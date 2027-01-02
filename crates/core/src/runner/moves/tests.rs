use std::sync::atomic::AtomicU64;
use std::sync::{Mutex, OnceLock};

use super::*;
use crate::action::MouseButton;
use crate::events::AxNotification;
use crate::gate::DenyAllGate;
use crate::input::recording::{Posted, RecordingInput};
use crate::platform::{MouseEventKind, PlatformFuture};

mod rows;

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// What becomes of a page when something in it is used.
type Change = fn(&mut Vec<RawElement>);

/// What a browser does to bring one of them into view, and maybe to the middle,
/// and what it says to that.
type Brings = fn(&mut Vec<RawElement>, usize, bool) -> bool;

/// A page with a form in a browser.
struct Page {
    all: Mutex<Vec<RawElement>>,
    /// When it was scrolled. It shows that so much later, glides for so long,
    /// and by so much.
    turned: Mutex<Option<Instant>>,
    scrolls: (Duration, Duration, f64),
    /// It stands still for so long half way.
    halts: Mutex<Duration>,
    change: Option<Change>,
    /// That comes of this one of it.
    by: AtomicU64,
    /// A look has what begins above that.
    sight: Mutex<f64>,
    /// The browser says that something changed.
    tells: bool,
    router: OnceLock<Arc<EventRouter>>,
    done: Mutex<Vec<String>>,
    brings: Mutex<Option<Brings>>,
    /// How often it was asked for that.
    asked: AtomicUsize,
    /// It does nothing with an element itself: that takes the pointer.
    by_pointer: AtomicBool,
    /// Its app says of these that they are out of sight.
    hidden: Mutex<Vec<u64>>,
    /// It was asked so often what is at a place when this becomes of it.
    later: Mutex<Option<(usize, Change)>>,
}

fn part(id: u64, role: Role, label: &str, y: f64) -> RawElement {
    let (high, parent) = match role {
        Role::Window => (600.0, None),
        Role::WebArea => (600.0, Some(0)),
        _ => (20.0, Some(1)),
    };
    RawElement {
        handle: NativeHandle(id),
        identity: id,
        role,
        label: label.into(),
        value: None,
        frame: Rect::new(20.0, y, 400.0, high),
        enabled: true,
        focused: false,
        selected: false,
        secure: false,
        parent,
    }
}

impl Page {
    fn new(scrolls: (Duration, Duration, f64), change: Option<Change>, tells: bool) -> Arc<Self> {
        let all = vec![
            part(1, Role::Window, "Courses", 0.0),
            part(2, Role::WebArea, "Courses", 0.0),
            part(3, Role::Link, "Home", 5.0),
            part(4, Role::TextField, "Name", 60.0),
            part(5, Role::StaticText, "Please tell us your name", 90.0),
            part(6, Role::TextField, "Email", 120.0),
            part(7, Role::CheckBox, "Newsletter", 150.0),
            part(8, Role::Button, "Next", 180.0),
            part(9, Role::StaticText, "We answer within a day", 500.0),
        ];
        Arc::new(Self {
            all: Mutex::new(all),
            turned: Mutex::default(),
            scrolls,
            halts: Mutex::default(),
            change,
            by: AtomicU64::new(4),
            sight: Mutex::new(600.0),
            tells,
            router: OnceLock::new(),
            done: Mutex::default(),
            brings: Mutex::default(),
            asked: AtomicUsize::default(),
            by_pointer: AtomicBool::default(),
            hidden: Mutex::default(),
            later: Mutex::default(),
        })
    }

    fn app(&self) -> AppContext {
        AppContext {
            name: "Browser".into(),
            pid: Some(7),
            url: Some("https://courses.example.com".into()),
            ..AppContext::default()
        }
    }

    /// The browser says so.
    fn has_changed(&self) {
        let n = AxNotification::LayoutChanged;
        let router = self.router.get().unwrap();
        router.ax_notification(ElementSource::Ax, n, None, Some(7));
    }

    /// Its bar at the top stays where it is.
    fn now(&self) -> Vec<RawElement> {
        let (later, glides, by) = self.scrolls;
        let since = self.turned.lock().unwrap().map(|at| at + later);
        let since = since.map_or(Duration::ZERO, |at| Instant::now().duration_since(at));
        let halts = *self.halts.lock().unwrap();
        let since = since.min((glides / 2).max(since.saturating_sub(halts)));
        let share = (since.as_secs_f64() / glides.as_secs_f64()).min(1.0);
        let mut all = self.all.lock().unwrap().clone();
        for e in all.iter_mut().filter(|e| e.identity > 3) {
            e.frame.y -= by * share;
        }
        all
    }
}

