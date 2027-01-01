use std::sync::{Mutex, OnceLock};

use super::*;
use crate::events::AxNotification;
use crate::gate::DenyAllGate;
use crate::input::recording::RecordingInput;
use crate::platform::PlatformFuture;

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// What becomes of a page when a field of it is filled in.
type Change = fn(&mut Vec<RawElement>);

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
    /// A look has what begins above that.
    sight: Mutex<f64>,
    /// The browser says that something changed.
    tells: bool,
    router: OnceLock<Arc<EventRouter>>,
    done: Mutex<Vec<String>>,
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
            sight: Mutex::new(600.0),
            tells,
            router: OnceLock::new(),
            done: Mutex::default(),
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
        if let Some(change) = self.change.filter(|_| h.0 == 4) {
            change(&mut all);
            if self.tells {
                self.has_changed();
            }
        }
        Box::pin(async { Ok(()) })
    }
    fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async { Ok(None) })
    }
    fn hit_test(&self, _: Point) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async { Ok(None) })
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
    let e = Engine::new(EngineParts {
        primary: page.clone(),
        primary_source: ElementSource::Ax,
        extra: Vec::new(),
        input: Arc::new(RecordingInput::default()),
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
        mode: ExecMode::Background,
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

fn scroll(target: Target) -> Action {
    Action::Scroll {
        target: Some(target),
        dx: 0,
        dy: 300,
    }
}

/// A scroll is over when the page shows it and has come to rest. Where that
/// does not come, as at the end of a page, it is not waited for long. It may be
/// aimed at the page or at something small in it.
#[tokio::test(start_paused = true)]
async fn a_scroll_is_over_when_the_page_has_moved() {
    for (later, glides, halts, by) in [
        (0, 1, 0, 300.0),
        (150, 1, 0, 300.0),
        (80, 200, 0, 300.0),
        (80, 200, 50, 300.0),
        (0, 1, 0, 0.0),
    ] {
        for aim in ["Courses", "Email"] {
            let page = Page::new((ms(later), ms(glides), by), None, false);
            *page.halts.lock().unwrap() = ms(halts);
            let (status, took) = run(&page, &[(aim, scroll)]).await;
            assert!(status == BatchStatus::Completed, "{aim}: {status:?}");
            let there = match by > 0.0 {
                true => ms(later + glides + halts),
                false => SCROLL_SHOWS_WITHIN,
            };
            let soon = there + SCROLL_LOOK * (SCROLL_RESTS_FOR + 1);
            let well = took >= there && took <= soon;
            assert!(well, "{aim}, {later}, {glides}: {took:?}");
        }
    }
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
