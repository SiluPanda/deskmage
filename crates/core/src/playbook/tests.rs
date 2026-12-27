use std::sync::Arc;

use super::*;
use crate::action::{ElementQuerySpec, PointSpec};
use crate::geometry::Rect;
use crate::keys::KeyCombo;
use crate::runner::{ActedOn, BatchResult, BatchStatus, StepOutcome, StepReport};
use crate::snapshot::{AppContext, Element, ElementSource, Role, Snapshot};
use crate::token::ElementToken;

const NOTES: &str = "com.example.notes";

fn acted(role: &str, label: &str) -> ActedOn {
    ActedOn {
        source: ElementSource::Ax,
        role: Some(role.into()),
        label: label.into(),
        secret: false,
        app: "Notes".into(),
        bundle_id: Some(NOTES.into()),
        window: Some("Notes".into()),
        url: None,
        recognized: None,
        described: None,
    }
}

fn report(index: usize, a: &Action, on: Option<ActedOn>) -> StepReport {
    StepReport {
        index,
        op: a.op_name(),
        tier: None,
        reason: String::new(),
        outcome: StepOutcome::Done,
        elapsed_us: 1_000,
        detail: None,
        aim: None,
        output: None,
        risk: None,
        acted_on: on.map(Box::new),
        dropped_on: None,
        doing: String::new(),
    }
}

/// A batch that completed, each step having acted on what is given.
fn ran(actions: Vec<(Action, Option<ActedOn>)>) -> (Batch, BatchResult) {
    let steps = actions
        .iter()
        .enumerate()
        .map(|(i, (a, on))| report(i, a, on.clone()))
        .collect();
    let batch = Batch {
        id: None,
        mode: ExecMode::Background,
        actions: actions.into_iter().map(|(a, _)| a).collect(),
    };
    let result = BatchResult {
        id: "b".into(),
        status: BatchStatus::Completed,
        steps,
        generation: 1,
        delta: None,
        observation: None,
    };
    (batch, result)
}

fn el(i: u32, role: Role, label: &str) -> Element {
    Element {
        token: ElementToken::new(1, i),
        source: ElementSource::Ax,
        role,
        label: label.into(),
        value: None,
        frame: Rect::new(0.0, f64::from(i) * 30.0, 100.0, 28.0),
        enabled: true,
        focused: false,
        selected: false,
        secure: false,
        parent: None,
        identity: u64::from(i),
    }
}

fn screen(elements: Vec<Element>) -> Arc<Snapshot> {
    Arc::new(Snapshot {
        generation: 1,
        apps: vec![(
            ElementSource::Ax,
            AppContext {
                bundle_id: Some(NOTES.into()),
                name: "Notes".into(),
                pid: Some(7),
                window_title: Some("Notes".into()),
                url: None,
            },
        )],
        elements,
    })
}

fn click(t: Target) -> Action {
    Action::Click {
        target: t,
        button: Default::default(),
        count: 1,
        modifiers: Vec::new(),
    }
}

fn typing(text: &str) -> Action {
    Action::Type {
        text: text.into(),
        clear_first: false,
        target: None,
    }
}

fn key(combo: &str) -> Action {
    Action::Key {
        combo: combo.parse::<KeyCombo>().unwrap(),
        target: None,
    }
}

/// Search the notes: click the field (by ref), type, press Return; the
/// result's heading appears.
fn search_recording(goal: &str, query: &str) -> Recorder {
    let mut r = Recorder::new(goal);
    let before = screen(vec![
        el(0, Role::SearchField, "Search"),
        el(1, Role::Row, "Groceries"),
    ]);
    let after = screen(vec![
        el(0, Role::SearchField, "Search"),
        el(1, Role::Row, "Groceries"),
        el(2, Role::Heading, &format!("Results for {query}")),
    ]);
    let by_ref = Target {
        element: Some(ElementToken::new(1, 0)),
        point: Some(PointSpec::Norm { x: 200, y: 90 }),
        ..Default::default()
    };
    let field = acted("search_field", "Search");
    let (b, res) = ran(vec![
        (click(by_ref), Some(field.clone())),
        (typing(query), Some(field.clone())),
        (key("return"), Some(field)),
    ]);
    r.batch(&b, &res, Some(before), Some(after));
    r
}

