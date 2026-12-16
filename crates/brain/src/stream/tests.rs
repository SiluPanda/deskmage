use std::sync::{Arc, Mutex};

use opendive_core::action::{Action, Condition, Target};
use proptest::prelude::*;
use tokio::sync::mpsc;

use super::*;

/// PLAN.md Pillar 3, verbatim.
const PLAN_MD_BATCH: &str = r#"[
  {"op": "focus_or_click", "target": {"ax": "s12:4", "label": "Search", "vla_hint": "top search bar"}},
  {"op": "type", "text": "Q4 revenue deck", "clear_first": true},
  {"op": "key", "combo": "Return"},
  {"op": "wait_for", "any": [{"ax_changed": true}, {"frame_diff_pct": 1.5}], "timeout_ms": 1500}
]"#;

type Run = (Vec<PlanEvent>, Result<usize, PlanError>);

fn run_chunks(chunks: &[&[u8]]) -> Run {
    let mut p = PlanParser::new();
    let mut events = Vec::new();
    for c in chunks {
        if let Err(e) = p.push_bytes(c, |e| events.push(e)) {
            assert_eq!(
                p.finish(|e| events.push(e)),
                Err(e.clone()),
                "errors are sticky"
            );
            return (events, Err(e));
        }
    }
    let r = p.finish(|e| events.push(e));
    (events, r)
}

fn run(text: &str) -> Run {
    run_chunks(&[text.as_bytes()])
}

fn actions(events: &[PlanEvent]) -> Vec<Action> {
    events
        .iter()
        .filter_map(|e| match e {
            PlanEvent::Action { action, .. } => Some(action.clone()),
            PlanEvent::Note(_) => None,
        })
        .collect()
}

fn notes(events: &[PlanEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            PlanEvent::Note(n) => Some(n.clone()),
            PlanEvent::Action { .. } => None,
        })
        .collect()
}

fn split_at<'a>(bytes: &'a [u8], cuts: &[usize]) -> Vec<&'a [u8]> {
    let mut out = Vec::new();
    let mut last = 0;
    for &c in cuts {
        out.push(&bytes[last..c]);
        last = c;
    }
    out.push(&bytes[last..]);
    out
}

#[test]
fn plan_md_example_parses_to_its_four_actions() {
    let expected: Vec<Action> = serde_json::from_str(PLAN_MD_BATCH).unwrap();
    let (events, r) = run(PLAN_MD_BATCH);
    assert_eq!(r, Ok(4));
    assert_eq!(actions(&events), expected);
    let indices: Vec<usize> = events
        .iter()
        .filter_map(|e| match e {
            PlanEvent::Action { index, .. } => Some(*index),
            PlanEvent::Note(_) => None,
        })
        .collect();
    assert_eq!(indices, [0, 1, 2, 3]);
}

#[test]
fn each_action_is_released_on_its_closing_brace() {
    // Feed one character at a time; each action must arrive on exactly the
    // character that closes its object, not at the end of the line or the
    // array.
    let closers: Vec<usize> = {
        let mut out = Vec::new();
        let mut offset = 0;
        for line in PLAN_MD_BATCH.split_inclusive('\n') {
            if line.trim_start().starts_with('{') {
                let last = line
                    .char_indices()
                    .filter(|(_, c)| *c == '}')
                    .map(|(i, _)| i)
                    .next_back()
                    .unwrap();
                out.push(PLAN_MD_BATCH[..offset + last].chars().count());
            }
            offset += line.len();
        }
        out
    };
    assert_eq!(closers.len(), 4);
    let mut p = PlanParser::new();
    let mut arrived = Vec::new();
    for (i, c) in PLAN_MD_BATCH.chars().enumerate() {
        let mut buf = [0u8; 4];
        p.push(c.encode_utf8(&mut buf), |e| {
            if matches!(e, PlanEvent::Action { .. }) {
                arrived.push(i);
            }
        })
        .unwrap();
    }
    assert_eq!(arrived, closers);
    assert_eq!(p.finish(|_| {}), Ok(4));
}

