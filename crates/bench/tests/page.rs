//! Pages that take a moment to come, and one that lets no programs in, up to
//! what the model reads and the user is told. The browser is a stand-in, and the
//! model is scripted: no network. Time is tokio's paused clock.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use deskmage_brain::planner::compact::CompactPlanner;
use deskmage_brain::planner::mock::ScriptedPlanner;
use deskmage_brain::planner::{Part, PlanRequest, Turn};
use deskmage_brain::task::{Task, TaskConfig, TaskOutcome};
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
/// The window, and what is in it beside the page.
const WINDOW: u64 = 1;

/// What is in a page: its number, its role, its name, and what it is in.
type Part4 = (u64, Role, &'static str, u64);

fn books() -> Vec<Part4> {
    vec![
        (2, Role::WebArea, "All books", WINDOW),
        (10, Role::Row, "Travel", 2),
        (11, Role::Link, "Travel", 10),
        (12, Role::StaticText, "1,000 results", 2),
        (13, Role::Button, "Show more", 2),
    ]
}

fn travel() -> Vec<Part4> {
    vec![
        (20, Role::WebArea, "Travel books", WINDOW),
        (21, Role::Heading, "Travel", 20),
        (22, Role::StaticText, "11 results", 20),
    ]
}

fn a_check() -> Vec<Part4> {
    vec![
        (30, Role::WebArea, "Just a moment...", WINDOW),
        (31, Role::StaticText, "This may take a few seconds.", 30),
        (32, Role::CheckBox, "Verify you are human", 30),
    ]
}

struct Browser {
    shows: Arc<Mutex<Vec<Part4>>>,
    /// What a press leads to, each after so long.
    then: Mutex<Vec<(Duration, Vec<Part4>)>>,
    pressed: Mutex<Vec<u64>>,
    router: OnceLock<Arc<EventRouter>>,
}

fn app() -> AppContext {
    AppContext {
        name: "Browser".into(),
        pid: Some(PID),
        window_title: Some("Books - Browser".into()),
        url: Some("https://books.example.com/".into()),
        ..AppContext::default()
    }
}

impl Browser {
    fn elements(&self) -> Vec<RawElement> {
        let shows = self.shows.lock().unwrap_or_else(PoisonError::into_inner);
        let window = (WINDOW, Role::Window, "Books - Browser", 0);
        let reload = (3, Role::Button, "Reload", WINDOW);
        let all: Vec<&Part4> = [&window, &reload].into_iter().chain(&*shows).collect();
        let at = |id: u64| all.iter().position(|p| p.0 == id);
        let element = |(i, (id, role, label, parent)): (usize, &&Part4)| RawElement {
            handle: NativeHandle(*id),
            identity: *id,
            role: role.clone(),
            label: (*label).into(),
            value: None,
            frame: Rect::new(20.0, 40.0 * i as f64, 300.0, 30.0),
            enabled: true,
            focused: false,
            selected: false,
            secure: false,
            parent: at(*parent).and_then(|p| u32::try_from(p).ok()),
        };
        all.iter().enumerate().map(element).collect()
    }
}

impl PlatformAccessibility for Browser {
    fn name(&self) -> &'static str {
        "browser"
    }
    fn snapshot<'a>(&'a self, _: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
        let page = RawSnapshot {
            source: ElementSource::Ax,
            app: app(),
            elements: self.elements(),
        };
        Box::pin(async { Ok(vec![page]) })
    }
    fn read_live(&self, handle: NativeHandle) -> PlatformFuture<'_, LiveElement> {
        let found = self.elements().into_iter().find(|e| e.handle == handle);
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
        assert_eq!(op, ElementOp::Press);
        let mut pressed = self.pressed.lock().unwrap_or_else(PoisonError::into_inner);
        pressed.push(handle.0);
        let mut then = self.then.lock().unwrap_or_else(PoisonError::into_inner);
        let (then, start) = (std::mem::take(&mut *then), Instant::now());
        let (shows, router) = (self.shows.clone(), self.router.get().cloned());
        tokio::spawn(async move {
            for (after, page) in then {
                tokio::time::sleep_until(start + after).await;
                *shows.lock().unwrap_or_else(PoisonError::into_inner) = page;
                if let Some(router) = &router {
                    let n = AxNotification::LayoutChanged;
                    router.ax_notification(ElementSource::Ax, n, None, Some(PID));
                }
            }
        });
        Box::pin(async { Ok(()) })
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

/// How the task ended, what the model was told each time, what was pressed, and
/// how long all of it took.
struct Ran {
    outcome: TaskOutcome,
    told: Vec<String>,
    pressed: Vec<u64>,
    took: Duration,
}