#[test]
fn a_recorded_task_becomes_a_parameterized_playbook() {
    let mut r = search_recording("Search the notes for flight receipts", "flight receipts");
    r.took(4_200);
    let p = r.finish("search-notes").unwrap();
    assert_eq!(p.goal, "Search the notes for {search}");
    assert_eq!(p.triggers, ["Search the notes for {search}"]);
    assert_eq!(
        p.params,
        [Param {
            name: "search".into(),
            about: "Search".into(),
            secret: false,
            example: Some("flight receipts".into()),
        }]
    );
    assert_eq!(
        p.starts_in,
        Some(StartsIn {
            app: "Notes".into(),
            bundle_id: Some(NOTES.into()),
            host: None,
        })
    );
    // The ref and the point are gone: the field is kept by its name, with
    // a description for when no element has it, in its app.
    let Action::Click { target, .. } = &p.steps[0].action else {
        panic!("{:?}", p.steps[0]);
    };
    assert_eq!(
        *target,
        Target {
            element: None,
            label: Some("Search".into()),
            role: Some("search_field".into()),
            point: None,
            vla_hint: Some("the “Search” search field".into()),
            app: Some(NOTES.into()),
        }
    );
    assert_eq!(p.steps[1].action, typing("{search}"));
    // The heading that appeared shows the batch did its work; its text
    // holds the query, so it is a parameter too.
    assert_eq!(
        p.steps[2].then,
        [Condition::ElementExists(ElementQuerySpec {
            label: Some("Results for {search}".into()),
            role: Some("heading".into()),
            exact: true,
        })]
    );
    assert_eq!(p.stats.recorded_ms, Some(4_200));
    assert_eq!(p.version, 1);
    assert_eq!(p.steps[0].summary(), "click “Search” (search field)");
}

#[test]
fn a_playbook_may_do_what_was_needed_to_record_it() {
    use ExecMode::{Auto, Background, Drive};
    for (modes, want) in [
        (vec![Background, Background], Background),
        (vec![Auto, Background], Auto),
        (vec![Background, Drive, Auto], Drive),
    ] {
        let mut r = Recorder::new("open the list");
        let before = screen(vec![el(0, Role::Button, "Open")]);
        let after = screen(vec![
            el(0, Role::Button, "Open"),
            el(1, Role::Heading, "The list"),
        ]);
        for mode in modes {
            let open = Action::Press {
                target: Target::label("Open"),
            };
            let (mut b, res) = ran(vec![(open, Some(acted("button", "Open")))]);
            b.mode = mode;
            r.batch(&b, &res, Some(before.clone()), Some(after.clone()));
        }
        let p = r.finish("open-list").unwrap();
        assert_eq!(p.mode, want);
        p.validate().unwrap();
    }
}

#[test]
fn a_playbook_compiles_with_new_arguments() {
    let p = search_recording("Search the notes for flight receipts", "flight receipts")
        .finish("search-notes")
        .unwrap();
    let args = Args::from([("search".to_string(), "tax 2026".to_string())]);
    let c = p.compile(&args).unwrap();
    assert_eq!(c.batches.len(), 1);
    let b = &c.batches[0];
    assert_eq!(b.mode, ExecMode::Background);
    assert_eq!(b.id.as_deref(), Some("search-notes#0"));
    assert_eq!(b.actions[1], typing("tax 2026"));
    let Action::Expect {
        all, timeout_ms, ..
    } = &b.actions[3]
    else {
        panic!("{:?}", b.actions[3]);
    };
    assert_eq!(*timeout_ms, DEFAULT_WITHIN_MS);
    assert_eq!(
        all[0],
        Condition::ElementExists(ElementQuerySpec {
            label: Some("Results for tax 2026".into()),
            role: Some("heading".into()),
            exact: true,
        })
    );
    assert_eq!(c.origin[0], [(0, false), (1, false), (2, false), (2, true)]);
    assert_eq!(
        p.compile(&Args::new()).unwrap_err(),
        ReplayError::MissingParam("search".into())
    );
    let extra = Args::from([
        ("search".to_string(), "x".to_string()),
        ("who".to_string(), "y".to_string()),
    ]);
    assert_eq!(
        p.compile(&extra).unwrap_err(),
        ReplayError::UnknownParam("who".into())
    );
}

