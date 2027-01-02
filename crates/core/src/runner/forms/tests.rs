use super::*;
use crate::gate::DenyAllGate;
use crate::input::recording::RecordingInput;
use crate::platform::PlatformFuture;

/// A page with a form in a browser, or the same in a window of an app.
struct Desk {
    is_a_page: bool,
    /// What the page shows, if it is another one, and what it shows after that.
    shows: std::sync::Mutex<Vec<(Role, &'static str)>>,
    next: Vec<(Role, &'static str)>,
    focus: Option<u64>,
    /// The button that Return presses, if the app tells.
    default: Option<u64>,
    done: std::sync::Mutex<Vec<(u64, ElementOp)>>,
}

impl Desk {
    fn app(&self) -> AppContext {
        AppContext {
            name: "Browser".into(),
            pid: Some(7),
            url: self.is_a_page.then(|| "https://jobs.example.com".into()),
            ..AppContext::default()
        }
    }

    fn all(&self) -> Vec<RawElement> {
        let area = match self.is_a_page {
            true => Role::WebArea,
            false => Role::Group,
        };
        let shows = self.shows.lock().unwrap().clone();
        let is_other = !shows.is_empty();
        let mut other = vec![
            (Role::Window, "Shop", None),
            (area.clone(), "Shop", Some(0)),
        ];
        for (role, label) in shows {
            // A choice is in the group before it, a text in the button, and a
            // button in the heading of the same name.
            let in_heading = |r: &Role, l: &str| *r == Role::Heading && l == label;
            if let Some(i) = other.iter().rposition(|(r, l, _)| in_heading(r, l)) {
                other.push((role, label, Some(i as u32)));
                continue;
            }
            let around = match role {
                Role::RadioButton | Role::CheckBox => Role::Group,
                Role::StaticText => Role::Button,
                _ => Role::WebArea,
            };
            let around = other.iter().rposition(|(r, ..)| *r == around);
            other.push((role, label, Some(around.unwrap_or(1) as u32)));
        }
        let jobs = vec![
            (Role::Window, "Jobs", None),
            (area, "Jobs", Some(0)),
            (Role::TextField, "Name", Some(1)),
            (Role::Other("date_field".into()), "Start", Some(1)),
            (Role::TextField, "Day Start", Some(3)),
            (Role::Button, "Book a date", Some(3)),
            (Role::TextArea, "Letter", Some(1)),
            (Role::SearchField, "Find a job", Some(1)),
            (Role::TextField, "Search this site", Some(1)),
            (Role::Button, "Apply now", Some(1)),
            (Role::StaticText, "Apply now!", Some(9)),
            (Role::TextField, "Salary from", Some(1)),
            (Role::Button, "Apply", Some(1)),
            (Role::Link, "Register", Some(1)),
            (Role::Button, "Send", Some(0)),
            (Role::Button, "OK", Some(0)),
        ];
        let all = if is_other { other } else { jobs };
        let all = (1..)
            .zip(all)
            .map(|(id, (role, label, parent))| RawElement {
                handle: NativeHandle(id),
                identity: id,
                role,
                label: label.into(),
                value: None,
                frame: Rect::new(20.0, 40.0 * id as f64, 300.0, 30.0),
                enabled: true,
                focused: self.focus == Some(id),
                selected: false,
                secure: false,
                parent,
            });
        all.collect()
    }

    fn live(&self, id: u64) -> Option<LiveElement> {
        let all = self.all();
        let e = all.iter().find(|e| e.identity == id)?.clone();
        let around = e.parent.and_then(|p| all.get(p as usize));
        let around = around.filter(|p| matches!(p.role, Role::Group | Role::Button));
        Some(LiveElement {
            role: e.role,
            label: e.label,
            value: e.value,
            frame: e.frame,
            placed: true,
            enabled: true,
            focused: e.focused,
            secure: false,
            parent_label: around.map(|p| p.label.clone()),
            autocomplete: None,
            input_type: None,
            by_keys: false,
            identity: id,
            handle: e.handle,
            app: self.app(),
        })
    }
}

impl PlatformAccessibility for Desk {
    fn name(&self) -> &'static str {
        "desk"
    }
    fn snapshot<'a>(&'a self, _: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
        let all = RawSnapshot {
            source: ElementSource::Ax,
            app: self.app(),
            elements: self.all(),
        };
        Box::pin(async { Ok(vec![all]) })
    }
    fn read_live(&self, h: NativeHandle) -> PlatformFuture<'_, LiveElement> {
        Box::pin(async move { self.live(h.0).ok_or(PlatformError::ElementGone) })
    }
    fn perform(&self, h: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()> {
        // This one cannot be written to.
        let gone = h.0 == 12;
        let on = self.live(h.0).filter(|l| l.label == "Continue");
        if on.is_some() && matches!(op, ElementOp::Press) {
            *self.shows.lock().unwrap() = self.next.clone();
        }
        if !gone {
            self.done.lock().unwrap().push((h.0, op));
        }
        Box::pin(async move {
            match gone {
                true => Err(PlatformError::ElementGone),
                false => Ok(()),
            }
        })
    }
    fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async { Ok(self.focus.and_then(|id| self.live(id))) })
    }
    fn default_button(
        &self,
        _: Option<NativeHandle>,
        _: Option<i32>,
    ) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async { Ok(self.default.and_then(|id| self.live(id))) })
    }
    fn hit_test(&self, _: Point) -> PlatformFuture<'_, Option<LiveElement>> {
        Box::pin(async { Ok(None) })
    }
    fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
        Box::pin(async { Ok(self.app()) })
    }
}

