//! A list whose rows have the same buttons, and which changes in any way while
//! a plan is made, carried out or approved: a step is done in the row that it
//! is for, or not at all.

use tokio::sync::oneshot;

use super::*;
use crate::gate::{ApprovalProof, ConfirmationGate, ConfirmationRequest, HumanDecision};
use crate::platform::Holder;

/// How many lists are tried. Each has its own number, which a failure names.
const LISTS: u64 = 1500;

/// Numbers that look random and are the same each time (SplitMix64).
struct Dice(u64);

impl Dice {
    fn throw(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.throw() % n.max(1) as u64) as usize
    }

    /// True once in `n` times.
    fn once_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn of<T: Clone>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())].clone()
    }
}

/// A row, whatever shows it.
#[derive(Clone, Debug)]
struct Row {
    /// Which one it is.
    key: u64,
    who: String,
    when: String,
    /// This goes on by itself.
    left: u64,
    /// This comes and goes.
    hint: bool,
    /// The first of the objects that show it, and of those for its texts.
    objects: u64,
    texts: u64,
}

/// How an app tells of its list.
#[derive(Clone, Debug)]
struct Style {
    /// What each row is in, and whether that has a name.
    around: Option<(Role, bool)>,
    /// All of a row goes by one identity.
    one_identity: bool,
    /// The texts of a row come before its buttons.
    texts_first: bool,
    /// What is out of sight is not told.
    only_in_sight: bool,
    high: f64,
}

/// What is on the screen.
#[derive(Clone, Debug)]
struct Shown {
    rows: Vec<Row>,
    ad: bool,
    dialog: bool,
    clock: u64,
    down: f64,
    /// The next number for a row or an object.
    next: u64,
}

const WHO: &[&str] = &["Anna", "Tom", "Kim", "Lena", "Omar"];

/// What each row has.
const CONTROLS: &[(Role, &str)] = &[
    (Role::CheckBox, "Select"),
    (Role::TextField, "Quantity"),
    (Role::Button, "Edit"),
    (Role::Button, "Open"),
    (Role::Button, "Delete"),
];

impl Shown {
    fn new(dice: &mut Dice) -> Self {
        let mut shown = Self {
            rows: Vec::new(),
            ad: dice.once_in(4),
            dialog: false,
            clock: 1,
            down: 0.0,
            next: 100,
        };
        for _ in 0..2 + dice.below(12) {
            let at = shown.rows.len();
            shown.another_row(dice, at);
        }
        shown
    }

    fn number(&mut self) -> u64 {
        self.next += 10;
        self.next
    }

    fn another_row(&mut self, dice: &mut Dice, at: usize) {
        let key = self.number();
        let row = Row {
            key,
            who: dice.of(WHO).into(),
            // No two rows say the same.
            when: format!("May {key}"),
            left: 60,
            hint: dice.once_in(3),
            objects: self.number(),
            texts: self.number(),
        };
        self.rows.insert(at, row);
    }