async fn ask(
    request: &str,
    page: Vec<Part4>,
    then: Vec<(Duration, Vec<Part4>)>,
    answers: &[&'static str],
) -> Ran {
    let browser = Arc::new(Browser {
        shows: Arc::new(Mutex::new(page)),
        then: Mutex::new(then),
        pressed: Mutex::default(),
        router: OnceLock::new(),
    });
    let engine = Engine::new(EngineParts {
        primary: browser.clone(),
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
    let _ = browser.router.set(engine.router().clone());
    let small = Arc::new(ScriptedPlanner::replies("small", answers.iter().copied()));
    let planner = CompactPlanner::new(small.clone());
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
    let report = task.run(request).await;
    let pressed = browser.pressed.lock();
    let pressed = pressed.unwrap_or_else(PoisonError::into_inner).clone();
    Ran {
        outcome: report.outcome,
        told: small.requests().iter().map(told).collect(),
        pressed,
        took: start.elapsed(),
    }
}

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

/// Asked how many books there are about travel, the local model pressed
/// "Travel" and was shown the page that it had come from, as the next one was
/// still on its way: it took the number there.
#[tokio::test(start_paused = true)]
async fn the_model_sees_the_page_that_a_link_leads_to() {
    let ms = Duration::from_millis;
    let request = "How many books are there about travel?";
    let first = travel().into_iter().take(2).collect::<Vec<_>>();
    let answers = ["press 4 \"Travel\"", "done 11"];
    for (case, then) in [
        ("at once", vec![(ms(0), travel())]),
        ("late", vec![(ms(1_500), travel())]),
        (
            "no page for a moment, and then bit by bit",
            vec![
                (ms(300), vec![]),
                (ms(3_000), first.clone()),
                (ms(3_100), travel()),
            ],
        ),
        (
            "a slow one",
            vec![(ms(2_000), vec![]), (ms(6_000), travel())],
        ),
    ] {
        let last = then.last().map(|(at, _)| *at).unwrap_or_default();
        let ran = ask(request, books(), then, &answers).await;
        let done = matches!(&ran.outcome, TaskOutcome::Done { summary } if summary == "11");
        assert!(done, "{case}: {:?}", ran.outcome);
        // The row has nothing in its middle: what is pressed is the link.
        assert_eq!(ran.pressed, [11], "{case}");
        let [_, second] = &ran.told[..] else {
            panic!("{case}: {:?}", ran.told);
        };
        assert!(second.contains("\"11 results\""), "{case}: {second}");
        assert!(!second.contains("1,000"), "{case}: {second}");
        assert!(ran.took <= last + ms(1_500), "{case}: {:?}", ran.took);
    }
}

/// A page that says "Loading…" is looked at once it has loaded, whatever the
/// step was. One that always says so, or does not stop, holds nobody up for
/// long.
#[tokio::test(start_paused = true)]
async fn the_model_sees_what_a_page_was_loading() {
    let ms = Duration::from_millis;
    let with = |more: &[&Part4]| {
        let more = more.iter().map(|p| (*p).clone());
        books().into_iter().chain(more).collect::<Vec<_>>()
    };
    let says = (14, Role::StaticText, "Loading more books…", 2);
    let bar = (15, Role::Other("progress_bar".into()), "", 2);
    let stock = (16, Role::CheckBox, "In stock", 2);
    let more = (17, Role::StaticText, "Gardens of Kyoto", 2);
    for (case, page, answer, then, within) in [
        (
            "a text",
            books(),
            "press 7 \"Show more\"",
            vec![(ms(300), with(&[&says])), (ms(6_000), with(&[&more]))],
            (6_000, 7_000),
        ),
        (
            "a bar, after a step that leads to no other page",
            with(&[&stock]),
            "press 8 \"In stock\"",
            vec![
                (ms(20), with(&[&stock, &bar])),
                (ms(5_000), with(&[&stock, &more])),
            ],
            (5_000, 6_000),
        ),
        (
            "it does not stop",
            books(),
            "press 7 \"Show more\"",
            vec![(ms(300), with(&[&says, &more]))],
            (8_000, 9_000),
        ),
        (
            "it always says so",
            with(&[&says]),
            "press 7 \"Show more\"",
            vec![(ms(300), with(&[&says, &more]))],
            (300, 2_000),
        ),
    ] {
        let ran = ask(
            "show more books",
            page,
            then,
            &[answer, "done Here they are."],
        )
        .await;
        let told = ran.told.last().cloned().unwrap_or_default();
        assert_eq!(ran.told.len(), 2, "{case}: {:?}", ran.outcome);
        assert!(told.contains("Gardens of Kyoto"), "{case}: {told}");
        let took = ran.took.as_millis();
        assert!((within.0..within.1).contains(&took), "{case}: {took} ms");
    }
}

/// What does nothing that shows does not hold up the task for long.
#[tokio::test(start_paused = true)]
async fn nobody_waits_for_ever_for_a_page_that_does_not_come() {
    let request = "show more books";
    let answers = ["press 7 \"Show more\"", "done"];
    let ran = ask(request, books(), vec![], &answers).await;
    assert_eq!(ran.pressed, [13]);
    assert!(ran.told[1].contains("nothing changed"), "{}", ran.told[1]);
    assert!(ran.took <= Duration::from_secs(4), "{:?}", ran.took);
}

/// "Verify you are human" is for the user, whether the model presses it or
/// waits for the page behind it. It is told so at once.
#[tokio::test(start_paused = true)]
async fn a_page_that_wants_a_person_is_left_to_the_user() {
    let request = "Until when is the museum open?";
    for answer in ["press 5 \"Verify you are human\"", "wait"] {
        let ran = ask(request, a_check(), vec![], &[answer]).await;
        let question = "The page wants to know whether a person is there. Please answer “Verify \
                        you are human” yourself, then ask me again.";
        let want = TaskOutcome::NeedsUser {
            question: question.into(),
        };
        assert_eq!(ran.outcome, want, "{answer}");
        assert_eq!(ran.pressed, [0u64; 0], "{answer}");
    }
}