#[test]
fn accepts_the_layouts_models_produce() {
    let one = r#"{"op":"observe"}"#;
    let two = r#"{"op":"key","combo":"cmd+n"}"#;
    let expected: Vec<Action> = vec![
        serde_json::from_str(one).unwrap(),
        serde_json::from_str(two).unwrap(),
    ];
    for text in [
        format!("{one}\n{two}\n"),
        format!("{one}\n{two}"),
        format!("[{one},{two}]"),
        format!("[\n{one},\n{two}\n]\n"),
        format!("[\n  {one}\n  ,{two}\n]"),
        format!("{one}{two}"),
        format!("{one}, {two}"),
        format!(
            "Sure — here is the plan:\n```json\n[\n  {one},\n  {two}\n]\n```\nThat should do it.\n"
        ),
        format!("```ndjson\n{one}\n{two}\n```"),
        format!("\r\n  {one}\r\n\t{two}\r\n"),
        // Objects spanning lines (pretty-printed).
        serde_json::to_string_pretty(&expected).unwrap(),
    ] {
        let (events, r) = run(&text);
        assert_eq!(r, Ok(2), "{text:?}");
        assert_eq!(actions(&events), expected, "{text:?}");
    }
    let (events, r) =
        run("Sure — here is the plan:\n```json\n[{\"op\":\"observe\"}]\n```\nThat should do it.");
    assert_eq!(r, Ok(1));
    assert_eq!(
        notes(&events),
        ["Sure — here is the plan:", "That should do it."]
    );
}

#[test]
fn prose_that_starts_with_a_bracket_is_not_an_array() {
    let (events, r) = run("[thinking] the search box is focused\n{\"op\":\"observe\"}\n[ note ]\n");
    assert_eq!(r, Ok(1));
    assert_eq!(
        notes(&events),
        ["[thinking] the search box is focused", "[ note ]"]
    );
    assert_eq!(run("[]"), (vec![], Ok(0)));
    assert_eq!(run("[\n]\n"), (vec![], Ok(0)));
}

#[test]
fn json_syntax_inside_strings_is_inert() {
    let text = r#"{"op":"type","text":"a } \" { ] [ \\\" ``` \n"}"#;
    let (events, r) = run(text);
    assert_eq!(r, Ok(1));
    assert_eq!(
        actions(&events),
        [Action::Type {
            text: "a } \" { ] [ \\\" ``` \n".into(),
            clear_first: false,
            target: None
        }]
    );
}

#[test]
fn a_bad_action_stops_the_plan_but_earlier_ones_stand() {
    let text = "{\"op\":\"observe\"}\n{\"op\":\"format_disk\"}\n{\"op\":\"observe\"}\n";
    let (events, r) = run(text);
    assert_eq!(actions(&events).len(), 1);
    assert!(
        matches!(
            r,
            Err(PlanError::InvalidAction {
                index: 1,
                line: 2,
                ..
            })
        ),
        "{r:?}"
    );

    // Schema-valid JSON that fails validation stops the plan too.
    let (events, r) = run(
        "{\"op\":\"observe\"}\n{\"op\":\"wait_for\",\"any\":[{\"ax_changed\":true}],\"timeout_ms\":0}\n",
    );
    assert_eq!(actions(&events).len(), 1);
    assert!(
        matches!(r, Err(PlanError::InvalidAction { index: 1, .. })),
        "{r:?}"
    );

    // Unknown fields are rejected, not ignored.
    assert!(matches!(
        run("{\"op\":\"observe\",\"also\":\"rm -rf ~\"}").1,
        Err(PlanError::InvalidAction { index: 0, .. })
    ));
}

