use deskmage_core::action::PointSpec;
use deskmage_core::geometry::Rect;
use deskmage_core::snapshot::{AppContext, ElementSource};
use serde_json::{Value, json};

use super::*;
use crate::planner::mock::ScriptedPlanner;
use crate::stream::parse_plan;
use crate::task::been::Been;

mod wild;

fn element(i: usize, role: &str, label: &str) -> Element {
    Element {
        token: ElementToken::new(7, u32::try_from(i).unwrap()),
        source: ElementSource::Ax,
        role: Role::from_name(role),
        label: label.into(),
        value: None,
        frame: Rect::new(0.0, 0.0, 100.0, 20.0),
        enabled: true,
        focused: false,
        selected: false,
        secure: false,
        parent: None,
        identity: 0,
    }
}

fn screen(app: &str, elements: Vec<Element>) -> Arc<Snapshot> {
    let app = AppContext {
        name: app.into(),
        ..AppContext::default()
    };
    Arc::new(Snapshot {
        generation: 7,
        apps: vec![(ElementSource::Ax, app)],
        elements,
    })
}

fn mail() -> Arc<Snapshot> {
    let e = [
        ("window", "New Message"),
        ("text_field", "To:"),
        ("text_area", "Message body"),
        ("button", "Send"),
        ("button", "Send this message later today, please"),
        ("button", ""),
        ("static_text", "Send"),
    ];
    let e = e.iter().enumerate();
    screen("Mail", e.map(|(i, (r, l))| element(i, r, l)).collect())
}

/// What the translator makes of a whole reply.
fn translated(screen: &Arc<Snapshot>, reply: &str) -> String {
    let mut t = Translator::new(Some(screen.clone()), &[]);
    let mut out = t.push(reply);
    out.push_str(&t.finish(true));
    out
}

fn actions(screen: &Arc<Snapshot>, reply: &str) -> Vec<Value> {
    let plan = parse_plan(&translated(screen, reply)).unwrap();
    plan.iter()
        .map(|a| serde_json::to_value(a).unwrap())
        .collect()
}

// ---------------------------------------------------- shared with training

/// Examples written by the training side (see the module's docs).
fn shared() -> Value {
    serde_json::from_str(include_str!("../../../tests/data/compact.json")).unwrap()
}

/// The elements of an example. None: nothing could be read.
fn elements_of(all: &Value) -> Option<Vec<Element>> {
    let all = all.as_array()?.iter().enumerate();
    let element = |(i, e): (usize, &Value)| Element {
        value: e[2].as_str().map(str::to_string),
        focused: e[3].as_bool().unwrap(),
        enabled: e[4].as_bool().unwrap(),
        secure: e[5].as_bool().unwrap(),
        parent: e[6].as_u64().map(|p| u32::try_from(p).unwrap()),
        selected: e[7].as_bool().unwrap(),
        ..element(i, e[0].as_str().unwrap(), e[1].as_str().unwrap())
    };
    Some(all.map(element).collect())
}

/// A step the history tells of, with an error that gives `why`, and the
/// apps that an error may name.
fn did(line: &str, why: Option<&str>, installed: &[String]) -> Did {
    did_on(None, line, why, installed)
}

fn did_on(
    screen: Option<Arc<Snapshot>>,
    line: &str,
    why: Option<&str>,
    installed: &[String],
) -> Did {
    let idle = why == Some("nothing changed");
    let failed = why.filter(|_| !idle).map(|w| match w {
        "it is not there" => StepError::NotFound("x".into()),
        "the screen changed" => StepError::Shifted("x".into()),
        "it is disabled" => StepError::Disabled,
        "it timed out" => StepError::Timeout { op: "x", ms: 1 },
        "it did not work" => StepError::Unsupported("x".into()),
        "no app has that name" => StepError::NoSuchApp {
            name: "x".into(),
            installed: installed.to_vec(),
        },
        "not a step" => StepError::Invalid("x".into()),
        "the screen does not show it" => StepError::Invalid("done".into()),
        other => panic!("{other}"),
    });
    if line == "done" {
        return Did::NotDone;
    }
    let mut t = Translator::new(screen, &[]);
    match parse_step(line).map(|s| t.action(s)) {
        Some(Ok(action)) => Did::Step {
            action: Box::new(action),
            failed,
            idle,
        },
        Some(Err(prose)) => Did::Said(prose.trim_end_matches('\n').into()),
        None => Did::Said(format!("{UNREAD}{}", line.trim())),
    }
}