#[test]
fn values_in_urls_are_found_encoded_and_filled_encoded() {
    let mut r = Recorder::new("look up best pizza in rome");
    let addr = ActedOn {
        source: ElementSource::Cdp,
        url: Some("https://maps.example.com/".into()),
        app: "Browser".into(),
        bundle_id: None,
        ..acted("text_field", "Search maps")
    };
    let (b, res) = ran(vec![
        (click(Target::label("Search maps")), Some(addr.clone())),
        (typing("best pizza in rome"), Some(addr)),
        (
            Action::Navigate {
                url: "https://maps.example.com/search?q=best+pizza+in+rome&hl=en".into(),
            },
            None,
        ),
    ]);
    r.batch(&b, &res, None, None);
    let p = r.finish("pizza").unwrap();
    assert_eq!(p.goal, "look up {search_maps}");
    assert_eq!(
        p.steps[2].action,
        Action::Navigate {
            url: "https://maps.example.com/search?q={search_maps}&hl=en".into()
        }
    );
    // A page's targets are not tied to an app: browsers differ.
    let Action::Click { target, .. } = &p.steps[0].action else {
        panic!()
    };
    assert_eq!(target.app, None);
    assert_eq!(
        p.starts_in.as_ref().unwrap().host.as_deref(),
        Some("maps.example.com")
    );
    let c = p
        .compile(&Args::from([(
            "search_maps".to_string(),
            "tapas & wine".to_string(),
        )]))
        .unwrap();
    assert_eq!(
        c.batches[0].actions[2],
        Action::Navigate {
            url: "https://maps.example.com/search?q=tapas%20%26%20wine&hl=en".into()
        }
    );
}

#[test]
fn secrets_become_parameters_and_are_never_written_down() {
    let api_key = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz012345";
    let card = "4111 1111 1111 1111";
    let mut r = Recorder::new("unlock the vault with hunter2 and paste my key");
    let vault = ActedOn {
        secret: true,
        ..acted("secure_text_field", "Vault password")
    };
    let notes = acted("text_area", "Note body");
    let (b, res) = ran(vec![
        (click(Target::label("Vault password")), Some(vault.clone())),
        (typing("hunter2"), Some(vault)),
        (key("return"), Some(notes.clone())),
        (typing(api_key), Some(notes.clone())),
        (typing(card), Some(notes)),
    ]);
    let after = screen(vec![el(0, Role::Heading, "Unlocked hunter2")]);
    r.batch(&b, &res, Some(screen(vec![])), Some(after));
    let p = r.finish("vault").unwrap();
    let json = serde_json::to_string(&p).unwrap();
    for s in ["hunter2", api_key, card, "4111"] {
        assert!(!json.contains(s), "{s} in {json}");
    }
    let secrets: Vec<(&str, bool, bool)> = p
        .params
        .iter()
        .map(|q| (q.name.as_str(), q.secret, q.example.is_none()))
        .collect();
    assert_eq!(
        secrets,
        [
            ("vault_password", true, true),
            ("note_body", true, true),
            ("note_body_2", true, true),
        ]
    );
    assert_eq!(
        p.goal,
        "unlock the vault with {vault_password} and paste my key"
    );
    assert_eq!(p.steps[1].action, typing("{vault_password}"));
    // A check that would show a secret is not kept.
    assert!(p.steps[4].then.is_empty(), "{:?}", p.steps[4].then);
    // Replaying needs them, every time.
    assert_eq!(
        p.compile(&Args::new()).unwrap_err(),
        ReplayError::MissingParam("vault_password".into())
    );
    // A file that keeps a secret's value is refused.
    let mut leaky = p.clone();
    leaky.params[0].example = Some("hunter2".into());
    assert!(leaky.validate().is_err());
}

