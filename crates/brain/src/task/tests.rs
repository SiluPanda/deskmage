//! The task loop's pieces that need no engine. The loop itself runs on
//! the simulated desktop in `crates/bench/tests/task.rs`.

use deskmage_core::events::AxNotification;
use deskmage_core::playbook::{FORMAT, Param, PlayStep, Stats};
use deskmage_core::runner::StepError;
use deskmage_core::snapshot::InvalidationCause;
use deskmage_core::token::ElementToken;

use super::*;
use crate::stream::parse_plan;

#[test]
fn a_reply_in_words_is_a_question_or_a_done() {
    assert_eq!(
        classify("Done: the Q4 deck is open"),
        Some(Said::Done("the Q4 deck is open".into()))
    );
    assert_eq!(
        classify("question: which of the two accounts?"),
        Some(Said::Question("which of the two accounts?".into()))
    );
    assert_eq!(
        classify("Unconfirmed: I pressed \"Save\". Was it saved?"),
        Some(Said::Unconfirmed(
            "I pressed \"Save\". Was it saved?".into()
        ))
    );
    // Without the prefixes: a question mark asks.
    assert_eq!(
        classify("Which calendar should it go in?"),
        Some(Said::Question("Which calendar should it go in?".into()))
    );
    assert_eq!(classify("All set."), Some(Said::Done("All set.".into())));
    // The last line of prose counts; actions and fences do not.
    let text = "Checking first.\n```json\n{\"op\": \"observe\"}\n```\nDone: it is there\n";
    assert_eq!(classify(text), Some(Said::Done("it is there".into())));
    // No words at all is neither.
    for nothing in [
        "",
        "  \n",
        "[]\n",
        "[\n]\n",
        "```json\n```\n",
        "```\n[]\n```",
    ] {
        assert_eq!(classify(nothing), None, "{nothing:?}");
    }
}

/// Where one press only selects, two open. An entry of a list in a page that
/// holds a link opens with one: told to double-click it, the local model tried
/// the same thing until it was given up.
#[test]
fn a_double_click_is_no_way_out_for_a_link() {
    let screen = |place: Role, inside: Role| {
        let mut s = snapshot("json");
        s.elements = vec![
            element(place, "Docs"),
            element(Role::Row, "Installing Python modules"),
            element(inside, "Installing Python modules"),
        ];
        for (i, e) in s.elements.iter_mut().enumerate() {
            e.token = ElementToken::new(7, u32::try_from(i).unwrap());
            e.parent = i.checked_sub(1).map(|p| u32::try_from(p).unwrap());
        }
        s
    };
    let press = |i: u32| {
        [Action::Press {
            target: Target::token(ElementToken::new(7, i)),
        }]
    };
    let twice = Some("Double-click “Installing Python modules”.".to_string());
    for (place, inside, at, hint) in [
        (Role::WebArea, Role::Link, 1, None),
        (Role::WebArea, Role::StaticText, 1, twice.clone()),
        (Role::Window, Role::Link, 1, twice.clone()),
        (Role::Window, Role::StaticText, 1, twice),
    ] {
        let s = screen(place.clone(), inside.clone());
        let got = way_out(&press(at), Some(&s));
        assert_eq!(got, hint, "{place:?}, {inside:?}");
    }
}