impl PlatformAccessibility for Page {
    fn name(&self) -> &'static str {
        "page"
    }
    fn snapshot<'a>(&'a self, _: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
        let mut elements = self.now();
        let sight = *self.sight.lock().unwrap();
        elements.retain(|e| e.frame.y < sight);
        let all = RawSnapshot {
            source: ElementSource::Ax,
            app: self.app(),
            elements,
        };
        Box::pin(async { Ok(vec![all]) })
    }
    fn read_live(&self, h: NativeHandle) -> PlatformFuture<'_, LiveElement> {
        let e = self.now().into_iter().find(|e| e.handle == h);
        let live = e.map(|e| LiveElement {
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
            app: self.app(),
        });
        Box::pin(async { live.ok_or(PlatformError::ElementGone) })
    }
    fn perform(&self, h: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()> {
        let mut all = self.all.lock().unwrap();
        let Some(e) = all.iter_mut().find(|e| e.handle == h) else {
            return Box::pin(async { Err(PlatformError::ElementGone) });
        };
        match op {
            ElementOp::ScrollBy { .. } => *self.turned.lock().unwrap() = Some(Instant::now()),
            ElementOp::SetValue(text) => e.value = Some(text),
            _ => {}
        }
        self.done.lock().unwrap().push(e.label.clone());
        let by = self.by.load(Ordering::SeqCst);
        if let Some(change) = self.change.filter(|_| h.0 == by) {
            change(&mut all);
            if self.tells {
                self.has_changed();
            }
        }
        Box::pin(async { Ok(()) })
    }
    fn offers<'a>(&'a self, _: NativeHandle, _: &'a ElementOp) -> PlatformFuture<'a, bool> {
        let does = !self.by_pointer.load(Ordering::SeqCst);
        Box::pin(async move { Ok(does) })
    }
    fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async { Ok(None) })
    }
    /// What comes later is on top.
    fn hit_test(&self, at: Point) -> PlatformFuture<'_, Option<LiveElement>> {
        let all = self.now();
        let hit = all.iter().rev().find(|e| e.frame.contains(at));
        let hit = hit.map(|e| e.handle);
        let mut later = self.later.lock().unwrap();
        if let Some((n, change)) = *later {
            *later = n.checked_sub(1).map(|n| (n, change));
            if n == 0 {
                change(&mut self.all.lock().unwrap());
            }
        }
        Box::pin(async move {
            match hit {
                Some(h) => self.read_live(h).await.map(Some),
                None => Ok(None),
            }
        })
    }
    fn bring_into_view(&self, h: NativeHandle, clear: bool) -> PlatformFuture<'_, bool> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let mut all = self.all.lock().unwrap();
        let i = all.iter().position(|e| e.handle == h).unwrap();
        let does = self.brings.lock().unwrap().unwrap();
        let done = does(&mut all, i, clear);
        Box::pin(async move { Ok(done) })
    }
    fn out_of_sight(&self, h: NativeHandle) -> PlatformFuture<'_, bool> {
        let hidden = self.hidden.lock().unwrap().contains(&h.0);
        Box::pin(async move { Ok(hidden) })
    }
    fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
        Box::pin(async { Ok(self.app()) })
    }
}