#[test]
fn strict_where_looseness_would_be_unsafe() {
    type Expect = fn(&PlanError) -> bool;
    let cases: &[(&str, Expect)] = &[
        // Text after an action on the same line.
        ("{\"op\":\"observe\"} and then delete everything\n", |e| {
            matches!(
                e,
                PlanError::Unexpected {
                    found: 'a',
                    line: 1,
                    context: "after an action on the same line"
                }
            )
        }),
        // Prose inside the array.
        ("[\n{\"op\":\"observe\"},\n// now submit\n]", |e| {
            matches!(
                e,
                PlanError::Unexpected {
                    found: '/',
                    line: 3,
                    ..
                }
            )
        }),
        // Nested arrays.
        ("[\n[{\"op\":\"observe\"}]\n]", |e| {
            matches!(e, PlanError::Unexpected { found: '[', .. })
        }),
        // Mismatched brackets.
        ("{\"op\":\"observe\"]", |e| {
            matches!(e, PlanError::InvalidAction { index: 0, .. })
        }),
        // Stream ends inside an action (truncated generation).
        (
            "{\"op\":\"observe\"}\n{\"op\":\"type\",\"text\":\"hel",
            |e| *e == PlanError::EndedInsideAction { index: 1 },
        ),
        // Stream ends inside the array.
        ("[\n{\"op\":\"observe\"},\n", |e| {
            *e == PlanError::EndedInsideArray
        }),
        // A stray closer outside any array.
        ("{\"op\":\"observe\"}]", |e| {
            matches!(e, PlanError::Unexpected { found: ']', .. })
        }),
    ];
    for (text, ok) in cases {
        let (_, r) = run(text);
        let e = r.expect_err(text);
        assert!(ok(&e), "{text:?} -> {e:?}");
    }
}

#[test]
fn limits_are_enforced() {
    let many: String = (0..=MAX_BATCH_LEN)
        .map(|_| "{\"op\":\"observe\"}\n")
        .collect();
    let (events, r) = run(&many);
    assert_eq!(actions(&events).len(), MAX_BATCH_LEN);
    assert_eq!(r, Err(PlanError::TooManyActions));

    let huge = format!(
        "{{\"op\":\"type\",\"text\":\"{}\"}}",
        "x".repeat(MAX_ACTION_BYTES)
    );
    assert_eq!(
        run(&huge).1,
        Err(PlanError::ActionTooLarge { index: 0, line: 1 })
    );

    let deep = format!(
        "{{\"op\":\"observe\",\"x\":{}{}}}",
        "[".repeat(MAX_NESTING),
        "]".repeat(MAX_NESTING)
    );
    assert_eq!(run(&deep).1, Err(PlanError::TooDeep { index: 0, line: 1 }));

    let long_note = "n".repeat(MAX_NOTE_CHARS * 3);
    let (events, r) = run(&long_note);
    assert_eq!(r, Ok(0));
    assert_eq!(notes(&events), ["n".repeat(MAX_NOTE_CHARS)]);
}

#[test]
fn utf8_split_across_chunks_and_invalid_bytes() {
    let text = "Plan — ok\n{\"op\":\"type\",\"text\":\"héllo 😀 中\"}\n";
    let bytes = text.as_bytes();
    for cut in 0..=bytes.len() {
        assert_eq!(
            run_chunks(&[&bytes[..cut], &bytes[cut..]]),
            run(text),
            "cut at {cut}"
        );
    }
    assert_eq!(
        run_chunks(&[b"{\"op\":\"observe\"}\n\xff"]).1,
        Err(PlanError::InvalidUtf8)
    );
    // A dangling partial sequence at the end of the stream.
    assert_eq!(
        run_chunks(&[b"{\"op\":\"observe\"}\n\xe4\xb8"]).1,
        Err(PlanError::InvalidUtf8)
    );
}

#[test]
fn parse_plan_is_the_whole_input_shortcut() {
    let expected: Vec<Action> = serde_json::from_str(PLAN_MD_BATCH).unwrap();
    assert_eq!(parse_plan(PLAN_MD_BATCH), Ok(expected));
    assert_eq!(
        parse_plan("[{\"op\":\"observe\"}"),
        Err(PlanError::EndedInsideArray)
    );
}

// ------------------------------------------------------------------ pump

