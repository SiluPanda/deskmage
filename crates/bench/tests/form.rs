//! A form in a page, filled in from what the request says and saved, up to
//! what the user is told in the end. And one that a model sends before it has
//! filled it in. The page is a stand-in, and the model is scripted: no browser,
//! no network. Time is tokio's paused clock.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use deskmage_brain::planner::compact::CompactPlanner;
use deskmage_brain::planner::mock::ScriptedPlanner;
use deskmage_brain::planner::{Part, PlanRequest, Planner, Turn};
use deskmage_brain::task::{Task, TaskConfig, TaskOutcome, TaskReport};
use deskmage_core::events::{AxNotification, EventRouter};
use deskmage_core::firewall::Firewall;
use deskmage_core::gate::DenyAllGate;
use deskmage_core::geometry::{Point, Rect};
use deskmage_core::platform::{
    ElementOp, LiveElement, ObserveScope, PlatformAccessibility, PlatformError, PlatformFuture,
    UnsupportedPlatform,
};
use deskmage_core::playbook::Args;
use deskmage_core::runner::{Engine, EngineConfig, EngineParts};
use deskmage_core::snapshot::{
    AppContext, ElementSource, NativeHandle, RawElement, RawSnapshot, Role,
};
use tokio::time::Instant;

const PID: i32 = 7;
const FIELDS: [&str; 3] = ["Name", "Phone", "City"];
const SAVE: &str = "Save draft";
const SUBMIT: &str = "Submit";

/// What the buttons do.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Saves {
    Nothing,
    /// A list was open: a click beside it closes it, and nothing more.
    ClosesAList,
    /// It says "Draft saved" after so long.
    After(Duration),
    /// The same further down, where one has to scroll to.
    OutOfView(Duration),
}

#[derive(Default)]
struct Shown {
    values: [String; 3],
    menu: bool,
    saved: bool,
    /// The buttons that were pressed, and what was in the fields each time.
    pressed: Vec<&'static str>,
    sent: Vec<[String; 3]>,
}

struct Page {
    saves: Saves,
    shown: Arc<Mutex<Shown>>,
    router: OnceLock<Arc<EventRouter>>,
}

fn app() -> AppContext {
    AppContext {
        name: "Browser".into(),
        pid: Some(PID),
        window_title: Some("Booking".into()),
        url: Some("https://forms.example.com/booking".into()),
        ..AppContext::default()
    }
}

impl Page {
    /// What there is, or only what is in view.
    fn elements(&self, all: bool) -> Vec<RawElement> {
        let shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        let mut elements = Vec::new();
        let mut put = |id: u64, role: Role, label: &str, value: Option<&str>, parent| {
            let at = u32::try_from(elements.len()).unwrap_or(0);
            elements.push(RawElement {
                handle: NativeHandle(id),
                identity: id,
                role,
                label: label.into(),
                value: value.map(str::to_string),
                frame: Rect::new(20.0, 40.0 * elements.len() as f64, 300.0, 30.0),
                enabled: true,
                focused: false,
                selected: false,
                secure: false,
                parent,
            });
            Some(at)
        };
        let window = put(1, Role::Window, "Booking", None, None);
        let page = put(2, Role::WebArea, "Booking", None, window);
        for ((id, name), value) in (10..).zip(FIELDS).zip(&shown.values) {
            put(id + 10, Role::StaticText, name, None, page);
            let value = Some(&**value).filter(|v| !v.is_empty());
            put(id, Role::TextField, name, value, page);
        }
        put(3, Role::Button, SAVE, None, page);
        put(8, Role::Button, SUBMIT, None, page);
        // A browser has news of its own. And on a Mac, its menu bar cannot be
        // read while a list is open.
        let tab = format!("Booking - Memory usage - {} MB", 26 + shown.pressed.len());
        put(9, Role::Tab, &tab, None, window);
        if shown.menu {
            let menu = put(4, Role::Other("menu".into()), "", None, page);
            put(5, Role::MenuItem, "Portland", None, menu);
        } else {
            let bar = put(30, Role::Other("menu_bar".into()), "", None, None);
            let file = put(31, Role::Other("menu".into()), "File", None, bar);
            put(32, Role::MenuItem, "Save Page As…", None, file);
        }
        if shown.saved && (all || !matches!(self.saves, Saves::OutOfView(_))) {
            put(6, Role::StaticText, "Draft saved", None, page);
        }
        // Far below there is always something that sounds like it.
        if all {
            let thanks = "Thank you for your visit";
            put(7, Role::StaticText, thanks, None, page);
        }
        elements
    }