#[test]
fn targets_found_by_text_or_description_keep_how_they_were_found() {
    let mut r = Recorder::new("start a new game");
    let text = ActedOn {
        role: Some("group".into()),
        label: String::new(),
        recognized: Some("New game".into()),
        ..acted("group", "")
    };
    let seen = ActedOn {
        role: None,
        label: String::new(),
        described: Some("the green flag at the top".into()),
        ..acted("group", "")
    };
    let (b, res) = ran(vec![
        (
            click(Target {
                point: Some(PointSpec::Norm { x: 500, y: 500 }),
                ..Default::default()
            }),
            Some(text),
        ),
        (
            click(Target {
                vla_hint: Some("the green flag at the top".into()),
                ..Default::default()
            }),
            Some(seen),
        ),
    ]);
    r.batch(&b, &res, None, None);
    let p = r.finish("game").unwrap();
    let targets: Vec<Target> = p
        .steps
        .iter()
        .map(|s| s.action.target().unwrap().clone())
        .collect();
    // Text on the screen: found again by text recognition (no role, which
    // pixels cannot show).
    assert_eq!(targets[0].label.as_deref(), Some("New game"));
    assert_eq!(targets[0].role, None);
    assert_eq!(targets[0].vla_hint.as_deref(), Some("“New game”"));
    assert_eq!(targets[1].label, None);
    assert_eq!(
        targets[1].vla_hint.as_deref(),
        Some("the green flag at the top")
    );
    // A playbook that starts with a game in front starts there.
    assert_eq!(p.starts_in.as_ref().unwrap().app, "Notes");
}

#[test]
fn a_spot_with_no_name_cannot_be_recorded() {
    let mut r = Recorder::new("click there");
    let (b, res) = ran(vec![(
        click(Target {
            point: Some(PointSpec::Norm { x: 10, y: 10 }),
            ..Default::default()
        }),
        Some(acted("group", "")),
    )]);
    r.batch(&b, &res, None, None);
    assert_eq!(
        r.finish("there").unwrap_err(),
        RecordError::Unnamed {
            step: 0,
            op: "click"
        }
    );
    assert_eq!(
        Recorder::new("x").finish("x").unwrap_err(),
        RecordError::Empty
    );
    assert_eq!(
        Recorder::new("x").finish("../x").unwrap_err(),
        RecordError::BadName("../x".into())
    );
}

/// "Remove milk from my list", kept as a playbook, would put the list of that
/// day back each time.
#[test]
fn a_text_that_was_changed_is_not_kept() {
    let set = |v: &str| Action::SetValue {
        target: Target::label("Body"),
        value: v.into(),
    };
    let over = |v: &str| Action::Type {
        text: v.into(),
        clear_first: true,
        target: Some(Target::label("Body")),
    };
    let list = "bread\nmilk\ntea";
    let goal = "remove milk from my list";
    let kept = |goal: &str, was: Option<&str>, steps: Vec<Action>| {
        let mut body = el(1, Role::TextArea, "Body");
        body.value = was.map(Into::into);
        let before = was.map(|_| screen(vec![el(0, Role::Window, "Notes"), body]));
        let on = |a: Action| (a, Some(acted("text_area", "Body")));
        let (batch, result) = ran(steps.into_iter().map(on).collect());
        let mut r = Recorder::new(goal);
        r.batch(&batch, &result, before.clone(), before);
        r.finish("a-list").map(|_| ())
    };
    let old = |step| Err(RecordError::OldText { step });
    assert_eq!(kept(goal, Some(list), vec![set("bread\ntea")]), old(0));
    assert_eq!(kept(goal, Some(list), vec![over("bread")]), old(0));
    // The app was opened by the same plan: nobody saw what was in it.
    assert_eq!(kept(goal, None, vec![set("bread\ntea")]), old(0));
    let typed = vec![key("cmd+a"), typing("bread\ntea")];
    assert_eq!(kept(goal, Some(list), typed), old(1));
    // Nothing was there, more was added, or the words come with the request.
    for (goal, was, step) in [
        (goal, Some(""), set("Dear all,\nsee you soon.")),
        (goal, Some(list), typing("\neggs")),
        (goal, None, set("bread")),
        (
            "write out of office in my note",
            Some(list),
            set("out of office"),
        ),
    ] {
        assert_eq!(kept(goal, was, vec![step.clone()]), Ok(()), "{step:?}");
    }
}