#[tokio::test(start_paused = true)]
async fn pump_hands_each_action_over_before_the_next_one_arrives() {
    let (ctx, crx) = mpsc::channel::<String>(8);
    let (atx, mut arx) = mpsc::channel::<Action>(8);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let task = tokio::spawn(pump(crx, atx, move |n| sink.lock().unwrap().push(n)));

    ctx.send("Plan:\n[\n  {\"op\": \"observe\"".into())
        .await
        .unwrap();
    tokio::task::yield_now().await;
    assert!(arx.try_recv().is_err(), "nothing is complete yet");

    ctx.send("},\n  {\"op\": \"key\", \"combo\": \"Ret".into())
        .await
        .unwrap();
    assert_eq!(arx.recv().await, Some(Action::Observe {}));
    tokio::task::yield_now().await;
    assert!(
        arx.try_recv().is_err(),
        "the second action is still streaming"
    );

    ctx.send("urn\"}\n]\n".into()).await.unwrap();
    assert!(matches!(arx.recv().await, Some(Action::Key { .. })));
    drop(ctx);
    assert_eq!(task.await.unwrap(), Ok(2));
    assert_eq!(*seen.lock().unwrap(), ["Plan:"]);
}

#[tokio::test]
async fn pump_reports_plan_errors_after_forwarding_what_was_valid() {
    let (ctx, crx) = mpsc::channel::<String>(8);
    let (atx, mut arx) = mpsc::channel::<Action>(8);
    ctx.send("{\"op\":\"observe\"}\n{\"op\":\"nope\"}\n{\"op\":\"observe\"}\n".into())
        .await
        .unwrap();
    drop(ctx);
    let r = pump(crx, atx, |_| {}).await;
    assert!(
        matches!(
            r,
            Err(PumpError::Plan(PlanError::InvalidAction { index: 1, .. }))
        ),
        "{r:?}"
    );
    assert_eq!(arx.recv().await, Some(Action::Observe {}));
    assert_eq!(
        arx.recv().await,
        None,
        "nothing after the fault, and the channel is closed"
    );
}

#[tokio::test]
async fn pump_stops_when_the_runner_does() {
    let (ctx, crx) = mpsc::channel::<String>(8);
    let (atx, arx) = mpsc::channel::<Action>(8);
    drop(arx);
    ctx.send("{\"op\":\"observe\"}\n".into()).await.unwrap();
    drop(ctx);
    assert_eq!(
        pump(crx, atx, |_| {}).await,
        Err(PumpError::RunnerStopped { accepted: 0 })
    );
}

// ------------------------------------------------------------ properties

fn arb_text() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop_oneof![
            3 => proptest::char::range('a', 'z'),
            1 => prop::sample::select(vec!['{', '}', '[', ']', '"', '\\', '\n', '\t', ',', '`', ' ', 'é', '中', '😀', '\u{7f}']),
        ],
        0..24,
    )
    .prop_map(|v| v.into_iter().collect())
}

fn arb_action() -> impl Strategy<Value = Action> {
    prop_oneof![
        // `type` needs text (validation rejects an empty one).
        (arb_text(), any::<bool>()).prop_map(|(text, clear_first)| Action::Type {
            text: format!("{text}x"),
            clear_first,
            target: None
        }),
        arb_text().prop_map(|l| Action::Press {
            target: Target::label(l)
        }),
        (arb_text(), arb_text()).prop_map(|(l, value)| Action::SetValue {
            target: Target::label_role(l, "AXTextField"),
            value
        }),
        prop::sample::select(vec![
            "Return",
            "cmd+n",
            "ctrl+shift+Tab",
            "Escape",
            "alt+Return",
            "cmd+shift+Delete"
        ])
        .prop_map(|c| Action::Key {
            combo: c.parse().unwrap(),
            target: None
        }),
        (1u32..=60_000).prop_map(|t| Action::WaitFor {
            any: vec![Condition::AxChanged(true)],
            all: vec![],
            timeout_ms: t
        }),
        arb_text().prop_map(|t| Action::Expect {
            any: vec![],
            all: vec![Condition::TitleContains(t)],
            timeout_ms: 1000
        }),
        Just(Action::Observe {}),
    ]
}