/// A step for the element of this name, as it is numbered on the screen.
type Step = (&'static str, fn(Target) -> Action);

/// Does the steps: how that went, and how long it took.
async fn run(page: &Arc<Page>, steps: &[Step]) -> (BatchStatus, Duration) {
    plan_and_run(&engine(page), page, steps, None).await
}

fn engine(page: &Arc<Page>) -> Arc<Engine> {
    engine_with(page, Arc::default())
}

fn engine_with(page: &Arc<Page>, input: Arc<RecordingInput>) -> Arc<Engine> {
    let e = Engine::new(EngineParts {
        primary: page.clone(),
        primary_source: ElementSource::Ax,
        extra: Vec::new(),
        input,
        overlay: None,
        audio: None,
        capture: None,
        tools: None,
        grounder: None,
        decisions: None,
        gate: Arc::new(DenyAllGate),
        firewall: Firewall::default(),
        config: EngineConfig::default(),
    });
    let _ = page.router.set(e.router().clone());
    e
}

/// A look, and the steps that somebody plans on it. `meanwhile`: what becomes
/// of the page while that takes its time.
async fn plan_and_run(
    e: &Arc<Engine>,
    page: &Arc<Page>,
    steps: &[Step],
    meanwhile: Option<Change>,
) -> (BatchStatus, Duration) {
    plan_and_run_in(ExecMode::Background, e, page, steps, meanwhile).await
}

async fn plan_and_run_in(
    mode: ExecMode,
    e: &Arc<Engine>,
    page: &Arc<Page>,
    steps: &[Step],
    meanwhile: Option<Change>,
) -> (BatchStatus, Duration) {
    let screen = e.observe().await.unwrap();
    let token = |name: &str| {
        let mut all = screen.elements.iter().rev();
        Target::token(all.find(|e| e.label == name).unwrap().token)
    };
    let actions = steps.iter().map(|(name, step)| step(token(name))).collect();
    if let Some(change) = meanwhile {
        change(&mut page.all.lock().unwrap());
        if page.tells {
            page.has_changed();
        }
    }
    let batch = Batch {
        id: None,
        mode,
        actions,
    };
    let start = Instant::now();
    let res = e.run_batch(batch, None, None).await;
    (res.status, start.elapsed())
}

fn set(target: Target) -> Action {
    Action::SetValue {
        target,
        value: "Ann".into(),
    }
}

fn press(target: Target) -> Action {
    Action::Press { target }
}

fn click(target: Target) -> Action {
    Action::Click {
        target,
        button: MouseButton::Left,
        count: 1,
        modifiers: Vec::new(),
    }
}

fn scroll(target: Target) -> Action {
    Action::Scroll {
        target: Some(target),
        dx: 0,
        dy: 300,
    }
}

/// A scroll is over when the page shows it and has come to rest. Where that
/// does not come, as at the end of a page, it is not waited for long. It may be
/// aimed at the page or at something small in it, by its number or by its name,
/// and then nobody may have looked before.
#[tokio::test(start_paused = true)]
async fn a_scroll_is_over_when_the_page_has_moved() {
    for (later, glides, halts, by) in [
        (0, 1, 0, 300.0),
        (150, 1, 0, 300.0),
        (80, 200, 0, 300.0),
        (80, 200, 50, 300.0),
        // It has a lot to draw on its way.
        (80, 200, 150, 300.0),
        // That is the end of the page.
        (80, 200, 0, 100.0),
        (0, 1, 0, 0.0),
    ] {
        for (aim, role) in [("Courses", "web_area"), ("Email", "text_field")] {
            let page = Page::new((ms(later), ms(glides), by), None, false);
            *page.halts.lock().unwrap() = ms(halts);
            let there = match by > 0.0 {
                true => ms(later + glides + halts),
                false => SCROLL_SHOWS_WITHIN,
            };
            let rests = match by < 300.0 {
                true => SCROLL_HALTS_FOR,
                false => SCROLL_RESTS_FOR,
            };
            let soon = there + SCROLL_LOOK * (rests + 1);
            let numbered = run(&page, &[(aim, scroll)]).await;
            *page.turned.lock().unwrap() = None;
            let batch = Batch {
                id: None,
                mode: ExecMode::Background,
                actions: vec![scroll(Target::label_role(aim, role))],
            };
            let start = Instant::now();
            let res = engine(&page).run_batch(batch, None, None).await;
            for (status, took) in [numbered, (res.status, start.elapsed())] {
                assert!(status == BatchStatus::Completed, "{aim}: {status:?}");
                let well = took >= there && took <= soon;
                assert!(well, "{aim}, {later}, {glides}, {halts}, {by}: {took:?}");
            }
        }
    }
}

/// A wheel turns by whole clicks, and never further than to the nearest. Where
/// nobody knows how far one goes, it is to go as far as it was told.
#[test]
fn how_far_a_scroll_is_to_go() {
    assert_eq!(goes(0, 300, None), 300.0);
    assert_eq!(goes(-500, 20, None), 500.0);
    assert_eq!(goes(0, -290, Some(120.0)), 240.0);
    assert_eq!(goes(0, 310, Some(120.0)), 310.0);
    assert_eq!(goes(0, 10, Some(120.0)), 10.0);
    assert_eq!(goes(0, 300, Some(0.0)), 300.0);
}

/// The page takes back what it said below the field that was filled in.
fn no_hint(all: &mut Vec<RawElement>) {
    all.remove(4);
    for e in &mut all[4..] {
        e.frame.y -= 30.0;
    }
}

/// And it makes the field after that anew.
fn anew(all: &mut Vec<RawElement>) {
    no_hint(all);
    (all[4].handle, all[4].identity) = (NativeHandle(20), 20);
}

#[tokio::test(start_paused = true)]
async fn a_field_that_a_page_moves_or_makes_anew_is_still_filled_in() {
    let twice: Change = |all| {
        no_hint(all);
        all.push(part(21, Role::TextField, "Email", 400.0));
    };
    let asks: Change = |all| {
        no_hint(all);
        all.push(part(22, Role::Dialog, "Leave this page?", 100.0));
    };
    let other: Change = |all| {
        anew(all);
        all[4].label = "Phone".into();
    };
    let cases: [(Change, Step, bool); 7] = [
        (no_hint, ("Email", set), true),
        (anew, ("Email", set), true),
        (no_hint, ("Newsletter", press), true),
        // It may do something else by now.
        (no_hint, ("Next", press), false),
        (twice, ("Email", set), false),
        (asks, ("Email", set), false),
        (other, ("Email", set), false),
    ];
    for (i, (change, step, goes)) in cases.into_iter().enumerate() {
        for tells in [true, false] {
            let page = Page::new((ms(0), ms(1), 0.0), Some(change), tells);
            let (status, _) = run(&page, &[("Name", set), step]).await;
            let done = page.done.lock().unwrap().clone();
            assert_eq!(status == BatchStatus::Completed, goes, "{i}: {status:?}");
            assert_eq!(done.len(), 1 + usize::from(goes), "{i}: {done:?}");
        }
    }
}

/// There may be another field of that name, and what was planned was not for it.
#[tokio::test(start_paused = true)]
async fn another_field_of_the_same_name_is_left_alone() {
    // The page is scrolled: what was there is below it now, and what looks the
    // same in its place is for another address.
    let another_block: Change = |all| {
        let its = all[3..8].iter().cloned().map(|mut e| {
            e.identity += 40;
            e.handle.0 += 40;
            e
        });
        let its: Vec<RawElement> = its.collect();
        for e in &mut all[3..] {
            e.frame.y += 600.0;
        }
        all.splice(3..3, its);
    };
    // A button may lead on to another page, whatever that is made of.
    let (name, next) = (("Name", 4), ("Next", 8));
    let cases: [(Change, (&str, u64), Step, bool); 8] = [
        (another_block, name, ("Email", set), false),
        (another_block, name, ("Newsletter", press), false),
        (no_hint, name, ("Email", set), true),
        (anew, name, ("Email", set), true),
        (no_hint, next, ("Email", set), false),
        (anew, next, ("Email", set), false),
        (anew, next, ("Newsletter", press), false),
        (no_hint, ("Newsletter", 7), ("Email", set), true),
    ];
    for (i, (change, (by, id), step, goes)) in cases.into_iter().enumerate() {
        for tells in [true, false] {
            let page = Page::new((ms(0), ms(1), 0.0), Some(change), tells);
            page.by.store(id, Ordering::SeqCst);
            let first = (
                by,
                if by == "Name" { set } else { press } as fn(Target) -> Action,
            );
            let (status, _) = run(&page, &[first, step]).await;
            let done = page.done.lock().unwrap().clone();
            assert_eq!(status == BatchStatus::Completed, goes, "{i}: {status:?}");
            assert_eq!(done.len(), 1 + usize::from(goes), "{i}: {done:?}");
        }
    }
    // Nor after a Return, which may have sent the first answer.
    let enter = |target: Target| Action::Type {
        text: "Ann\n".into(),
        clear_first: false,
        target: Some(target),
    };
    assert!(!only_fills_in(&enter(Target::default()), None));
}

/// What becomes of the page while a model thinks, the step that it plans, and
/// whether that is done.
type Case = (Change, &'static str, fn(Target) -> Action, bool);

/// Something new at the top, and the rest goes down: some of it out of sight.
fn an_ad(all: &mut Vec<RawElement>) {
    for e in &mut all[3..] {
        e.frame.y += 90.0;
    }
    all.insert(3, part(30, Role::Link, "Buy a boat", 60.0));
}

/// A page goes on loading, or shows an ad, while a model thinks: what is below
/// goes down. The first step is done then, wherever its button is. Not if that
/// may do something else by now, and not without a new look if somebody has to
/// approve it.
#[tokio::test(start_paused = true)]
async fn the_first_step_goes_on_where_a_page_moved_by_itself() {
    let a_clock: Change = |all| all[10].label = "12:31".into();
    // The list has the same buttons, for other courses.
    let other_rows: Change = |all| {
        an_ad(all);
        all[5].label = "Please tell us your street".into();
    };
    let another: Change = |all| {
        an_ad(all);
        (all[8].handle, all[8].identity) = (NativeHandle(31), 31);
    };
    let other_name: Change = |all| all[7].label = "Pay now".into();
    let other_order: Change = |all| {
        an_ad(all);
        all.swap(4, 5);
    };
    let gone: Change = |all| {
        an_ad(all);
        all.remove(8);
    };
    let asks: Change = |all| {
        an_ad(all);
        all.push(part(32, Role::Dialog, "Leave this page?", 100.0));
    };
    // Of a row at the edge, its text is out of sight.
    let half_a_row: Change = |all| {
        an_ad(all);
        all.last_mut().unwrap().label.clear();
    };
    let other_row: Change = |all| {
        an_ad(all);
        all.last_mut().unwrap().label = "Tom".into();
    };
    let cases: [Case; 14] = [
        (an_ad, "Next", press, true),
        (an_ad, "Home", press, true),
        (an_ad, "Email", set, true),
        (an_ad, "Newsletter", press, true),
        // That is in the window of the browser, and so is a button that moved.
        (a_clock, "Next", press, true),
        (an_ad, "Reload", press, false),
        (other_rows, "Next", press, false),
        (another, "Next", press, false),
        (other_name, "Next", press, false),
        (other_order, "Next", press, false),
        (gone, "Next", press, false),
        (asks, "Next", press, false),
        (half_a_row, "Next", press, true),
        (other_row, "Next", press, false),
    ];
    for (i, (change, name, step, goes)) in cases.into_iter().enumerate() {
        for (tells, sight) in [(true, 600.0), (true, 200.0), (false, 600.0)] {
            let page = Page::new((ms(0), ms(1), 0.0), None, tells);
            *page.sight.lock().unwrap() = sight;
            for (id, role, text, parent) in [
                (40, Role::Button, "Reload", 0),
                (41, Role::StaticText, "12:30", 0),
                (42, Role::Row, "Anna", 1),
            ] {
                let more = RawElement {
                    parent: Some(parent),
                    ..part(id, role, text, 180.0)
                };
                page.all.lock().unwrap().push(more);
            }
            let e = engine(&page);
            let (status, _) = plan_and_run(&e, &page, &[(name, step)], Some(change)).await;
            let done = page.done.lock().unwrap().clone();
            let case = format!("{i}, {tells}, {sight}: {status:?}");
            assert_eq!(status == BatchStatus::Completed, goes, "{case}");
            assert_eq!(done.len(), usize::from(goes), "{case} {done:?}");
        }
    }
    // With a clock in the page, what is right beside the button has to be enough.
    // Firefox says what a page is called only after what is in it. Another name
    // is another page.
    let named: Change = |all| {
        all[1].label = "Courses".into();
        all[12].label = "12:31".into();
    };
    for (name, goes) in [("Courses", true), ("", true), ("Your courses", false)] {
        let page = Page::new((ms(0), ms(1), 0.0), None, true);
        {
            let mut all = page.all.lock().unwrap();
            all[1].label = name.into();
            for (id, role, text, parent) in [
                (40, Role::Group, "Level", 1),
                (41, Role::RadioButton, "Beginner", 9),
                (42, Role::RadioButton, "Advanced", 9),
                (43, Role::StaticText, "12:30", 1),
            ] {
                all.push(RawElement {
                    parent: Some(parent),
                    ..part(id, role, text, id as f64 * 10.0)
                });
            }
        }
        let e = engine(&page);
        let (status, _) = plan_and_run(&e, &page, &[("Advanced", press)], Some(named)).await;
        assert_eq!(
            status == BatchStatus::Completed,
            goes,
            "{name:?}: {status:?}"
        );
    }
    // What was pressed just now may be why the page changes, only later.
    let page = Page::new((ms(0), ms(1), 0.0), None, true);
    let e = engine(&page);
    for (name, change, goes) in [
        ("Next", None, true),
        ("Next", Some(an_ad as Change), false),
        ("Newsletter", Some(an_ad as Change), true),
        ("Next", Some(an_ad as Change), true),
    ] {
        let (status, _) = plan_and_run(&e, &page, &[(name, press)], change).await;
        assert_eq!(status == BatchStatus::Completed, goes, "{name}: {status:?}");
    }
    // Nobody is asked about a step that was planned on another screen.
    let page = Page::new((ms(0), ms(1), 0.0), None, true);
    page.all.lock().unwrap()[7].label = "Delete account".into();
    let e = engine(&page);
    for (change, asked) in [(None, true), (Some(an_ad as Change), false)] {
        let (status, _) = plan_and_run(&e, &page, &[("Delete account", press)], change).await;
        let denied = matches!(status, BatchStatus::Denied { .. });
        assert_eq!(denied, asked, "{status:?}");
    }
    assert!(page.done.lock().unwrap().is_empty());
}

/// What is scrolled may have grown, have another name or be somewhere else.
#[tokio::test(start_paused = true)]
async fn a_page_that_changed_is_still_scrolled() {
    let grew: Change = |all| {
        no_hint(all);
        all[1].frame.h += 90.0;
        all[1].label = "Courses (1)".into();
    };
    let gone: Change = |all| {
        (all[1].handle, all[1].identity) = (NativeHandle(30), 30);
        all[1].frame.h += 90.0;
    };
    for (change, goes) in [(no_hint as Change, true), (grew, true), (gone, false)] {
        for tells in [true, false] {
            let page = Page::new((ms(0), ms(1), 300.0), Some(change), tells);
            let (status, _) = run(&page, &[("Name", set), ("Courses", scroll)]).await;
            assert_eq!(status == BatchStatus::Completed, goes, "{status:?}");
        }
    }
}

/// Where "Next" is once the page has shown an ad: so far down.
fn down_to(all: &mut Vec<RawElement>, y: f64) {
    an_ad(all);
    let by = y - all[8].frame.y;
    for e in &mut all[4..] {
        e.frame.y += by;
    }
}

/// The page is scrolled until what is `i` is there. What stays where it is has
/// no number below 60.
fn scrolled_to(all: &mut [RawElement], i: usize, y: f64) {
    let by = y - all[i].frame.y;
    for e in all[3..].iter_mut().filter(|e| e.identity < 60) {
        e.frame.y += by;
    }
}

/// How a step went, and where the pointer did it.
async fn pointed(
    page: &Arc<Page>,
    (mode, step): (ExecMode, Step),
    screen: Rect,
    meanwhile: Change,
) -> (BatchStatus, Vec<Point>) {
    use MouseEventKind::{Down, Move};
    let input = Arc::new(RecordingInput {
        screens: vec![screen],
        ..RecordingInput::default()
    });
    let e = engine_with(page, input.clone());
    let (status, _) = plan_and_run_in(mode, &e, page, &[step], Some(meanwhile)).await;
    let places = input.posted().into_iter().filter_map(|p| match p {
        Posted::Mouse(m) => {
            assert!(screen.contains(m.at), "{m:?}");
            matches!(m.kind, Down(_)).then_some(m.at)
        }
        Posted::Scroll { at, .. } => Some(at),
        other => panic!("{other:?}"),
    });
    let places: Vec<_> = places.collect();
    let moved = input.posted().iter().any(|p| match p {
        Posted::Mouse(m) => m.kind == Move,
        _ => false,
    });
    assert_eq!(moved, !places.is_empty(), "{status:?}");
    (status, places)
}

/// A click goes to the nearest edge of the screen if there is nothing at its
/// place, and what is there gets it. So what has been pushed out of view is
/// brought back first, clear of what stays at the edge of the page, or else the
/// pointer stays where it is.
#[tokio::test(start_paused = true)]
async fn the_pointer_goes_only_where_something_is_to_be_seen() {
    let screen = Rect::new(0.0, 0.0, 800.0, 600.0);
    let at = |y: f64| Some(Point::new(220.0, y));
    let as_far_as_needed: Brings = |all, i, clear| {
        scrolled_to(all, i, if clear { 290.0 } else { 580.0 });
        true
    };
    let does_not: Brings = |_, _, _| false;
    let only_says_so: Brings = |_, _, _| true;
    let to_another: Brings = |all, i, _| {
        scrolled_to(all, i, 290.0);
        all[i].label = "Pay now".into();
        true
    };
    let gone: Change = |all| down_to(all, 700.0);
    let most_of_it: Change = |all| down_to(all, 595.0);
    let half_of_it: Change = |all| down_to(all, 591.0);
    let a_bar: Change = |all| {
        down_to(all, 700.0);
        let mut bar = part(60, Role::Button, "Accept cookies", 540.0);
        bar.frame.h = 60.0;
        all.push(bar);
    };
    let higher: Change = |all| down_to(all, 450.0);
    let cases: [(Change, Brings, f64, Option<Point>, usize); 9] = [
        (gone, as_far_as_needed, 600.0, at(590.0), 1),
        (a_bar, as_far_as_needed, 600.0, at(300.0), 2),
        (gone, does_not, 600.0, None, 2),
        (gone, only_says_so, 600.0, None, 2),
        (gone, to_another, 600.0, None, 1),
        (most_of_it, as_far_as_needed, 600.0, at(590.0), 1),
        // What is left of it is enough.
        (half_of_it, does_not, 600.0, at(595.5), 0),
        // The window hangs out of the screen.
        (higher, does_not, 600.0, at(460.0), 0),
        (higher, does_not, 400.0, None, 2),
    ];
    for (i, (change, brings, high, place, asked)) in cases.into_iter().enumerate() {
        let screen = Rect { h: high, ..screen };
        // A press that its app does not do is a click.
        let how: [(ExecMode, Step); 2] = [
            (ExecMode::Drive, ("Next", click)),
            (ExecMode::Auto, ("Next", press)),
        ];
        for (mode, step) in how {
            let page = Page::new((ms(0), ms(1), 0.0), None, true);
            *page.brings.lock().unwrap() = Some(brings);
            page.by_pointer.store(true, Ordering::SeqCst);
            let (status, places) = pointed(&page, (mode, step), screen, change).await;
            let case = format!("{i}, {mode:?}: {status:?}");
            assert_eq!(places, Vec::from_iter(place), "{case}");
            assert_eq!(page.asked.load(Ordering::SeqCst), asked, "{case}");
            let diverged = matches!(status, BatchStatus::Diverged { .. });
            let done = status == BatchStatus::Completed;
            assert_eq!(
                (done, diverged),
                (place.is_some(), place.is_none()),
                "{case}"
            );
            assert!(page.done.lock().unwrap().is_empty(), "{case}");
        }
        // One that its app does is done wherever it is.
        let page = Page::new((ms(0), ms(1), 0.0), None, true);
        let step: (ExecMode, Step) = (ExecMode::Auto, ("Next", press));
        let (status, places) = pointed(&page, step, screen, change).await;
        assert!(status == BatchStatus::Completed && places.is_empty(), "{i}");
        assert_eq!(*page.done.lock().unwrap(), ["Next"]);
    }
}

/// Not each app tells right how large things are: what is there is there. A
/// long list goes on below its window, and is scrolled where it is in view.
#[tokio::test(start_paused = true)]
async fn what_is_in_view_gets_the_pointer() {
    let screen = Rect::new(0.0, 0.0, 800.0, 600.0);
    let nothing: Change = |_| {};
    for (height, high, step, y) in [
        (100.0, 600.0, ("Next", click as fn(Target) -> Action), 190.0),
        (600.0, 600.0, ("Courses", scroll), 300.0),
        (5000.0, 600.0, ("Courses", scroll), 300.0),
        (5000.0, 250.0, ("Courses", scroll), 120.0),
    ] {
        let page = Page::new((ms(0), ms(1), 300.0), None, true);
        page.all.lock().unwrap()[1].frame.h = height;
        let screen = Rect { h: high, ..screen };
        page.by_pointer.store(true, Ordering::SeqCst);
        let step = (ExecMode::Drive, step);
        let (status, places) = pointed(&page, step, screen, nothing).await;
        assert_eq!(places, [Point::new(220.0, y)], "{height}: {status:?}");
        assert_eq!(page.asked.load(Ordering::SeqCst), 0);
    }
}

/// What scrolls cuts off what is in it, and so does a window. A menu hangs out
/// of that, and the entries of a box do. A dialog of a page is no window.
#[tokio::test(start_paused = true)]
async fn what_holds_something_cuts_it_off() {
    use Role::{Button, ComboBox, Dialog, Group, MenuItem, Row, ScrollArea, WebArea, Window};
    let menu = || Role::Other("menu".into());
    for (around, cuts) in [
        (vec![Window, Group, Button], vec![0]),
        (
            vec![Window, ScrollArea, WebArea, Dialog, Group, Button],
            vec![2, 1, 0],
        ),
        (
            vec![Window, WebArea, ScrollArea, WebArea, Button],
            vec![3, 2, 1, 0],
        ),
        (
            vec![Window, ScrollArea, Dialog, ScrollArea, Button],
            vec![3, 2],
        ),
        (vec![Window, WebArea, menu(), MenuItem], vec![1, 0]),
        (vec![Window, ScrollArea, menu(), MenuItem], vec![]),
        (vec![Window, WebArea, ComboBox, Row], vec![]),
        (
            vec![Window, ScrollArea, menu(), ScrollArea, MenuItem],
            vec![3],
        ),
        (vec![Window, Role::List, Row], vec![0, 1]),
        (vec![Window, WebArea, Role::Table, Row], vec![1, 0, 2]),
        // The list of a box hangs out with its entries.
        (vec![Window, WebArea, ComboBox, Role::List, Row], vec![]),
    ] {
        let page = Page::new((ms(0), ms(1), 0.0), None, true);
        let each = around.iter().zip(0_u32..).map(|(role, i)| RawElement {
            parent: i.checked_sub(1),
            ..part(u64::from(i) + 1, role.clone(), "", 0.0)
        });
        *page.all.lock().unwrap() = each.collect();
        let e = engine(&page);
        e.observe().await.unwrap();
        let inmost = NativeHandle(around.len() as u64);
        let live = page.read_live(inmost).await.unwrap();
        let edges = e.edges(ElementSource::Ax, &live);
        let edges: Vec<_> = edges.iter().map(|(h, _)| h.0 - 1).collect();
        assert_eq!(edges, cuts, "{around:?}");
    }
}

/// A part of a page that scrolls by itself is not told as such. What is scrolled
/// out of it has a place on the page, where something else is: its app says that
/// it is out of sight, or has a line for it at the edge.
#[tokio::test(start_paused = true)]
async fn what_was_scrolled_out_of_a_part_of_a_page_is_brought_back() {
    let screen = Rect::new(0.0, 0.0, 800.0, 600.0);
    let nothing: Change = |_| {};
    let brings: Brings = |all, _, _| {
        // It had been under the text below the list.
        all.retain(|e| e.identity != 70);
        let next = all.iter_mut().find(|e| e.identity == 8).unwrap();
        next.frame = Rect::new(20.0, 300.0, 400.0, 20.0);
        true
    };
    let does_not: Brings = |_, _, _| false;
    for (line, over, brings, y, asked) in [
        // It lies under something else there.
        (false, true, brings, Some(310.0), 1),
        (true, true, brings, Some(310.0), 1),
        (false, true, does_not, None, 2),
        (true, true, does_not, None, 2),
        // Its app may be wrong: it is what is seen there.
        (false, false, does_not, Some(190.0), 0),
    ] {
        let how: [(ExecMode, Step); 2] = [
            (ExecMode::Drive, ("Next", click)),
            (ExecMode::Auto, ("Next", press)),
        ];
        for step in how {
            let page = Page::new((ms(0), ms(1), 0.0), None, true);
            {
                let mut all = page.all.lock().unwrap();
                match line {
                    true => all[7].frame.h = 1.0,
                    false => page.hidden.lock().unwrap().push(8),
                }
                if over {
                    all.push(part(70, Role::StaticText, "Terms and conditions", 180.0));
                }
            }
            *page.brings.lock().unwrap() = Some(brings);
            page.by_pointer.store(true, Ordering::SeqCst);
            let back = page.clone();
            let (status, places) = pointed(&page, step, screen, nothing).await;
            let case = format!("{line}, {over}: {status:?}");
            let place = y.map(|y| Point::new(220.0, y));
            assert_eq!(places, Vec::from_iter(place), "{case}");
            assert_eq!(back.asked.load(Ordering::SeqCst), asked, "{case}");
        }
    }
}

/// A page goes on moving after it was asked where a button is: that is asked
/// again right before the click. Once the page rests it is clicked there.
#[tokio::test(start_paused = true)]
async fn a_click_goes_where_its_target_is_by_then() {
    let screen = Rect::new(0.0, 0.0, 800.0, 600.0);
    let nothing: Change = |_| {};
    let a_hair: Change = |all| {
        for e in &mut all[3..] {
            e.frame.y += 3.0;
        }
    };
    // That is how often it is asked what is at the place, and then it is clicked.
    for n in 0..2 {
        for (later, y) in [(an_ad as Change, 280.0), (a_hair, 190.0)] {
            let page = Page::new((ms(0), ms(1), 0.0), None, false);
            *page.later.lock().unwrap() = Some((n, later));
            let step: (ExecMode, Step) = (ExecMode::Drive, ("Next", click));
            let (status, places) = pointed(&page, step, screen, nothing).await;
            assert_eq!(places, [Point::new(220.0, y)], "{n}: {status:?}");
            assert!(page.later.lock().unwrap().is_none());
        }
    }
}

/// A page that is scrolled to what is dragged takes along what that goes to.
#[tokio::test(start_paused = true)]
async fn a_drag_goes_where_its_end_is_once_the_page_was_scrolled() {
    let brings: Brings = |all, i, _| {
        scrolled_to(all, i, 300.0);
        true
    };
    let renames: Brings = |all, i, _| {
        scrolled_to(all, i, 300.0);
        let to = all.iter_mut().find(|e| e.identity == 7).unwrap();
        to.label = "Trash".into();
        true
    };
    for (brings, goes) in [(brings, true), (renames, false)] {
        let page = Page::new((ms(0), ms(1), 0.0), None, false);
        down_to(&mut page.all.lock().unwrap(), 700.0);
        *page.sight.lock().unwrap() = 1_000.0;
        *page.brings.lock().unwrap() = Some(brings);
        let input = Arc::new(RecordingInput {
            screens: vec![Rect::new(0.0, 0.0, 800.0, 600.0)],
            ..RecordingInput::default()
        });
        let e = engine_with(&page, input.clone());
        let screen = e.observe().await.unwrap();
        let token = |name: &str| {
            let it = screen.elements.iter().find(|e| e.label == name);
            Target::token(it.unwrap().token)
        };
        let drag = Action::Drag {
            from: token("Next"),
            to: token("Newsletter"),
            modifiers: Vec::new(),
            duration_ms: 50,
        };
        let batch = Batch {
            id: None,
            mode: ExecMode::Drive,
            actions: vec![drag],
        };
        let status = e.run_batch(batch, None, None).await.status;
        assert_eq!(status == BatchStatus::Completed, goes, "{status:?}");
        let places = input.posted().into_iter().filter_map(|p| match p {
            Posted::Mouse(m) => match m.kind {
                MouseEventKind::Down(_) | MouseEventKind::Up(_) => Some(m.at.y),
                _ => None,
            },
            _ => None,
        });
        let went = if goes { vec![310.0, 280.0] } else { vec![] };
        assert_eq!(places.collect::<Vec<f64>>(), went);
    }
}