#[test]
fn the_next_batch_waits_for_its_first_target() {
    let mut r = Recorder::new("share the groceries note");
    let (b1, r1) = ran(vec![(
        click(Target::label("Share")),
        Some(acted("button", "Share")),
    )]);
    let (b2, r2) = ran(vec![(
        click(Target::label("Send")),
        Some(acted("button", "Send")),
    )]);
    let mid = screen(vec![
        el(0, Role::Button, "Share"),
        el(1, Role::Dialog, "Share note"),
        el(2, Role::Button, "Send"),
    ]);
    r.batch(
        &b1,
        &r1,
        Some(screen(vec![el(0, Role::Button, "Share")])),
        Some(mid.clone()),
    );
    r.batch(
        &b2,
        &r2,
        Some(mid),
        Some(screen(vec![el(0, Role::Button, "Share")])),
    );
    let p = r.finish("share").unwrap();
    let q = |role: &str, label: &str| ElementQuerySpec {
        label: Some(label.into()),
        role: Some(role.into()),
        exact: true,
    };
    // The dialog that appeared, and the button the next batch clicks.
    assert_eq!(
        p.steps[0].then,
        [
            Condition::ElementExists(q("dialog", "Share note")),
            Condition::ElementExists(q("button", "Send")),
        ]
    );
    // After the last batch: the dialog went away.
    assert_eq!(
        p.steps[1].then,
        [Condition::ElementGone(q("dialog", "Share note"))]
    );
    assert_eq!(p.triggers, ["share the groceries note"]);
}

#[test]
fn files_cannot_say_a_step_is_safe_or_hold_refs() {
    let p = search_recording("Search the notes for receipts", "receipts")
        .finish("search-notes")
        .unwrap();
    let mut v = serde_json::to_value(&p).unwrap();
    v["steps"][0]["risk"] = "green".into();
    assert!(serde_json::from_value::<Playbook>(v).is_err());
    let mut v = serde_json::to_value(&p).unwrap();
    v["steps"][0]["action"]["confirmed"] = true.into();
    assert!(serde_json::from_value::<Playbook>(v).is_err());

    let mut with_ref = p.clone();
    with_ref.steps[0].action = click(Target::token(ElementToken::new(4, 2)));
    assert!(
        with_ref
            .validate()
            .unwrap_err()
            .0
            .contains("refs and points")
    );
    let mut observe = p.clone();
    observe.steps.push(PlayStep::new(Action::Observe {}));
    assert!(observe.validate().is_err());
    let mut undeclared = p.clone();
    undeclared.steps[1].action = typing("{who}");
    assert!(undeclared.validate().unwrap_err().0.contains("{who}"));
    let mut guide = p.clone();
    guide.mode = ExecMode::Guide;
    assert!(guide.validate().is_err());
    let mut newer = p;
    newer.format = 2;
    assert!(newer.validate().is_err());
}

#[test]
fn long_playbooks_split_into_batches_between_steps() {
    let mut r = Recorder::new("press tab a lot");
    let field = acted("text_field", "Name");
    let (b, res) = ran((0..40).map(|_| (key("tab"), Some(field.clone()))).collect());
    let after = screen(vec![el(0, Role::Dialog, "Done")]);
    r.batch(&b, &res, Some(screen(vec![])), Some(after.clone()));
    let (b, res) = ran((0..40).map(|_| (key("tab"), Some(field.clone()))).collect());
    r.batch(&b, &res, Some(after), Some(screen(vec![])));
    let p = r.finish("tabs").unwrap();
    let c = p.compile(&Args::new()).unwrap();
    let lens: Vec<usize> = c.batches.iter().map(|b| b.actions.len()).collect();
    assert_eq!(lens, [64, 18]);
    // Step 39 and its check stay together.
    assert_eq!(c.origin[0][39..41], [(39, false), (39, true)]);
    assert_eq!(c.batches[1].id.as_deref(), Some("tabs#1"));
}