#[derive(Clone, Copy, Debug)]
enum Layout {
    Ndjson,
    PlanStyleArray,
    PrettyArray,
    CompactArray,
    FencedWithProse,
}

fn render(actions: &[Action], layout: Layout) -> String {
    let line = |a: &Action| serde_json::to_string(a).unwrap();
    let ndjson: String = actions.iter().map(|a| line(a) + "\n").collect();
    match layout {
        Layout::Ndjson => ndjson,
        Layout::PlanStyleArray => {
            let body: Vec<String> = actions.iter().map(|a| format!("  {}", line(a))).collect();
            format!("[\n{}\n]\n", body.join(",\n"))
        }
        Layout::PrettyArray => serde_json::to_string_pretty(actions).unwrap(),
        Layout::CompactArray => serde_json::to_string(actions).unwrap(),
        Layout::FencedWithProse => format!("Here is the plan:\n```json\n{ndjson}```\nDone.\n"),
    }
}

/// Fragments that often combine into valid actions, half-actions and junk.
fn arb_garbage() -> impl Strategy<Value = String> {
    proptest::collection::vec(
        prop::sample::select(vec![
            "{\"op\":\"observe\"}",
            "{\"op\":\"key\",\"combo\":\"Return\"}",
            "{\"op\":\"type\",\"text\":\"",
            "\"}",
            "[",
            "]",
            ",",
            "\n",
            "\r\n",
            "```json\n",
            "```\n",
            "prose ",
            "{",
            "}",
            "\"",
            "\\",
            "é",
            "😀",
            " ",
            "{\"op\":\"nope\"}",
        ]),
        0..40,
    )
    .prop_map(|v| v.concat())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn any_chunking_yields_the_same_plan(
        plan in proptest::collection::vec(arb_action(), 0..8),
        layout in prop::sample::select(vec![Layout::Ndjson, Layout::PlanStyleArray, Layout::PrettyArray, Layout::CompactArray, Layout::FencedWithProse]),
        cuts in proptest::collection::vec(any::<prop::sample::Index>(), 0..16),
    ) {
        let text = render(&plan, layout);
        let bytes = text.as_bytes();
        let whole = run(&text);
        prop_assert_eq!(&whole.1, &Ok(plan.len()), "{}", text);
        prop_assert_eq!(actions(&whole.0), plan);

        let mut offsets: Vec<usize> = cuts.iter().map(|i| i.index(bytes.len() + 1)).collect();
        offsets.sort_unstable();
        offsets.dedup();
        prop_assert_eq!(&run_chunks(&split_at(bytes, &offsets)), &whole);
        let singles: Vec<&[u8]> = bytes.chunks(1).collect();
        prop_assert_eq!(&run_chunks(&singles), &whole);
    }

    #[test]
    fn garbage_never_panics_and_is_chunking_invariant(
        text in arb_garbage(),
        cuts in proptest::collection::vec(any::<prop::sample::Index>(), 0..16),
    ) {
        let bytes = text.as_bytes();
        let whole = run(&text);
        let mut offsets: Vec<usize> = cuts.iter().map(|i| i.index(bytes.len() + 1)).collect();
        offsets.sort_unstable();
        offsets.dedup();
        prop_assert_eq!(&run_chunks(&split_at(bytes, &offsets)), &whole);
        let singles: Vec<&[u8]> = bytes.chunks(1).collect();
        prop_assert_eq!(&run_chunks(&singles), &whole);
        // Every emitted action is schema-valid, and indices count up from 0.
        for (i, e) in whole.0.iter().filter(|e| matches!(e, PlanEvent::Action { .. })).enumerate() {
            let PlanEvent::Action { index, action } = e else { unreachable!() };
            prop_assert_eq!(*index, i);
            prop_assert!(action.validate().is_ok());
        }
    }
}