/// "It did not work" says nothing about a box for the hours: the model wrote
/// "7:30" there again.
#[test]
fn the_model_is_told_what_a_field_takes() {
    let takes = "this box takes a number from 0 to 23";
    let mut t = Translator::new(None, &[]);
    let set = parse_step(r#"set 100 "" = "7:30""#).unwrap();
    let set = t.action(set).unwrap();
    let step = |failed| Did::Step {
        action: Box::new(set.clone()),
        failed: Some(failed),
        idle: false,
    };
    let told = did_line(&step(StepError::Platform(PlatformError::NotTaken(
        takes.into(),
    ))));
    let want = format!(r#"set "" = "7:30" -> failed: {takes}"#);
    assert_eq!(told.as_deref(), Some(&*want));
    let slow = did_line(&step(StepError::Platform(PlatformError::Behind)));
    let want = r#"set "" = "7:30" -> failed: it timed out"#;
    assert_eq!(slow.as_deref(), Some(want));
}

/// Told only that a field takes AM or PM, it wrote "7" there again, and again.
/// So it is told what sets the time, by a name that it can write.
#[test]
fn the_model_is_told_how_to_set_all_of_a_time() {
    let mut t = Translator::new(None, &[]);
    let set = parse_step(r#"set 47 "AM/PM Time" = "7""#).unwrap();
    let set = t.action(set).unwrap();
    for (whole, name) in [
        ("Time", r#""Time""#),
        ("When do you want to come?", r#""When do you want""#),
        ("Time\n(24 \"h\")", r#""Time (24 \"h\")""#),
    ] {
        let told = did_line(&Did::Step {
            action: Box::new(set.clone()),
            failed: Some(StepError::OnlyAPart {
                takes: "this takes AM or PM",
                whole: whole.into(),
                example: "14:30",
            }),
            idle: false,
        });
        let failed = r#"set "AM/PM Time" = "7" -> failed: this takes AM or PM"#;
        let want = format!(r#"{failed}; set {name} = "14:30" sets all of it"#);
        assert_eq!(told.as_deref(), Some(&*want));
    }
}

/// And which fields a form still needs before it is sent.
#[test]
fn the_model_is_told_what_is_still_empty() {
    let mut t = Translator::new(None, &[]);
    let press = parse_step(r#"press 41 "Apply now""#).unwrap();
    let empty = r#"still empty: "Name", "Email""#;
    let told = did_line(&Did::Step {
        action: Box::new(t.action(press).unwrap()),
        failed: Some(StepError::StillEmpty(empty.into())),
        idle: false,
    });
    let want = format!(r#"press "Apply now" -> failed: {empty}"#);
    assert_eq!(told.as_deref(), Some(&*want));
}

#[test]
fn the_prompt_is_the_one_the_model_was_trained_on() {
    let shared = shared();
    let cases = shared["prompts"].as_array().unwrap();
    assert!(cases.len() >= 30);
    for c in cases {
        let s = |v: &Value| v.as_str().map(str::to_string);
        let elements = elements_of(&c["elements"]);
        let app = AppContext {
            name: s(&c["app"]).unwrap(),
            window_title: s(&c["title"]),
            url: s(&c["url"]),
            ..AppContext::default()
        };
        let steps = c["did"].as_array().unwrap().iter();
        let installed: Vec<String> = serde_json::from_value(c["installed"].clone()).unwrap();
        let view = TaskView {
            request: s(&c["task"]).unwrap(),
            today: s(&c["today"]),
            apps: serde_json::from_value(c["apps"].clone()).unwrap(),
            did: steps
                .map(|d| did(d[0].as_str().unwrap(), d[1].as_str(), &installed))
                .collect(),
            hint: s(&c["hint"]),
            screen: elements.map(|elements| {
                Arc::new(Snapshot {
                    generation: 7,
                    apps: vec![(ElementSource::Ax, app)],
                    elements,
                })
            }),
            text: None,
            entries: Vec::new(),
            next: None,
            ends: None,
            vain: Vec::new(),
        };
        let text = user_text(&view, c["os"].as_str().unwrap());
        assert_eq!(text, c["text"].as_str().unwrap(), "{}", c["name"]);
        assert!(!text.contains("never shown"), "a secret: {}", c["name"]);
    }
}

#[test]
fn steps_mean_what_they_meant_in_training() {
    let shared = shared();
    let n = |n: &Named| [json!(n.index), json!(n.label)];
    for c in shared["steps"].as_array().unwrap() {
        let line = c[0].as_str().unwrap();
        let read = parse_step(line).map(|s| match s {
            Step::Press(a) => [vec![json!("press")], n(&a).into()].concat(),
            Step::Double(a) => [vec![json!("double")], n(&a).into()].concat(),
            Step::Menu(a) => [vec![json!("menu")], n(&a).into()].concat(),
            Step::Set(a, v) => [vec![json!("set")], n(&a).into(), vec![json!(v)]].concat(),
            Step::Drag(a, b) => [vec![json!("drag")], n(&a).into(), n(&b).into()].concat(),
            Step::Type(t) => vec![json!("type"), json!(t)],
            Step::Key(k) => vec![json!("key"), json!(k)],
            Step::Scroll { down } => vec![json!("scroll"), json!(if down { "down" } else { "up" })],
            Step::Open(a) => vec![json!("open"), json!(a)],
            Step::Go(a) => vec![json!("go"), json!(a)],
            Step::Note(a) => vec![json!("note"), json!(a)],
            Step::Wait => vec![json!("wait")],
            Step::Done(a) => vec![json!("done"), json!(a)],
            Step::Ask(a) => vec![json!("ask"), json!(a)],
        });
        assert_eq!(json!(read), c[1], "{line:?}");
    }
}

#[test]
fn a_list_tells_what_it_has_as_in_training() {
    let shared = shared();
    let cases = shared["lists"].as_array().unwrap();
    assert!(cases.len() >= 8);
    for c in cases {
        let choices: Vec<String> = serde_json::from_value(c[1].clone()).unwrap();
        let wanted = c[0].as_str().unwrap();
        assert_eq!(
            choice::none_so(wanted, &choices),
            c[2].as_str().unwrap(),
            "{wanted}"
        );
    }
}

#[test]
fn a_place_that_is_there_again_is_told_as_in_training() {
    let shared = shared();
    let cases = shared["been"].as_array().unwrap();
    assert!(cases.len() >= 6);
    for c in cases {
        let mut been = Been::default();
        for (n, look) in c["looks"].as_array().unwrap().iter().enumerate() {
            let s = |v: &Value| v.as_str().map(str::to_string);
            let screen = elements_of(&look["elements"]).map(|elements| {
                let app = AppContext {
                    name: s(&look["app"]).unwrap(),
                    window_title: s(&look["title"]),
                    url: s(&look["url"]),
                    ..AppContext::default()
                };
                Arc::new(Snapshot {
                    generation: 7,
                    apps: vec![(ElementSource::Ax, app)],
                    elements,
                })
            });
            let told = screen.as_ref().and_then(|s| been.look(s));
            assert_eq!(told, s(&look["told"]), "{}, {n}", c["name"]);
            let gone: Vec<usize> = screen.as_ref().map_or_else(Vec::new, |screen| {
                let left = been.without_what_led_nowhere(screen, None);
                let both = screen.elements.iter().zip(&left.elements).enumerate();
                both.filter(|(_, (was, is))| was.label != is.label)
                    .map(|(i, _)| i)
                    .collect()
            });
            assert_eq!(json!(gone), look["gone"], "{}, {n}", c["name"]);
            let steps = look["did"].as_array().unwrap().iter();
            let steps: Vec<Did> = steps
                .map(|d| did_on(screen.clone(), d[0].as_str().unwrap(), d[1].as_str(), &[]))
                .collect();
            been.ran(&steps);
        }
    }
}

// -------------------------------------------------------------- the reply

#[test]
fn each_line_becomes_an_action_for_the_element_it_names() {
    let got = actions(
        &mail(),
        "set 1 \"To:\" = \"Anna\"\nset 2 \"Message body\" = \"I'm late\\nSorry!\"\npress 4 \
         \"Send this message later\"\nmenu 3 \"Send\"\ndouble 3 \"Send\"\npress 5 \"\"\nkey \
         cmd+Return\ntype \"x\"\nopen \"Notes\"\ndrag 1 \"To:\" to 3 \"Send\"",
    );
    let long = "Send this message later today, please";
    assert_eq!(
        got,
        [
            json!({"op": "set_value", "target": {"ref": "s7:1", "label": "To:"}, "value": "Anna"}),
            json!({"op": "set_value", "target": {"ref": "s7:2", "label": "Message body"}, "value": "I'm late\nSorry!"}),
            json!({"op": "press", "target": {"ref": "s7:4", "label": long}}),
            json!({"op": "click", "target": {"ref": "s7:3", "label": "Send"}, "button": "right"}),
            json!({"op": "click", "target": {"ref": "s7:3", "label": "Send"}, "count": 2}),
            json!({"op": "press", "target": {"ref": "s7:5"}}),
            json!({"op": "key", "combo": "cmd+Return"}),
            json!({"op": "type", "text": "x"}),
            json!({"op": "open_app", "name": "Notes"}),
            json!({"op": "drag", "from": {"ref": "s7:1", "label": "To:"}, "to": {"ref": "s7:3", "label": "Send"}, "duration_ms": 300}),
        ]
    );
}

#[test]
fn a_wrong_number_is_put_right_by_the_name_or_refused() {
    let s = mail();
    let press = |line: &str| actions(&s, line)[0]["target"].clone();
    // The only control with that name (a text with it is not one).
    let to = json!({"ref": "s7:1", "label": "To:"});
    assert_eq!(press("press 4 \"To:\""), to);
    assert_eq!(press("press 99 \"To:\""), to);
    assert_eq!(
        press("press 0 \"Send\""),
        json!({"ref": "s7:3", "label": "Send"})
    );
    // Nothing has that name. The number and the name go together, so the
    // runner refuses the step; a name alone might fit another element.
    assert_eq!(
        press("press 3 \"Discard\""),
        json!({"ref": "s7:3", "label": "Discard"})
    );
    assert_eq!(
        press("press 99 \"Discard\""),
        json!({"ref": "s7:99", "label": "Discard"})
    );
    let nameless = press("press 3 \"\"");
    assert_eq!(nameless, json!({"ref": "s7:3", "label": NAMELESS}));
    // Two of them: not guessed at.
    let twice = screen(
        "A",
        vec![element(0, "button", "OK"), element(1, "button", "OK")],
    );
    assert_eq!(
        actions(&twice, "press 5 \"OK\"")[0]["target"],
        json!({"ref": "s7:5", "label": "OK"})
    );
    // With no screen at all, still never by name alone.
    let mut t = Translator::new(None, &[]);
    let out = t.push("press 3 \"Send\"\n");
    assert!(out.contains("\"ref\":\"s0:3\""), "{out}");
}

#[test]
fn any_split_of_the_reply_gives_the_same_plan_line_by_line() {
    let s = mail();
    let reply = "note \"é 你好\"\nset 1 \"To:\" = \"Zoë\"\nthinking…\npress 3 \"Send\"\ndone Sent.";
    let whole = translated(&s, reply);
    let chars: Vec<char> = reply.chars().collect();
    for size in 1..chars.len() {
        let mut t = Translator::new(Some(s.clone()), &[]);
        let mut out = String::new();
        for c in chars.chunks(size) {
            out.push_str(&t.push(&c.iter().collect::<String>()));
        }
        out.push_str(&t.finish(true));
        assert_eq!(out, whole, "in pieces of {size}");
    }
    // A step is handed on when its line ends, not when the reply does.
    let mut t = Translator::new(Some(s), &[]);
    assert_eq!(t.push("press 3 \"Send\""), "");
    assert!(t.push("\npress").contains("s7:3"));
}

#[test]
fn words_that_are_not_steps_never_read_as_an_answer() {
    let s = mail();
    for reply in [
        "I will press Send now",
        "Done.",
        "key nonsense",
        "press Send",
        "note \"4711\"",
        "{\"op\": \"press\", \"target\": {\"label\": \"Send\"}}",
        "Done: everything",
    ] {
        let out = translated(&s, reply);
        let last = out.lines().last().unwrap();
        assert_eq!(last, r#"{"op":"observe"}"#, "{reply:?} gave {out}");
        let first = out.lines().next().unwrap();
        assert!(
            first.starts_with(UNREAD) || first.starts_with(NOTE),
            "{reply:?} gave {out}"
        );
    }
    // Between steps, they are only told back to the model.
    let out = translated(&s, "hm\npress 3 \"Send\"");
    assert_eq!(out.lines().count(), 2, "{out}");
    assert_eq!(translated(&s, " \n\n"), "");
    // A step too long for the engine is not one either.
    let long = format!(
        "type \"{}\"",
        "x".repeat(deskmage_core::action::MAX_TEXT_LEN + 1)
    );
    assert!(translated(&s, &long).starts_with(UNREAD));
}

#[test]
fn a_model_that_was_not_trained_on_the_steps_is_understood_too() {
    let s = mail();
    let steps = |reply: &str| {
        let plan = parse_plan(&translated(&s, reply)).unwrap();
        let plan = plan.iter().map(|a| serde_json::to_string(a).unwrap());
        plan.collect::<Vec<_>>()
    };
    for (loose, meant) in [
        ("click 3 \"Send\"", "press 3 \"Send\""),
        ("click 3", "press 3 \"Send\""),
        ("Tap [3].", "press 3 \"Send\""),
        ("press N 3 \"Send\"", "press 3 \"Send\""),
        ("press 3 button \"Send\"", "press 3 \"Send\""),
        ("- press \"Send\"", "press 3 \"Send\""),
        ("2. click the button \"Send\"", "press 3 \"Send\""),
        ("`press 3 \"Send\"`", "press 3 \"Send\""),
        ("press “Send”", "press 3 \"Send\""),
        ("press 5", "press 5 \"\""),
        ("press Return", "key Return"),
        ("press \"Enter\"", "key Return"),
        ("Press cmd+s", "key cmd+s"),
        ("key \"Return\"", "key Return"),
        ("right-click 3", "menu 3 \"Send\""),
        ("set 1 = \"Anna\"", "set 1 \"To:\" = \"Anna\""),
        ("set \"To:\" = \"Anna\"", "set 1 \"To:\" = \"Anna\""),
        ("set 1 \"To:\" to \"Anna\"", "set 1 \"To:\" = \"Anna\""),
        ("type \"Anna\" in 1 \"To:\"", "set 1 \"To:\" = \"Anna\""),
        ("enter 1 \"To:\" \"Anna\"", "set 1 \"To:\" = \"Anna\""),
        ("enter \"Anna\"", "type \"Anna\""),
        ("type: \"Anna\"", "type \"Anna\""),
        ("open Google Chrome", "open \"Google Chrome\""),
        ("go to example.com/x", "go \"example.com/x\""),
        ("scroll 4 down", "scroll down"),
        ("wait 2 seconds", "wait"),
    ] {
        assert_eq!(steps(loose), steps(meant), "{loose:?}");
    }
    // A number that is not on the screen, and a name nothing has: refused by
    // the runner, never guessed at.
    assert!(translated(&s, "click 99").starts_with(UNREAD));
    let gone = &actions(&s, "press \"Discard\"")[0]["target"];
    assert_eq!(gone["label"], "Discard");
    // The key or the button? Quotes say which; without them it is not
    // guessed.
    let trash = screen("A", vec![element(0, "button", "Delete")]);
    assert!(translated(&trash, "press Delete").starts_with(UNREAD));
    let button = &actions(&trash, "press \"Delete\"")[0];
    assert_eq!(button["target"], json!({"ref": "s7:0", "label": "Delete"}));
    // A sentence is no step, whatever it begins with.
    for prose in [
        "Select the message and press Send",
        "Type the message, then send it",
        "click Send",
        "click on it",
        "open the settings",
        "Go to the next page",
        "Set the subject",
        "press 3 \"Send\" and wait for \"Sent\"",
        "type \"Anna\" and press Return",
        "Wait until the page has loaded, then go on",
        "I will click 3",
    ] {
        assert!(translated(&s, prose).starts_with(UNREAD), "{prose:?}");
    }
}

#[test]
fn done_and_ask_end_the_reply() {
    let s = mail();
    assert_eq!(
        translated(&s, "done It costs $5.\npress 3 \"Send\""),
        "Done: It costs $5.\n"
    );
    assert_eq!(
        translated(&s, "ask Which Anna?\ndone x"),
        "Question: Which Anna?\n"
    );
    let out = translated(&s, "press 3 \"Send\"\ndone Sent.");
    assert!(out.ends_with("}\nDone: Sent.\n"), "{out}");
}

#[test]
fn a_reply_that_was_cut_off_loses_its_last_line() {
    let s = mail();
    let cut = |reply: &str| {
        let mut t = Translator::new(Some(s.clone()), &[]);
        let out = t.push(reply);
        out + &t.finish(false)
    };
    assert_eq!(cut("press 3 \"Send\"\nkey Return").lines().count(), 1);
    assert_eq!(cut("open \"Notes\""), "");
    // A summary cut short is still a claim.
    assert_eq!(cut("done The meeting is"), "Done: The meeting is\n");
}

/// Chromium on a Mac tells of all that is in a page, and has what is out of view
/// as a line at the edge. The model saw the beginning of a long page, however far
/// it had scrolled.
#[test]
fn of_a_long_page_the_model_sees_what_is_in_view() {
    // The rows `from` to `from + 15` of a page of `all` are in view.
    let told = |all: usize, from: usize, app: &str| {
        let mut e = vec![
            element(0, "window", "Shop"),
            element(1, "web_area", "Shoes"),
        ];
        e[1].parent = Some(0);
        e[1].frame = Rect::new(0.0, 100.0, 1000.0, 600.0);
        for i in 0..all {
            let mut row = element(2 + i, "link", &format!("Shoe {i}"));
            row.parent = Some(1);
            row.frame = match i {
                _ if i < from => Rect::new(20.0, 100.0, 200.0, 1.0),
                _ if i < from + 15 => {
                    Rect::new(20.0, 100.0 + 40.0 * (i - from) as f64, 200.0, 40.0)
                }
                _ => Rect::new(20.0, 699.0, 200.0, 1.0),
            };
            e.push(row);
        }
        // A box that the page has drawn itself.
        let mut own = element(2 + all, "check_box", "Only red ones");
        own.parent = Some(1);
        own.frame = Rect::new(500.0, 300.0, 1.0, 1.0);
        e.push(own);
        if app == "Files" {
            e[1].role = Role::from_name("group");
        }
        let view = TaskView {
            request: "find the red shoes".into(),
            screen: Some(screen(app, e)),
            ..TaskView::default()
        };
        let all = user_text(&view, "macOS");
        let rows: Vec<usize> = all
            .lines()
            .filter_map(|l| {
                l.split_once("link \"Shoe ")?
                    .1
                    .strip_suffix('"')?
                    .parse()
                    .ok()
            })
            .collect();
        assert!(all.contains("check_box \"Only red ones\""), "{all}");
        (rows, all.contains("more elements not shown"))
    };
    assert_eq!(told(400, 0, "Google Chrome"), ((0..15).collect(), false));
    assert_eq!(
        told(400, 200, "Google Chrome"),
        ((200..215).collect(), false)
    );
    // A short one is told of whole, and what is no page is left as it was.
    assert_eq!(told(60, 20, "Google Chrome"), ((0..60).collect(), false));
    assert_eq!(told(400, 200, "Files"), ((0..159).collect(), true));
}

/// A model sees a part of a long text, and writes that part anew. The rest of
/// the text was gone after that.
#[test]
fn a_long_text_keeps_what_the_model_did_not_see() {
    let line = |i: usize| format!("Day {i}: we went to town{i} by bus and had a good lunch.");
    let text = (1..=40).map(line).collect::<Vec<_>>().join("\n");
    let view = |app: &str, role: &str, text: &str| {
        let mut e = vec![element(0, "window", "Trip"), element(1, role, "Text")];
        e[1].value = Some(text.into());
        TaskView {
            request: "change town30 to Lucerne".into(),
            screen: Some(screen(app, e)),
            ..TaskView::default()
        }
    };
    // What the model is told of the field, and what it says for it.
    let told = |view: &TaskView| {
        let all = user_text(view, "Linux");
        let line = all.lines().find(|l| l.starts_with("1 ")).unwrap();
        let value = line.split_once(" =\"").unwrap().1;
        value.strip_suffix('"').unwrap().to_string()
    };
    let set = |view: &TaskView, value: &str| {
        let mut t = Translator::new(view.screen.clone(), &[]).read(reading(view));
        let reply = format!("set 1 \"Text\" = \"{value}\"\n");
        let plan = parse_plan(&(t.push(&reply) + &t.finish(true))).unwrap();
        serde_json::to_value(&plan[0]).unwrap()["value"].clone()
    };
    // Windows calls it a field, however many lines it has.
    for role in ["text_area", "text_field"] {
        let view = view("Text Editor", role, &text);
        let part = told(&view);
        assert!(part.starts_with('…') && part.ends_with('…'), "{part}");
        assert!(part.contains("Day 30: we went to town30 by"), "{part}");
        assert!(part.chars().count() < 340, "{part}");
        let new = part.replace("town30", "Lucerne");
        assert_eq!(set(&view, &new), text.replace("town30", "Lucerne"));
        // All of it is to be another one: the firewall asks about that.
        assert_eq!(set(&view, "Hello"), "Hello");
    }
    // Of one line, it sees the beginning.
    let one = text.replace('\n', " ");
    let field = view("Mail", "text_field", &one);
    let part = told(&field);
    assert_eq!(part, one[..80]);
    let new = part.replace("bus", "train");
    assert_eq!(set(&field, &new), one.replacen("bus", "train", 1));
    // The start of an address is another one.
    let long = format!("https://example.com/{}", "x/".repeat(50));
    let home = "https://example.com/";
    assert_eq!(set(&view("Files", "text_field", &long), home), home);
    // The last lines say what a command has done.
    let mut shell = view("Terminal", "text_area", &text);
    let screen = Arc::make_mut(shell.screen.as_mut().unwrap());
    screen.apps[0].1.bundle_id = Some("org.gnome.Ptyxis".into());
    let part = told(&shell);
    assert!(part.ends_with(&line(40)), "{part}");
}

/// Filling in a field leaves the focus where it was: in an app that has it
/// on a list, Return would go to the row.
#[test]
fn a_key_after_a_filled_field_goes_to_that_field() {
    let s = mail();
    let targets = |reply: &str| -> Vec<Value> {
        let keys = actions(&s, reply).into_iter().filter(|a| a["op"] == "key");
        keys.map(|a| a["target"]["ref"].clone()).collect()
    };
    let to = json!("s7:1");
    let one = "set 1 \"To:\" = \"Ann\"\nkey Return";
    assert_eq!(targets(one), std::slice::from_ref(&to));
    // The key may have moved the focus.
    let two = "set 1 \"To:\" = \"Ann\"\nkey Tab\nkey Return";
    assert_eq!(targets(two), [to, Value::Null]);
    for not_for_it in [
        "key Return",
        "set 1 \"To:\" = \"Ann\"\nkey ctrl+s",
        "set 1 \"To:\" = \"Ann\"\npress 2 \"Message body\"\nkey Return",
    ] {
        assert_eq!(targets(not_for_it), [Value::Null], "{not_for_it}");
    }

    // Also when the model looks at the screen in between.
    let set = did("set 1 \"To:\" = \"Ann\"", None, &[]);
    let key = |value: &str, did: &[Did]| {
        let mut now = Snapshot::clone(&s);
        now.elements[1].value = Some(value.into());
        let mut t = Translator::new(Some(Arc::new(now)), did);
        let plan = parse_plan(&(t.push("key Return\n") + &t.finish(true))).unwrap();
        serde_json::to_value(&plan[0]).unwrap()["target"]["ref"].clone()
    };
    assert_eq!(key("Ann", std::slice::from_ref(&set)), "s7:1");
    assert_eq!(key("Ann", &[]), Value::Null);
    assert_eq!(key("Ann Lee", &[set]), Value::Null, "it was changed since");
}

/// GNOME's Calendar has the date in a row that goes by the same name. The row
/// took the text, and the event was saved on the day that was there before.
#[test]
fn a_row_is_filled_in_by_the_one_field_in_it() {
    let form = |fields: usize| {
        let mut e = vec![
            element(0, "window", "New Event"),
            element(1, "row", "Start Date Start Date"),
            element(2, "static_text", "Start Date"),
        ];
        e.extend((0..fields).map(|i| element(3 + i, "text_field", "Start Date")));
        for (i, e) in e.iter_mut().enumerate().skip(1) {
            e.parent = Some(u32::from(i > 1));
        }
        e.push(element(3 + fields, "button", "Save"));
        screen("Calendar", e)
    };
    let line = "set 1 \"Start Date\" = \"12/27/26\"\nkey Return";
    let field = json!({"ref": "s7:3", "label": "Start Date"});
    let row = json!({"ref": "s7:1", "label": "Start Date Start Date"});
    for (fields, target, key) in [
        (1, &field, json!("s7:3")),
        // Which one is meant?
        (2, &row, Value::Null),
        (0, &row, Value::Null),
    ] {
        let got = actions(&form(fields), line);
        assert_eq!(&got[0]["target"], target, "{fields}");
        assert_eq!(got[1]["target"]["ref"], key, "{fields}");
    }
    // It is only so for a text: a press is for the row.
    let press = actions(&form(1), "press 1 \"Start Date\"");
    assert_eq!(press[0]["target"], row);
}

/// An entry of a list in a page is as wide as the page, with a link in it. A
/// press in the middle of it hits nothing, or what happens to be there.
#[test]
fn a_press_on_an_entry_of_a_page_is_for_its_link() {
    // What is in the entry, and which of that is pressed.
    let entry = |place: &str, name: &str, inside: &[(&str, &str)]| {
        let mut e = vec![element(0, place, "Books"), element(1, "row", name)];
        let inside = inside.iter().enumerate();
        e.extend(inside.map(|(i, (r, l))| element(2 + i, r, l)));
        for (i, e) in e.iter_mut().enumerate().skip(1) {
            e.parent = Some(u32::from(i > 1));
        }
        screen("Browser", e)
    };
    let page = "web_area";
    for (place, name, inside, at) in [
        (page, "Travel", &[("link", "Travel")][..], 2),
        (
            page,
            "Travel 11",
            &[("link", "Travel"), ("static_text", "11")],
            2,
        ),
        (
            page,
            "Issues",
            &[("static_text", "Issues"), ("link", "Issues (93)")],
            3,
        ),
        (page, "More", &[("button", "More")], 2),
        // Which one is meant, or is it about the row after all?
        (page, "Travel", &[("link", "Travel"), ("button", "Fold")], 1),
        (page, "Travel", &[("link", "Delete")], 1),
        (page, "Travel", &[("check_box", "Travel")], 1),
        (page, "Travel", &[("static_text", "Travel")], 1),
        // An app opens its row.
        ("window", "Travel", &[("link", "Travel")], 1),
    ] {
        let s = entry(place, name, inside);
        let press = actions(&s, &format!("press 1 \"{name}\""));
        let want = json!({"ref": format!("s7:{at}"), "label": s.elements[at].label});
        assert_eq!(press[0]["target"], want, "{place}, {name}: {inside:?}");
        assert_eq!(press[0]["op"], "press", "{place}, {name}: {inside:?}");
    }
}

/// The model learned that one press opens Documents, as in a sidebar. Among the
/// files that selects it, and what was meant for it went into the home folder.
#[test]
fn a_press_opens_documents_among_the_files_too() {
    let files = |app: Option<&str>| {
        let mut s = Snapshot::clone(&screen(
            "Files",
            vec![
                element(0, "cell", "Documents"),
                element(1, "list_item", "Downloads"),
                element(2, "cell", "Trips"),
                element(3, "row", "Documents"),
            ],
        ));
        s.apps[0].1.bundle_id = app.map(str::to_string);
        Arc::new(s)
    };
    let nautilus = files(Some("org.gnome.Nautilus"));
    for (line, op, count) in [
        ("press 0 \"Documents\"", "click", json!(2)),
        ("press 1 \"Downloads\"", "click", json!(2)),
        // Another folder may be meant to be renamed, or moved.
        ("press 2 \"Trips\"", "press", Value::Null),
        ("press 3 \"Documents\"", "press", Value::Null),
    ] {
        let a = &actions(&nautilus, line)[0];
        assert_eq!((&a["op"], &a["count"]), (&json!(op), &count), "{line}");
    }
    let other = &actions(&files(Some("org.gnome.Notes")), "press 0 \"Documents\"")[0];
    assert_eq!(other["op"], "press");
}

/// The form for a new event in GNOME's Calendar 46, as Ubuntu 24.04 has it:
/// what its rows "Starts" and "Ends" show. `open`: one of them, with the hour,
/// the minute, and AM or PM if there is such a menu; `menu`: that is open.
fn event_46(
    whole_day: bool,
    rows: [&str; 2],
    open: Option<(&str, [&str; 3])>,
    menu: bool,
) -> Arc<Snapshot> {
    let mut e: Vec<(&str, String, Option<&str>, Option<u32>)> = Vec::new();
    let mut add = |role, label: &str, value, parent| {
        e.push((role, label.to_string(), value, parent));
        u32::try_from(e.len() - 1).unwrap()
    };
    add("window", "Calendar", None, None);
    add("static_text", "New Event", None, Some(0));
    let title = add("row", "Title Title", None, Some(0));
    add("text_field", "Title", None, Some(title));
    let day = add("row", "All Day", None, Some(0));
    let on = if whole_day { "1" } else { "0" };
    add("check_box", "All Day", Some(on), Some(day));
    for (name, shows) in ["Starts", "Ends"].into_iter().zip(rows) {
        let row = add("row", name, None, Some(0));
        let head = add("row", name, None, Some(row));
        add("static_text", name, None, Some(head));
        add("static_text", shows, None, Some(head));
        let Some((_, [hour, minute, half])) = open.filter(|(n, _)| *n == name) else {
            continue;
        };
        let boxes = add("row", ":", None, Some(row));
        add("text_field", "", Some("12/28/26"), Some(boxes));
        add("text_field", "", Some(hour), Some(boxes));
        add("static_text", ":", None, Some(boxes));
        add("text_field", "", Some(minute), Some(boxes));
        if !half.is_empty() {
            let choice = add("combo_box", half, None, Some(boxes));
            add("button", half, Some("0"), Some(choice));
            if menu {
                add("row", "AM", None, Some(choice));
                add("row", "PM", None, Some(choice));
            }
        }
    }
    add("button", "Save", None, Some(0));
    let e = e
        .into_iter()
        .enumerate()
        .map(|(i, (role, label, value, parent))| Element {
            value: value.map(str::to_string),
            parent,
            ..element(i, role, &label)
        });
    screen("Calendar", e.collect())
}

/// The one of GNOME's Calendar 50, as Ubuntu 26.04 has it.
fn event_50(slot: Option<[&str; 2]>) -> Arc<Snapshot> {
    let chosen = |on| Some(if on { "1" } else { "0" });
    let mut e = vec![
        ("window", "Calendar", None),
        ("static_text", "New Event", None),
        ("text_field", "Title", None),
        ("radio_button", "All Day", chosen(slot.is_none())),
        ("radio_button", "Time Slot", chosen(slot.is_some())),
        ("text_field", "Start Date", Some("12/28/26")),
        ("text_field", "End Date", Some("12/28/26")),
        ("button", "Save", None),
    ];
    if let Some([start, end]) = slot {
        e.insert(6, ("text_field", "Start Time", Some(start)));
        e.push(("text_field", "End Time", Some(end)));
    }
    let e = e
        .into_iter()
        .enumerate()
        .map(|(i, (role, label, value))| Element {
            value: value.map(str::to_string),
            ..element(i, role, label)
        });
    screen("Calendar", e.collect())
}

/// `press All Day; set 11 = 10`
fn told_steps(screen: &Snapshot, request: &str) -> Option<String> {
    let when = hours::when(request).unwrap();
    let steps = event::steps(&screen.elements, &when)?;
    let told = steps.iter().map(|a| {
        let (verb, target, value) = match a {
            Action::Press { target } => ("press", target, String::new()),
            Action::SetValue { target, value } => ("set", target, format!(" = {value}")),
            other => panic!("{other:?}"),
        };
        let i = target.element.unwrap().index;
        let name = target.label.clone().unwrap_or(i.to_string());
        format!("{verb} {name}{value}")
    });
    Some(told.collect::<Vec<_>>().join("; "))
}

/// The local model wrote the time into the title, and the event was one for
/// the whole day.
#[test]
fn the_time_of_an_event_is_set_in_the_form_with_rows() {
    let row = |i: usize, starts, hour, minute, half, menu| {
        let name = ["Starts", "Ends"][i];
        event_46(false, starts, Some((name, [hour, minute, half])), menu)
    };
    let closed = |rows| event_46(false, rows, None, false);
    let (midnight, one) = (["Tomorrow, 12:00 am"; 2], ["Tomorrow, 01:00 am"; 2]);
    let at_one = ["Tomorrow, 01:00 pm", "Tomorrow, 02:00 pm"];
    let day = ["Tomorrow", "Tomorrow"];
    let request = "put Lunch with Sam in my calendar on Friday at 1 pm";
    for (form, steps) in [
        (
            event_46(true, day, None, false),
            "press All Day; press Starts",
        ),
        (closed(midnight), "press Starts"),
        (
            row(0, midnight, "12", "00", "AM", false),
            "set 12 = 1; press AM",
        ),
        (row(0, one, "01", "00", "AM", true), "press PM"),
        // Closed again, as the model knows it.
        (
            row(0, at_one, "01", "00", "PM", false),
            "press Starts; press Title",
        ),
        (closed(at_one), ""),
        // On a clock of 24 hours.
        (
            row(0, ["Tomorrow, 00:30"; 2], "00", "30", "", false),
            "set 12 = 13; set 14 = 0",
        ),
        (closed(["Tomorrow, 13:00", "Tomorrow, 14:00"]), ""),
    ] {
        assert_eq!(told_steps(&form, request).as_deref(), Some(steps));
    }
    // With an end, that is next. It is never before the start on its way.
    let request = "a workshop on January 12 from 9 to 5";
    let at_nine = |ends| ["Tomorrow, 09:00 am", ends];
    let (ten, late) = (at_nine("Tomorrow, 10:00 am"), at_nine("Tomorrow, 10:00 pm"));
    for (form, steps) in [
        (closed(ten), "press Ends"),
        (row(1, ten, "10", "00", "AM", false), "press AM"),
        (row(1, ten, "10", "00", "AM", true), "press PM"),
        (row(1, late, "10", "00", "PM", false), "set 16 = 5"),
        (closed(at_nine("Tomorrow, 05:00 pm")), ""),
    ] {
        assert_eq!(told_steps(&form, request).as_deref(), Some(steps));
    }
}

#[test]
fn the_time_of_an_event_is_set_in_the_form_with_fields() {
    let at_ten = "add an event called Dentist tomorrow at 10 am";
    for (form, steps) in [
        (event_50(None), "press Time Slot"),
        (
            event_50(Some(["12:00 AM", "01:00 AM"])),
            "set Start Time = 10:00 AM; press Start Time; press Title",
        ),
        (
            event_50(Some(["00:00", "01:00"])),
            "set Start Time = 10:00; press Start Time; press Title",
        ),
        (event_50(Some(["10:00 AM", "11:00 AM"])), ""),
        (event_50(Some(["10:00", "11:00"])), ""),
    ] {
        assert_eq!(told_steps(&form, at_ten).as_deref(), Some(steps));
    }
    let until = "a meeting tomorrow from 10 am to 2:30 pm";
    assert_eq!(
        told_steps(&event_50(Some(["10:00", "11:00"])), until).as_deref(),
        Some("set End Time = 14:30; press End Time; press Title")
    );
    // It is written there, but not read before the cursor leaves.
    let form = event_50(Some(["10:00", "01:00"]));
    let typing = form.elements.iter().map(|e| Element {
        focused: e.label == "Start Time",
        ..e.clone()
    });
    let form = screen("Calendar", typing.collect());
    assert_eq!(told_steps(&form, at_ten).as_deref(), Some("press Title"));
    // It is not a form for a new event.
    assert_eq!(told_steps(&mail(), until), None);
}

/// The model read of no time, and chose "All Day" after the time was set. The
/// event was saved without one, and Deskmage said that it had one.
#[test]
fn the_model_does_not_take_back_the_time_that_was_set() {
    let plan = |form: &Arc<Snapshot>, request: &str, reply: &str| {
        let when = hours::when(request);
        let mut t = Translator::new(Some(form.clone()), &[]).at(when, request);
        let plan = t.push(reply) + &t.finish(true);
        let steps = parse_plan(&plan).unwrap().into_iter().map(|a| match a {
            Action::Press { target } => format!("press {}", target.label.unwrap()),
            Action::SetValue { target, .. } => format!("set {}", target.label.unwrap()),
            Action::Observe {} => "look".into(),
            a => panic!("{a:?}"),
        });
        steps.collect::<Vec<_>>().join("; ")
    };
    let form = event_50(Some(["12:00", "13:00"]));
    let reply = "set 2 \"Title\" = \"Lunch\"\npress 3 \"All Day\"\n\
                 set 6 \"Start Time\" = \"00:00\"\nset 9 \"End Time\" = \"14:00\"\n\
                 press 8 \"Save\"\n";
    let whole = "set Title; press All Day; set Start Time; set End Time; press Save";
    for (request, want) in [
        ("Lunch at noon", "set Title; set End Time; press Save"),
        ("Lunch from 12 to 1 pm", "set Title; press Save"),
        ("Lunch on Thursday", whole),
    ] {
        assert_eq!(plan(&form, request, reply), want, "{request}");
    }
    assert_eq!(
        plan(&form, "Lunch at noon", "press 3 \"All Day\"\n"),
        "look"
    );
    let form = event_46(
        false,
        ["Tomorrow, 12:00 pm", "Tomorrow, 01:00 pm"],
        None,
        false,
    );
    for i in form.elements.iter().filter(|e| e.label == "All Day") {
        let reply = format!("press {} \"All Day\"\npress 13 \"Save\"\n", i.token.index);
        assert_eq!(plan(&form, "Lunch at noon", &reply), "press Save");
    }
}

/// "Holiday from January 15 to January 18" was one on January 15, and Deskmage said
/// that it was done. The steps in the form with rows are as they went in GNOME's
/// Calendar 46.
#[tokio::test]
async fn an_event_ends_on_the_last_day_that_was_named() {
    let day = |n: usize| {
        let first = Day::read("Friday, January 1, 2027").unwrap();
        first.after(n - 1)
    };
    let told = |form: &Snapshot, [first, last, today]: [Day; 3]| {
        let steps = event::on_days(&form.elements, [first, last], today, None)?.steps;
        let told = steps.iter().map(|a| {
            let (verb, target, value) = match a {
                Action::Press { target } => ("press", target, String::new()),
                Action::SetValue { target, value } => ("set", target, format!(" = {value}")),
                other => panic!("{other:?}"),
            };
            let i = target.element.unwrap().index;
            let name = target.label.clone().unwrap_or(i.to_string());
            format!("{verb} {name}{value}")
        });
        Some(told.collect::<Vec<_>>().join("; "))
    };
    // A row that is open has the day that it shows in a field, too.
    let rows = |shows: [&str; 2], open: Option<(usize, &str)>| {
        let midnight = ["12", "00", "AM"];
        let name = open.map(|(i, _)| (["Starts", "Ends"][i], midnight));
        let mut form = (*event_46(true, shows, name, false)).clone();
        for e in &mut form.elements {
            if e.value.as_deref() == Some("12/28/26") {
                e.value = open.map(|(_, date)| date.to_string());
            }
        }
        form
    };
    let days = [day(15), day(18), day(1)];
    let (both, done) = (["01/15/27"; 2], ["01/15/27", "01/18/27"]);
    for (form, steps) in [
        (rows(both, None), "press Ends"),
        (
            rows(both, Some((1, "01/15/27"))),
            "set 15 = 01/18/27; press 15; press Title",
        ),
        // Closed again, as the model knows it.
        (rows(done, Some((1, "01/18/27"))), "press Ends; press Title"),
        (rows(done, None), ""),
        // Without the first day, which the model had not chosen.
        (rows(["Today"; 2], None), "press Starts"),
        // January 1 does not tell how it writes a day.
        (rows(["Today"; 2], Some((0, "01/01/27"))), ""),
        // As other countries write it.
        (
            rows(["15.01.2027"; 2], Some((1, "15.01.2027"))),
            "set 15 = 18.01.2027; press 15; press Title",
        ),
    ] {
        assert_eq!(told(&form, days).as_deref(), Some(steps));
    }
    let soon = [day(2), day(4), day(1)];
    for (form, steps) in [
        (rows(["Tomorrow"; 2], None), "press Ends"),
        (
            rows(["Tomorrow"; 2], Some((1, "01/02/27"))),
            "set 15 = 01/04/27; press 15; press Title",
        ),
        (rows(["Tomorrow", "This Monday"], None), ""),
    ] {
        assert_eq!(told(&form, soon).as_deref(), Some(steps));
    }

    // The form with fields, which begins on today.
    let fields = |start: &str, end: &str| {
        let mut form = (*event_50(None)).clone();
        for e in &mut form.elements {
            match e.label.as_str() {
                "Start Date" => e.value = Some(start.into()),
                "End Date" => e.value = Some(end.into()),
                _ => {}
            }
        }
        form
    };
    let days = [day(15), day(18), day(2)];
    for (form, steps) in [
        (
            fields("1/2/27", "1/2/27"),
            "set Start Date = 1/15/27; press Start Date; set End Date = 1/18/27; press End Date; \
             press Title",
        ),
        (
            fields("1/15/27", "1/15/27"),
            "set End Date = 1/18/27; press End Date; press Title",
        ),
        (fields("1/15/27", "1/18/27"), ""),
    ] {
        assert_eq!(told(&form, days).as_deref(), Some(steps));
    }
    // On January 2, this is that day, or February 1 as others write it.
    let swapped = [day(32), day(36), day(2)];
    let form = fields("1/2/27", "1/2/27");
    assert_eq!(told(&form, swapped).as_deref(), Some(""));
    let set = |form: &Snapshot, known| {
        let days = event::on_days(&form.elements, [day(32), day(36)], day(2), known).unwrap();
        (days.steps.len(), days.are_set, days.notation)
    };
    assert_eq!(set(&form, None), (0, false, None));
    // Unless it has told before how it writes them.
    let known = crate::task::days::Notation::of("1/15/27", day(15));
    assert_eq!(set(&form, known), (5, false, known));
    assert_eq!(set(&fields("2/1/27", "2/5/27"), known), (0, true, known));
    // No form for a new event.
    assert_eq!(told(&mail(), days), None);

    // The model is asked once that is done, and reads nothing of it.
    let inner = Arc::new(ScriptedPlanner::new("small", |req: &PlanRequest| {
        let asked = format!("{:?}", req.turns);
        assert!(!asked.contains("Ends"), "{asked}");
        Ok("done Holiday is in the calendar on January 15.\n".into())
    }));
    let planner = CompactPlanner::new(inner.clone());
    let mut did = vec![Did::Step {
        action: Box::new(Action::Observe {}),
        failed: None,
        idle: false,
    }];
    let gone = screen("Calendar", vec![element(0, "window", "Calendar")]);
    for (form, steps) in [
        (rows(both, None), 1),
        (rows(both, Some((1, "01/15/27"))), 3),
        (rows(done, Some((1, "01/18/27"))), 2),
        ((*gone).clone(), 0),
    ] {
        let req = PlanRequest {
            system: String::new(),
            turns: Vec::new(),
            max_tokens: 4096,
            task: Some(TaskView {
                request: "add Holiday to my calendar from January 15 to January 18".into(),
                screen: Some(Arc::new(form)),
                today: Some("Friday, January 1, 2027".into()),
                did: did.clone(),
                ..TaskView::default()
            }),
            grammar: None,
        };
        let reply = planner.plan(&req).await.unwrap().finish().await.unwrap();
        let text = reply.reply.text;
        if steps == 0 {
            let said = "Done: Holiday is in the calendar on January 15. It is until January 18.";
            assert_eq!(text.trim(), said);
            continue;
        }
        let plan = parse_plan(&text).unwrap();
        assert_eq!(plan.len(), steps, "{text}");
        did.extend(plan.into_iter().map(|a| Did::Step {
            action: Box::new(a),
            failed: None,
            idle: false,
        }));
    }
    assert_eq!(inner.requests().len(), 1);
}

/// "Rent on the 3rd" was saved on today, the 2nd, and a small model that read
/// "Today" in the form for tomorrow's dentist gave it up.
#[test]
fn an_event_is_on_the_one_day_that_was_named() {
    let today = Day::read("Saturday, January 2, 2027").unwrap();
    let form = |whole_day, shows: [&str; 2], open: Option<(usize, [&str; 4])>| {
        let of = open.map(|(i, [_, h, m, half])| (["Starts", "Ends"][i], [h, m, half]));
        let mut form = (*event_46(whole_day, shows, of, false)).clone();
        for e in &mut form.elements {
            if e.value.as_deref() == Some("12/28/26") {
                e.value = open.map(|(_, [date, ..])| date.to_string());
            }
        }
        form
    };
    let steps = |form: &Snapshot, days: usize, request: Option<&str>| {
        let when = request.map(|r| hours::when(r).unwrap());
        let day = today.after(days);
        let steps = event::on_one(&form.elements, day, when.as_ref(), today, None)?.steps;
        let told = steps.iter().map(|a| {
            let (verb, target, value) = match a {
                Action::Press { target } => ("press", target, String::new()),
                Action::SetValue { target, value } => ("set", target, format!(" = {value}")),
                other => panic!("{other:?}"),
            };
            let i = target.element.unwrap().index;
            let name = target.label.clone().unwrap_or(i.to_string());
            format!("{verb} {name}{value}")
        });
        Some(told.collect::<Vec<_>>().join("; "))
    };
    let all_day = ["12", "00", "AM"];
    let midnight = |date| [date, all_day[0], all_day[1], all_day[2]];
    for (shows, open, want) in [
        (["Today"; 2], None, Some("press Starts")),
        (
            ["Today"; 2],
            Some((0, midnight("01/02/27"))),
            Some("set 11 = 01/03/27; press 11; press Title"),
        ),
        (
            ["Tomorrow"; 2],
            Some((0, midnight("01/03/27"))),
            Some("press Starts; press Title"),
        ),
        (["Tomorrow"; 2], None, Some("")),
        // The end did not come along.
        (["Tomorrow", "Today"], None, Some("press Ends")),
        // The model chose that.
        (["This Friday"; 2], None, None),
    ] {
        let form = form(true, shows, open);
        assert_eq!(steps(&form, 1, None).as_deref(), want, "{shows:?}");
    }
    // On the 2nd of January, 02/01/27 is the first of February, or today.
    assert_eq!(steps(&form(true, ["Today"; 2], None), 30, None), None);

    let ten = "add Dentist tomorrow at 10 am to my calendar";
    let night = "add Shift tomorrow at 11 pm to my calendar";
    for (request, whole_day, shows, open, want) in [
        (ten, true, ["Today"; 2], None, "press All Day; press Starts"),
        (
            ten,
            false,
            ["Today, 12:00 am"; 2],
            Some((0, midnight("01/02/27"))),
            "set 11 = 01/03/27; press 11; press Title",
        ),
        (
            ten,
            false,
            ["Tomorrow, 12:00 am"; 2],
            Some((0, midnight("01/03/27"))),
            "set 12 = 10",
        ),
        (
            ten,
            false,
            ["Tomorrow, 10:00 am", "Tomorrow, 11:00 am"],
            Some((0, ["01/03/27", "10", "00", "AM"])),
            "press Starts; press Title",
        ),
        (
            ten,
            false,
            ["Tomorrow, 10:00 am", "Tomorrow, 11:00 am"],
            None,
            "",
        ),
        (
            night,
            false,
            ["Tomorrow, 11:00 pm", "Tomorrow, 12:00 am"],
            None,
            "press Ends",
        ),
        (
            night,
            false,
            ["Tomorrow, 11:00 pm", "This Monday, 12:00 am"],
            None,
            "",
        ),
    ] {
        let form = form(whole_day, shows, open);
        let told = steps(&form, 1, Some(request));
        assert_eq!(told.as_deref(), Some(want), "{request}: {shows:?}");
    }
    // The form with fields is the model's.
    assert_eq!(steps(&event_50(None), 1, None), None);
    assert_eq!(
        steps(&event_50(Some(["10:00", "11:00"])), 1, Some(ten)),
        None
    );
}

/// "Rent is in the calendar on January 3", and the page had it on the 2nd.
#[tokio::test]
async fn an_event_on_another_day_of_the_page_is_not_done() {
    let january = |name: &str| {
        let mut e = weeks_of_january();
        for e in e.iter_mut().filter(|e| e.label == "Rent") {
            e.label = name.into();
        }
        screen("Calendar", e)
    };
    let did = [
        "press 1 \"Add Event\"",
        "set 1 \"Title\" = \"Rent\"",
        "press 4 \"Save\"",
    ];
    for (day, request, right) in [
        ("5th", "add Rent to my calendar on the 5th", true),
        ("6th", "add Rent to my calendar on the 6th", false),
    ] {
        let asked = Asked::new(request, "done It is there.");
        asked.says(&january("Something"), &[]).await;
        let said = asked.says(&january("Rent"), &did).await;
        let wrong = "Question: The calendar has \"Rent\" for Tuesday January 5, which is not what \
                     you asked for. Please correct it there.\n";
        assert_eq!(said == wrong, !right, "{day}: {said}");
        assert_eq!(said == "Done: It is there.\n", right, "{said}");
    }
}

/// "Wake me up at 6:45": the form in GNOME's Clocks has two boxes without a name.
#[test]
fn a_time_goes_into_the_boxes_for_the_hour_and_the_minute() {
    let form = |half: Option<&str>| {
        let mut e = vec![
            element(0, "dialog", "New Alarm"),
            element(1, "text_field", ""),
            element(2, "static_text", "∶"),
            element(3, "text_field", ""),
            element(4, "text_field", "Name"),
            element(5, "button", "Add"),
        ];
        e[1].value = Some("04".into());
        e[3].value = Some("10".into());
        if let Some(half) = half {
            e.insert(4, element(4, "button", half));
            for (i, e) in e.iter_mut().enumerate() {
                e.token = element(i, "button", "").token;
            }
        }
        e
    };
    let told = |elements: &[Element], at: usize, value: &str| {
        let a = Action::SetValue {
            target: super::named(&elements[at]),
            value: value.into(),
        };
        let steps = clock::in_boxes(elements, &a)?;
        let told = steps.iter().map(|a| match a {
            Action::SetValue { target, value } => {
                format!("{} = {value}", target.element.unwrap().index)
            }
            Action::Press { target } => format!("press {}", target.element.unwrap().index),
            other => panic!("{other:?}"),
        });
        Some(told.collect::<Vec<_>>().join("; "))
    };
    for (half, at, value, want) in [
        (None, 1, "645", Some("1 = 06; 3 = 45")),
        (None, 1, "6:45", Some("1 = 06; 3 = 45")),
        (None, 3, "18:45", Some("1 = 18; 3 = 45")),
        (None, 1, "6:45 pm", Some("1 = 18; 3 = 45")),
        (Some("AM"), 1, "6:45 pm", Some("1 = 06; 3 = 45; press 4")),
        (Some("PM"), 1, "18:45", Some("1 = 06; 3 = 45")),
        (Some("PM"), 1, "6:45", Some("1 = 06; 3 = 45")),
        // The hour alone, and the name.
        (None, 1, "6", None),
        (None, 1, "06", None),
        (None, 1, "999", None),
        (None, 4, "6:45", None),
    ] {
        assert_eq!(
            told(&form(half), at, value).as_deref(),
            want,
            "{half:?} {value}"
        );
    }
    // Two numbers that are no time.
    let mut other = form(None);
    other[2].label = "x".into();
    assert_eq!(told(&other, 1, "645"), None);
}

/// "Change Nina's phone number": the new one went into the empty field that an
/// address book has for one more, and she had two.
#[tokio::test]
async fn what_is_to_be_changed_is_not_added() {
    let contact = |phones: &[&str]| {
        let mut all = vec![element(0, "window", "Editing Nina Berg")];
        all.push(element(1, "text_field", "Full name"));
        for (i, phone) in phones.iter().enumerate() {
            let mut field = element(i + 2, "text_field", "Add phone number");
            field.value = Some((*phone).into());
            all.push(field);
        }
        for e in &mut all[1..] {
            e.parent = Some(0);
        }
        screen("Contacts", all)
    };
    const CHANGE: &str = "change Nina Berg's phone number to 555 0100";
    for (request, phones, field) in [
        (CHANGE, &["555 0111", ""][..], 2),
        (
            "Please update her number to 555 0100.",
            &["555 0111", ""],
            2,
        ),
        (
            "add 555 0100 to Nina Berg's phone numbers",
            &["555 0111", ""],
            3,
        ),
        ("change her second number to 555 0100", &["555 0111", ""], 3),
        // Which of them, nobody knows.
        (CHANGE, &["555 0111", "", "555 0122"], 3),
        (CHANGE, &["555 0100", ""], 3),
        (CHANGE, &["", ""], 3),
    ] {
        let asked = Asked::new(request, "set 3 \"Add phone number\" = \"555 0100\"");
        let said = asked.says(&contact(phones), &[]).await;
        let want = format!("\"ref\":\"s7:{field}\"");
        assert!(said.contains(&want), "{request} {phones:?}: {said}");
    }
}

/// "15 March 2027" became "15/03/2027" in a field that says "mm/dd/yyyy".
#[tokio::test]
async fn a_date_is_written_as_the_page_says() {
    let page = |before: &str, after: &str| {
        let all = [
            ("window", "Flights"),
            ("web_area", "Flights"),
            ("static_text", before),
            ("text_field", "Date"),
            ("group", after),
            ("button", "Choose Date"),
        ];
        let all = all.iter().enumerate();
        screen("Safari", all.map(|(i, (r, l))| element(i, r, l)).collect())
    };
    let asked = Asked::new(
        "Set the date to 15 March 2027",
        "set 3 \"Date\" = \"15/03/2027\"",
    );
    for (before, after, want) in [
        ("Date", "(date format:mm/dd/yyyy)", "03/15/2027"),
        ("Date (MM/DD/YYYY)", "Required", "03/15/2027"),
        ("Date", "DD.MM.YYYY", "15.03.2027"),
        ("Date", "Any day", "15/03/2027"),
    ] {
        let said = asked.says(&page(before, after), &[]).await;
        assert!(said.contains(&format!("\"{want}\"")), "{after}: {said}");
    }
}

/// A task that a playbook began has done something before it asks for the first
/// time. That is not what the task before it did about the same days.
#[tokio::test]
async fn the_steps_for_an_event_are_those_of_this_task() {
    let inner = Arc::new(ScriptedPlanner::new("small", |_: &PlanRequest| {
        Ok("done Holiday is in the calendar on January 15.\n".into())
    }));
    let planner = CompactPlanner::new(inner.clone());
    let did = |name: &str| Did::Step {
        action: Box::new(Action::Press {
            target: Target::label(name),
        }),
        failed: None,
        idle: false,
    };
    let form = event_46(true, ["01/15/27"; 2], None, false);
    let gone = screen("Calendar", vec![element(0, "window", "Calendar")]);
    let said = async |screen: &Arc<Snapshot>, did: Vec<Did>| {
        let req = PlanRequest {
            system: String::new(),
            turns: Vec::new(),
            max_tokens: 4096,
            task: Some(TaskView {
                request: "add Holiday to my calendar from January 15 to January 18".into(),
                screen: Some(screen.clone()),
                today: Some("Friday, January 1, 2027".into()),
                did,
                ..TaskView::default()
            }),
            grammar: None,
        };
        let reply = planner.plan(&req).await.unwrap().finish().await.unwrap();
        reply.reply.text
    };
    let before: Vec<Did> = ["a", "b", "c", "d", "e"].map(did).into();
    assert!(said(&form, before.clone()).await.contains("Ends"));
    let after = [before, vec![did("Ends"), did("Title")]].concat();
    // Nobody saw that the end is right.
    let end = said(&gone, after).await;
    assert_eq!(
        end.trim(),
        "Done: Holiday is in the calendar on January 15."
    );
    // The next task, with fewer steps and with others.
    for did in [
        vec![did("x")],
        ["v", "w", "x", "y", "z", "v", "w"].map(did).into(),
    ] {
        let steps = did.len();
        said(&gone, did).await;
        let asked = inner.requests().last().unwrap().clone();
        let asked = format!("{:?}", asked.turns);
        assert_eq!(asked.matches("- press ").count(), steps, "{asked}");
    }
}

/// "Add a trip to my calendar on February 12": with the day chosen, the model pressed
/// Save at once. The calendar took an event without a name.
#[tokio::test]
async fn an_event_gets_a_name_before_it_is_saved() {
    let inner = Arc::new(ScriptedPlanner::new("small", |req: &PlanRequest| {
        Ok(match &req.grammar {
            None => "press 7 \"Save\"\n".into(),
            Some(_) => {
                let Turn::User(parts) = &req.turns[0] else {
                    panic!("no question");
                };
                let told = crate::planner::joined_text(parts);
                let hint = "\nHint: It is Friday. Fill in “Title”.\nScreen: ";
                assert!(told.contains(hint), "{told}");
                "set 2 \"Title\" = \"Trip\"\npress 7 \"Save\"\n".into()
            }
        })
    }));
    let planner = CompactPlanner::new(inner.clone());
    let plans = async |form: Arc<Snapshot>| {
        let req = PlanRequest {
            system: String::new(),
            turns: Vec::new(),
            max_tokens: 4096,
            task: Some(TaskView {
                request: "add a trip to my calendar on February 12".into(),
                hint: Some("It is Friday.".into()),
                screen: Some(form),
                ..TaskView::default()
            }),
            grammar: None,
        };
        let reply = planner.plan(&req).await.unwrap().finish().await.unwrap();
        let plan = parse_plan(&reply.reply.text).unwrap();
        let ops: Vec<_> = plan.iter().map(Action::op_name).collect();
        ops.join(" ")
    };
    let titled = |title: Option<&str>| {
        let mut form = (*event_50(None)).clone();
        form.elements[2].value = title.map(str::to_string);
        Arc::new(form)
    };
    for empty in [None, Some(""), Some(" ")] {
        assert_eq!(plans(titled(empty)).await, "set_value press", "{empty:?}");
    }
    assert_eq!(plans(titled(Some("Trip"))).await, "press");
    // A form of another app is its own matter.
    let other = ["static_text", "text_field", "button"];
    let other = other.iter().zip(["Comment", "Title", "Save"]).enumerate();
    let other = other.map(|(i, (role, label))| element(i + 5, role, label));
    assert_eq!(event::nameless(&other.collect::<Vec<_>>(), ""), None);
    // One that gives it up at once begins over and over.
    let mut form = (*event_50(None)).clone();
    form.elements.push(element(8, "button", "Cancel"));
    let lines = |request: &str| event::nameless(&form.elements, request).unwrap();
    let both = ["press 7 \"Save\"", "press 8 \"Cancel\""];
    assert_eq!(lines("add a trip to my calendar"), both);
    assert_eq!(lines("open a new event, then cancel it"), both[..1]);
    assert_eq!(inner.requests().len(), 7);
}

/// GNOME's Calendar goes from December 28 to January 5 by way of December of
/// the next year, and leaves the end of the event there. It ends one for a
/// whole day on the day before, and starts it there as well.
#[test]
fn an_event_ends_on_the_day_it_starts() {
    let (start, end) = ("Start Date 1/5/27", "End Date 1/5/27");
    let until = "End Time 03:30 PM";
    for (form, want) in [
        (event_50(None), &[start, end, start][..]),
        (event_50(Some(["02:00 PM", "03:00 PM"])), &[start, end]),
        // That is not its end, but the calendar has not moved it yet.
        (event_50(Some(["02:00 PM", "01:00 AM"])), &[start, end]),
        // It would become an hour long.
        (
            event_50(Some(["02:00 PM", "03:30 PM"])),
            &[start, end, until],
        ),
    ] {
        let start = form.elements.iter().find(|e| e.label == "Start Date");
        let i = start.unwrap().token.index;
        let reply = format!("set {i} \"Start Date\" = \"1/5/27\"\n");
        let filled: Vec<_> = actions(&form, &reply)
            .iter()
            .map(|a| format!("{} {}", a["target"]["label"], a["value"]).replace('"', ""))
            .collect();
        assert_eq!(filled, want);
    }
    // The model reads of what it wrote.
    for (form, save) in [(event_50(None), 7), (event_50(Some(["14:00", "15:30"])), 8)] {
        let reply = format!(
            "set 2 \"Title\" = \"Talk\"\nset 5 \"Start Date\" = \"1/5/27\"\n\
             press {save} \"Save\"\n"
        );
        let done = parse_plan(&translated(&form, &reply)).unwrap();
        let done = done.into_iter().map(|a| Did::Step {
            action: Box::new(a),
            failed: None,
            idle: false,
        });
        let mut done: Vec<_> = done.collect();
        assert_eq!(done.len(), 5);
        event::hide_ends(&mut done);
        let told: Vec<_> = done.iter().filter_map(did_line).collect();
        let want = [
            r#"set "Title" = "Talk""#,
            r#"set "Start Date" = "1/5/27""#,
            r#"press "Save""#,
        ];
        assert_eq!(told, want);
    }
    // One of several days is as the model wants it.
    let form = event_50(None);
    let several = form.elements.iter().map(|e| match e.label.as_str() {
        "End Date" => Element {
            value: Some("12/30/26".into()),
            ..e.clone()
        },
        _ => e.clone(),
    });
    let form = screen("Calendar", several.collect());
    let reply = "set 5 \"Start Date\" = \"12/29/26\"\n";
    assert_eq!(actions(&form, reply).len(), 1);
    // Someone else's form: a booking, or when a job began.
    let form = ["Start Date", "End Date"].iter().enumerate();
    let form = form.map(|(i, name)| element(i, "text_field", name));
    let form = screen("Your stay", form.collect());
    let reply = "set 0 \"Start Date\" = \"1/5/27\"\n";
    assert_eq!(actions(&form, reply).len(), 1);
}

/// A page of GNOME's Calendar 50, from December 27 to January 30, with these
/// events and with what else is there.
fn month_50(events: &[&str], more: &[(&str, &str)]) -> Arc<Snapshot> {
    let mut e = vec![element(0, "window", "Calendar")];
    let mut put = |role: &str, label: &str, parent: usize| {
        let i = e.len();
        let parent = Some(u32::try_from(parent).unwrap());
        e.push(Element {
            parent,
            ..element(i, role, label)
        });
        i
    };
    let month = put("group", "Month", 0);
    let table = put("table", "", month);
    for n in (27..=31).chain(1..=30) {
        let name = match n {
            1 => "January".to_string(),
            n => n.to_string(),
        };
        let day = put("cell", &name, table);
        put("button", "", day);
    }
    for event in events {
        put("button", event, table);
    }
    put("static_text", "TUE", table);
    put("button", "Next Month", 0);
    put("button", "Add Event", 0);
    for (role, label) in more {
        put(role, label, 0);
    }
    screen("Calendar", e)
}

/// The number of an element, as a reply names it: `7 "30"`.
fn called(s: &Snapshot, label: &str, nth: usize) -> String {
    let mut same = s.elements.iter().filter(|e| e.label == label);
    format!("{} {label:?}", same.nth(nth).unwrap().token.index)
}

/// Since GNOME 48 a press on a day opens a small window for a new event. The
/// form that came up behind it missed the days that were filled in: each event
/// went on the day of today.
#[test]
fn a_day_is_left_out_before_the_form_for_an_event() {
    let page = month_50(&[], &[]);
    let does = |reply: &str| -> Vec<String> {
        let pressed = actions(&page, reply).into_iter().map(|a| match &a["op"] {
            op if op == "press" => a["target"]["label"].as_str().unwrap().to_string(),
            op => op.as_str().unwrap().to_string(),
        });
        pressed.collect()
    };
    let add = called(&page, "Add Event", 0);
    let tuesday = called(&page, "29", 0).replace("29", "TUE");
    // The button in the day shows a 0 as well.
    let zero = called(&page, "", 2).replace("\"\"", "\"0\"");
    for day in [
        called(&page, "30", 0),
        called(&page, "30", 1),
        called(&page, "January", 0),
        tuesday,
        zero,
    ] {
        let reply = format!("press {day}\npress {add}\n");
        assert_eq!(does(&reply), ["Add Event"], "{day}");
    }
    // With anything else, or nothing, after it the day is pressed.
    let (day, next) = (called(&page, "30", 0), called(&page, "Next Month", 0));
    assert_eq!(does(&format!("press {day}\n")), ["30"]);
    let both = does(&format!("press {day}\npress {next}\npress {add}\n"));
    assert_eq!(both, ["30", "Next Month", "Add Event"]);
    let done = translated(&page, &format!("press {day}\ndone That is Wednesday.\n"));
    let (first, last) = done.split_once('\n').unwrap();
    assert!(first.contains("\"30\""), "{first}");
    assert_eq!(last, "Done: That is Wednesday.\n");
    // Elsewhere it is chosen that way.
    let page = little_month(&["", "December", ""], &[29..=30, 1..=31, 1..=9]);
    let (day, add) = (called(&page, "14", 0), called(&page, "Add Event", 0));
    let reply = format!("press {day}\npress {add}\n");
    assert_eq!(actions(&page, &reply).len(), 2);
}

/// What was done, from the lines that the model wrote.
fn all_done(lines: &[&str]) -> Vec<Did> {
    lines.iter().map(|l| did(l, None, &[])).collect()
}

/// A planner of the short prompt that always gets `reply`, and what it says to
/// a request with a page and with what was done.
struct Asked {
    inner: Arc<ScriptedPlanner>,
    planner: CompactPlanner,
    request: &'static str,
}

impl Asked {
    fn new(request: &'static str, reply: &str) -> Self {
        let replies = (0..9).map(|_| reply.to_string());
        let inner = Arc::new(ScriptedPlanner::replies("small", replies));
        Asked {
            planner: CompactPlanner::new(inner.clone()),
            inner,
            request,
        }
    }

    async fn says(&self, screen: &Arc<Snapshot>, did: &[&str]) -> String {
        let req = PlanRequest {
            system: String::new(),
            turns: Vec::new(),
            max_tokens: 4096,
            task: Some(TaskView {
                request: self.request.into(),
                today: Some("Sunday, December 27, 2026".into()),
                screen: Some(screen.clone()),
                did: all_done(did),
                ..TaskView::default()
            }),
            grammar: None,
        };
        let reply = self.planner.plan(&req).await.unwrap();
        reply.finish().await.unwrap().reply.text
    }

    /// The last prompt that the model got.
    fn prompt(&self) -> String {
        let requests = self.inner.requests();
        requests
            .last()
            .map_or(String::new(), |r| format!("{:?}", r.turns))
    }
}

#[tokio::test]
async fn the_small_window_for_an_event_is_closed() {
    let small = [
        ("static_text", "New Event on December 30"),
        ("button", "Edit Details"),
        ("button", "Save Event"),
    ];
    let (page, open) = (month_50(&[], &[]), month_50(&[], &small));
    let asked = Asked::new("put the vet in my calendar for Wednesday", "ask What?");
    let day = r#"press 7 "30""#;
    let said = asked.says(&open, &[day]).await;
    assert!(
        said.contains(r#""op":"key""#) && said.contains("Escape"),
        "{said}"
    );
    assert_eq!(asked.inner.requests().len(), 0);
    // The model is told of nothing that it did not do.
    assert_eq!(
        asked.says(&page, &[day, "key Escape"]).await,
        "Question: What?\n"
    );
    let prompt = asked.prompt();
    assert!(
        prompt.contains(r#"press \"30\""#) && !prompt.contains("key Escape"),
        "{prompt}"
    );
    // One that someone else opened is not touched.
    for did in [&[][..], &[r#"set 1 "Title" = "The vet""#]] {
        assert_eq!(asked.says(&open, did).await, "Question: What?\n");
    }
}

/// At the end of a page it scrolled on, and was told that nothing changed, and
/// scrolled on. So it is asked once more, and has to begin with something else.
#[tokio::test]
async fn what_came_to_nothing_here_is_no_answer() {
    let page = screen(
        "Safari",
        vec![
            element(0, "window", "Settings"),
            element(1, "button", "Advanced"),
            element(2, "static_text", "Editor"),
        ],
    );
    let says = async |answer: &'static str, vain: &[&str]| {
        let inner = Arc::new(ScriptedPlanner::new("small", move |req: &PlanRequest| {
            Ok(match &req.grammar {
                None => answer.to_string(),
                Some(_) => "press 1 \"Advanced\"\n".into(),
            })
        }));
        let req = PlanRequest {
            system: String::new(),
            turns: Vec::new(),
            max_tokens: 4096,
            task: Some(TaskView {
                request: "what is the memory limit?".into(),
                screen: Some(page.clone()),
                vain: vain.iter().map(|v| (*v).into()).collect(),
                ..TaskView::default()
            }),
            grammar: None,
        };
        let planner = CompactPlanner::new(inner.clone());
        let reply = planner.plan(&req).await.unwrap().finish().await.unwrap();
        let asked = inner.requests();
        assert!(asked.iter().all(|r| r.turns == asked[0].turns), "{asked:?}");
        let rules = asked.last().unwrap().grammar.clone();
        (reply.reply.text, asked.len(), rules)
    };
    let (goes_on, asked, rules) = says("scroll down\n", &[]).await;
    assert!(goes_on.contains(r#""op":"scroll""#), "{goes_on}");
    assert_eq!((asked, rules), (1, None));
    for answer in ["scroll down", "\nscroll down \npress 1 \"Advanced\"\n"] {
        let (other, asked, rules) = says(answer, &["scroll down", "wait"]).await;
        assert!(
            other.contains("Advanced") && !other.contains("scroll"),
            "{other}"
        );
        assert_eq!(asked, 2);
        let steps = r#"root ::= ("press " | "double " | "menu " | "set " | "key " | "open " | "go " | "ask ") ([^\n] | "\n")*"#;
        assert_eq!(rules, Some(Grammar::Steps(format!("{steps}\n"))));
    }
    // Any other answer is taken as it is, with all of its lines.
    let both = "scroll up\npress 1 \"Advanced\"\n";
    let (taken, asked, _) = says(both, &["key Return", "scroll down"]).await;
    assert!(
        taken.contains(r#""op":"scroll""#) && taken.contains("Advanced"),
        "{taken}"
    );
    assert_eq!(asked, 1);
    // What a list does not have, whatever number it has now.
    let set = "set 48 \"Subject\" = \"Computer Vision\"";
    let (other, asked, rules) = says(set, &["set \"Subject\" = \"Computer Vision\""]).await;
    assert!(other.contains("Advanced"), "{other}");
    assert_eq!(asked, 2);
    let Some(Grammar::Steps(rules)) = rules else {
        panic!("{rules:?}")
    };
    assert!(
        rules.contains("scroll") && !rules.contains("set"),
        "{rules}"
    );
    let (.., rules) = says("key Return", &["key Return"]).await;
    let Some(Grammar::Steps(rules)) = rules else {
        panic!("{rules:?}")
    };
    assert!(!rules.contains("key"), "{rules}");
}

/// Told that the list has no "19:00", the model wrote it once more. The list had
/// "7:00 PM".
#[tokio::test]
async fn a_list_is_set_to_what_means_the_same_without_the_model() {
    let page = |lists: &[&str]| {
        let mut e = vec![element(0, "window", "Book a table")];
        e.push(element(1, "static_text", "Time"));
        let lists = lists.iter().enumerate();
        e.extend(lists.map(|(i, l)| element(2 + i, "pop_up_button", l)));
        screen("Safari", e)
    };
    let inner = Arc::new(ScriptedPlanner::replies(
        "small",
        (0..9).map(|_| "ask What?".to_string()),
    ));
    let planner = CompactPlanner::new(inner.clone());
    let asks = async |screen: Arc<Snapshot>, label: &str, value: &str, choices: &[&str]| {
        let failed = PlatformError::NoSuchChoice {
            value: value.into(),
            choices: choices.iter().map(|c| (*c).into()).collect(),
        };
        let set = Action::SetValue {
            target: Target {
                element: Some(ElementToken::new(6, 3)),
                label: (!label.is_empty()).then(|| label.into()),
                ..Target::default()
            },
            value: value.into(),
        };
        let req = PlanRequest {
            system: String::new(),
            turns: Vec::new(),
            max_tokens: 4096,
            task: Some(TaskView {
                request: "book a table at 19:00".into(),
                screen: Some(screen),
                did: vec![Did::Step {
                    action: Box::new(set),
                    failed: Some(StepError::Platform(failed)),
                    idle: false,
                }],
                ..TaskView::default()
            }),
            grammar: None,
        };
        let reply = planner.plan(&req).await.unwrap().finish().await.unwrap();
        let prompts = inner.requests();
        let told = prompts
            .last()
            .map_or(String::new(), |r| format!("{:?}", r.turns));
        (reply.reply.text, prompts.len(), told)
    };
    let times = &["Choose a time", "6:30 PM", "7:00 PM", "7:30 PM"];
    let set = |i: u32, label: Option<&str>, value: &str| {
        let mut target = json!({"ref": format!("s7:{i}")});
        if let Some(label) = label {
            target["label"] = label.into();
        }
        let step = json!({"op": "set_value", "target": target, "value": value});
        (step, 0)
    };
    let does = async |screen, label: &str, value: &str, choices: &[&str]| {
        let (text, asked, _) = asks(screen, label, value, choices).await;
        let plan = parse_plan(&text).unwrap();
        assert_eq!(plan.len(), 1, "{text}");
        (serde_json::to_value(&plan[0]).unwrap(), asked)
    };
    let moved = page(&["Time", "Guests"]);
    let here = page(&["Guests", "Time", "Time"]);
    let nameless = page(&["", ""]);
    let time = Some("Time");
    assert_eq!(
        does(moved.clone(), "Time", "19:00", times).await,
        set(2, time, "7:00 PM")
    );
    assert_eq!(
        does(here, "Time", "19:00", times).await,
        set(3, time, "7:00 PM")
    );
    assert_eq!(
        does(nameless, "", "19:00", times).await,
        set(3, None, "7:00 PM")
    );

    // Nothing there is at that time: the model is told what there is.
    let (said, asked, told) = asks(moved.clone(), "Time", "20:00", times).await;
    assert_eq!((&*said, asked), ("Question: What?\n", 1));
    let why = r#"the list has no such entry; it has "6:30 PM", "7:00 PM", "7:30 PM""#;
    let line = format!(r#"set "Time" = "20:00" -> failed: {why}"#);
    assert!(
        told.contains(&format!("{line:?}").trim_matches('"').to_string()),
        "{told}"
    );
    // And where the list is gone, or may be either of two.
    for lists in [&["Guests", "Date"][..], &["Time", "Guests", "Time"]] {
        let before = inner.requests().len();
        asks(page(lists), "Time", "19:00", times).await;
        assert_eq!(inner.requests().len(), before + 1, "{lists:?}");
    }
}

/// A small model wrote what was to go in the place of all the rest.
#[tokio::test]
async fn a_line_goes_out_of_a_list_without_the_model() {
    let list = |text: &str| {
        let mut e = vec![
            element(0, "window", "Packing list.txt"),
            element(1, "text_area", ""),
        ];
        e[1].value = Some(text.into());
        let s = Arc::try_unwrap(screen("Text Editor", e));
        let mut s = s.unwrap_or_else(|_| unreachable!());
        s.apps[0].1.window_title = Some("Packing list.txt (~/Documents) - Text Editor".into());
        Arc::new(s)
    };
    let request = "remove socks from Packing list.txt in Documents and save it";
    let (was, left) = (
        list("passport\ncharger\nsocks\n"),
        list("passport\ncharger\n"),
    );
    let set = r#"set 1 "" = "passport\ncharger\n""#;
    let asked = Asked::new(request, "ask What?");
    let step = asked.says(&was, &[r#"open "Files""#]).await;
    assert!(
        step.contains(r#""op":"set_value""#) && step.contains(r#""value":"passport\ncharger\n""#),
        "{step}"
    );
    let gone = "“socks” is no longer in Packing list.txt";
    let said = asked.says(&left, &[set]).await;
    assert_eq!(said, format!("Done: {gone}.\n"));
    let said = asked.says(&left, &[set, "key ctrl+s"]).await;
    assert_eq!(said, format!("Done: {gone}, and the file is saved.\n"));
    assert_eq!(asked.inner.requests().len(), 0);
    // It is not said again and again to somebody who does not believe it.
    let said = asked.says(&left, &[set, "key ctrl+s"]).await;
    assert_eq!(said, "Question: What?\n");
    // Where the text is as it was, the model has to see to it.
    let asked = Asked::new(request, "ask What?");
    asked.says(&was, &[]).await;
    assert_eq!(asked.says(&was, &[set]).await, "Question: What?\n");
    // A new task may want the same.
    assert_eq!(asked.says(&was, &[]).await, step);
}

/// A window of `app` with a text in it.
fn a_text(app: &str, title: &str, text: &str) -> Arc<Snapshot> {
    let mut e = vec![element(0, "window", title), element(1, "text_area", "")];
    e[1].value = Some(text.into());
    let mut s = Arc::unwrap_or_clone(screen(app, e));
    s.apps[0].1.window_title = Some(title.into());
    Arc::new(s)
}

/// On a Mac, a small model pressed Cmd+H, which hides the window. Then it said
/// that the word was another one, and the file saved.
#[tokio::test]
async fn a_word_is_changed_without_the_model() {
    let request = "in Trip report.txt in Documents, change Basel to Bern and save it";
    let text = |city: &str| format!("Trip report\n\nWe took the train to {city}.\n");
    let title = "Trip report.txt — Edited";
    let (was, new) = (
        a_text("TextEdit", title, &text("Basel")),
        a_text("TextEdit", title, &text("Bern")),
    );
    let asked = Asked::new(request, "ask What?");
    let step = asked.says(&was, &[r#"open "Finder""#]).await;
    let value = json!(text("Bern")).to_string();
    assert!(
        step.contains(r#""op":"set_value""#) && step.contains(&value),
        "{step}"
    );
    let set = format!("set 1 \"\" = {value}");
    let said = asked.says(&new, &[&set, "key cmd+s"]).await;
    let is = "“Basel” is “Bern” now in Trip report.txt, and the file is saved";
    assert_eq!(said, format!("Done: {is}.\n"));
    assert_eq!(asked.inner.requests().len(), 0);
}

/// Other letters may be open behind this one, and a window that asks something
/// may lie before it.
#[tokio::test]
async fn the_text_in_front_is_the_one_that_changes() {
    let with = |more: Vec<Element>| {
        let mut s = Arc::unwrap_or_clone(a_text("TextEdit", "Shopping.txt", "milk\nmint\n"));
        s.elements[1].parent = Some(0);
        s.elements.extend(more);
        Arc::new(s)
    };
    let letter = |i: u32| {
        let mut text = element(i as usize + 1, "text_area", "");
        text.value = Some("milk\n".into());
        text.parent = Some(i);
        vec![element(i as usize, "window", "Letter.txt"), text]
    };
    let request = "change milk to tea in Shopping.txt";
    let says = |screen: Arc<Snapshot>| async move {
        Asked::new(request, "ask What?").says(&screen, &[]).await
    };
    let step = says(with([letter(2), letter(4)].concat())).await;
    assert!(
        step.contains(r#""ref":"s7:1""#) && step.contains(r#""value":"tea\nmint\n""#),
        "{step}"
    );
    let mut sheet = element(2, "dialog", "Save changes?");
    sheet.parent = Some(0);
    let mut save = element(3, "button", "Save");
    save.parent = Some(2);
    assert_eq!(says(with(vec![sheet, save])).await, "Question: What?\n");
}

/// Of 45 things to buy, a small model took out the first, and not candles.
#[tokio::test]
async fn what_the_model_writes_is_what_was_asked_for() {
    let request = "remove candles from my shopping list";
    let list = "Shopping list\napples\ncandles\npencils\n";
    let notes = a_text("Notes", "Shopping list", list);
    let says = |reply: &'static str| {
        let notes = notes.clone();
        async move { Asked::new(request, reply).says(&notes, &[]).await }
    };
    let wrong = "set 1 \"\" = \"Shopping list\\ncandles\\npencils\"";
    let set = says(wrong).await;
    let value = r#""value":"Shopping list\napples\npencils\n""#;
    assert!(set.contains(value), "{set}");
    // Only there, and only if it writes.
    assert!(says("key cmd+f").await.contains("cmd+f"));
    let other = says("set 0 \"Shopping list\" = \"candles\"").await;
    assert!(other.contains(r#""value":"candles""#), "{other}");
    // There is always a last line, so the second time would take another.
    let last = Asked::new("remove the last line", wrong);
    let set = last.says(&notes, &[]).await;
    assert!(set.contains(r"\ncandles\npencils"), "{set}");
}

/// Where the model does it, its word is not taken for that.
#[tokio::test]
async fn it_is_not_done_while_the_text_is_as_it_was() {
    let done = "done The word \"Basel\" is now \"Bern\".";
    let says = |request: &'static str, screen: Arc<Snapshot>| async move {
        Asked::new(request, done)
            .says(&screen, &["key cmd+h"])
            .await
    };
    let letter = |city: &str| {
        let text = format!("Dear Ana,\nwe were in {city}, and in {city} again.\n");
        a_text("Pages", "Letter", &text)
    };
    let request = "change Basel to Bern in my letter";
    let still = "Question: “Basel” is still in the letter. Please change it there.\n";
    assert_eq!(says(request, letter("Basel")).await, still);
    let yes = "Done: The word \"Basel\" is now \"Bern\".\n";
    assert_eq!(says(request, letter("Bern")).await, yes);
    // Another text, and one that nobody can tell from the request.
    let other = a_text("Pages", "Recipe", "Basel cakes\n");
    assert_eq!(says(request, other).await, yes);
    let list = a_text("Notes", "Shopping", "Shopping\nmilk\ntea\n");
    assert_eq!(says("remove the last line", list.clone()).await, yes);
    let still = "Question: “milk” is still in the list. Please take it out there.\n";
    assert_eq!(says("remove milk from my list", list).await, still);
}

/// It was asked for 1 PM. The calendar had it at midnight, and Deskmage said:
/// "It starts at 1:00 PM."
#[tokio::test]
async fn an_event_that_went_wrong_is_not_done() {
    const TEAM: &str = "Team meeting\n12/28/26, 09:00 - 09:30";
    let lunch = "put Lunch in my calendar on Friday at 1 pm";
    let vet = "put Vet in my calendar for Wednesday";
    let days = "add Vet to my calendar from December 30 to January 2";
    let made = |title: &str, days: [&str; 2]| {
        [
            format!("set 1 \"Title\" = {title:?}"),
            format!("set 2 \"Start Date\" = {:?}", days[0]),
            format!("set 3 \"End Date\" = {:?}", days[1]),
            "press 4 \"Save\"".to_string(),
        ]
    };
    let (friday, wednesday) = (["1/1/27"; 2], ["12/30/26"; 2]);
    let several = ["12/30/26", "1/2/27"];
    for (request, title, filled, event, right) in [
        (lunch, "Lunch", friday, "01/01/27, 13:00 - 14:00", true),
        (
            lunch,
            "Lunch",
            friday,
            "01/01/27, 01:00 pm - 02:00 pm",
            true,
        ),
        (lunch, "Lunch", friday, "01/01/27, 00:00 - 01:00", false),
        (lunch, "Lunch", friday, "12/27/26, 13:00 - 14:00", false),
        (lunch, "Lunch", friday, "01/01/27", false),
        (vet, "Vet", wednesday, "12/30/26", true),
        (vet, "Vet", wednesday, "30.12.2026", false),
        (vet, "Vet", wednesday, "12/27/26", false),
        (vet, "Vet", wednesday, "12/30/26 - 12/30/27", false),
        (days, "Vet", several, "12/30/26 - 01/02/27", true),
        (days, "Vet", several, "12/30/26", false),
        // It says nothing of a day in words.
        (vet, "Vet", ["Wednesday"; 2], "12/27/26", true),
    ] {
        let asked = Asked::new(request, "done It is there.");
        asked.says(&month_50(&[TEAM], &[]), &[]).await;
        let did = made(title, filled);
        let did: Vec<&str> = did.iter().map(String::as_str).collect();
        let label = format!("{title}\n{event}");
        let said = asked.says(&month_50(&[TEAM, &label], &[]), &did).await;
        let wrong = format!(
            "Question: The calendar has {title:?} for {event}, which is not what you asked for. \
             Please correct it there.\n"
        );
        assert_eq!(said == wrong, !right, "{request}, {event}: {said}");
        assert_eq!(said.starts_with("Done: It is there."), right, "{said}");
    }

    // One of that name was there before, and the new one is on another page.
    let asked = Asked::new(vet, "done It is there.");
    let page = month_50(&["Vet\n12/28/26"], &[]);
    asked.says(&page, &[]).await;
    let did = made("Vet", ["3/30/27"; 2]);
    let did: Vec<&str> = did.iter().map(String::as_str).collect();
    assert_eq!(asked.says(&page, &did).await, "Done: It is there.\n");
}

/// GNOME's Calendar took "January 12" for a day in the year 12.
#[test]
fn a_day_in_words_is_put_in_the_digits_of_a_date_field() {
    let dates = days::dates("a workshop on January 12", "Monday, December 28, 2026");
    let mut t = Translator::new(Some(event_50(None)), &[]).on(dates);
    let plan = t.push(
        "set 2 \"Title\" = \"January 12\"\n\
         set 5 \"Start Date\" = \"January 12\"\n",
    );
    let filled = parse_plan(&plan).unwrap().into_iter().map(|a| match a {
        Action::SetValue { target, value } => format!("{} {value}", target.label.unwrap()),
        a => panic!("{a:?}"),
    });
    let filled: Vec<_> = filled.collect();
    let (start, end) = ("Start Date 1/12/27", "End Date 1/12/27");
    assert_eq!(filled, ["Title January 12", start, end, start]);
}

/// The model took the 14 it saw for the 14 it meant, and Anna's birthday in
/// March was put on a day in December.
#[test]
fn a_day_is_chosen_on_the_page_of_its_month() {
    const GNOME: [&str; 3] = ["", "December", ""];
    let december = || [29..=30, 1..=31, 1..=9];
    let does = |s: &Arc<Snapshot>, request: &str, day: usize| -> Vec<String> {
        let dates = days::dates(request, "Saturday, December 26, 2026");
        let mut t = Translator::new(Some(s.clone()), &[]).on(dates);
        let reply = format!(
            "press {day} \"{}\"\npress 999 \"Add Event\"",
            s.elements[day].label
        );
        let plan = t.push(&reply) + &t.finish(true);
        let steps = parse_plan(&plan).unwrap().into_iter().map(|a| match a {
            Action::Press { target } => target.element.unwrap().index.to_string(),
            a => panic!("{a:?}"),
        });
        steps.collect()
    };
    let at = |s: &Arc<Snapshot>, label: &str, nth: usize| {
        let same = s.elements.iter().enumerate();
        let mut same = same.filter(|(_, e)| e.role == Role::Button && e.label == label);
        same.nth(nth).unwrap().0
    };
    let page = little_month(&GNOME, &december());
    let add = at(&page, "Add Event", 0).to_string();

    // The buttons beside the name have none: 1 and 3. It is looked at again
    // before the day is chosen.
    let fourteen = at(&page, "14", 0);
    let march = "add Anna's birthday to my calendar on March 14";
    assert_eq!(does(&page, march, fourteen), ["3", "3", "3"]);
    let soon = "put the dentist in my calendar on January 14 at 10 am";
    assert_eq!(does(&page, soon, fourteen), ["3"]);
    // Then it is there.
    let turned = little_month(&["", "March", ""], &[28..=28, 1..=31, 1..=10]);
    let (day, add_there) = (at(&turned, "14", 0), at(&turned, "Add Event", 0));
    let both = [day.to_string(), add_there.to_string()];
    assert_eq!(does(&turned, march, day), both);
    // A page too far.
    assert_eq!(does(&turned, soon, day), ["1", "1"]);

    // The right one of two, whichever the model took.
    let (own, grey) = (at(&page, "2", 0), at(&page, "2", 1));
    let right = [grey.to_string(), add];
    for day in [own, grey] {
        assert_eq!(does(&page, "swimming on Saturday", day), right);
    }

    // Names say which button it is, wherever that is.
    let named = little_month(
        &["December 2026", "Previous Month", "Next Month"],
        &december(),
    );
    let fourteen = at(&named, "14", 0);
    assert_eq!(does(&named, soon, fourteen), ["3"]);
    // One that has the year is known for the wrong year's, too.
    let november = little_month(&["November 2026", "Previous", "Next"], &[1..=30, 1..=12]);
    let day = at(&november, "20", 0);
    assert_eq!(does(&november, "a concert on Nov 20", day), ["3"; PRESSES]);

    // As it is: nothing to turn the page with, two days with that number, or
    // one that the request does not name.
    let bare = little_month(&["December"], &december());
    let fixed = little_month(&["Today", "December", "Week"], &december());
    for (s, request) in [
        (&bare, soon),
        (&fixed, soon),
        (&page, "a trip from February 14 to March 14"),
        (&page, "add a trip on January 20"),
        (&page, "add a trip"),
    ] {
        let (day, add) = (at(s, "14", 0), at(s, "Add Event", 0));
        let same = [day.to_string(), add.to_string()];
        assert_eq!(does(s, request, day), same, "{request}");
    }
}

#[test]
fn many_presses_of_a_nameless_button_are_told_as_one() {
    let press = |label: &str| Did::Step {
        action: Box::new(Action::Press {
            target: Target {
                label: Some(label.into()),
                ..Target::default()
            },
        }),
        failed: None,
        idle: false,
    };
    let view = TaskView {
        request: "add it on March 14".into(),
        did: ["Next", "Next", "", "", "", "14", ""].map(press).to_vec(),
        ..TaskView::default()
    };
    let told =
        "Did:\n- press \"Next\"\n- press \"Next\"\n- press \"\"\n- press \"14\"\n- press \"\"\n";
    let text = user_text(&view, "Linux");
    assert!(text.contains(told), "{text}");
}

/// GNOME's Calendar turned one page for three presses: it takes none while
/// one is moving. The model is asked again when the right one is there.
#[tokio::test]
async fn a_page_is_turned_until_it_is_there() {
    let page = |month: &str, grey: u32, days: u32| {
        little_month(&["", month, ""], &[grey..=grey, 1..=days])
    };
    let first = page("December", 30, 31);
    let press = |i: usize, failed: Option<StepError>| Did::Step {
        action: Box::new(Action::Press {
            target: field(&first.elements[i]),
        }),
        failed,
        idle: false,
    };
    let march = "add Anna's birthday to my calendar on March 14";
    let day = first.elements.iter().position(|e| e.label == "14").unwrap();
    let inner = Arc::new(ScriptedPlanner::replies(
        "small",
        (0..9).map(|_| format!("press {day} \"14\"")),
    ));
    let planner = CompactPlanner::new(inner.clone());
    let asks = async |request: &str, screen: &Arc<Snapshot>, did: Vec<Did>| {
        let before = inner.requests().len();
        let req = PlanRequest {
            system: String::new(),
            turns: Vec::new(),
            max_tokens: 4096,
            task: Some(TaskView {
                request: request.into(),
                today: Some("Saturday, December 26, 2026".into()),
                screen: Some(screen.clone()),
                did,
                ..TaskView::default()
            }),
            grammar: None,
        };
        let out = planner.plan(&req).await.unwrap().finish().await.unwrap();
        assert_eq!(out.stop, StopReason::Done);
        let plan = parse_plan(&out.reply.text).unwrap();
        let Some(Action::Press { target }) = plan.first() else {
            panic!("{plan:?}")
        };
        let asked = inner.requests().len() > before;
        (target.element.unwrap().index, plan.len(), asked)
    };
    let turned = || vec![press(3, None)];
    assert_eq!(asks(march, &first, vec![]).await, (3, 3, true));
    let next = page("January 2027", 31, 31);
    assert_eq!(asks(march, &next, turned()).await, (3, 2, false));
    let near = page("February 2027", 31, 28);
    assert_eq!(asks(march, &near, turned()).await, (3, 1, false));
    let there = page("March 2027", 28, 31);
    let its_day = (u32::try_from(day).unwrap(), 1, true);
    assert_eq!(asks(march, &there, turned()).await, its_day);

    // The last press came too soon, and the page is nearer all the same.
    assert_eq!(asks(march, &first, vec![]).await, (3, 3, true));
    let too_soon = vec![press(3, Some(StepError::Disabled))];
    assert_eq!(asks(march, &next, too_soon).await, (3, 2, false));

    // It is asked as well where that gets no nearer, and for another request.
    let other = "add Leo's birthday to my calendar on March 14";
    for (request, screen, did) in [
        (march, &first, turned()),
        (march, &next, vec![]),
        (other, &next, turned()),
    ] {
        assert_eq!(asks(march, &first, vec![]).await, (3, 3, true));
        let (_, _, asked) = asks(request, screen, did).await;
        assert!(asked, "{request}");
    }
}

#[test]
fn a_model_that_repeats_itself_is_stopped() {
    let s = mail();
    let mut t = Translator::new(Some(s), &[]);
    let out = t.push(&"key Down\n".repeat(500));
    assert_eq!(out.lines().count(), MAX_STEPS);
    assert!(t.full());
}

#[test]
fn scrolling_moves_the_largest_area_by_most_of_a_page() {
    let at = |i, role: &str, w, h| Element {
        frame: Rect::new(0.0, 0.0, w, h),
        ..element(i, role, "")
    };
    let s = screen(
        "Notes",
        vec![
            at(0, "window", 1000.0, 900.0),
            at(1, "list", 200.0, 900.0),
            at(2, "scroll_area", 800.0, 500.0),
        ],
    );
    let down = json!({"op": "scroll", "target": {"ref": "s7:2"}, "dx": 0, "dy": 350});
    assert_eq!(actions(&s, "scroll down"), [down]);
    let up = json!({"op": "scroll", "target": {"ref": "s7:2"}, "dx": 0, "dy": -350});
    assert_eq!(actions(&s, "scroll up"), [up]);
    // Nothing that scrolls: the window.
    let s = screen("Notes", vec![at(0, "window", 1000.0, 100.0)]);
    assert_eq!(actions(&s, "scroll down")[0]["target"]["ref"], "s7:0");
}

/// Google Forms has its questions in a list. As the largest thing on the page
/// it was to scroll, and its middle was below the window.
#[test]
fn a_page_scrolls_and_not_the_long_list_on_it() {
    let at = |i, role: &str, parent: Option<u32>, frame: (f64, f64, f64, f64)| Element {
        frame: Rect::new(frame.0, frame.1, frame.2, frame.3),
        parent,
        ..element(i, role, "")
    };
    let window = || at(0, "window", None, (0.0, 0.0, 1400.0, 1000.0));
    let page = |high| at(1, "web_area", Some(0), (0.0, 100.0, 1400.0, high));
    let scrolls = |e: Vec<Element>| {
        let all = actions(&screen("Chrome", e), "scroll down");
        let what = all[0]["target"]["ref"].as_str().unwrap().to_string();
        (what, all[0]["dy"].as_i64().unwrap())
    };
    for role in ["list", "table"] {
        // As the page opens, and half way down it.
        for y in [150.0, -700.0] {
            let long = at(2, role, Some(1), (30.0, y, 1300.0, 2300.0));
            assert_eq!(
                scrolls(vec![window(), page(900.0), long]),
                ("s7:1".into(), 630)
            );
        }
    }
    // Safari has a page as long as all that is on it, in what scrolls.
    let area = at(1, "scroll_area", Some(0), (0.0, 100.0, 1400.0, 900.0));
    let long = at(2, "web_area", Some(1), (0.0, 100.0, 1400.0, 5000.0));
    assert_eq!(scrolls(vec![window(), area, long]), ("s7:1".into(), 630));
    // No further than what is in view of it, or some of it is never seen.
    let longer = page(1500.0);
    assert_eq!(scrolls(vec![window(), longer]), ("s7:1".into(), 630));
    // Nothing is known of where the window is.
    let nowhere = at(0, "window", None, (0.0, 0.0, 0.0, 0.0));
    assert_eq!(scrolls(vec![nowhere, page(900.0)]), ("s7:1".into(), 630));
}

#[test]
fn a_wait_ends_when_what_said_loading_is_gone() {
    let wait = |e: Vec<Element>| actions(&screen("Safari", e), "wait")[0]["any"].clone();
    assert_eq!(
        wait(vec![element(0, "static_text", "Loading your inbox…")]),
        json!([{"ax_changed": true}, {"element_gone": {"label": "Loading your inbox…", "role": "static_text", "exact": true}}])
    );
    assert_eq!(
        wait(vec![element(0, "progressindicator", "")]),
        json!([{"ax_changed": true}, {"element_gone": {"role": "progressindicator"}}])
    );
    assert_eq!(
        wait(vec![element(0, "button", "Loading dock")]),
        json!([{"ax_changed": true}])
    );
}

#[test]
fn addresses_and_searches_come_back_as_they_were_written() {
    for (said, url) in [
        ("github.com", "https://github.com"),
        ("bbc.com/news?x=1#top", "https://bbc.com/news?x=1#top"),
        ("https://example.com/A", "https://example.com/A"),
        ("localhost:3000", "http://localhost:3000"),
        (
            "cheap flights",
            "https://www.google.com/search?q=cheap+flights",
        ),
        (
            "c++ & rust?",
            "https://www.google.com/search?q=c%2B%2B+%26+rust%3F",
        ),
        ("weather", "https://www.google.com/search?q=weather"),
        (
            "café 你好",
            "https://www.google.com/search?q=caf%C3%A9+%E4%BD%A0%E5%A5%BD",
        ),
        // Never a scheme that runs something.
        (
            "javascript:alert(1)",
            "https://www.google.com/search?q=javascript%3Aalert%281%29",
        ),
        (
            "file:///etc/passwd",
            "https://www.google.com/search?q=file%3A%2F%2F%2Fetc%2Fpasswd",
        ),
    ] {
        assert_eq!(address(said), url);
        let back = said.strip_prefix("https://").unwrap_or(said);
        assert_eq!(spoken(url), back);
    }
    assert_eq!(spoken("https://github.com/"), "github.com");
}

#[test]
fn steps_of_other_planners_are_told_in_the_same_words() {
    let point = Target {
        point: Some(PointSpec::Norm { x: 1, y: 2 }),
        ..Target::default()
    };
    let said = |a: Action| step_line(&a);
    assert_eq!(
        said(Action::FocusOrClick {
            target: Target::label("Search the whole wide web")
        }),
        Some("press \"Search the whole wide\"".into())
    );
    assert_eq!(
        said(Action::Press { target: point }),
        Some("press \"\"".into())
    );
    assert_eq!(said(Action::Observe {}), None);
    assert_eq!(did_line(&Did::Said("Opening Mail".into())), None);
}

// ------------------------------------------------------------ the planner

#[tokio::test]
async fn it_asks_with_the_short_prompt_and_answers_with_actions() {
    let steps = "set 1 \"To:\" = \"Anna\"\npress 3 \"Send\"";
    let inner = Arc::new(ScriptedPlanner::replies("small", [steps]));
    let planner = CompactPlanner::new(inner.clone());
    let req = PlanRequest {
        system: "the long prompt".into(),
        turns: vec![Turn::user("the long conversation")],
        max_tokens: 4096,
        task: Some(TaskView {
            request: "tell Anna I'm late".into(),
            screen: Some(mail()),
            ..TaskView::default()
        }),
        grammar: None,
    };
    let out = planner.plan(&req).await.unwrap().finish().await.unwrap();
    assert_eq!(out.stop, StopReason::Done);
    let plan = parse_plan(&out.reply.text).unwrap();
    assert_eq!(plan.len(), 2, "{}", out.reply.text);
    let asked = inner.requests();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].system, SYSTEM);
    assert_eq!(asked[0].max_tokens, MAX_REPLY_TOKENS);
    let Turn::User(parts) = &asked[0].turns[0] else {
        panic!("{:?}", asked[0].turns)
    };
    let text = crate::planner::joined_text(parts);
    assert!(text.starts_with("Task: tell Anna I'm late\nOS: "), "{text}");
    assert!(!text.contains("the long"), "{text}");
    // Without the task as data there is nothing to ask with.
    let bare = PlanRequest { task: None, ..req };
    let e = planner.plan(&bare).await.err().unwrap();
    assert!(matches!(e, PlannerError::Config(_)), "{e}");
}

/// A calendar with a little month: its `head`, the weekdays and the numbers
/// of the weeks, and the `days`, each with its text in it.
fn little_month(head: &[&str], days: &[std::ops::RangeInclusive<u32>]) -> Arc<Snapshot> {
    let mut e = vec![element(0, "window", "Calendar")];
    for name in head {
        e.push(element(e.len(), "button", name));
    }
    for text in ["S", "M", "T", "W", "T", "F", "S", "49", "50", "1"] {
        e.push(element(e.len(), "static_text", text));
    }
    for d in days.iter().cloned().flatten() {
        let mut own = element(e.len(), "button", &d.to_string());
        own.parent = Some(0);
        let mut text = element(e.len() + 1, "static_text", &d.to_string());
        text.parent = Some(own.token.index);
        e.extend([own, text]);
    }
    e.push(element(e.len(), "button", "Add Event"));
    screen("Calendar", e)
}

/// Chrome's word that it is not the default browser is a dialog to AT-SPI. It is a
/// bar above the page, which can be used all the same. A dialog over the page takes
/// every click.
#[test]
fn a_bar_above_the_page_does_not_hide_that() {
    let at = |y: f64, h: f64| Rect::new(0.0, y, 1280.0, h);
    let parts = [
        ("window", "Shop - Google Chrome", None, at(0.0, 900.0)),
        ("button", "Reload", Some(0), at(50.0, 30.0)),
        ("dialog", "Infobar", Some(0), at(87.0, 40.0)),
        ("button", "Set as default", Some(2), at(92.0, 30.0)),
        ("web_area", "Shop", Some(0), at(127.0, 773.0)),
        ("button", "Add to cart", Some(4), at(300.0, 30.0)),
    ];
    let lines = |bar: Rect| {
        let parts = parts.iter().enumerate();
        let mut e: Vec<Element> = parts
            .map(|(i, (role, label, parent, frame))| Element {
                parent: *parent,
                frame: *frame,
                ..element(i, role, label)
            })
            .collect();
        e[2].frame = bar;
        let shop = Reading {
            title: "Shop - Google Chrome".into(),
            ..Reading::default()
        };
        screen_lines(&e, &shop).join("\n")
    };
    let above = lines(at(87.0, 40.0));
    for part in ["Reload", "Set as default", "Add to cart"] {
        assert!(above.contains(part), "{part}: {above}");
    }
    for over in [at(200.0, 300.0), Rect::default()] {
        let said = lines(over);
        assert!(said.contains("Set as default"), "{said}");
        assert!(!said.contains("Add to cart"), "{said}");
    }
}

/// From half a year ahead on, a page without its year was taken for the one before
/// today. The calendar was no longer turned, and a concert in November went to July.
#[test]
fn a_page_is_turned_over_all_the_months_on_the_way() {
    let today = Day::read("Saturday, January 2, 2027").unwrap();
    let on = |request: &str| days::dates(request, "Saturday, January 2, 2027").unwrap().1[0];
    let concert = on("a concert on Nov 20");
    // What the calendar has over its weeks, if it tells more than the month.
    let page = |month: usize, over: &[&str]| {
        let days = [1..=days::length(month, 2027), 1..=7];
        let mut s = (*little_month(&["", days::MONTHS[month], ""], &days)).clone();
        for text in over {
            s.elements
                .push(element(s.elements.len(), "static_text", text));
        }
        s
    };
    let left =
        |s: &Snapshot, to: Day| month::on_to(&s.elements, today, to).map(|t| (t.button, t.times));
    for m in 0..10 {
        let weeks = format!("{}–{}", days::MONTHS[(m + 11) % 12], days::MONTHS[m]);
        let year = if m == 0 { "2026–2027" } else { "2027" };
        for over in [vec![], vec![weeks.as_str(), year]] {
            assert_eq!(
                left(&page(m, &over), concert),
                Some((3, 10 - m)),
                "{m} {over:?}"
            );
        }
    }
    for over in [vec![], vec!["October–November", "2027"]] {
        assert_eq!(left(&page(10, &over), concert), None, "{over:?}");
    }
    // Before today, and after the day.
    assert_eq!(left(&page(11, &[]), concert), Some((3, 11)));
    assert_eq!(
        left(&page(5, &[]), on("the dentist on April 3")),
        Some((1, 2))
    );
    // Those of another year, as the calendar tells. A year by itself may be any.
    assert_eq!(
        left(&page(10, &["November", "2026"]), concert),
        Some((3, 12))
    );
    assert_eq!(left(&page(7, &["July–August", "2026"]), concert), None);
    assert_eq!(left(&page(10, &["Photos", "2026"]), concert), None);
}

/// The little month of GNOME's Calendar 46 has two buttons called "2" in
/// December, and only the order they are in tells which is January's.
#[test]
fn the_grey_days_of_a_little_month_say_their_month() {
    let shows = |head: &str, days: &[_]| little_month(&[head], days);
    let lines = |s: &Arc<Snapshot>| {
        let calendar = Reading {
            title: "Calendar".into(),
            ..Reading::default()
        };
        let lines = screen_lines(&s.elements, &calendar);
        lines.join("\n").replace(" button ", " ")
    };
    let december = shows("December", &[29..=30, 1..=31, 1..=9]);
    let text = lines(&december);
    assert!(text.contains("\n12 \"November 29\"\n14 \"November 30\"\n16 \"1\"\n18 \"2\"\n"));
    assert!(text.contains("\n76 \"31\"\n78 \"January 1\"\n80 \"January 2\"\n"));
    assert!(
        text.ends_with("\n94 \"January 9\"\n96 \"Add Event\""),
        "{text}"
    );

    // The step is for the button by the name that its app has for it.
    for (step, r) in [
        ("press 80 \"January 2\"", "s7:80"),
        ("press 80 \"2\"", "s7:80"),
        ("press 18 \"January 2\"", "s7:80"),
        ("press 18 \"2\"", "s7:18"),
        ("press 80 \"December 2\"", "s7:18"),
    ] {
        let target = &actions(&december, step)[0]["target"];
        assert_eq!(target, &json!({"ref": r, "label": "2"}), "{step}");
    }

    let named = |s: &Arc<Snapshot>| {
        let grey = month::days(&s.elements).into_values().filter(|d| d.grey());
        let mut all: Vec<String> = grey.map(|d| d.name()).collect();
        all.sort();
        all.join(", ")
    };
    let february = shows("February 2027", &[31..=31, 1..=28, 1..=13]);
    assert!(named(&february).contains("January 31, March 1, March 10"));
    let june = shows("2027 June", &[30..=31, 1..=30, 1..=3]);
    assert_eq!(named(&june), "July 1, July 2, July 3, May 30, May 31");
    for (head, days) in [
        // A month of its own has no grey days, and one has 31 of them.
        ("February 2027", vec![1..=14, 15..=28]),
        ("June", vec![30..=31, 1..=31, 1..=2]),
        // Pages, the keys of a calculator, days that are not said to be any.
        ("Page 1", vec![1..=31, 1..=9]),
        ("December", vec![7..=9, 4..=6, 1..=3]),
        ("Today", vec![29..=30, 1..=31, 1..=9]),
        ("December", vec![12..=20, 1..=31, 1..=9]),
    ] {
        assert_eq!(named(&shows(head, &days)), "", "{head} {days:?}");
    }
}

/// Boxes one in the other, and the texts in the last of them.
fn boxed(e: &mut Vec<Element>, parent: usize, boxes: &[Rect], texts: &[(&str, Rect)]) -> usize {
    let mut add = |role: &str, label: &str, frame: Rect, parent: usize| {
        let parent = u32::try_from(parent).ok();
        e.push(Element {
            frame,
            parent,
            ..element(e.len(), role, label)
        });
        e.len() - 1
    };
    let last = boxes
        .iter()
        .fold(parent, |parent, frame| add("group", "", *frame, parent));
    for (text, frame) in texts {
        add("static_text", text, *frame, last);
    }
    last
}

/// An event of GNOME's Calendar 46 on a page of weeks, which has a box of this
/// size. What goes on in another week ends 16 points earlier, and begins so.
fn on_days(e: &mut Vec<Element>, week: usize, at: Rect, name: &str, time: Option<&str>) {
    let inner = Rect::new(at.x + 9.0, at.y + 4.0, at.w - 13.0, 16.0);
    let mut texts = vec![(name, Rect::new(inner.x, inner.y, 60.0, 16.0))];
    texts.extend(time.map(|t| (t, Rect::new(inner.max_x() - 53.0, inner.y, 53.0, 16.0))));
    boxed(e, week, &[at, at, inner, inner], &texts);
}

/// The page with all weeks of January 2027 in GNOME's Calendar 46, as it tells of
/// itself. Each week has its days, and after them what is on these.
fn weeks_of_january() -> Vec<Element> {
    let (left, wide, high) = (366.0, 153.5, 150.0);
    let mut e = (*little_month(&["", "January", ""], &[27..=31, 1..=31, 1..=6]))
        .clone()
        .elements;
    let page = boxed(
        &mut e,
        0,
        &[Rect::new(left, 78.0, 1074.0, 822.0)],
        &[
            ("December–January", Rect::new(378.0, 90.0, 579.0, 49.0)),
            ("2026–2027", Rect::new(957.0, 90.0, 495.0, 49.0)),
        ],
    );
    for (n, day) in ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"]
        .into_iter()
        .enumerate()
    {
        let x = left + wide * n as f64;
        boxed(
            &mut e,
            page,
            &[],
            &[(day, Rect::new(x + 6.0, 127.0, 146.0, 16.0))],
        );
    }
    let mut days = (27..=31).chain(1..=30);
    for w in 0..5 {
        let y = 150.0 + high * f64::from(w);
        let line = Rect::new(left, y, 1074.0, high);
        let week = boxed(&mut e, page, &[line], &[]);
        for n in 0..7 {
            let day = days.next().unwrap().to_string();
            let x = left + wide * f64::from(n);
            let cell = Rect::new(x, y, wide, high);
            let mut texts = vec![(day.as_str(), Rect::new(x + 6.0, y + 6.0, 16.0, 16.0))];
            if day == "1" {
                texts.push(("Jan", Rect::new(x + 20.0, y + 6.0, 22.0, 16.0)));
            }
            let head = Rect::new(x + 6.0, y + 6.0, 141.0, 16.0);
            boxed(&mut e, week, &[cell, head], &texts);
        }
        // From the first to the last of these days, and where in the week.
        let mut on = |from: f64, to: f64, line: f64, name: &str, time: Option<&str>| {
            let x = left + wide * from + 1.0;
            let (slant, until) = match name {
                "Holiday" if from == 0.0 => (16.0, 0.0),
                "Holiday" => (0.0, 16.0),
                _ => (0.0, 0.0),
            };
            let w = wide * (to - from + 1.0) - 3.0 - slant - until;
            let at = Rect::new(x + slant, y + 28.0 + 26.0 * line, w, 24.0);
            on_days(&mut e, week, at, name, time);
        };
        match w {
            1 => {
                on(2.0, 2.0, 1.0, "Dinner with Kim", Some("07:00 pm"));
                on(0.0, 0.0, 0.0, "Standup", Some("09:30 am"));
                on(2.0, 2.0, 0.0, "Rent", None);
                on(5.0, 6.0, 0.0, "Night train", None);
            }
            2 => on(5.0, 6.0, 0.0, "Holiday", None),
            3 => on(0.0, 1.0, 0.0, "Holiday", None),
            _ => {}
        }
    }
    e
}

/// Asked for a dinner on Tuesday, a small model said that it is today: that page
/// lists the days of a week and then its events, and only where these stand tells
/// which day they are on.
#[test]
fn an_event_on_a_page_of_weeks_tells_its_day() {
    let told = |e: &[Element]| {
        let days = month::events(e);
        let mut on: Vec<usize> = days.keys().copied().collect();
        on.sort_unstable();
        let on = on.iter().map(|i| format!("{} {}", e[*i].label, days[i]));
        on.collect::<Vec<_>>().join("\n")
    };
    let january = weeks_of_january();
    let holiday = "Holiday Friday January 15 – Monday January 18";
    let all = format!(
        "Dinner with Kim Tuesday January 5\nStandup Sunday January 3\nRent Tuesday January \
         5\nNight train Friday January 8 – Saturday January 9\n{holiday}\n{holiday}"
    );
    assert_eq!(told(&january), all);
    let calendar = Reading {
        title: "Calendar".into(),
        ..Reading::default()
    };
    let lines = screen_lines(&january, &calendar).join("\n");
    let dinner = " static_text \"Dinner with Kim\" =\"Tuesday January 5\"\n";
    assert!(lines.contains(dinner), "{lines}");

    // Once the page was turned, a week is left behind its head, without its days.
    let mut turned = january.clone();
    let week = |name: &str| {
        let i = january.iter().position(|e| e.label == name).unwrap();
        let wide = |a: &usize| january[*a].frame.w == 1074.0 && january[*a].frame.h == 150.0;
        upward(&january, i).find(wide).unwrap()
    };
    for hidden in [week("Jan"), week("Standup")] {
        for (i, e) in turned.iter_mut().enumerate() {
            let number = e.label == "Jan" || e.label.parse::<u32>().is_ok();
            if number && upward(&january, i).any(|a| a == hidden) {
                e.label.clear();
            }
        }
    }
    assert_eq!(told(&turned), "");
    let lines = screen_lines(&turned, &calendar).join("\n");
    for gone in ["Dinner with Kim", "Standup", "Rent", "07:00 pm"] {
        assert!(!lines.contains(gone), "{gone}: {lines}");
    }
    for there in ["Holiday", "SUN", "December–January", " \"10\"", "Add Event"] {
        assert!(lines.contains(there), "{there}: {lines}");
    }

    // The small window that a press on an event opens lies over other days, and so
    // does the form for a new one.
    let mut pressed = january.clone();
    let dinner = pressed.iter().position(|e| e.label == "Dinner with Kim");
    let around = upward(&pressed, dinner.unwrap()).nth(4).unwrap();
    let small = Rect::new(547.0, 124.0, 402.0, 255.0);
    let text = Rect::new(583.0, 358.0, 330.0, 17.0);
    boxed(&mut pressed, around, &[small, small], &[("Location", text)]);
    let form = Element {
        parent: Some(0),
        frame: Rect::new(403.0, 80.0, 700.0, 772.0),
        ..element(pressed.len(), "dialog", "")
    };
    pressed.push(form);
    let form = pressed.len() - 1;
    boxed(&mut pressed, form, &[small], &[("Reminders", text)]);
    assert_eq!(told(&pressed), all);

    // The one week of its other page, where two are at the same time.
    let mut week = (*little_month(&["", "January", ""], &[27..=31, 1..=31, 1..=6]))
        .clone()
        .elements;
    let page = boxed(
        &mut week,
        0,
        &[Rect::new(366.0, 78.0, 1074.0, 822.0)],
        &[("January–February ", Rect::new(378.0, 90.0, 220.0, 49.0))],
    );
    let heads = boxed(
        &mut week,
        page,
        &[Rect::new(418.0, 127.0, 1022.0, 40.0)],
        &[],
    );
    for (n, (day, number)) in [
        ("SUN", "31"),
        ("MON", "1"),
        ("TUE", "2"),
        ("WED", "3"),
        ("THU", "4"),
        ("FRI", "5"),
        ("SAT", "6"),
    ]
    .into_iter()
    .enumerate()
    {
        let at = |y: f64, h: f64| Rect::new(424.0 + 146.0 * n as f64, y, 140.0, h);
        let texts = [(day, at(127.0, 17.0)), (number, at(144.0, 23.0))];
        boxed(&mut week, heads, &[at(127.0, 40.0)], &texts);
    }
    let hours = boxed(
        &mut week,
        page,
        &[Rect::new(366.0, 198.0, 1074.0, 702.0)],
        &[("9 AM", Rect::new(372.0, 669.0, 52.0, 121.0))],
    );
    for (x, name) in [(1296.0, "Gym"), (1368.0, "Lunch"), (420.0, "Standup")] {
        let wide = if x < 1000.0 { 144.0 } else { 72.0 };
        let at = Rect::new(x, 726.0, wide, 58.0);
        on_days(&mut week, hours, at, name, None);
    }
    assert_eq!(
        told(&week),
        "Gym Saturday February 6\nLunch Saturday February 6\nStandup Sunday January 31"
    );

    // Not where it is told already, or where a month is not.
    let mut other = january.clone();
    let add = other.iter_mut().find(|e| e.label == "Add Event").unwrap();
    add.label = "New Event".into();
    assert_eq!(told(&other), "");
    // In a web page, all is told as it is there.
    let mut page = january.clone();
    page[1].role = Role::WebArea;
    assert_eq!(told(&page), "");
    assert_eq!(month::behind_the_head(&page).len(), 0);
    // An event whose name is a number is no day.
    let mut numbered = january.clone();
    let rent = numbered.iter_mut().find(|e| e.label == "Rent").unwrap();
    rent.label = "30".into();
    assert_eq!(told(&numbered), all.replace("Rent", "30"));
    let mut nameless = january;
    for e in &mut nameless {
        if e.label == "Jan" {
            e.label = "+2".into();
        }
    }
    assert_eq!(told(&nameless), "");
}

#[test]
fn a_screenshot_on_a_mac_has_its_own_keys() {
    for (keys, request, os, want) in [
        ("cmd+shift+s", "take a screenshot", "macOS", "cmd+shift+3"),
        ("cmd+shift+s", "Screen shot, please", "macOS", "cmd+shift+3"),
        ("cmd+shift+4", "take a screenshot", "macOS", "cmd+shift+4"),
        ("cmd+shift+s", "save it as plan", "macOS", "cmd+shift+s"),
        ("cmd+shift+s", "take a screenshot", "Windows", "cmd+shift+s"),
    ] {
        let combo = for_a_screenshot(keys.parse().unwrap(), request, os);
        assert_eq!(combo.to_string(), want, "{keys} for {request:?} on {os}");
    }
}