#[test]
fn the_store_keeps_playbooks_privately_and_finds_them_by_request() {
    let dir = tempfile::tempdir().unwrap();
    let store = PlaybookStore::new(dir.path().join("playbooks"));
    let p = search_recording("Search the notes for flight receipts", "flight receipts")
        .finish("search-notes")
        .unwrap();
    let path = store.save(&p).unwrap();
    assert!(path.starts_with(store.dir()), "{path:?}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let dmode = std::fs::metadata(store.dir()).unwrap().permissions().mode();
        assert_eq!(dmode & 0o777, 0o700);
    }
    assert_eq!(store.load("search-notes").unwrap(), p);

    let found = store
        .find("search the notes for Tax returns.", None)
        .expect("a match");
    assert_eq!(found.playbook.name, "search-notes");
    assert_eq!(found.args["search"], "Tax returns");
    assert!(found.missing.is_empty());
    assert!(store.find("search the web for cats", None).is_none());
    // Somewhere else in front: not this playbook.
    let elsewhere = Snapshot {
        generation: 1,
        apps: vec![(
            ElementSource::Ax,
            AppContext {
                bundle_id: Some("com.example.mail".into()),
                name: "Mail".into(),
                pid: None,
                window_title: None,
                url: None,
            },
        )],
        elements: Vec::new(),
    };
    assert!(
        store
            .find("search the notes for x", Some(&elsewhere))
            .is_none()
    );
    assert!(
        store
            .find("search the notes for x", Some(&screen(vec![])))
            .is_some()
    );

    store
        .update_stats("search-notes", |s| {
            s.runs += 1;
            s.completed += 1;
        })
        .unwrap();
    assert_eq!(store.load("search-notes").unwrap().stats.completed, 1);

    // A broken file is reported, never run; names cannot leave the folder.
    std::fs::write(store.dir().join("broken.json"), b"{\"format\": 1}").unwrap();
    let (ok, bad) = store.list();
    assert_eq!(ok.len(), 1);
    assert_eq!(bad.len(), 1);
    assert!(matches!(store.load("../x"), Err(StoreError::BadName(_))));
    assert!(matches!(store.load("nope"), Err(StoreError::NotFound(_))));
    assert!(store.remove("search-notes").unwrap());
    assert!(!store.remove("search-notes").unwrap());
}

#[test]
fn healing_keeps_what_worked_and_adds_what_the_planner_did() {
    let base = search_recording("Search the notes for receipts", "receipts")
        .finish("search-notes")
        .unwrap();
    let args = Args::from([("search".to_string(), "tax".to_string())]);
    // The replay got through the click, then the field would not take
    // text: the planner typed into another one and pressed Return.
    let mut tail = Recorder::new("Search the notes for tax").with_args(args);
    let other = acted("text_field", "Find");
    let (b, res) = ran(vec![
        (click(Target::label("Find")), Some(other.clone())),
        (typing("tax"), Some(other.clone())),
        (key("return"), Some(other)),
    ]);
    r_batch(&mut tail, &b, &res);
    let healed = tail.heal(&base, 1, false).unwrap();
    assert_eq!(healed.version, 2);
    assert_eq!(healed.stats.healed, 1);
    assert_eq!(healed.steps.len(), 4);
    assert_eq!(healed.steps[0].action, base.steps[0].action);
    assert_eq!(healed.steps[2].action, typing("{search}"));
    assert_eq!(
        healed.params, base.params,
        "the same parameter, by its value"
    );
    assert_eq!(healed.triggers, base.triggers);
    // The kept step now waits for the planner's first target.
    assert_eq!(
        healed.steps[0].then,
        [Condition::ElementExists(ElementQuerySpec {
            label: Some("Find".into()),
            role: Some("text_field".into()),
            exact: true,
        })]
    );
    // A failed check is not kept.
    let mut tail = Recorder::new("Search the notes for tax");
    let (b, res) = ran(vec![(key("escape"), Some(acted("text_field", "Find")))]);
    r_batch(&mut tail, &b, &res);
    let healed = tail.heal(&base, 3, true).unwrap();
    assert!(healed.steps[2].then.is_empty());
    assert_eq!(healed.steps.len(), 4);
}

fn r_batch(r: &mut Recorder, b: &Batch, res: &BatchResult) {
    r.batch(b, res, None, None);
}

#[test]
fn slugs_name_files_safely() {
    assert!(is_slug("search-notes-2"));
    for bad in ["", "Search", "a/b", "../x", "-x", "a b", "a.json"] {
        assert!(!is_slug(bad), "{bad}");
    }
    assert_eq!(
        slug_of("Export the deck as a PDF!"),
        "export-the-deck-as-a-pdf"
    );
    assert_eq!(slug_of("¿?"), "playbook");
}