    /// Something happens to it.
    fn change(&mut self, dice: &mut Dice) -> &'static str {
        let n = self.rows.len();
        let kind = dice.below(16);
        match kind {
            0 => self.ad = !self.ad,
            1 => self.down += f64::from(dice.of(&[-300, -90, -40, 40, 90, 120, 300])),
            2 => {
                let at = dice.below(n + 1);
                self.another_row(dice, at);
            }
            3 if n > 0 => {
                self.rows.remove(dice.below(n));
            }
            4 => self.rows.reverse(),
            5 => self.rows.sort_by(|a, b| a.who.cmp(&b.who)),
            // Made anew: other objects, and nothing else.
            6 => {
                for i in 0..n {
                    self.rows[i].objects = self.number();
                    self.rows[i].texts = self.number();
                }
            }
            7 if n > 0 => {
                let i = dice.below(n);
                self.rows[i].objects = self.number();
            }
            8 if n > 0 => {
                let i = dice.below(n);
                self.rows[i].texts = self.number();
            }
            // The objects stay where they are and show other rows, as in a
            // list that makes only as many as there is room for.
            9..=11 if n > 1 => {
                let objects = self.rows.iter().map(|r| (r.objects, r.texts));
                let objects: Vec<(u64, u64)> = objects.collect();
                match dice.below(3) {
                    0 => self.rows.rotate_left(1 + dice.below(n - 1)),
                    1 => self.rows.reverse(),
                    _ => {
                        self.another_row(dice, 0);
                        self.rows.pop();
                    }
                }
                // Or only its buttons stay.
                let all = !dice.once_in(4);
                for (row, (objects, texts)) in self.rows.iter_mut().zip(objects) {
                    row.objects = objects;
                    row.texts = if all { texts } else { row.texts };
                }
            }
            12 => self.clock += 1,
            13 => self.dialog = !self.dialog,
            14 => self.rows.iter_mut().for_each(|row| row.left -= 1),
            15 if n > 0 => {
                let i = dice.below(n);
                self.rows[i].hint = !self.rows[i].hint;
            }
            _ => {}
        }
        const NAMES: [&str; 16] = [
            "ad",
            "scroll",
            "insert",
            "remove",
            "reverse",
            "sort",
            "anew",
            "one-anew",
            "texts-anew",
            "recycle",
            "recycle",
            "recycle",
            "clock",
            "dialog",
            "counts",
            "hint",
        ];
        NAMES[kind]
    }

    /// Its elements, each with the row that it is in.
    fn all(&self, style: &Style) -> Vec<(RawElement, Option<u64>)> {
        let mut out: Vec<(RawElement, Option<u64>)> = Vec::new();
        let mut add = |id: u64, role: &Role, label: &str, frame: Rect, parent: u32, row| {
            let e = RawElement {
                frame,
                parent: (id > 1).then_some(parent),
                ..part(id, role.clone(), label, 0.0)
            };
            out.push((e, row));
            (out.len() - 1) as u32
        };
        let wide = |y: f64, h: f64| Rect::new(0.0, y, 800.0, h);
        add(1, &Role::Window, "Shop", wide(0.0, 600.0), 0, None);
        let clock = format!("12:{}", 10 + self.clock);
        let at = Rect::new(700.0, 2.0, 60.0, 16.0);
        add(2, &Role::StaticText, &clock, at, 0, None);
        let page = add(3, &Role::WebArea, "Orders", wide(20.0, 580.0), 0, None);
        let mut y = 20.0 - self.down;
        add(4, &Role::Heading, "Orders", wide(y, 30.0), page, None);
        y += 40.0;
        if self.ad {
            add(5, &Role::Link, "Buy a boat", wide(y, 80.0), page, None);
            y += 90.0;
        }
        for row in &self.rows {
            let key = Some(row.key);
            let mut parent = page;
            if let Some((role, has_name)) = &style.around {
                let name = format!("{} {}", row.who, row.when);
                let name = if *has_name { name.as_str() } else { "" };
                let frame = wide(y, style.high);
                parent = add(row.objects, role, name, frame, page, key);
            }
            let left = format!("{} s left", row.left);
            let hint = if row.hint { "New" } else { "" };
            let texts = [&row.who, &row.when, &left, hint];
            let texts = texts.iter().enumerate().map(|(n, says)| {
                let at = Rect::new(10.0 + 70.0 * n as f64, y + 4.0, 60.0, 16.0);
                (row.texts + n as u64, &Role::StaticText, *says, at)
            });
            let controls = CONTROLS.iter().enumerate().map(|(n, (role, name))| {
                let x = 300.0 + 90.0 * n as f64;
                let at = Rect::new(x, y + style.high - 24.0, 80.0, 20.0);
                (row.objects + 1 + n as u64, role, *name, at)
            });
            let mut parts: Vec<_> = texts.filter(|(_, _, says, _)| !says.is_empty()).collect();
            let at = if style.texts_first { parts.len() } else { 0 };
            parts.splice(at..at, controls);
            for (id, role, name, at) in parts {
                add(id, role, name, at, parent, key);
            }
            y += style.high;
        }
        if self.dialog {
            let frame = Rect::new(200.0, 200.0, 400.0, 200.0);
            let dialog = add(6, &Role::Dialog, "Stay signed in?", frame, 0, None);
            let yes = Rect::new(300.0, 340.0, 80.0, 20.0);
            add(7, &Role::Button, "Yes", yes, dialog, None);
        }
        for (e, row) in out.iter_mut().filter(|_| style.one_identity) {
            let its = self.rows.iter().find(|r| Some(r.key) == *row);
            e.identity = its.map_or(e.identity, |r| r.objects);
        }
        out
    }
}

/// An app with such a list.
struct List {
    style: Style,
    shown: Mutex<Shown>,
    dice: Mutex<Dice>,
    /// It says when something changed.
    tells: bool,
    /// How often it changes: with a step, and while a person is asked.
    changes: [usize; 2],
    router: OnceLock<Arc<EventRouter>>,
    told: Mutex<Vec<&'static str>>,
    /// What was used, and in which row.
    done: Mutex<Vec<(String, Option<u64>)>>,
}

