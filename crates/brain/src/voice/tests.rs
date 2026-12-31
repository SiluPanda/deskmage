use std::collections::BTreeSet;

use deskmage_core::action::{Action, OPS, Target};
use deskmage_core::firewall::Sending;
use deskmage_core::runner::{BatchResult, BatchStatus, StepOutcome, StepReport};
use deskmage_core::sovereignty::AbortCause;
use serde_json::{Value, json};

use super::mic::SharedPause;
use super::tools::{self, ACT, OBSERVE};
use super::{LastWord, Spoken, Utterance, pause_for, scheduling};
use crate::instant::{Grammar, KeyStyle, Tier0};
use crate::live::Scheduling;
use crate::planner::prompt::EXAMPLES;
use deskmage_core::endpoint::{Pause, WordTiming};

/// Every key path in `v` (`target.point.norm.x`), arrays looked through.
fn key_paths(v: &Value, prefix: &str, out: &mut BTreeSet<String>) {
    match v {
        Value::Object(o) => {
            for (k, v) in o {
                let path = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                out.insert(path.clone());
                key_paths(v, &path, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|v| key_paths(v, prefix, out)),
        _ => {}
    }
}

/// Every property path a JSON Schema declares, arrays looked through.
fn schema_paths(s: &Value, prefix: &str, out: &mut BTreeSet<String>) {
    if let Some(items) = s.get("items") {
        schema_paths(items, prefix, out);
    }
    for (k, v) in s["properties"].as_object().into_iter().flatten() {
        let path = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        out.insert(path.clone());
        schema_paths(v, &path, out);
    }
}

#[test]
fn the_act_schema_declares_every_field_the_instructions_show() {
    let specs = tools::specs();
    let names: Vec<&str> = specs.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, [ACT, OBSERVE]);
    let item = &specs[0].parameters["properties"]["actions"]["items"];
    assert_eq!(item["properties"]["op"]["enum"], json!(OPS));
    let mut declared = BTreeSet::new();
    schema_paths(item, "", &mut declared);
    let mut shown = BTreeSet::new();
    for line in EXAMPLES.lines() {
        key_paths(&serde_json::from_str(line).unwrap(), "", &mut shown);
    }
    // Every tool's example in the instructions, as a `tool` field.
    let instructions = crate::planner::prompt::system_prompt(None);
    let tools = instructions.split("# Tools").nth(1).unwrap();
    let tools = tools.split("\n# ").next().unwrap();
    for call in tools.split('`').skip(1).step_by(2) {
        if call.starts_with("{\"name\"") {
            let v: Value = serde_json::from_str(call).unwrap();
            key_paths(&json!({ "tool": v }), "", &mut shown);
        }
    }
    let missing: Vec<&String> = shown.difference(&declared).collect();
    assert!(missing.is_empty(), "undeclared: {missing:?}");
    let filter_ops =
        &item["properties"]["tool"]["properties"]["filter"]["items"]["properties"]["op"]["enum"];
    for op in filter_ops.as_array().unwrap() {
        let f: deskmage_core::shadow::table::FilterOp = serde_json::from_value(op.clone()).unwrap();
        assert_eq!(serde_json::to_value(f).unwrap(), *op);
    }
    assert_eq!(filter_ops.as_array().unwrap().len(), 11, "every filter op");
    // And everything the schema declares is a real field: an action made
    // of all of them per op parses (checked by op in the planner tests);
    // here, the conditions' and targets' names.
    for c in [
        "any.ax_changed",
        "any.element_exists.label",
        "any.value_equals.target.ref",
        "all.focused.label",
        "target.point.norm.y",
        "from.ref",
        "to.label",
    ] {
        assert!(declared.contains(c), "{c}");
    }
}

#[test]
fn act_arguments_parse_as_a_list_or_a_plan_and_name_what_is_wrong() {
    let press = json!({ "op": "press", "target": { "label": "Send" } });
    let want = vec![Action::Press {
        target: Target::label("Send"),
    }];
    assert_eq!(
        tools::parse_act(&json!({ "actions": [press] })),
        Ok(want.clone())
    );
    // A model that stringifies the list.
    let plan = format!("{press}\n");
    assert_eq!(tools::parse_act(&json!({ "actions": plan })), Ok(want));
    let err = |args: Value| tools::parse_act(&args).unwrap_err();
    assert_eq!(err(json!({})), "`actions` is missing");
    assert_eq!(err(json!({ "actions": [] })), "`actions` is empty");
    assert_eq!(err(json!({ "actions": 3 })), "`actions` must be a list");
    let bad = err(json!({ "actions": [press, { "op": "press", "target": {}, "x": 1 }] }));
    assert!(bad.starts_with("action 1: "), "{bad}");
}

fn result(status: BatchStatus) -> BatchResult {
    BatchResult {
        id: "voice-1".into(),
        status,
        steps: vec![StepReport {
            index: 0,
            op: "press",
            tier: None,
            reason: String::new(),
            outcome: StepOutcome::Done,
            elapsed_us: 1234,
            detail: None,
            aim: None,
            output: None,
            risk: None,
            acted_on: None,
            dropped_on: None,
            doing: "Pressing “Send”".into(),
        }],
        generation: 3,
        delta: None,
        observation: None,
    }
}

#[test]
fn a_batch_answer_is_its_outcome_and_steps_without_the_bulk() {
    let v = tools::batch_response(&result(BatchStatus::Completed), None, Some("a note"));
    assert_eq!(
        v,
        json!({
            "status": "completed",
            "steps": [{ "index": 0, "op": "press", "outcome": "done" }],
            "generation": 3,
            "note": "a note",
        })
    );
    let v = tools::batch_response(
        &result(BatchStatus::Aborted {
            cause: AbortCause::BargeIn,
        }),
        None,
        None,
    );
    assert_eq!(
        (&v["status"], &v["cause"]),
        (&json!("aborted"), &json!("barge_in"))
    );
    assert_eq!(
        tools::observe_response(None, Some("no screen")),
        json!({ "status": "failed", "reason": "no screen" })
    );
}

#[test]
fn what_the_user_stopped_goes_in_without_a_reply() {
    let aborted = |cause| BatchStatus::Aborted { cause };
    for (status, stopped, want) in [
        (BatchStatus::Completed, None, Scheduling::WhenIdle),
        (
            BatchStatus::Failed {
                step: 0,
                error: deskmage_core::runner::StepError::Disabled,
            },
            None,
            Scheduling::WhenIdle,
        ),
        (
            aborted(AbortCause::BargeIn),
            Some(AbortCause::BargeIn),
            Scheduling::Silent,
        ),
        // It finished just before the user spoke: still theirs to steer.
        (
            BatchStatus::Completed,
            Some(AbortCause::BargeIn),
            Scheduling::Silent,
        ),
        (aborted(AbortCause::DoubleEscape), None, Scheduling::Silent),
        (
            aborted(AbortCause::UserTookControl),
            None,
            Scheduling::Silent,
        ),
        (
            aborted(AbortCause::ClientRequest),
            None,
            Scheduling::WhenIdle,
        ),
    ] {
        assert_eq!(scheduling(&status, stopped), want, "{status:?} {stopped:?}");
    }
}

/// "Don't" holds until it is taken back, and an order until it is carried out.
#[test]
fn the_last_word_on_sending_something_counts() {
    use Sending::{NotTold, Told, ToldNotTo};
    let mut last = LastWord {
        says: NotTold,
        has_acted: false,
    };
    // What is said, whether that is all of it, what counts then, and whether
    // something is done after it.
    for (said, settled, says, acts) in [
        ("fill in the RSVP", true, NotTold, true),
        ("and now submit it", false, NotTold, false),
        ("and now submit it", true, Told, false),
        // Something else to do with it.
        ("take the second one", true, Told, true),
        // Not all of it was heard yet.
        ("open the contact", false, Told, false),
        ("open the contact form and fill it in", true, NotTold, true),
        ("register me", true, Told, true),
        ("no wait, don't", false, ToldNotTo, true),
        ("what does it say", true, ToldNotTo, true),
        ("my email is ann@example.com", true, ToldNotTo, true),
        ("okay, submit it", true, Told, true),
        ("thanks", true, NotTold, false),
    ] {
        let before = last.says;
        assert_eq!(last.hear(said, settled), before != says, "{said}");
        assert_eq!(last.says, says, "{said}");
        last.has_acted |= acts;
    }
}

#[test]
fn an_utterance_is_its_settled_text_and_the_current_guess() {
    let mut u = Utterance::default();
    assert_eq!(u.text(), "");
    u.settled.push_str(" scroll");
    u.settled.push_str(" down ");
    u.guess = " a  lot".into();
    assert_eq!(u.text(), "scroll down a lot");
}

#[test]
fn pieces_join_as_given_even_within_a_word() {
    // Gemini's pieces carry their own spaces, in the middle of a word too:
    // a space between pieces would split "How".
    let mut u = Utterance::default();
    for piece in [" Ho", "w", " are", " you"] {
        u.hear(piece.into(), false, &[]);
    }
    assert_eq!(u.text(), "How are you");
}

#[test]
fn the_agent_s_words_are_shown_whole_with_secrets_taken_out() {
    let mut s = Spoken::default();
    let mut shown: Vec<(u64, String)> = Vec::new();
    // A key read out comes in pieces: no piece holds all of it.
    for piece in [
        "Your key is sk-proj-abc",
        "defghijklmnop",
        "qrstuvwxyz0123 and",
        " that is all.",
    ] {
        shown.extend(s.add(1, piece));
    }
    assert!(
        shown
            .iter()
            .all(|(_, t)| !t.contains("abcdef") && !t.contains("sk-proj")),
        "{shown:?}"
    );
    // The turn's last word, once the turn ends.
    shown.extend(s.rest());
    let all: String = shown.iter().map(|(_, t)| t.as_str()).collect();
    assert_eq!(
        all,
        "Your key is [redacted: OpenAI API key] and that is all."
    );
    assert!(shown.iter().all(|(turn, _)| *turn == 1));
    assert_eq!(s.rest(), None);
    // A new turn lets go of the last one's rest first.
    assert_eq!(s.add(2, "Done"), []);
    assert_eq!(s.add(3, "Next "), [(2, "Done".into()), (3, "Next ".into())]);
    // Words without spaces between them still show as they come.
    assert_eq!(s.add(4, "完了しました"), [(4, "完了しました".into())]);
    assert_eq!(s.add(4, "。鍵はsk-proj-abc"), [(4, "。鍵は".into())]);
}

#[test]
fn an_unfinished_sentence_or_the_start_of_a_command_waits_longer() {
    let mut t = Tier0::new(Grammar::new(KeyStyle::Mac));
    for said in [
        "search for",
        "scroll down and",
        "scroll",
        "go to",
        "type",
        "open",
    ] {
        assert_eq!(pause_for(&t, said, None), Pause::Hold, "{said:?}");
        assert_eq!(pause_for(&t, said, Some(900)), Pause::Hold, "{said:?}");
    }
    // Untimed, a whole command gets the usual pause, never a shorter one:
    // "search" is a whole command, and how "search for trip ideas" begins.
    for said in [
        "",
        "search",
        "scroll down",
        "new tab",
        "type hello",
        "what is on my screen",
        "do it again",
    ] {
        assert_eq!(pause_for(&t, said, None), Pause::Normal, "{said:?}");
    }
    t.remember(&[Action::Scroll {
        target: None,
        dx: 0,
        dy: 300,
    }]);
    assert_eq!(pause_for(&t, "do it again", None), Pause::Normal);
}

#[test]
fn a_timed_transcript_of_a_command_no_word_can_change_waits_less() {
    let t = Tier0::new(Grammar::new(KeyStyle::Mac));
    for said in ["new tab", "go back", "do it again", "close this tab please"] {
        assert_eq!(
            pause_for(&t, said, Some(1_240)),
            Pause::Quick { heard_to_ms: 1_240 },
            "{said:?}"
        );
    }
    // More words could still change these: the usual pause, timed or not.
    for said in [
        "search",
        "scroll down",
        "type hello",
        "undo",
        "what is on my screen",
    ] {
        assert_eq!(pause_for(&t, said, Some(1_240)), Pause::Normal, "{said:?}");
    }
}

#[test]
fn the_transcript_is_timed_only_when_every_word_came_with_a_time() {
    let word = |w: &str, start_ms, end_ms| WordTiming {
        word: w.into(),
        start_ms,
        end_ms,
    };
    let mut u = Utterance::default();
    assert_eq!(u.heard_to_ms(), None);
    u.hear("new".into(), true, &[word("new", 300, 520)]);
    assert_eq!(u.heard_to_ms(), Some(520));
    // A guess replaces the last one, timings included.
    u.hear(
        "new tab".into(),
        true,
        &[word("new", 300, 520), word("tab", 560, 840)],
    );
    assert_eq!(u.heard_to_ms(), Some(840));
    u.hear(
        "new tab".into(),
        false,
        &[word("new", 300, 520), word("tab", 560, 850)],
    );
    assert_eq!((u.text().as_str(), u.heard_to_ms()), ("new tab", Some(850)));
    // A guess with no timings: where the transcript ends is unknown, until
    // a timed guess replaces it.
    u.hear(" and".into(), true, &[]);
    assert_eq!(u.heard_to_ms(), None);
    u.hear(" and".into(), true, &[word("and", 900, 1_010)]);
    assert_eq!(u.heard_to_ms(), Some(1_010));
    // Settled words with no timings leave the whole utterance untimed.
    u.hear(" and".into(), false, &[]);
    assert_eq!(u.heard_to_ms(), None);
    u.hear(" reload".into(), true, &[word("reload", 1_100, 1_400)]);
    assert_eq!(u.heard_to_ms(), None);
    // Blank text needs no times.
    let mut u = Utterance::default();
    u.hear(
        "go back".into(),
        false,
        &[word("go", 0, 150), word("back", 160, 400)],
    );
    u.hear(" ".into(), true, &[]);
    assert_eq!(u.heard_to_ms(), Some(400));
}

#[test]
fn the_capture_thread_reads_the_pause_the_session_set() {
    let shared = SharedPause::default();
    assert_eq!(shared.get(), Pause::Normal);
    for p in [
        Pause::Hold,
        Pause::Quick { heard_to_ms: 0 },
        Pause::Quick {
            heard_to_ms: 86_400_000 * 365,
        },
        Pause::Normal,
    ] {
        shared.set(p);
        assert_eq!(shared.get(), p);
    }
}