#[test]
fn a_secret_that_would_be_written_down_stops_the_recording() {
    use crate::shadow::ToolCall;
    let mut r = Recorder::new("save my password");
    let vault = ActedOn {
        secret: true,
        ..acted("secure_text_field", "Vault password")
    };
    let tool: ToolCall = serde_json::from_value(serde_json::json!({
        "name": "write_file", "path": "notes.txt", "text": "pw: hunter22"
    }))
    .unwrap();
    let (b, res) = ran(vec![
        (typing("hunter22"), Some(vault)),
        (Action::Tool { tool }, None),
    ]);
    r.batch(&b, &res, None, None);
    assert_eq!(r.finish("save").unwrap_err(), RecordError::KeepsSecret);
}

#[test]
fn a_secret_in_an_address_becomes_a_parameter() {
    let key = "AIzaSyA1234567890abcdefghijklmnopqrstuv";
    let token = "a8f5f167f44f4964e6c998dee827110c";
    let mut r = Recorder::new("open the map");
    let (b, res) = ran(vec![(
        Action::Navigate {
            url: format!("https://maps.example.com/embed?key={key}&q=rome#access_token={token}"),
        },
        None,
    )]);
    r.batch(&b, &res, None, None);
    let p = r.finish("map").unwrap();
    let json = serde_json::to_string(&p).unwrap();
    assert!(!json.contains(key) && !json.contains(token), "{json}");
    assert_eq!(
        p.steps[0].action,
        Action::Navigate {
            url: "https://maps.example.com/embed?key={google_api_key}&q=rome#access_token={access_token}"
                .into()
        }
    );
    let named: Vec<(&str, bool)> = p
        .params
        .iter()
        .map(|q| (q.name.as_str(), q.secret))
        .collect();
    assert_eq!(named, [("google_api_key", true), ("access_token", true)]);
    assert!(p.params.iter().all(|q| q.example.is_none()));
    // An ID in an address is not a secret.
    let mut r = Recorder::new("open the doc");
    let doc = "https://docs.example.com/document/d/1aBcD3fGhIjKlMnOpQrStUvWxYz0123456789/edit";
    let (b, res) = ran(vec![(Action::Navigate { url: doc.into() }, None)]);
    r.batch(&b, &res, None, None);
    let p = r.finish("doc").unwrap();
    assert_eq!(p.steps[0].action, Action::Navigate { url: doc.into() });
    assert!(p.params.is_empty());
}

#[test]
fn a_known_secret_or_card_anywhere_else_stops_the_recording() {
    use crate::shadow::ToolCall;
    let write = |text: &str| -> Action {
        let tool: ToolCall = serde_json::from_value(serde_json::json!({
            "name": "write_file", "path": "notes.txt", "text": text
        }))
        .unwrap();
        Action::Tool { tool }
    };
    for (goal, action) in [
        (
            "save the key",
            write("KEY=sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz012345"),
        ),
        ("save the card", write("card: 4111 1111 1111 1111")),
        (
            "save the key file",
            write("-----BEGIN OPENSSH PRIVATE KEY-----\nb3Blbn\n"),
        ),
        (
            "use ghp_0123456789abcdefghijklmnopqrstuvwxyzAB to push",
            write("pushed"),
        ),
    ] {
        let mut r = Recorder::new(goal);
        let (b, res) = ran(vec![(action, None)]);
        r.batch(&b, &res, None, None);
        assert_eq!(
            r.finish("leak").unwrap_err(),
            RecordError::KeepsSecret,
            "{goal}"
        );
    }
}

#[test]
fn a_short_secret_never_lands_inside_another_parameters_slot() {
    let mut r = Recorder::new("book flights to rome");
    let field = acted("text_field", "Field 123");
    let pin = ActedOn {
        secret: true,
        ..acted("secure_text_field", "PIN")
    };
    let (b, res) = ran(vec![
        (click(Target::label("Field 123")), Some(field.clone())),
        (typing("flights to rome"), Some(field)),
        (click(Target::label("PIN")), Some(pin.clone())),
        (typing("123"), Some(pin)),
    ]);
    r.batch(&b, &res, None, None);
    let p = r.finish("flights").unwrap();
    assert_eq!(p.goal, "book {field_123}");
    assert_eq!(p.steps[1].action, typing("{field_123}"));
    assert_eq!(p.steps[3].action, typing("{pin}"));
    assert!(p.validate().is_ok());
}