    fn tell(&self, notification: AxNotification) {
        if let Some(router) = self.router.get() {
            router.ax_notification(ElementSource::Ax, notification, None, Some(PID));
        }
    }

    fn press(&self, button: &'static str) {
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        shown.pressed.push(button);
        let values = shown.values.clone();
        shown.sent.push(values);
        shown.menu = false;
        drop(shown);
        self.tell(AxNotification::FocusedElementChanged);
        let (Saves::After(late) | Saves::OutOfView(late)) = self.saves else {
            return;
        };
        let (at, shown) = (Instant::now() + late, self.shown.clone());
        let router = self.router.get().cloned();
        tokio::spawn(async move {
            tokio::time::sleep_until(at).await;
            shown.lock().unwrap_or_else(PoisonError::into_inner).saved = true;
            if let Some(router) = router {
                let created = AxNotification::Created;
                router.ax_notification(ElementSource::Ax, created, None, Some(PID));
            }
        });
    }
}

impl PlatformAccessibility for Page {
    fn name(&self) -> &'static str {
        "page"
    }
    fn snapshot<'a>(&'a self, scope: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
        let page = RawSnapshot {
            source: ElementSource::Ax,
            app: app(),
            elements: self.elements(!scope.visible_only),
        };
        Box::pin(async { Ok(vec![page]) })
    }
    fn read_live(&self, handle: NativeHandle) -> PlatformFuture<'_, LiveElement> {
        let all = self.elements(true);
        let found = all.into_iter().find(|e| e.handle == handle);
        let live = found.map(|e| LiveElement {
            role: e.role,
            label: e.label,
            value: e.value,
            frame: e.frame,
            placed: true,
            enabled: true,
            focused: false,
            secure: false,
            parent_label: None,
            autocomplete: None,
            input_type: None,
            by_keys: false,
            identity: e.identity,
            handle,
            app: app(),
        });
        Box::pin(async { live.ok_or(PlatformError::ElementGone) })
    }
    fn perform(&self, handle: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()> {
        Box::pin(async move {
            match op {
                ElementOp::Press if handle == NativeHandle(3) => self.press(SAVE),
                ElementOp::Press if handle == NativeHandle(8) => self.press(SUBMIT),
                ElementOp::SetValue(text) => {
                    let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
                    let i = usize::try_from(handle.0).unwrap_or(0).checked_sub(10);
                    let field = i.and_then(|i| shown.values.get_mut(i));
                    *field.ok_or(PlatformError::ElementGone)? = text;
                    // The last one is a list: Deskmage has it open when it goes on.
                    shown.menu = self.saves == Saves::ClosesAList && i == Some(2);
                    drop(shown);
                    self.tell(AxNotification::ValueChanged);
                }
                _ => {}
            }
            Ok(())
        })
    }
    fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async { Ok(None) })
    }
    fn hit_test(&self, _: Point) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async { Ok(None) })
    }
    fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
        Box::pin(async { Ok(app()) })
    }
}