/// Is never content with a form, if it `holds`.
#[derive(Default)]
struct Eye {
    holds: bool,
    asked: std::sync::Mutex<Vec<String>>,
    done: std::sync::Mutex<Vec<String>>,
}

impl FormCheck for Eye {
    fn done(&self, _: &Action, source: ElementSource, on: &LiveElement) {
        assert_eq!(source, ElementSource::Ax);
        self.done.lock().unwrap().push(on.label.clone());
    }
    fn holds(&self, screen: &Snapshot, button: usize, into: Option<usize>) -> Option<String> {
        let label = |i: usize| &*screen.elements[i].label;
        let into = into.map_or(String::new(), |i| format!(", {} first", label(i)));
        let asked = format!("{}{into}", label(button));
        self.asked.lock().unwrap().push(asked);
        self.holds.then(|| "still empty: \"Name\"".into())
    }
}

/// Does `plan` with an `eye` on the form: how it went, and what the app and the
/// keyboard got.
async fn run(
    desk: Desk,
    mode: ExecMode,
    plan: Vec<Action>,
    eye: Option<&Arc<Eye>>,
) -> (BatchStatus, usize) {
    let (desk, input) = (Arc::new(desk), Arc::new(RecordingInput::default()));
    let e = Engine::new(EngineParts {
        primary: desk.clone(),
        primary_source: ElementSource::Ax,
        extra: Vec::new(),
        input: input.clone(),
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
    e.observe().await.unwrap();
    let (tx, rx) = mpsc::channel(4);
    for a in plan {
        tx.try_send(a).unwrap();
    }
    drop(tx);
    let eye = eye.map(|e| e.clone() as Arc<dyn FormCheck>);
    let (id, abort) = ("plan".into(), BatchCancel::new());
    let res = e.run_planned(id, mode, rx, None, eye, None, abort).await;
    let did = desk.done.lock().unwrap().len() + input.posted().len();
    (res.status, did)
}

fn desk(is_a_page: bool, focus: Option<u64>, default: Option<u64>) -> Desk {
    Desk {
        is_a_page,
        shows: std::sync::Mutex::default(),
        next: Vec::new(),
        focus,
        default,
        done: std::sync::Mutex::default(),
    }
}

fn press(label: &str, role: &str) -> Action {
    Action::Press {
        target: Target::label_role(label, role),
    }
}

fn key(combo: &str) -> Action {
    Action::Key {
        combo: combo.parse().unwrap(),
        target: None,
    }
}

fn types(text: &str) -> Action {
    Action::Type {
        text: text.into(),
        clear_first: false,
        target: None,
    }
}

fn click(button: crate::action::MouseButton) -> Action {
    Action::Click {
        target: Target::label_role("Apply now", "button"),
        button,
        count: 1,
        modifiers: Vec::new(),
    }
}

/// The button that a step sends a form with is known, also if it is pressed with
/// Return. Nothing is done then, and nothing after it.
#[tokio::test(start_paused = true)]
async fn a_step_that_sends_a_form_can_be_held() {
    use crate::action::MouseButton::{Left, Right};
    let (page, window) = (true, false);
    let (name, day, letter, find, search) = (Some(3), Some(5), Some(7), Some(8), Some(9));
    let (apply, salary, send, ok) = (Some(10), Some(12), Some(15), Some(16));
    for (on, step, asked) in [
        (
            desk(page, None, None),
            press("Apply now", "button"),
            "Apply now",
        ),
        (desk(page, None, None), click(Left), "Apply now"),
        (desk(page, None, None), click(Right), ""),
        // The text in it.
        (
            desk(page, None, None),
            press("Apply now!", "static_text"),
            "Apply now",
        ),
        // A filter, and something that is no button.
        (desk(page, None, None), press("Apply", "button"), ""),
        (desk(page, None, None), press("Register", "link"), ""),
        (desk(page, name, None), key("Return"), "Apply now"),
        (desk(page, day, None), key("Return"), "Apply now"),
        (
            desk(page, name, None),
            types("Dana\n"),
            "Apply now, Name first",
        ),
        (desk(page, name, None), types("\n"), "Apply now"),
        (desk(page, name, None), types("Dana"), ""),
        // That fills in the next field as well.
        (desk(page, name, None), types("Dana\t2 May\n"), ""),
        (desk(page, name, None), key("Tab"), ""),
        (desk(page, apply, None), key("Return"), "Apply now"),
        // There it is a new line.
        (desk(page, letter, None), key("Return"), ""),
        (desk(page, letter, None), types("Dear all,\nhello"), ""),
        (desk(page, letter, None), key("ctrl+Return"), "Apply now"),
        // A search is no form, and the next button is a filter.
        (desk(page, find, None), key("Return"), ""),
        (desk(page, search, None), key("Return"), ""),
        (desk(page, salary, None), key("Return"), ""),
        // The app says which button that is.
        (desk(page, name, send), key("Return"), "Send"),
        (desk(window, name, send), key("Return"), "Send"),
        (desk(window, name, ok), key("Return"), ""),
        (desk(window, name, None), key("Return"), ""),
        (desk(window, None, None), press("Send", "button"), "Send"),
    ] {
        let eye = Arc::new(Eye {
            holds: true,
            ..Eye::default()
        });
        let case = format!("{step:?} on {:?}", on.focus);
        let plan = vec![step, press("OK", "button")];
        let (status, did) = run(on, ExecMode::Background, plan, Some(&eye)).await;
        let all: Vec<&str> = Some(asked).into_iter().filter(|a| !a.is_empty()).collect();
        assert_eq!(*eye.asked.lock().unwrap(), all, "{case}: {status:?}");
        if all.is_empty() {
            continue;
        }
        let BatchStatus::Failed { step: 0, error } = status else {
            panic!("{case}: {status:?}");
        };
        assert_eq!(error.kind(), "still_empty");
        assert_eq!(error.to_string(), "still empty: \"Name\"");
        assert_eq!(did, 0, "{case}");
        assert!(eye.done.lock().unwrap().is_empty(), "{case}");
    }
}

/// A plan that only tells what it would do is not held, and neither is one that
/// nobody has an eye on: a saved one, or one that came over the protocol.
#[tokio::test(start_paused = true)]
async fn other_plans_send_as_ever() {
    let plan = || vec![press("Apply now", "button")];
    let on = || desk(true, None, None);
    let eye = Arc::new(Eye {
        holds: true,
        ..Eye::default()
    });
    let (status, did) = run(on(), ExecMode::DryRun, plan(), Some(&eye)).await;
    assert_eq!((status, did), (BatchStatus::Completed, 0));
    assert!(eye.asked.lock().unwrap().is_empty());
    let (status, did) = run(on(), ExecMode::Background, plan(), None).await;
    assert_eq!((status, did), (BatchStatus::Completed, 1));
}

#[tokio::test(start_paused = true)]
async fn the_form_hears_what_was_done() {
    let eye = Arc::new(Eye::default());
    let set = |label: &str| Action::SetValue {
        target: Target::label(label),
        value: "x".into(),
    };
    let plan = vec![
        set("Name"),
        press("Apply now", "button"),
        types("hi"),
        // This fails.
        set("Salary from"),
    ];
    let on = desk(true, Some(7), None);
    let (status, _) = run(on, ExecMode::Background, plan, Some(&eye)).await;
    assert!(!matches!(status, BatchStatus::Completed), "{status:?}");
    let done = ["Name", "Apply now", "Letter"];
    assert_eq!(*eye.done.lock().unwrap(), done);
    assert_eq!(*eye.asked.lock().unwrap(), ["Apply now"]);
}

/// The form of a shop, as it ends with `button`.
fn shop(fields: &[&'static str], button: &'static str) -> Desk {
    let fields = fields.iter().map(|f| (Role::TextField, *f));
    let after = [(Role::CheckBox, "I agree"), (Role::Button, button)];
    Desk {
        shows: std::sync::Mutex::new(fields.chain(after).collect()),
        ..desk(true, Some(3), None)
    }
}

/// How `plan` ends on `desk` for a request that `says` so about sending.
async fn asked(desk: Desk, says: Sending, plan: Vec<Action>) -> bool {
    let e = Engine::new(EngineParts {
        primary: Arc::new(desk),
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
    let _asks = e.ask_before_sending(says);
    e.observe().await.unwrap();
    let all = plan.len();
    let (tx, rx) = mpsc::channel(all);
    for a in plan {
        tx.try_send(a).unwrap();
    }
    drop(tx);
    let (id, mode, abort) = ("plan".into(), ExecMode::Background, BatchCancel::new());
    let res = e.run_planned(id, mode, rx, None, None, None, abort).await;
    match res.status {
        BatchStatus::Completed => false,
        status => {
            let why = res.steps.last().unwrap();
            let known = ["_to_send", "replaces_a_file"];
            let is_known = known.iter().any(|k| why.reason.contains(k));
            assert!(is_known, "{status:?} {why:?}");
            assert_eq!(res.steps.len(), all, "{status:?}");
            true
        }
    }
}

/// A button with a name that says nothing of sending asks as well, if it ends a
/// form with somebody's details in it and the request does not say to send it.
#[tokio::test(start_paused = true)]
async fn what_ends_a_form_asks_first_whatever_it_is_called() {
    const QUOTE: [&str; 3] = ["Full name", "Email", "Roof size"];
    const ROOF: [&str; 3] = ["Roof size", "Pitch", "Colour"];
    let on = |label: &str| vec![press(label, "button")];
    for (fields, button, asks) in [
        (&QUOTE[..], "Dispatch request", true),
        (&QUOTE, "Get my free quote", true),
        (&QUOTE, "Clear form", false),
        (&QUOTE, "Continue", false),
        (&QUOTE, "Save draft", false),
        // Nobody's details, and a log-in.
        (&ROOF, "Work it out", false),
        (&["Email", "Member number"], "Let me in", false),
    ] {
        for (says, asks) in [
            (Sending::Told, false),
            (Sending::NotTold, asks),
            (Sending::ToldNotTo, asks),
        ] {
            let got = asked(shop(fields, button), says, on(button)).await;
            assert_eq!(got, asks, "{button} with {says:?}");
        }
    }
    let quote = || shop(&QUOTE, "Dispatch request");
    let not = Sending::NotTold;
    assert!(asked(quote(), not, vec![key("Return")]).await);
    assert!(!asked(quote(), Sending::Told, vec![key("Return")]).await);
    // That is a search for somebody.
    let find = shop(&["Name", "City", "Postcode"], "Search");
    assert!(!asked(find, not, vec![key("Return")]).await);
}

/// "Replace" where the app asks what is to become of a file that is there, and
/// whatever the request says about sending.
#[tokio::test(start_paused = true)]
async fn a_file_that_is_there_is_not_replaced_without_a_yes() {
    const THERE: &str = "A file named “ideas.txt” already exists. Do you want to replace it?";
    let dialog = |text: &'static str, button: &'static str, default| Desk {
        shows: std::sync::Mutex::new(vec![
            (Role::Heading, text),
            (Role::Button, "Cancel"),
            (Role::Button, button),
        ]),
        ..desk(false, default, default)
    };
    // The window and what is in it come first.
    let (cancel, replace) = (Some(4), Some(5));
    for (text, button, focus, step, asks) in [
        (THERE, "Replace", None, press("Replace", "button"), true),
        (THERE, "Yes", None, press("Yes", "button"), true),
        (THERE, "Replace", replace, key("Return"), true),
        (THERE, "Replace", cancel, key("Return"), false),
        (THERE, "Replace", None, press("Cancel", "button"), false),
        (
            THERE,
            "Keep Both",
            None,
            press("Keep Both", "button"),
            false,
        ),
        // A word in a text.
        (
            "Find and replace",
            "Replace",
            None,
            press("Replace", "button"),
            false,
        ),
    ] {
        for says in [Sending::Told, Sending::NotTold] {
            let got = asked(dialog(text, button, focus), says, vec![step.clone()]).await;
            assert_eq!(got, asks, "{button} in {text:?}, {step:?}");
        }
    }
}

/// "Open the billing address section" asked whether that is to be sent.
#[tokio::test(start_paused = true)]
async fn a_heading_that_opens_does_not_end_a_form() {
    for (heading, button, asks) in [
        ("Billing address", "Billing address", false),
        ("Your details", "Dispatch request", true),
        // Wherever it is.
        ("Submit", "Submit", true),
    ] {
        let form = Desk {
            shows: std::sync::Mutex::new(vec![
                (Role::TextField, "Full name"),
                (Role::TextField, "Email"),
                (Role::TextField, "City"),
                (Role::Heading, heading),
                (Role::Button, button),
            ]),
            ..desk(true, Some(3), None)
        };
        let got = asked(form, Sending::NotTold, vec![press(button, "button")]).await;
        assert_eq!(got, asks, "{button}");
    }
}

/// A choice is no end of a form, whatever its group is called.
#[tokio::test(start_paused = true)]
async fn what_is_chosen_in_a_form_does_not_end_it() {
    for (on, role, asks) in [
        ("Mirrorless", "radio_button", false),
        ("Film", "check_box", false),
        ("Dispatch now!", "static_text", true),
    ] {
        let form = Desk {
            shows: std::sync::Mutex::new(vec![
                (Role::TextField, "Full name"),
                (Role::TextField, "Email"),
                (Role::TextField, "City"),
                (Role::Group, "Equipment type"),
                (Role::RadioButton, "Mirrorless"),
                (Role::CheckBox, "Film"),
                (Role::Button, "Dispatch request"),
                (Role::StaticText, "Dispatch now!"),
            ]),
            ..desk(true, Some(3), None)
        };
        let got = asked(form, Sending::NotTold, vec![press(on, role)]).await;
        assert_eq!(got, asks, "{on}");
    }
}

/// The end of a long form shows none of the fields that were filled in before.
#[tokio::test(start_paused = true)]
async fn the_end_of_a_long_form_is_known_by_what_was_written_before() {
    let long = |fields: &[&'static str]| Desk {
        next: vec![
            (Role::TextField, "Anything else?"),
            (Role::Button, "Dispatch request"),
        ],
        ..shop(fields, "Continue")
    };
    let set = |label: &str| Action::SetValue {
        target: Target::label(label),
        value: "x".into(),
    };
    let end = || ["Continue", "Dispatch request"].map(|b| press(b, "button"));
    for (fields, asks) in [
        (&["Full name", "Email", "Roof size"][..], true),
        // Nobody's details, or only a part of a form.
        (&["Roof size", "Pitch", "Colour"], false),
        (&["Full name", "Roof size"], false),
    ] {
        let plan: Vec<_> = fields.iter().map(|f| set(f)).chain(end()).collect();
        for (says, asks) in [(Sending::Told, false), (Sending::NotTold, asks)] {
            let got = asked(long(fields), says, plan.clone()).await;
            assert_eq!(got, asks, "{fields:?} with {says:?}");
        }
    }
    // What was written on another site does not count.
    let mut filled = Filled {
        site: "roofs.example.com".into(),
        fields: ["Email", "City", "Colour"].map(String::from).into(),
    };
    assert!(filled.is_about_somebody(Some("roofs.example.com")));
    assert!(!filled.is_about_somebody(Some("news.example.com")));
    filled.fields.pop_first();
    assert!(!filled.is_about_somebody(Some("roofs.example.com")));
}