impl List {
    fn app() -> AppContext {
        AppContext {
            name: "Browser".into(),
            pid: Some(7),
            url: Some("https://shop.example.com".into()),
            ..AppContext::default()
        }
    }

    fn all(&self) -> Vec<(RawElement, Option<u64>)> {
        self.shown.lock().unwrap().all(&self.style)
    }

    fn change(&self, times: usize) {
        let mut dice = self.dice.lock().unwrap();
        for _ in 0..times {
            let what = self.shown.lock().unwrap().change(&mut dice);
            self.told.lock().unwrap().push(what);
        }
        if let Some(router) = self.router.get().filter(|_| self.tells && times > 0) {
            let n = AxNotification::LayoutChanged;
            router.ax_notification(ElementSource::Ax, n, None, Some(7));
        }
    }

    /// What is on top at a place.
    fn at(&self, at: Point) -> Option<(RawElement, Option<u64>)> {
        let all = self.all().into_iter().rev();
        all.into_iter().find(|(e, _)| e.frame.contains(at))
    }
}

fn live(e: RawElement) -> LiveElement {
    LiveElement {
        role: e.role,
        label: e.label,
        value: e.value,
        frame: e.frame,
        placed: true,
        enabled: true,
        focused: e.focused,
        secure: false,
        parent_label: None,
        autocomplete: None,
        input_type: None,
        by_keys: false,
        identity: e.identity,
        handle: e.handle,
        app: List::app(),
    }
}

impl PlatformAccessibility for List {
    fn name(&self) -> &'static str {
        "list"
    }
    fn snapshot<'a>(&'a self, _: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
        let window = Rect::new(0.0, 0.0, 800.0, 600.0);
        let told = |e: &RawElement| !self.style.only_in_sight || window.intersects(&e.frame);
        // What a part is in comes along with it.
        let (mut is, mut elements) = (Vec::new(), Vec::new());
        for (mut e, _) in self.all() {
            is.push(told(&e).then_some(elements.len() as u32));
            if told(&e) {
                e.parent = e.parent.and_then(|p| is[p as usize]);
                elements.push(e);
            }
        }
        let all = RawSnapshot {
            source: ElementSource::Ax,
            app: Self::app(),
            elements,
        };
        Box::pin(async { Ok(vec![all]) })
    }
    fn read_live(&self, h: NativeHandle) -> PlatformFuture<'_, LiveElement> {
        let e = self.all().into_iter().find(|(e, _)| e.handle == h);
        Box::pin(async { e.map(|(e, _)| live(e)).ok_or(PlatformError::ElementGone) })
    }
    fn perform(&self, h: NativeHandle, _: ElementOp) -> PlatformFuture<'_, ()> {
        let Some((e, row)) = self.all().into_iter().find(|(e, _)| e.handle == h) else {
            return Box::pin(async { Err(PlatformError::ElementGone) });
        };
        self.told.lock().unwrap().push("STEP");
        self.done.lock().unwrap().push((e.label, row));
        self.change(self.changes[0]);
        Box::pin(async { Ok(()) })
    }
    fn offers<'a>(&'a self, _: NativeHandle, _: &'a ElementOp) -> PlatformFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }
    fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async { Ok(None) })
    }
    fn hit_test(&self, at: Point) -> PlatformFuture<'_, Option<LiveElement>> {
        let hit = self.at(at).map(|(e, _)| live(e));
        Box::pin(async { Ok(hit) })
    }
    fn holders(&self, h: NativeHandle) -> PlatformFuture<'_, Vec<Holder>> {
        let all = self.all();
        let first = all.iter().find(|(e, _)| e.handle == h);
        let up = std::iter::successors(first, |(e, _)| Some(&all[e.parent? as usize]));
        let holders = up.map(|(e, _)| Holder {
            handle: e.handle,
            identity: e.identity,
            role: e.role.clone(),
        });
        let holders = holders.collect();
        Box::pin(async { Ok(holders) })
    }
    fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
        Box::pin(async { Ok(Self::app()) })
    }
}

/// Somebody who says yes to all, after a while.
struct Yes(Arc<List>);

impl ConfirmationGate for Yes {
    fn request(&self, req: ConfirmationRequest) -> oneshot::Receiver<HumanDecision> {
        self.0.told.lock().unwrap().push("CARD");
        self.0.change(self.0.changes[1]);
        self.0.told.lock().unwrap().push("YES");
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(HumanDecision::Approve(ApprovalProof::for_request(&req)));
        rx
    }
}