/// A page with the form, and an engine that nobody approves anything of.
fn open(saves: Saves) -> (Arc<Page>, Arc<Engine>) {
    let page = Arc::new(Page {
        saves,
        shown: Arc::default(),
        router: OnceLock::new(),
    });
    let engine = Engine::new(EngineParts {
        primary: page.clone(),
        primary_source: ElementSource::Ax,
        extra: Vec::new(),
        input: Arc::new(UnsupportedPlatform { platform: "test" }),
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
    let _ = page.router.set(engine.router().clone());
    (page, engine)
}

/// Fills in the form, and then does what `then` says: how that ended, what was
/// pressed, and how long all of it took.
async fn fill_in(saves: Saves, then: &str) -> (TaskOutcome, Vec<&'static str>, Duration) {
    let (page, engine) = open(saves);
    let answer = "1: Dana\n2: 555 0100\n3: Portland";
    let planner = CompactPlanner::new(Arc::new(ScriptedPlanner::replies("small", [answer])));
    let config = TaskConfig {
        screenshots: None,
        ..TaskConfig::default()
    };
    let secrets = Args::new();
    let task = Task {
        planner: Some(&planner),
        ..Task::new(&engine, &config, &secrets)
    };
    let start = Instant::now();
    let request = format!("fill in this form: Dana, Portland, 555 0100. {then}");
    let report = task.run(&request).await;
    let shown = page.shown.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(shown.values, ["Dana", "555 0100", "Portland"]);
    (report.outcome, shown.pressed.clone(), start.elapsed())
}

/// "Done" is said only if the page shows that the button did something, be it
/// late or where one has to scroll to. Else the user is asked to look. The
/// button is pressed once: the form may have been sent all the same.
#[tokio::test(start_paused = true)]
async fn a_form_is_done_only_if_the_page_shows_that_it_was_saved() {
    let ms = Duration::from_millis;
    let done = TaskOutcome::Done {
        summary: "Filled in 3 fields and pressed \"Save draft\".".into(),
    };
    let look = TaskOutcome::Unconfirmed {
        summary: "I filled in 3 fields and pressed \"Save draft\", but nothing on the screen \
                  shows that it was saved. Please check."
            .into(),
        p_done: None,
    };
    let then = "Then press Save draft";
    let (_, _, at_once) = fill_in(Saves::After(ms(0)), then).await;
    for (saves, end, waits) in [
        (Saves::After(ms(0)), &done, ms(0)),
        (Saves::OutOfView(ms(0)), &done, ms(0)),
        (Saves::After(ms(1200)), &done, ms(1200)),
        (Saves::OutOfView(ms(1200)), &done, ms(1200)),
        (Saves::Nothing, &look, ms(3000)),
        (Saves::ClosesAList, &look, ms(3000)),
    ] {
        let (ended, pressed, took) = fill_in(saves, then).await;
        assert_eq!(ended, *end, "{saves:?}");
        assert_eq!(pressed, [SAVE], "{saves:?}");
        // As long as the page takes, and hardly longer.
        let about = waits..=at_once + waits + ms(200);
        assert!(about.contains(&took), "{saves:?}: {took:?}, not {about:?}");
    }
}

/// A form is sent only if the request says so, and not because it has the word
/// in it. The user is told what was pressed, or that nothing was.
#[tokio::test(start_paused = true)]
async fn a_form_is_not_sent_if_the_request_says_not_to() {
    for (then, pressed) in [
        ("Do not submit it.", None),
        ("I'll check it. Then submit it.", None),
        ("Then save it, but do not submit it.", Some(SAVE)),
        ("Then submit it.", Some(SUBMIT)),
    ] {
        let (ended, all, _) = fill_in(Saves::After(Duration::ZERO), then).await;
        assert_eq!(all, Vec::from_iter(pressed), "{then}");
        let summary = match pressed {
            Some(button) => format!("Filled in 3 fields and pressed \"{button}\"."),
            None => "Filled in 3 fields. Nothing was pressed to save or send it.".into(),
        };
        assert_eq!(ended, TaskOutcome::Done { summary }, "{then}");
    }
}

/// What comes of a request, if `planner` plans its steps.
async fn ask(engine: &Arc<Engine>, planner: &dyn Planner, request: &str) -> TaskReport {
    let config = TaskConfig {
        screenshots: None,
        ..TaskConfig::default()
    };
    let secrets = Args::new();
    let task = Task {
        planner: Some(planner),
        ..Task::new(engine, &config, &secrets)
    };
    task.run(request).await
}

const PRESS: &str = r#"{"op": "press", "target": {"label": "Submit", "role": "button"}}"#;

/// The last thing that the model was told.
fn told(req: &PlanRequest) -> String {
    let Some(Turn::User(parts)) = req.turns.last() else {
        panic!("the last turn is the user's");
    };
    let texts = parts.iter().filter_map(|p| match p {
        Part::Text(t) => Some(t.as_str()),
        Part::Image(_) => None,
    });
    texts.collect::<Vec<_>>().join("\n")
}

/// A small model pressed "Apply now", then filled in the fields, and pressed it
/// again: an empty form went out first. Now the press waits, and so does all
/// that comes after it.
#[tokio::test(start_paused = true)]
async fn a_form_is_filled_in_before_it_is_sent() {
    let (page, engine) = open(Saves::After(Duration::ZERO));
    let small = Arc::new(ScriptedPlanner::replies(
        "small",
        [
            "press 9 \"Submit\"\nset 3 \"Name\" = \"Ann\"",
            "set 3 \"Name\" = \"Dana\"\nset 5 \"Phone\" = \"555 0100\"\n\
             set 7 \"City\" = \"Portland\"\npress 9 \"Submit\"",
            "done the booking was sent",
        ],
    ));
    let planner = CompactPlanner::new(small.clone());
    let request = "book for Dana, 555 0100, Portland, and submit it";
    let report = ask(&engine, &planner, request).await;
    let prompts: Vec<String> = small.requests().iter().map(told).collect();
    let line = "Did:\n- press \"Submit\" -> failed: still empty: \"Name\", \"Phone\", \"City\"\n";
    assert!(prompts[1].contains(line), "{}", prompts[1]);
    let after = prompts[1].split(line).nth(1).unwrap();
    assert!(after.starts_with("Screen: "), "{after}");
    let done = matches!(report.outcome, TaskOutcome::Done { .. });
    assert!(done && prompts.len() == 3, "{report:#?}");
    let shown = page.shown.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(shown.pressed, [SUBMIT]);
    assert_eq!(shown.sent, [["Dana", "555 0100", "Portland"]]);
}

/// Nobody knows from the outside what a form needs, and the user may want it
/// empty. So a model that presses again is not held up.
#[tokio::test(start_paused = true)]
async fn a_form_that_is_to_stay_empty_is_sent_at_the_second_press() {
    let (page, engine) = open(Saves::After(Duration::ZERO));
    let planner = ScriptedPlanner::replies("model", [PRESS, PRESS, "Done: it was sent"]);
    let request = "leave all of it empty and submit it";
    let report = ask(&engine, &planner, request).await;
    let done = matches!(report.outcome, TaskOutcome::Done { .. });
    assert!(done, "{report:#?}");
    let why = told(&planner.requests()[1]);
    assert!(why.contains("still_empty"), "{why}");
    let shown = page.shown.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(shown.pressed, [SUBMIT]);
    assert_eq!(shown.sent, [["", "", ""]]);
}

/// "Fill in this form" has rules of its own for what the text does not say.
#[tokio::test(start_paused = true)]
async fn a_form_that_is_filled_in_by_rules_is_not_held_up() {
    let (page, engine) = open(Saves::After(Duration::ZERO));
    let small = ScriptedPlanner::replies("small", ["1: Dana\n2: -\n3: -"]);
    let planner = CompactPlanner::new(Arc::new(small));
    let request = "fill in this form: Dana. Then submit it.";
    let report = ask(&engine, &planner, request).await;
    let shown = page.shown.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(shown.sent, [["Dana", "", ""]], "{report:#?}");
}

/// A model that presses "Submit" all the same does not get past the user. Nor
/// if nobody told it to. The first press waits, as the form is empty, and the
/// second is judged as ever.
#[tokio::test(start_paused = true)]
async fn a_model_that_sends_a_form_has_to_ask_unless_it_was_told_to() {
    for (request, is_sent) in [
        ("answer the RSVP, but do not submit it", false),
        ("answer the RSVP. I'll look at it before it goes out", false),
        ("responde al formulario, pero no lo envíes todavía", false),
        ("answer the RSVP", false),
        ("answer the RSVP. Email is ann@example.com", false),
        ("answer the RSVP and submit it", true),
        ("rellena el formulario y envíalo", true),
    ] {
        let (page, engine) = open(Saves::After(Duration::ZERO));
        let planner = ScriptedPlanner::replies("model", [PRESS, PRESS, "Done: answered"]);
        let outcome = ask(&engine, &planner, request).await.outcome;
        let denied = TaskOutcome::Denied { turn: 2, step: 0 };
        assert_eq!(outcome != denied, is_sent, "{request}: {outcome:?}");
        let shown = page.shown.lock().unwrap_or_else(PoisonError::into_inner);
        let sent = [SUBMIT].into_iter().filter(|_| is_sent);
        assert_eq!(shown.pressed, sent.collect::<Vec<_>>(), "{request}");
    }
}