/// Without a check there is no number of one.
#[test]
fn what_is_not_seen_is_told_as_such() {
    for (p_done, want) in [
        (None, r#"{"outcome":"unconfirmed","summary":"Look."}"#),
        (
            Some(0.1),
            r#"{"outcome":"unconfirmed","summary":"Look.","p_done":0.1}"#,
        ),
    ] {
        let summary = "Look.".into();
        let outcome = TaskOutcome::Unconfirmed { summary, p_done };
        assert_eq!(serde_json::to_string(&outcome).unwrap(), want);
    }
}

#[test]
fn a_plan_can_claim_the_task_with_its_last_line() {
    let plan = "Sending it.\n{\"op\": \"press\", \"target\": {\"label\": \"Send\"}}\nDone: sent";
    assert_eq!(claims_done(plan).as_deref(), Some("sent"));
    assert_eq!(
        claims_done("{\"op\": \"key\", \"combo\": \"Return\"}\nSearching."),
        None
    );
    // "Done" inside a line is not a claim.
    assert_eq!(claims_done("Not done: one more step"), None);
}

#[test]
fn an_answer_goes_with_the_request_and_the_question() {
    assert_eq!(
        with_answer(
            "tell Sam\n I'm late",
            "Which Sam:\n- Lee\n- Ortiz?",
            " Lee "
        ),
        "tell Sam I'm late (You asked: \"Which Sam: - Lee - Ortiz?\" My answer: Lee)"
    );
    assert!(is_verdict("Done: it is open") && is_verdict(" question: which one?"));
    assert!(is_verdict("Unconfirmed: nothing changed"));
    assert!(!is_verdict("Done with the first step") && !is_verdict("Opening it."));
}

fn snapshot(text: &str) -> Snapshot {
    use deskmage_core::snapshot::{AppContext, ElementSource};
    Snapshot {
        generation: 7,
        apps: vec![(
            ElementSource::Ax,
            AppContext {
                name: "Notes".into(),
                window_title: Some(text.into()),
                ..AppContext::default()
            },
        )],
        elements: Vec::new(),
    }
}

fn element(role: Role, label: &str) -> deskmage_core::snapshot::Element {
    use deskmage_core::geometry::Rect;
    use deskmage_core::snapshot::{Element, ElementSource};
    Element {
        token: ElementToken::new(7, 0),
        source: ElementSource::Ax,
        identity: 0,
        role,
        label: label.into(),
        value: None,
        frame: Rect::new(0.0, 0.0, 10.0, 10.0),
        enabled: true,
        focused: false,
        selected: false,
        secure: false,
        parent: None,
    }
}

#[test]
fn the_done_question_shows_the_goal_the_claim_and_the_screen() {
    let q = done_question("find my Q4 note", "it is open", &snapshot("Q4 numbers"));
    assert_eq!(q.kind, QuestionKind::Done);
    q.validate().unwrap();
    assert_eq!(q.choices[0].id, DONE);
    assert!(
        q.context.starts_with("Goal: find my Q4 note\n"),
        "{}",
        q.context
    );
    assert!(q.context.contains("The agent says: it is open"));
    assert!(q.context.contains("Q4 numbers"), "{}", q.context);
    // A huge screen is cut, not sent whole.
    let long = "x".repeat(10_000);
    let q = done_question("g", "", &snapshot(&long));
    assert!(q.context.chars().count() < 3200, "{}", q.context.len());
    assert!(!q.context.contains("The agent says"));
}

fn playbook() -> Playbook {
    Playbook {
        format: FORMAT,
        name: "log-in".into(),
        goal: "log in as {user}".into(),
        triggers: vec!["log in as {user}".into()],
        params: vec![
            Param {
                name: "user".into(),
                about: "User".into(),
                secret: false,
                example: Some("sam".into()),
            },
            Param {
                name: "password".into(),
                about: "Password".into(),
                secret: true,
                example: None,
            },
        ],
        starts_in: None,
        mode: ExecMode::Background,
        steps: vec![
            PlayStep::new(Action::Type {
                text: "{user}".into(),
                clear_first: false,
                target: None,
            }),
            PlayStep::new(Action::Type {
                text: "{password}".into(),
                clear_first: false,
                target: None,
            }),
            PlayStep::new(Action::Press {
                target: Target {
                    label: Some("Sign in".into()),
                    ..Target::default()
                },
            }),
        ],
        version: 3,
        stats: Stats::default(),
    }
}

#[test]
fn the_planner_hears_how_far_a_playbook_got_but_never_its_secrets() {
    let mut args = Args::new();
    args.insert("user".into(), "ana".into());
    args.insert("password".into(), "hunter22".into());
    let h = Heal {
        base: playbook(),
        drift: Drift {
            step: 2,
            check: false,
            error: StepError::NotFound("Sign in".into()),
            what: "press “Sign in”".into(),
            observation: None,
        },
    };
    let brief = heal_brief(&h, &args);
    assert!(brief.contains("It did its first 2 steps:\n1. type {user}\n2. type {password}\n"));
    assert!(brief.contains("{user} = “ana”"), "{brief}");
    assert!(!brief.contains("hunter22"), "{brief}");
    assert!(
        brief.contains("It stopped at step 3 (press “Sign in”)"),
        "{brief}"
    );

    // A check that failed after a step that ran.
    let h = Heal {
        drift: Drift {
            step: 0,
            check: true,
            ..h.drift
        },
        ..h
    };
    let brief = heal_brief(&h, &args);
    assert!(
        brief.contains("It did its first 1 steps:\n1. type {user}\n"),
        "{brief}"
    );
    assert!(brief.contains("After step 1 (press “Sign in”), what it waits for"));
}

#[test]
fn the_advisor_never_reads_what_was_typed() {
    let typed = Action::Type {
        text: "hunter22".into(),
        clear_first: true,
        target: None,
    };
    let line = attempt_line(2, &typed, Some("done".into()));
    assert_eq!(line, "turn 2: type 8 characters: done");
    let set = Action::SetValue {
        target: Target {
            label: Some("Password".into()),
            ..Target::default()
        },
        value: "hunter22".into(),
    };
    let line = attempt_line(1, &set, None);
    assert_eq!(line, "turn 1: set “Password” to 8 characters: not reached");
    let press = Action::Press {
        target: Target {
            vla_hint: Some("the gear icon".into()),
            ..Target::default()
        },
    };
    assert_eq!(
        attempt_line(3, &press, Some(outcome_text(&StepOutcome::Denied))),
        "turn 3: press “the gear icon”: declined by the user"
    );
}

#[test]
fn a_step_on_a_nameless_element_looks_the_same_every_turn() {
    // Each turn has a new snapshot.
    let set = |generation| Action::SetValue {
        target: Target::token(ElementToken::new(generation, 100)),
        value: "7:30".into(),
    };
    let line = attempt_line(0, &set(3), None);
    assert_eq!(line, attempt_line(0, &set(4), None));
    assert!(line.contains("“element 100”"), "{line}");
}

#[test]
fn a_cut_off_reply_keeps_exactly_what_was_taken() {
    let actions =
        parse_plan("{\"op\": \"key\", \"combo\": \"cmd+f\"}\n{\"op\": \"type\", \"text\": \"Q4\"}")
            .unwrap();
    let r = taken_reply(&["Searching.".into()], &actions);
    assert!(r.text.starts_with("Searching.\n"));
    assert_eq!(parse_plan(&r.text).unwrap(), actions);
    assert!(r.native.is_none());
}

#[test]
fn the_way_leads_to_the_folder_that_a_new_one_goes_into() {
    for (request, place) in [
        (
            "Make a new folder called Trip in Documents",
            Some("Documents"),
        ),
        (
            "please create a folder in my downloads folder named X",
            Some("Downloads"),
        ),
        ("New folder Taxes on the desktop.", Some("Desktop")),
        (
            "make a folder called Made in China in Pictures and open it",
            Some("Pictures"),
        ),
        ("make a new folder called Trip", None),
        ("make a folder called Trip in Projects", None),
        ("rename draft.txt in Documents to plan.txt", None),
        (
            "write a note and save it in the folder Trip in Documents",
            None,
        ),
        ("open Documents", None),
        ("folder", None),
    ] {
        assert_eq!(new_folder_in(request), place, "{request}");
    }

    let finder = |title: &str, items: &[(Role, &str)]| {
        let mut s = snapshot(title);
        s.apps[0].1.bundle_id = Some("com.apple.finder".into());
        s.elements = items.iter().map(|(r, l)| element(r.clone(), l)).collect();
        s
    };
    let step = |label: &str, failed| Did::Step {
        action: Box::new(Action::Press {
            target: Target {
                label: Some(label.into()),
                ..Target::default()
            },
        }),
        failed,
        idle: false,
    };
    let trip = "make a new folder called Trip in Documents";
    let taxes = "make a new folder called Taxes on the desktop";
    let rows = [
        (Role::Image, "Documents"),
        (Role::Row, "Documents old"),
        (Role::Row, "Documents"),
        (Role::MenuItem, "Desktop"),
    ];
    let home = finder("anna", &rows);
    let to = |place: &str| Some(format!("Press “{place}”."));
    assert_eq!(way_there(trip, &[], Some(&home)), to("Documents"));
    assert_eq!(way_there(taxes, &[], Some(&home)), to("Desktop"));
    // It is there, or has been.
    assert_eq!(way_there(taxes, &[], Some(&finder("", &rows))), None);
    assert_eq!(
        way_there(trip, &[], Some(&finder("", &rows))),
        to("Documents")
    );
    let there = finder("Documents", &rows);
    assert_eq!(way_there(trip, &[], Some(&there)), None);
    assert_eq!(
        way_there(trip, &[step("Documents", None)], Some(&home)),
        None
    );
    let failed = step("Documents", Some(StepError::NotFound("Documents".into())));
    assert_eq!(way_there(trip, &[failed], Some(&home)), to("Documents"));
    // Among the files, one press only selects it.
    for role in [Role::Cell, Role::Other("list_item".into())] {
        let files = finder("Home", &[(role, "Documents"), (Role::Row, "Home")]);
        let twice = Some("Double-click “Documents”.".to_string());
        assert_eq!(way_there(trip, &[], Some(&files)), twice);
    }
    // Windows says more in its names.
    let mut explorer = finder("Home - File Explorer", &[(Role::Row, "Documents (pinned)")]);
    explorer.apps[0].1.bundle_id = Some("explorer.exe".into());
    assert_eq!(
        way_there(trip, &[], Some(&explorer)),
        to("Documents (pinned)")
    );
    explorer.apps[0].1.window_title = Some("Documents - File Explorer".into());
    assert_eq!(way_there(trip, &[], Some(&explorer)), None);
    // Dolphin has rows among the files and in the sidebar.
    let items = [
        (Role::Other("list".into()), "anna"),
        (Role::Row, "Documents"),
        (Role::Other("list".into()), ""),
        (Role::Row, "Documents"),
    ];
    let mut dolphin = finder("Home — Dolphin", &items);
    dolphin.apps[0].1.bundle_id = Some("dolphin".into());
    dolphin.elements[1].parent = Some(0);
    dolphin.elements[3].parent = Some(2);
    let twice = Some("Double-click “Documents”.".to_string());
    assert_eq!(way_there(trip, &[], Some(&dolphin)), twice);
    let places = |s: &Snapshot| s.elements.iter().map(|e| place_among_files(s, e)).collect();
    let among: Vec<bool> = places(&dolphin);
    assert_eq!(among, [false, true, false, false]);
    dolphin.elements.remove(1);
    dolphin.elements[2].parent = Some(1);
    assert_eq!(way_there(trip, &[], Some(&dolphin)), to("Documents"));
    dolphin.apps[0].1.window_title = Some("Documents — Dolphin".into());
    assert_eq!(way_there(trip, &[], Some(&dolphin)), None);
    // Nothing leads there, or this is another app.
    let bare = finder("anna", &rows[..2]);
    assert_eq!(way_there(trip, &[], Some(&bare)), None);
    let mut other = home;
    other.apps[0].1.bundle_id = Some("com.apple.TextEdit".into());
    assert_eq!(way_there(trip, &[], Some(&other)), None);
    assert_eq!(way_there(trip, &[], None), None);
}

#[test]
fn a_request_names_the_folder_to_save_in() {
    for (request, place) in [
        (
            "make a text file called ideas.txt in Documents that says Paint the fence",
            Some("Documents"),
        ),
        (
            "write buy milk in a new document and save it as list on the desktop",
            Some("Desktop"),
        ),
        (
            "Save this to my downloads folder, please.",
            Some("Downloads"),
        ),
        (
            "type \"see you in Music\" and save it as plan.txt in Pictures",
            Some("Pictures"),
        ),
        (
            "save it in Documents, and call it Plan. It is in Documents then",
            Some("Documents"),
        ),
        // That may be what the file says.
        ("make a note that says meet me in Pictures", None),
        ("write I am in Music, and then print it", None),
        (
            "make a text file called a.txt that says I am in Music class",
            None,
        ),
        (
            "save a copy of the file in Downloads to Documents",
            Some("Documents"),
        ),
        // Which one?
        ("save it in Downloads and in Documents", None),
        ("save it as Documents", None),
        ("save it in Projects", None),
        ("save it", None),
    ] {
        assert_eq!(saved_in(request), place, "{request}");
    }
}

/// The dialogs to save in begin somewhere, which may not be the folder that was
/// named. What leads there is beside the files.
#[test]
fn the_way_leads_to_the_folder_to_save_in() {
    const IDEAS: &str = "make a text file called ideas.txt in Documents that says Paint";
    const DESKTOP: &str = "save this on the desktop as ideas.txt";
    let list = || Role::Other("list".into());
    // As GTK tells it. Each with what it is in.
    let parts = [
        (Role::Dialog, "Save As", None),
        (list(), "", Some(0)),
        (Role::Row, "Open your personal folder", Some(1)),
        (Role::Image, "Home", Some(2)),
        (
            Role::Row,
            "Open the contents of your desktop in a folder",
            Some(1),
        ),
        (Role::Group, "", Some(4)),
        (Role::Image, "Desktop", Some(5)),
        (Role::Row, "/home/demo/Documents", Some(1)),
        (Role::Image, "Documents", Some(7)),
        (list(), "", Some(0)),
        (
            Role::Row,
            "Pictures /home/demo/Pictures /home/demo/Pictures 00∶08",
            Some(9),
        ),
        (Role::Cell, "Pictures", Some(10)),
        (Role::StaticText, "Pictures", Some(11)),
        (Role::TextField, "Name", Some(0)),
        (Role::Button, "Save", Some(0)),
    ];
    let dialog = |chosen: usize| {
        let mut s = snapshot("Save As");
        s.apps[0].1.bundle_id = Some("org.gnome.TextEditor".into());
        let part = |(r, l, up): &(Role, &str, Option<u32>)| {
            let mut e = element(r.clone(), l);
            e.parent = *up;
            e
        };
        s.elements = parts.iter().map(part).collect();
        s.elements[chosen].selected = true;
        s
    };
    let pressed = |label: &str| Did::Step {
        action: Box::new(Action::Press {
            target: Target::label(label),
        }),
        failed: None,
        idle: false,
    };
    let home = dialog(2);
    let to = |place: &str| Some(format!("Press “{place}”."));
    let way = |request: &str, did: &[Did], s: &Snapshot| way_there(request, did, Some(s));
    assert_eq!(way(IDEAS, &[], &home), to("/home/demo/Documents"));
    assert_eq!(
        way(DESKTOP, &[], &home),
        to("Open the contents of your desktop in a folder")
    );
    // It is there, or was sent there.
    assert_eq!(way(IDEAS, &[], &dialog(7)), None);
    assert_eq!(way(DESKTOP, &[], &dialog(4)), None);
    assert_eq!(way(IDEAS, &[pressed("/home/demo/Documents")], &home), None);
    // That takes no model, as long as it works.
    let step = |did: &[Did], s: &Snapshot| to_the_folder(IDEAS, did, Some(s));
    let Some(Action::Press { target }) = step(&[], &home) else {
        panic!("no step");
    };
    assert_eq!(target.element, Some(home.elements[7].token));
    assert_eq!(target.label.as_deref(), Some("/home/demo/Documents"));
    let in_vain = Did::Step {
        action: Box::new(Action::Press { target }),
        failed: Some(StepError::Disabled),
        idle: false,
    };
    assert_eq!(step(&[in_vain], &home), None);
    assert_eq!(step(&[], &dialog(7)), None);
    // A press among the files opens nothing. And it may be there already.
    assert_eq!(way("save it in Pictures", &[], &home), None);
    assert_eq!(way(IDEAS, &[], &dialog(13)), None);
    // No folder was named, or nothing is saved here.
    assert_eq!(way("save it as ideas.txt", &[], &home), None);
    let mut reads = home.clone();
    reads.elements.pop();
    assert_eq!(way(IDEAS, &[], &reads), None);
}

/// Return came to nothing, since a window came up at that moment.
#[test]
fn return_is_pressed_again_while_the_words_are_still_in_the_field() {
    let mut s = snapshot("Reminders");
    s.apps[0].1.bundle_id = Some("com.apple.reminders".into());
    s.elements = vec![
        element(Role::Cell, "Incomplete"),
        element(Role::TextField, ""),
    ];
    s.elements[0].focused = true;
    s.elements[1].focused = true;
    s.elements[1].value = Some("Water the plants".into());
    s.elements[1].token = ElementToken::new(7, 1);
    let step = |action: Action, failed: Option<StepError>| Did::Step {
        action: Box::new(action),
        failed,
        idle: false,
    };
    let wrote = || {
        let action = Action::SetValue {
            target: Target::token(ElementToken::new(7, 1)),
            value: "Water the plants".into(),
        };
        step(action, None)
    };
    let changed = || {
        StepError::Token(TokenError::Invalidated {
            token: ElementToken::new(6, 1),
            cause: InvalidationCause::Ax(AxNotification::WindowCreated),
        })
    };
    let key = |name: &str, failed| {
        let combo = name.parse().unwrap();
        step(
            Action::Key {
                combo,
                target: None,
            },
            failed,
        )
    };
    let did = [wrote(), key("Return", Some(changed()))];
    let Some(Action::Key { combo, .. }) = return_again(&did, Some(&s)) else {
        panic!("no step");
    };
    assert_eq!(combo.to_string(), "Return");
    // Once. Not if it was pressed, or refused for another reason.
    for did in [
        vec![
            wrote(),
            key("Return", Some(changed())),
            key("Return", Some(changed())),
        ],
        vec![wrote(), key("Return", None)],
        vec![wrote(), key("Return", Some(StepError::Disabled))],
        vec![wrote(), key("cmd+s", Some(changed()))],
        vec![key("Return", Some(changed()))],
    ] {
        assert!(return_again(&did, Some(&s)).is_none(), "{did:?}");
    }
    // The field is empty again: it was taken.
    let mut taken = s.clone();
    taken.elements[1].value = Some(String::new());
    assert!(return_again(&did, Some(&taken)).is_none());
    // Elsewhere, the model looks again.
    let mut endeavour = s.clone();
    endeavour.apps[0].1.bundle_id = Some("org.gnome.Todo".into());
    assert!(return_again(&did, Some(&endeavour)).is_none());
    // In a page, a browser may offer something else there.
    let mut page = s.clone();
    page.elements[0] = element(Role::WebArea, "");
    page.elements[1].parent = Some(0);
    assert!(return_again(&did, Some(&page)).is_none());
}

/// A form that is filled in and still open: what was pressed last did nothing,
/// however much the fields have changed.
#[test]
fn a_press_that_did_nothing_is_told_from_the_fields_before_it() {
    let form = |title: &str, focused: usize, more: &[(Role, &str)]| {
        let mut s = snapshot("New Event");
        s.elements = vec![
            element(Role::TextField, "Title"),
            element(Role::TextField, "Location"),
            element(Role::Button, "Cancel"),
            element(Role::Button, "Save"),
        ];
        s.elements[0].value = Some(title.into());
        s.elements[3].enabled = !title.is_empty();
        s.elements
            .extend(more.iter().map(|(r, l)| element(r.clone(), l)));
        for (i, e) in (0u32..).zip(&mut s.elements) {
            e.token = ElementToken::new(7, i);
            e.identity = i.into();
            e.focused = i as usize == focused;
        }
        s
    };
    let on = |i: u32| Target::token(ElementToken::new(7, i));
    let set = |i: u32| Action::SetValue {
        target: on(i),
        value: "Lunch".into(),
    };
    let press = |i: u32| Action::Press { target: on(i) };
    let before = form("", 1, &[]);
    let open = form("Lunch", 0, &[]);
    assert_eq!(lost_press(&[set(0), press(3)], &before, &open), Some(1));

    // It went away, or something came.
    let gone = snapshot("New Event");
    assert_eq!(lost_press(&[set(0), press(3)], &before, &gone), None);
    let asks = form("Lunch", 0, &[(Role::StaticText, "Pick a calendar")]);
    assert_eq!(lost_press(&[set(0), press(3)], &before, &asks), None);
    // The press may have changed what no step wrote to.
    assert_eq!(lost_press(&[set(1), press(3)], &before, &open), None);
    let mut cleared = open.clone();
    cleared.elements[3].enabled = false;
    let filled = form("Dinner", 0, &[]);
    assert_eq!(lost_press(&[set(0), press(3)], &filled, &cleared), None);
    // Nor is it known after other steps, and not of a field.
    assert_eq!(lost_press(&[set(0)], &before, &open), None);
    assert_eq!(
        lost_press(&[press(2), set(0), press(3)], &before, &open),
        None
    );
    assert_eq!(lost_press(&[press(3)], &before, &open), None);
}

/// "Turn on line numbers": it pressed a shortcut that did nothing while the
/// app was still starting, and said that they were on.
#[test]
fn a_progress_bar_that_was_there_goes_away_by_itself() {
    let bar = |value: &str| {
        let mut e = element(Role::Other("progress_bar".into()), "");
        e.value = Some(value.into());
        e
    };
    let shows = |more: Vec<deskmage_core::snapshot::Element>| {
        let mut s = snapshot("New Document");
        s.elements = vec![element(Role::TextArea, ""), element(Role::Button, "Open")];
        s.elements.extend(more);
        for (i, e) in (0u32..).zip(&mut s.elements) {
            e.token = ElementToken::new(7, i);
            e.identity = i.into();
        }
        s
    };
    let none = || shows(Vec::new());
    for (before, after, same) in [
        (none(), none(), true),
        (shows(vec![bar("0")]), none(), true),
        (shows(vec![bar("0")]), shows(vec![bar("0.5")]), true),
        // It may be what the step set off.
        (none(), shows(vec![bar("0")]), false),
        (none(), shows(vec![element(Role::Button, "Undo")]), false),
        (shows(vec![element(Role::Button, "Undo")]), none(), false),
    ] {
        let d = difference(&before, &after);
        assert_eq!(d.is_empty(), same, "{d:?}");
    }
}

#[test]
fn a_day_is_told_where_one_is_chosen() {
    const TODAY: Option<&str> = Some("Saturday, December 26, 2026");
    let lunch = "put Lunch with Sam in my calendar on Friday at 1 pm";
    let told = Some("Friday is January 1, 2027.".to_string());
    let screen = |app: &str, title: &str, field: &str| {
        let mut s = snapshot(title);
        s.apps[0].1.name = app.into();
        s.elements = vec![element(Role::TextField, field)];
        s
    };
    for (app, title, field) in [
        ("Calendar", "", ""),
        ("Safari", "Google Calendar - Week of December 27, 2026", ""),
        ("Planner", "New trip", "Start Date"),
        ("Planner", "New trip", "Due date:"),
    ] {
        let s = screen(app, title, field);
        assert_eq!(the_days(lunch, TODAY, Some(&s)), told, "{app} {title}");
        assert_eq!(the_days("what is there today?", TODAY, Some(&s)), None);
        // Not every system says what day it is.
        assert_eq!(the_days(lunch, None, Some(&s)), None);
    }
    // In other languages, and with whatever a page has for it.
    let german = "eine Massage am Freitag um 15 Uhr";
    for (role, name) in [
        (Role::TextField, "Wunschdatum"),
        (Role::Other("date_field".into()), "Anreise"),
        (Role::PopUpButton, "Fecha de visita"),
        (Role::Button, "Choose a date"),
    ] {
        let mut s = screen("Firefox", "Studio", "");
        s.elements.push(element(role, name));
        let told = the_days(german, TODAY, Some(&s));
        assert_eq!(told.as_deref(), Some("Freitag is Friday, January 1, 2027."));
    }
    // The field tells how it writes a date.
    let mut form = screen("Calendar", "New Event", "Start Date");
    form.elements[0].value = Some("12/26/26".into());
    assert_eq!(
        the_days(lunch, TODAY, Some(&form)).as_deref(),
        Some("Friday is January 1, 2027 (1/1/27).")
    );
    // A day may be part of a text that is to be written as it is.
    let note = "write a note: call the plumber on Monday";
    for (title, field) in [("Untitled 1", "Update"), ("mandates.txt", "")] {
        let s = screen("Text Editor", title, field);
        assert_eq!(the_days(note, TODAY, Some(&s)), None, "{title}");
    }
    assert_eq!(the_days(lunch, TODAY, None), None);

    // "In a month" is said as a date there.
    let surgery = "add Dad's surgery in a month";
    let s = screen("Calendar", "", "");
    let dated = "add Dad's surgery on January 26";
    assert_eq!(in_dates(surgery, TODAY, Some(&s)), dated);
    assert_eq!(in_dates(surgery, None, Some(&s)), surgery);
    assert_eq!(in_dates(lunch, TODAY, Some(&s)), lunch);
    let s = screen("Text Editor", "Untitled 1", "");
    assert_eq!(in_dates(surgery, TODAY, Some(&s)), surgery);

    // It goes after what else there is to say.
    let press = || Some("Press “Save” first.".to_string());
    assert_eq!(both(press(), None), press());
    assert_eq!(both(None, told.clone()), told);
    assert_eq!(
        both(press(), told).as_deref(),
        Some("Press “Save” first. Friday is January 1, 2027.")
    );
}

#[test]
fn what_is_open_is_not_opened_again() {
    let app = |name: &str| Action::OpenApp { name: name.into() };
    let page = |url: &str| Action::Navigate { url: url.into() };
    let (chrome, page_a) = (app("Chrome"), page("https://a.example"));
    // The app, and the page in it.
    let opened = [chrome.clone(), page_a.clone()];
    assert!(is_open(&chrome, &opened) && is_open(&page_a, &opened));
    assert!(!is_open(&page("https://b.example"), &opened));
    assert!(!is_open(&app("Notes"), &opened));
    // The page opened elsewhere, before the app: now it opens in the app.
    let opened = [page_a.clone(), chrome.clone()];
    assert!(!is_open(&page_a, &opened) && is_open(&chrome, &opened));
    // Another app came to the front since.
    let opened = [chrome.clone(), app("Notes")];
    assert!(!is_open(&chrome, &opened));
    // Everything else can be done twice.
    let look = Action::Observe {};
    assert!(!is_open(&look, std::slice::from_ref(&look)));
    assert!(!is_open(&chrome, &[]));
}

#[test]
fn only_screen_actions_are_expected_to_change_it() {
    let tool: Action =
        serde_json::from_str(r#"{"op": "tool", "tool": {"name": "read_file", "path": "a.txt"}}"#)
            .unwrap();
    let wait: Action = serde_json::from_str(
        r#"{"op": "wait_for", "any": [{"ax_changed": true}], "timeout_ms": 500}"#,
    )
    .unwrap();
    assert!(!changes_screen(&[tool.clone(), wait.clone()]));
    let key: Action = serde_json::from_str(r#"{"op": "key", "combo": "Return"}"#).unwrap();
    assert!(changes_screen(&[tool, key, wait]));
}

#[tokio::test]
async fn a_stop_keeps_its_first_cause_and_wakes_the_waiter() {
    let stop = TaskStop::new();
    let mut rx = stop.tx.subscribe();
    let waiter = tokio::spawn(async move { TaskStop::stopped(&mut rx).await });
    stop.stop(AbortCause::ClientRequest);
    stop.stop(AbortCause::Shutdown);
    waiter.await.unwrap();
    assert_eq!(stop.cause(), Some(AbortCause::ClientRequest));
    assert!(stop.batch_cancel().is_cancelled());
    // One that starts waiting after the stop returns at once.
    let mut late = stop.tx.subscribe();
    TaskStop::stopped(&mut late).await;
}

/// An event was added to a calendar six times: on another day than the ones
/// that were shown, where the model looked for it.
#[test]
fn the_same_steps_are_not_done_a_third_time() {
    let at = |label: &str, n| Target {
        element: Some(ElementToken::new(n, n as u32)),
        ..Target::label(label)
    };
    let press = |label: &str, n| Action::Press {
        target: at(label, n),
    };
    let set = |label: &str, value: &str, n| Action::SetValue {
        target: at(label, n),
        value: value.into(),
    };
    let round = |day: &str, n| {
        [
            press("Add Event", n),
            set("Title", "Dentist", n),
            set("Start Date", day, n),
            press("Save", n),
        ]
    };
    let did = |steps: &[Action]| -> Vec<Did> {
        let step = |a: &Action| Did::Step {
            action: Box::new(a.clone()),
            failed: None,
            idle: false,
        };
        steps.iter().map(step).collect()
    };
    let open = Action::OpenApp {
        name: "Calendar".into(),
    };
    let (one, two) = (round("12/27/26", 3), round("12/27/26", 5));
    let twice = [&[open][..], &one, &two].concat();
    let add = press("Add Event", 7);
    assert!(third_round(&did(&twice), &add));
    // A line of prose or a step that failed in between makes no difference.
    let mut told = did(&twice);
    told.insert(4, Did::Said("Saved.".into()));
    let error = StepError::Disabled;
    told.insert(
        7,
        Did::Step {
            action: Box::new(press("Next", 5)),
            failed: Some(error),
            idle: false,
        },
    );
    assert!(third_round(&told, &add));
    // Once more is fine, and so are other steps, another day, and a button
    // that is pressed again and again.
    let other = [&one[..], &round("1/3/27", 5)].concat();
    let plus = vec![press("+", 3); 8];
    for (steps, next) in [
        (&twice[..5], &add),
        (&twice[..8], &press("Save", 5)),
        (&twice[..], &press("Month", 7)),
        (&other, &add),
        (&plus, &plus[0]),
    ] {
        assert!(!third_round(&did(steps), next), "{steps:?}");
    }
}

/// "Choose Option 2": it opened the list, and said that this was chosen.
#[test]
fn a_list_that_is_still_open_is_not_done() {
    let step = |action| Did::Step {
        action: Box::new(action),
        failed: None,
        idle: false,
    };
    let press = |label: &str| {
        step(Action::Press {
            target: Target::label(label),
        })
    };
    let page = |entries: &[&str]| {
        let mut s = snapshot("Dropdown");
        s.elements = vec![
            element(Role::WebArea, "Dropdown"),
            element(Role::ComboBox, "Size"),
            element(Role::Button, "Options"),
        ];
        s.elements[1].parent = Some(0);
        s.elements.extend(entries.iter().map(|l| Element {
            parent: Some(1),
            ..element(Role::MenuItem, l)
        }));
        s
    };
    let open = page(&["Small", "Large", "Extra large"]);
    let is_open = |did: &[Did], s: &Snapshot| open_list(did, Some(s)).is_some();
    assert!(is_open(&[press("Size")], &open));
    assert!(is_open(&[press("Size"), Did::NotDone], &open));
    assert!(!is_open(&[press("Size")], &page(&[])));
    assert!(!is_open(&[press("Size"), press("Large")], &open));
    assert!(!is_open(&[press("Options")], &open));
    assert!(!is_open(&[], &open));

    let hint = |request: &str| in_the_open_list(request, &[press("Size")], Some(&open));
    for (request, want) in [
        ("choose large", Some("Press “Large”.")),
        ("take the extra large one", Some("Press “Extra large”.")),
        ("small or large?", None),
        ("choose a size", None),
        ("choose the smallest", None),
    ] {
        assert_eq!(hint(request).as_deref(), want, "{request}");
    }
    assert_eq!(in_the_open_list("choose large", &[], Some(&open)), None);
}

/// It scrolled down the whole first page of Wikipedia for it.
#[test]
fn a_search_begins_in_the_field_for_it() {
    let page = |fields: &[(&str, &str)]| {
        let mut s = snapshot("Wikipedia");
        let bar = element(Role::TextField, "Address and search bar");
        s.elements = vec![bar, element(Role::WebArea, "Wikipedia")];
        s.elements.extend(fields.iter().map(|(l, v)| Element {
            parent: Some(1),
            value: Some((*v).into()),
            ..element(Role::TextField, l)
        }));
        s
    };
    let one = page(&[("Search Wikipedia", ""), ("Email", "")]);
    let hint = |request: &str, s: &Snapshot| Searching::default().hint(request, &[], Some(s));
    let told = Some("Fill in “Search Wikipedia”.".to_string());
    assert_eq!(
        hint("Search for Alan Turing and tell me when he was born", &one),
        told
    );
    assert_eq!(hint("Please look up Alan Turing", &one), told);
    for request in [
        "when was Alan Turing born?",
        "open the search settings",
        "find the login",
    ] {
        assert_eq!(hint(request, &one), None, "{request}");
    }
    for s in [
        page(&[("Email", "")]),
        page(&[("Search Wikipedia", "Ada Lovelace")]),
        page(&[("Search Wikipedia", ""), ("Search this page", "")]),
    ] {
        assert_eq!(hint("search for Alan Turing", &s), None);
    }
    let wrote = Did::Step {
        action: Box::new(Action::SetValue {
            target: Target::label("Search Wikipedia"),
            value: "Alan Turing".into(),
        }),
        failed: None,
        idle: false,
    };
    let searching = Searching::default();
    let hint = searching.hint("search for Alan Turing", &[wrote], Some(&one));
    assert_eq!(hint, None);
}

/// "How many downloads does serde have?": it scrolled through the whole first page
/// of the registry, and then through another one.
#[test]
fn a_page_at_its_end_is_searched_from_its_top() {
    const ASKS: &str = "How many downloads does serde have?";
    let page = |title: &str, field: &[&str]| {
        let mut s = snapshot(title);
        s.elements = vec![element(Role::WebArea, title)];
        s.elements.extend(field.iter().map(|l| Element {
            parent: Some(0),
            ..element(Role::SearchField, l)
        }));
        s
    };
    let scroll = |idle| Did::Step {
        action: Box::new(Action::Scroll {
            target: None,
            dx: 0,
            dy: 600,
        }),
        failed: None,
        idle,
    };
    let (top, end) = (
        page("Packages", &["Search packages"]),
        page("Packages", &[]),
    );
    let after = |request: &str, first: &Snapshot, did: &[Did], now: &Snapshot| {
        let mut searching = Searching::default();
        searching.look(Some(first));
        let up = searching.back(request, did, Some(now));
        let back = match up {
            Some(Action::Scroll { dy, .. }) => {
                assert!(dy < -1200, "{dy}");
                true
            }
            other => {
                assert_eq!(other, None);
                false
            }
        };
        let shows = if back { &top } else { now };
        let hint = searching.hint(request, did, Some(shows)).is_some();
        // That is done once.
        assert!(searching.back(request, did, Some(now)).is_none() || !back);
        (back, hint)
    };
    let ended = [scroll(false), scroll(true)];
    assert_eq!(after(ASKS, &top, &ended, &end), (true, true));
    let find = "find the page about serde";
    assert_eq!(after(find, &top, &ended, &end), (true, true));
    for (request, first, did, now) in [
        // It goes on, there was no such field, or this is another page.
        (ASKS, &top, &ended[..1], &end),
        (ASKS, &end, &ended[..], &end),
        (ASKS, &top, &ended, &page("serde", &[])),
        // What it is asked for may be right here.
        ("tick the box at the end", &top, &ended, &end),
    ] {
        assert_eq!(after(request, first, did, now), (false, false), "{request}");
    }
}

/// On the sites of React and Vue it scrolled until its turns were over, and the
/// button that opens the search was in sight all the time.
#[test]
fn a_page_with_a_search_is_not_only_scrolled() {
    let page = |has: &[(Role, &str, &str)]| {
        let mut s = snapshot("React");
        let bar = element(Role::TextField, "Address and search bar");
        s.elements = vec![bar, element(Role::WebArea, "React")];
        s.elements.extend(has.iter().map(|(role, l, v)| Element {
            parent: Some(1),
            value: Some((*v).into()),
            ..element(role.clone(), l)
        }));
        s
    };
    let scroll = |dy| Did::Step {
        action: Box::new(Action::Scroll {
            target: None,
            dx: 0,
            dy,
        }),
        failed: None,
        idle: false,
    };
    let button = page(&[
        (Role::Link, "Learn", ""),
        (Role::Button, "Search Ctrl K", ""),
    ]);
    let field = page(&[(Role::ComboBox, "Search docs", "")]);
    let looks: Vec<Did> = (0..8).map(|_| scroll(600)).collect();
    const FIND: &str = "Find the page about useEffect";
    const ASKS: &str = "Which version is the newest?";
    let opens = |request: &str, did: &[Did], s: &Snapshot| {
        let mut searching = Searching::default();
        let step = searching.open(request, did, Some(s))?;
        // Once, and then the field is to be filled in.
        assert_eq!(searching.open(request, did, Some(s)), None);
        assert!(searching.hint(request, did, Some(&field)).is_some());
        match step {
            Action::Press { target } => target.label,
            other => panic!("{other:?}"),
        }
    };
    let pressed = Some("Search Ctrl K".to_string());
    assert_eq!(opens(FIND, &looks[..4], &button), pressed);
    assert_eq!(opens(ASKS, &looks, &button), pressed);
    for (request, did, s) in [
        (FIND, &looks[..3], &button),
        // The answer may be far down in a long text.
        (ASKS, &looks[..7], &button),
        ("tick the box at the end", &looks[..], &button),
        // There is a field for it, or nothing.
        (FIND, &looks[..], &field),
        (FIND, &looks[..], &page(&[(Role::Link, "Search tips", "")])),
    ] {
        assert_eq!(opens(request, did, s), None, "{request}");
    }
    let up = [scroll(600), scroll(600), scroll(600), scroll(-600)];
    assert_eq!(opens(FIND, &up, &button), None);
    let hint = |did: &[Did]| Searching::default().hint(FIND, did, Some(&field));
    assert_eq!(hint(&looks[..3]), None);
    let told = Some("Fill in “Search docs”.".to_string());
    assert_eq!(hint(&looks[..4]), told);
}

/// It wrote "free will" into the field of an encyclopedia, and then scrolled.
#[test]
fn what_is_looked_for_is_sent_off() {
    let page = |fields: &[(&str, &str, u32)]| {
        let mut s = snapshot("Encyclopedia");
        s.elements = vec![element(Role::WebArea, "Encyclopedia")];
        for _ in 0..2 {
            let form = element(Role::Group, "");
            s.elements.push(Element {
                parent: Some(0),
                ..form
            });
        }
        s.elements.extend(fields.iter().map(|(l, v, form)| Element {
            parent: Some(*form),
            value: Some((*v).into()),
            ..element(Role::TextField, l)
        }));
        s
    };
    let wrote = |failed| Did::Step {
        action: Box::new(Action::SetValue {
            target: Target::label("Search SEP"),
            value: "free will".into(),
        }),
        failed,
        idle: false,
    };
    let mut searching = Searching::default();
    let mut enter = |request: &str, did: &[Did], s: &Snapshot| {
        let step = searching.enter(request, did, Some(s))?;
        match step {
            Action::Key { combo, target } => {
                Some((combo.to_string(), target.and_then(|t| t.label).unwrap()))
            }
            other => panic!("{other:?}"),
        }
    };
    const WHO: &str = "Who wrote the entry on free will?";
    let did = [wrote(None)];
    let full = page(&[("Search SEP", "free will", 1), ("Email", "", 2)]);
    for (request, did, s) in [
        ("write free will in the field", &did[..], &full),
        (WHO, &[], &full),
        (WHO, &did, &page(&[("Search SEP", "", 1)])),
        (WHO, &did, &page(&[("Name", "free will", 1)])),
        // Something else may be asked beside it.
        (
            WHO,
            &did,
            &page(&[("Search jobs", "free will", 1), ("Where", "", 1)]),
        ),
    ] {
        assert_eq!(enter(request, did, s), None, "{request}");
    }
    let sent = Some(("Return".to_string(), "Search SEP".to_string()));
    assert_eq!(enter(WHO, &did, &full), sent);
    // Once for these words.
    assert_eq!(enter(WHO, &did, &full), None);
}

/// It filled in an event, pressed "Cancel", looked at another day, and said that
/// the event was in the calendar.
#[test]
fn what_was_given_up_is_not_done() {
    let step = |line: &str| {
        let (verb, what) = line.split_once(' ').unwrap();
        let action = match verb {
            "press" => Action::Press {
                target: Target::label(what),
            },
            "key" => Action::Key {
                combo: what.parse().unwrap(),
                target: None,
            },
            _ => Action::SetValue {
                target: Target::label(verb),
                value: what.into(),
            },
        };
        Did::Step {
            action: Box::new(action),
            failed: None,
            idle: false,
        }
    };
    let gone = |request: &str, steps: &[&str]| {
        let did: Vec<Did> = steps.iter().map(|s| step(s)).collect();
        threw_away(request, &did)
    };
    let dentist = "add an event called Dentist tomorrow at 10 am to my calendar";
    let filled = ["press Add Event", "Title Dentist", "press Cancel"];
    for (more, want) in [
        (&[][..], true),
        (&["press 3", "press Search Events"], true),
        (&["press Add Event"], true),
        (&["press Add Event", "Title Dentist", "press Save"], false),
        (&["press Add Event", "Title Dentist", "key Return"], false),
        (&["press New", "Title Dentist", "press Add"], false),
        (&["press Add Event", "Title Dentist"], false),
        (&["press Save"], false),
        (&["Search dentist"], true),
    ] {
        let steps = [&filled[..], more].concat();
        assert_eq!(gone(dentist, &steps), want, "{more:?}");
    }
    // The first one is there, and the second one is not.
    let two = ["Title Gym", "press Save", "Title Swim", "press Discard"];
    assert!(gone("add Gym and Swim to my calendar", &two));
    for (request, steps) in [
        ("cancel my meeting", &filled[..]),
        ("what is Ben's number?", &["Search Ben", "press Cancel"]),
        (
            "is there a dentist in my calendar?",
            &["press Add Event", "press Cancel"],
        ),
        (
            "add Gym to my calendar",
            &["Title Gym", "press Add", "press Cancel"],
        ),
    ] {
        assert!(!gone(request, steps), "{request}");
    }
}

/// "change Oslo to Bergen and save it" was said to be done with the change.
#[test]
fn a_file_that_was_to_be_saved_is_saved() {
    let step = |action: Action, failed: Option<StepError>| Did::Step {
        action: Box::new(action),
        failed,
        idle: false,
    };
    let key = |combo: &str| Action::Key {
        combo: combo.parse().unwrap(),
        target: None,
    };
    let press = |label: &str| Action::Press {
        target: Target::label(label),
    };
    let changed = || {
        let set = Action::SetValue {
            target: Target::label("Replace"),
            value: "Bergen".into(),
        };
        vec![step(set, None), step(press("Replace All"), None)]
    };
    let shows = |elements: Vec<(Role, &str)>| {
        let mut s = snapshot("Trip ideas.txt");
        s.elements = elements.into_iter().map(|(r, l)| element(r, l)).collect();
        s
    };
    let text = shows(vec![(Role::TextArea, ""), (Role::Button, "Replace All")]);
    let oslo = "in Trip ideas.txt, change Oslo to Bergen and save it";
    let keys = || Some(key(if OS == "macOS" { "cmd+s" } else { "ctrl+s" }));
    assert_eq!(not_saved(oslo, &changed(), Some(&text)), keys());
    for request in [
        "write a note, then save the file.",
        "add butter to the list and save",
        "Add butter, and save my changes",
        "write a poem and save it as poem.txt",
        "Save this as a draft",
    ] {
        assert_eq!(
            not_saved(request, &changed(), Some(&text)),
            keys(),
            "{request}"
        );
    }
    // Nothing else is saved, nor what was not written.
    for request in [
        "change Oslo to Bergen",
        "make an event called Save the Date",
        "write a note: save the whales",
        "and save Anna's number in my contacts",
        "find a way to save it",
    ] {
        assert_eq!(
            not_saved(request, &changed(), Some(&text)),
            None,
            "{request}"
        );
    }
    let only = [step(press("Oslo"), None)];
    assert_eq!(not_saved(oslo, &only, Some(&text)), None);

    let and = |last: Action, failed: Option<StepError>| {
        let last = step(last, failed);
        changed().into_iter().chain([last]).collect::<Vec<_>>()
    };
    let failed = and(key("ctrl+s"), Some(StepError::Disabled));
    for did in [and(key("ctrl+z"), None), failed] {
        assert_eq!(not_saved(oslo, &did, Some(&text)), keys());
    }
    for saved in [
        key("ctrl+s"),
        key("cmd+shift+s"),
        press("Save"),
        press("Save As…"),
    ] {
        assert_eq!(not_saved(oslo, &and(saved, None), Some(&text)), None);
    }

    // With its button, if there is one. In a browser the keys save the page.
    let form = shows(vec![(Role::WebArea, "Notes"), (Role::Button, "Save")]);
    let button = Target {
        role: Some("button".into()),
        ..Target::label("Save")
    };
    let button = Action::Press { target: button };
    assert_eq!(
        not_saved(oslo, &changed(), Some(&form)),
        Some(button.clone())
    );
    let two = shows(vec![(Role::Button, "Save"), (Role::Button, "Save")]);
    assert_eq!(not_saved(oslo, &changed(), Some(&two)), keys());
    let mut grey = shows(vec![(Role::Button, "Save")]);
    grey.elements[0].enabled = false;
    assert_eq!(not_saved(oslo, &changed(), Some(&grey)), keys());
    let page = shows(vec![(Role::WebArea, "Notes")]);
    assert_eq!(not_saved(oslo, &changed(), Some(&page)), None);
    // In a terminal they stop the output.
    let mut terminal = text.clone();
    terminal.apps[0].1.bundle_id = Some("org.gnome.Terminal".into());
    assert_eq!(not_saved(oslo, &changed(), Some(&terminal)), None);
    assert_eq!(not_saved(oslo, &changed(), None), None);

    let told = "The task says to save, and nothing was saved yet. Save it with ";
    assert_eq!(told_to_save(&key("ctrl+s")), format!("{told}ctrl+s.\n"));
    // That the screen stays the same then is no sign that it did nothing.
    assert!(!changes_screen(&[key("ctrl+s")]));
    assert!(changes_screen(&[key("ctrl+z"), key("ctrl+s")]));
    assert_eq!(told_to_save(&button), format!("{told}“Save”.\n"));
}