/// How the plans went.
#[derive(Clone, Debug, Default)]
struct Sum {
    planned: usize,
    done: usize,
    wrong: Vec<String>,
    /// Not done, although it could have been.
    needless: usize,
}

/// Something that acts on such an app, and what it does with the mouse.
fn engine(list: &Arc<List>, gate: Arc<dyn ConfirmationGate>) -> (Arc<Engine>, Arc<RecordingInput>) {
    let input = Arc::new(RecordingInput::default());
    let e = Engine::new(EngineParts {
        primary: list.clone(),
        primary_source: ElementSource::Ax,
        extra: Vec::new(),
        input: input.clone(),
        overlay: None,
        audio: None,
        capture: None,
        tools: None,
        grounder: None,
        decisions: None,
        gate,
        firewall: Firewall::default(),
        config: EngineConfig::default(),
    });
    let _ = list.router.set(e.router().clone());
    (e, input)
}

/// How a plan for the list `number` went.
async fn play(number: u64, sum: &mut Sum) {
    let mut dice = Dice(number);
    let style = Style {
        around: dice.of(&[
            None,
            Some((Role::Row, false)),
            Some((Role::Row, true)),
            Some((Role::Group, false)),
        ]),
        one_identity: dice.once_in(4),
        texts_first: !dice.once_in(4),
        only_in_sight: !dice.once_in(4),
        high: dice.of(&[30.0, 60.0]),
    };
    let shown = Shown::new(&mut dice);
    let mode = dice.of(&[ExecMode::Background, ExecMode::Background, ExecMode::Drive]);
    let steps = match mode {
        ExecMode::Drive => 1,
        _ => 1 + dice.below(3),
    };
    let before = dice.below(3);
    let list = Arc::new(List {
        style,
        shown: Mutex::new(shown),
        tells: !dice.once_in(3),
        changes: [dice.below(3), dice.below(3)],
        dice: Mutex::new(Dice(!number)),
        router: OnceLock::new(),
        told: Mutex::default(),
        done: Mutex::default(),
    });
    let (e, input) = engine(&list, Arc::new(Yes(list.clone())));

    let screen = e.observe().await.unwrap();
    let all = list.all();
    // What is planned is for a row that the look tells of.
    let of_a_row = |t: &Element| {
        let is_it = |e: &RawElement| e.label == t.label && e.role == t.role && e.frame == t.frame;
        let (e, row) = all.iter().find(|(e, _)| is_it(e))?;
        let row = (*row)?;
        let its =
            |(e, of): &&(RawElement, Option<u64>)| *of == Some(row) && e.role == Role::StaticText;
        let mut texts = all.iter().filter(its);
        let told = texts.all(|(e, _)| screen.elements.iter().any(|s| s.label == e.label));
        let used = CONTROLS.iter().any(|(_, name)| *name == t.label);
        (used && told).then(|| (t.token, e.clone(), row))
    };
    let can: Vec<_> = screen.elements.iter().filter_map(of_a_row).collect();
    if can.is_empty() {
        return;
    }
    let plan: Vec<_> = (0..steps).map(|_| dice.of(&can)).collect();
    let actions = plan.iter().map(|(token, e, _)| {
        let target = Target {
            label: dice.once_in(2).then(|| e.label.clone()),
            ..Target::token(*token)
        };
        match e.label.as_str() {
            _ if mode == ExecMode::Drive => click(target),
            "Quantity" => set(target),
            _ => press(target),
        }
    });
    let batch = Batch {
        id: None,
        mode,
        actions: actions.collect(),
    };
    list.change(before);
    e.run_batch(batch, None, None).await;
    let mut done = list.done.lock().unwrap().clone();
    for p in input.posted() {
        if let Posted::Mouse(m) = p
            && matches!(m.kind, MouseEventKind::Down(_))
        {
            let hit = list.at(m.at).map(|(e, row)| (e.label, row));
            done.push(hit.unwrap_or_default());
        }
    }
    sum.planned += plan.len();
    sum.done += done.len();
    let st = &list.style;
    let style = format!(
        "{mode:?} tells={} {} one_id={} first={} cut={} high={} | {}",
        list.tells,
        match &st.around {
            None => "flat",
            Some((_, true)) => "named",
            _ => "unnamed",
        },
        st.one_identity,
        st.texts_first,
        st.only_in_sight,
        st.high,
        list.told.lock().unwrap().join(" ")
    );
    for ((_, e, row), did) in plan.iter().zip(&done) {
        if (e.label.clone(), Some(*row)) != *did {
            let what = format!("{number} {style} | {:?} {row} -> {did:?}", e.label);
            sum.wrong.push(what);
            break;
        }
    }
    if let Some((_, e, row)) = plan.get(done.len()) {
        let top = list.at(e.frame.center());
        let there = list.all().into_iter().any(|(now, of)| {
            of == Some(*row)
                && (now.handle, now.identity) == (e.handle, e.identity)
                && now.frame == e.frame
        });
        if there && top.is_some_and(|(top, _)| top.handle == e.handle) {
            sum.needless += 1;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_step_is_done_in_its_row_or_not_at_all() {
    let number = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let (from, lists) = (
        number("FROM").unwrap_or(0),
        number("LISTS").unwrap_or(LISTS),
    );
    let mut sum = Sum::default();
    for number in from..from + lists {
        play(number, &mut sum).await;
    }
    println!(
        "SUM {} done of {}, {} needless",
        sum.done, sum.planned, sum.needless
    );
    assert!(sum.wrong.is_empty(), "{:#?}", sum.wrong);
    assert!(sum.done * 3 > sum.planned, "too few are done: {sum:?}");
}

/// Somebody who says yes after something has happened.
struct YesAfter(Arc<List>, fn(&mut Shown));

impl ConfirmationGate for YesAfter {
    fn request(&self, req: ConfirmationRequest) -> oneshot::Receiver<HumanDecision> {
        (self.1)(&mut self.0.shown.lock().unwrap());
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(HumanDecision::Approve(ApprovalProof::for_request(&req)));
        rx
    }
}

/// "Delete" in the second of three rows, while this happens before the step and
/// while a person is asked: whether that row was deleted, or none.
async fn delete(before: fn(&mut Shown), asked: fn(&mut Shown)) -> bool {
    let mut shown = Shown::new(&mut Dice(3));
    shown.rows.truncate(1);
    for at in 1..3 {
        shown.another_row(&mut Dice(at as u64), at);
    }
    let list = Arc::new(List {
        style: Style {
            around: Some((Role::Row, false)),
            one_identity: false,
            texts_first: true,
            only_in_sight: true,
            high: 30.0,
        },
        shown: Mutex::new(shown),
        dice: Mutex::new(Dice(0)),
        tells: false,
        changes: [0, 0],
        router: OnceLock::new(),
        told: Mutex::default(),
        done: Mutex::default(),
    });
    let (e, _) = engine(&list, Arc::new(YesAfter(list.clone(), asked)));
    let screen = e.observe().await.unwrap();
    let mut buttons = screen.elements.iter().filter(|e| e.label == "Delete");
    let second = buttons.nth(1).unwrap().token;
    let key = list.shown.lock().unwrap().rows[1].key;
    before(&mut list.shown.lock().unwrap());
    let plan = Batch {
        id: None,
        mode: ExecMode::Background,
        actions: vec![press(Target::token(second))],
    };
    e.run_batch(plan, None, None).await;
    let done = list.done.lock().unwrap().clone();
    assert!(done.iter().all(|(_, row)| *row == Some(key)), "{done:?}");
    !done.is_empty()
}

/// Many a list makes only as many rows as there is room for. After a scroll, the
/// same button is another row's.
#[tokio::test(start_paused = true)]
async fn a_button_that_is_another_rows_by_now_is_not_pressed() {
    let other_rows = |shown: &mut Shown| {
        let objects: Vec<_> = shown.rows.iter().map(|r| (r.objects, r.texts)).collect();
        shown.rows.rotate_left(1);
        for (row, its) in shown.rows.iter_mut().zip(objects) {
            (row.objects, row.texts) = its;
        }
    };
    let nothing = |_: &mut Shown| {};
    assert!(delete(nothing, nothing).await);
    assert!(!delete(other_rows, nothing).await);
    assert!(!delete(nothing, other_rows).await);
    // A time that goes on makes no other row of it, nor do texts made anew.
    let goes_on = |shown: &mut Shown| shown.rows.iter_mut().for_each(|r| r.left -= 1);
    let anew = |shown: &mut Shown| shown.rows[1].texts = shown.number();
    assert!(delete(goes_on, nothing).await);
    assert!(delete(nothing, goes_on).await);
    assert!(delete(anew, nothing).await);
    assert!(delete(nothing, anew).await);
}
