//! A form in a page, filled in from what the request says and saved, up to
//! what the user is told in the end. The page is a stand-in, and the model is
//! scripted: no browser, no network. Time is tokio's paused clock.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use deskmage_brain::planner::compact::CompactPlanner;
use deskmage_brain::planner::mock::ScriptedPlanner;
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
const FIELDS: [&str; 3] = ["Name", "Phone", "City"];

/// What the button does.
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
    presses: usize,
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
        ..AppContext::default()
    }
}

impl Page {
    /// What there is, or only what is in view.
    fn elements(&self, all: bool) -> Vec<RawElement> {
        let shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        let mut elements = Vec::new();
        let mut put = |id: u64, role: Role, label: &str, value: Option<&str>, parent| {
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
        };
        put(1, Role::Window, "Booking", None, None);
        put(2, Role::WebArea, "Booking", None, Some(0));
        for ((id, name), value) in (10..).zip(FIELDS).zip(&shown.values) {
            put(id + 10, Role::StaticText, name, None, Some(1));
            let value = Some(&**value).filter(|v| !v.is_empty());
            put(id, Role::TextField, name, value, Some(1));
        }
        put(3, Role::Button, "Save draft", None, Some(1));
        if shown.menu {
            put(4, Role::Other("menu".into()), "", None, Some(1));
            put(5, Role::MenuItem, "Portland", None, Some(9));
        }
        if shown.saved && (all || !matches!(self.saves, Saves::OutOfView(_))) {
            put(6, Role::StaticText, "Draft saved", None, Some(1));
        }
        // Far below there is always something that sounds like it.
        if all {
            put(
                7,
                Role::StaticText,
                "Thank you for your visit",
                None,
                Some(1),
            );
        }
        elements
    }

    fn tell(&self, notification: AxNotification) {
        if let Some(router) = self.router.get() {
            router.ax_notification(ElementSource::Ax, notification, None, Some(PID));
        }
    }

    fn press(&self) {
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        shown.presses += 1;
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
                ElementOp::Press if handle == NativeHandle(3) => self.press(),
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

/// Fills in the form and saves it: how that ended, how often the button was
/// pressed, and how long all of it took.
async fn fill_in(saves: Saves) -> (TaskOutcome, usize, Duration) {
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
    let request = "fill in this form: Dana, Portland, 555 0100. Then press Save draft";
    let report = task.run(request).await;
    let shown = page.shown.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(shown.values, ["Dana", "555 0100", "Portland"]);
    (report.outcome, shown.presses, start.elapsed())
}

/// "Done" is said only if the page shows that the button did something, be it
/// late or where one has to scroll to. Else the user is asked to look. The
/// button is pressed once: the form may have been sent all the same.
#[tokio::test(start_paused = true)]
async fn a_form_is_done_only_if_the_page_shows_that_it_was_saved() {
    let ms = Duration::from_millis;
    let done = TaskOutcome::Done {
        summary: "Filled in 3 fields.".into(),
    };
    let look = TaskOutcome::Unconfirmed {
        summary: "I filled in 3 fields and pressed \"Save draft\", but nothing on the screen \
                  shows that it was saved. Please check."
            .into(),
        p_done: None,
    };
    let (_, _, at_once) = fill_in(Saves::After(ms(0))).await;
    for (saves, end, waits) in [
        (Saves::After(ms(0)), &done, ms(0)),
        (Saves::OutOfView(ms(0)), &done, ms(0)),
        (Saves::After(ms(1200)), &done, ms(1200)),
        (Saves::OutOfView(ms(1200)), &done, ms(1200)),
        (Saves::Nothing, &look, ms(3000)),
        (Saves::ClosesAList, &look, ms(3000)),
    ] {
        let (ended, presses, took) = fill_in(saves).await;
        assert_eq!(ended, *end, "{saves:?}");
        assert_eq!(presses, 1, "{saves:?}");
        // As long as the page takes, and hardly longer.
        let about = waits..=at_once + waits + ms(200);
        assert!(about.contains(&took), "{saves:?}: {took:?}, not {about:?}");
    }
}
