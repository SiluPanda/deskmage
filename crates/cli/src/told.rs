//! A task in words, for the person who asked for it: each step as it is
//! done, and how it ended. `deskmage task` prints this in a terminal (a
//! program gets the report as JSON), and the command bar says how it ended
//! in the same words.

use std::io::{self, Write};

use deskmage_brain::planner::compact;
use deskmage_brain::task::{Progress, TaskOutcome, TaskReport, is_verdict};
use deskmage_core::platform::PlatformError;
use deskmage_core::playbook::ReplayOutcome;
use deskmage_core::runner::{BatchEvent, BatchStatus, StepError, StepOutcome, StepReport};
use deskmage_core::snapshot::TokenError;

use crate::demo::Style;

/// The model's own last line, where it says it is done, or that the user
/// should look whether it is.
pub fn own_words(report: &TaskReport) -> Option<&str> {
    let summary = match &report.outcome {
        TaskOutcome::Done { summary } if !replayed(report) => summary,
        TaskOutcome::Unconfirmed {
            summary,
            p_done: None,
        } => summary,
        _ => return None,
    };
    Some(summary.trim()).filter(|s| !s.is_empty())
}

/// What to say while the planner is at work. `loading`: it has its model to
/// load first.
pub fn thinking(loading: bool) -> &'static str {
    if loading {
        "Loading the model…"
    } else {
        "Thinking…"
    }
}

/// Whether a playbook did all of it.
fn replayed(report: &TaskReport) -> bool {
    report.playbook.is_some() && report.instant.is_none() && report.turns.is_empty()
}

/// The app that the request seemed to be about, if there is none by that
/// name.
fn missing_app(report: &TaskReport) -> Option<&str> {
    report.instant.as_ref()?.missing_app()
}

/// That no app is called `name`, in words.
pub fn no_app(name: &str) -> String {
    format!("no app here is called “{name}”")
}

/// Whether nothing was done, as nothing but a planner could have done it.
pub fn lacked_a_planner(report: &TaskReport) -> bool {
    report.playbook.is_none()
        && report.instant.as_ref().is_none_or(|i| i.found_no_app())
        && matches!(
            report.outcome,
            TaskOutcome::GaveUp { .. } | TaskOutcome::Stuck { .. } | TaskOutcome::Failed { .. }
        )
}

/// Where a saved task stopped, or why the built-in rules did, if no planner
/// went on from there: in words for a person. A client gets the exact ones.
fn stopped_at(report: &TaskReport) -> Option<String> {
    if !report.turns.is_empty() {
        return None;
    }
    match (&report.outcome, &report.instant, &report.playbook) {
        (TaskOutcome::Failed { .. }, Some(run), _) => match &run.batch.status {
            // The planner was asked about that, and it is what failed.
            BatchStatus::Failed {
                error: StepError::NoSuchApp { .. },
                ..
            } => None,
            BatchStatus::Failed { error, .. } | BatchStatus::Diverged { error, .. } => {
                Some(why(error))
            }
            _ => None,
        },
        (TaskOutcome::GaveUp { .. }, None, Some(run)) => match &run.replay.as_ref()?.outcome {
            ReplayOutcome::Drifted(d) => {
                let place = if d.check { "after" } else { "at" };
                let why = why(&d.error);
                Some(format!(
                    "stopped {place} step {} ({}): {why}",
                    d.step + 1,
                    d.what
                ))
            }
            _ => None,
        },
        _ => None,
    }
}

/// How the task ended. `no_planner` is why there was none, if so.
pub fn ending(report: &TaskReport, no_planner: Option<&str>) -> String {
    match &report.outcome {
        TaskOutcome::Done { .. } => match (&report.playbook, own_words(report)) {
            (_, Some(said)) => said.to_string(),
            (Some(p), None) if replayed(report) => format!("done by the saved task “{}”", p.name),
            _ => "done".into(),
        },
        TaskOutcome::Unconfirmed { summary, .. } => match own_words(report) {
            Some(said) => said.to_string(),
            None => format!(
                "please check. The model says “{}”, but the screen does not show it.",
                summary.trim()
            ),
        },
        TaskOutcome::NeedsUser { question } => question.trim().to_string(),
        TaskOutcome::Unseen { opened } => {
            format!("{opened} is open, but what it shows cannot be read")
        }
        TaskOutcome::Denied { .. } => "stopped at a step you did not approve".into(),
        TaskOutcome::Stopped { .. } => "stopped".into(),
        TaskOutcome::Refused { .. } => "the model declined to do it".into(),
        TaskOutcome::GaveUp { reason }
        | TaskOutcome::Stuck { reason }
        | TaskOutcome::Failed { error: reason } => {
            // Say what is missing.
            let why = no_planner.filter(|_| lacked_a_planner(report));
            match (missing_app(report), why) {
                (Some(app), Some(why)) => {
                    format!("{}. If it is something else, {why}", no_app(app))
                }
                (_, Some(why)) => why.to_string(),
                (_, None) => stopped_at(report).unwrap_or_else(|| reason.clone()),
            }
        }
    }
}

/// The longest error shown after a step.
const ERROR: usize = 200;

/// Why a step failed, in words for a person. A client gets the exact ones.
fn why(e: &StepError) -> String {
    match e {
        StepError::NoSuchApp { .. } => "there is no such app here".into(),
        StepError::Ambiguous { count, .. } => format!("{count} things here are called that"),
        StepError::NotFound(_)
        | StepError::LabelMismatch { .. }
        | StepError::Token(TokenError::UnknownIndex { .. })
        | StepError::Platform(PlatformError::NotFound(_)) => "it is not there".into(),
        StepError::Token(_)
        | StepError::Shifted(_)
        | StepError::ChangedDuringConfirmation
        | StepError::Platform(PlatformError::ElementGone) => "the screen changed".into(),
        StepError::Disabled => "it is disabled".into(),
        // What sets all of it is for who plans the next step.
        StepError::OnlyAPart { takes, .. } => (*takes).into(),
        StepError::Timeout { .. } => "it took too long".into(),
        // The backends say which app it is.
        StepError::Platform(PlatformError::Timeout(who)) if who.ends_with(" does not answer") => {
            who.clone()
        }
        e => {
            let e = e.to_string();
            match e.char_indices().nth(ERROR) {
                Some((cut, _)) => format!("{}…", &e[..cut]),
                None => e,
            }
        }
    }
}

/// Tells a task to `out` as it goes.
pub struct Teller<W> {
    out: W,
    style: Style,
    /// "Thinking…" is on the last line, and the next line replaces it.
    passing: bool,
    /// The steps done.
    steps: usize,
}

impl<W: Write> Teller<W> {
    pub fn new(out: W, style: Style) -> Self {
        Teller {
            out,
            style,
            passing: false,
            steps: 0,
        }
    }

    fn line(&mut self, s: &str) -> io::Result<()> {
        self.clear()?;
        self.out.write_all(format!("{s}\n").as_bytes())
    }

    fn clear(&mut self) -> io::Result<()> {
        if std::mem::take(&mut self.passing) {
            write!(self.out, "\r\x1b[K")?;
        }
        Ok(())
    }

    /// Something that is over with the next line. Nothing, where a line
    /// cannot be taken back.
    fn passing(&mut self, s: &str) -> io::Result<()> {
        self.clear()?;
        if self.style.escapes() {
            write!(self.out, "  {}", self.style.dim(s))?;
            self.out.flush()?;
            self.passing = true;
        }
        Ok(())
    }

    /// What the task is doing, besides the steps. `loading`: the planner
    /// has its model to load first.
    pub fn progress(&mut self, p: &Progress, loading: bool) -> io::Result<()> {
        match p {
            Progress::Playbook { name } => self.line(&format!("  Repeating playbook {name}")),
            Progress::Planning { .. } => self.passing(thinking(loading)),
            Progress::Note { text } if compact::aside(text) || is_verdict(text) => Ok(()),
            Progress::Note { text } => {
                let said = self.style.dim(text.trim());
                self.line(&format!("  {said}"))
            }
            Progress::Checking => self.passing("Checking that it is done…"),
            Progress::Advising { why } => self.line(&format!("  Asking for advice: {why}")),
            Progress::Saved { name, .. } => self.line(&format!(
                "  Kept as playbook {name}: the next time needs no model"
            )),
        }
    }

    /// A step, or what holds one up.
    pub fn event(&mut self, e: &BatchEvent) -> io::Result<()> {
        match e {
            BatchEvent::Step(s) => self.step(s),
            BatchEvent::ConfirmPending {
                summary, detail, ..
            } => {
                let ask = self.style.bold(&format!("{summary}?"));
                self.line(&format!("  ! {ask}"))?;
                self.line(&format!("    {detail} Please answer on the card."))
            }
            BatchEvent::Yielded { .. } => self
                .line("  ! You took the mouse. Click the note at the top of your screen to go on."),
            BatchEvent::ConfirmResolved { .. } | BatchEvent::Resumed { .. } => Ok(()),
        }
    }

    fn step(&mut self, s: &StepReport) -> io::Result<()> {
        let quiet = matches!(s.op, "wait_for" | "expect" | "observe" | "highlight");
        let what = &s.doing;
        let why = match &s.outcome {
            StepOutcome::Done | StepOutcome::WouldRun if quiet => return Ok(()),
            StepOutcome::Done | StepOutcome::WouldRun => {
                self.steps += 1;
                let mark = self.style.good("✓");
                return self.line(&format!("  {mark} {what}"));
            }
            StepOutcome::Failed { error } => why(error),
            StepOutcome::Denied => "you did not approve it".into(),
            StepOutcome::Aborted => "stopped".into(),
        };
        let mark = self.style.bad("✗");
        self.line(&format!("  {mark} {what}: {why}"))
    }

    /// How it ended.
    pub fn ended(&mut self, report: &TaskReport, no_planner: Option<&str>) -> io::Result<()> {
        let end = ending(report, no_planner);
        let said = match &report.outcome {
            TaskOutcome::Done { .. } => self.style.bold(&sentence(&end)),
            TaskOutcome::NeedsUser { .. } => sentence(&end),
            TaskOutcome::Unconfirmed { .. }
            | TaskOutcome::Unseen { .. }
            | TaskOutcome::Stopped { .. }
            | TaskOutcome::Denied { .. } => self.style.bold(&sentence(&end)),
            _ => format!("{} {end}", self.style.bad("Not done:")),
        };
        let took = format!(
            "({} step{}, {:.1} s)",
            self.steps,
            if self.steps == 1 { "" } else { "s" },
            report.elapsed.as_secs_f64()
        );
        let took = self.style.dim(&took);
        self.line(&format!("{said} {took}"))
    }

    /// The question is on its way to the user, who will type on the next
    /// line.
    pub fn asking(&mut self) -> io::Result<()> {
        self.clear()
    }
}

/// `s` as a sentence of its own. "invoice.pdf" and "ana@example.com" stay as they
/// are at its start.
fn sentence(s: &str) -> String {
    let s = s.trim();
    let first = s.split_whitespace().next().unwrap_or_default();
    let first = first.trim_end_matches(['.', ',', ':', ';', '!', '?']);
    let is_a_name = first.contains(['.', '@', '/', '_']);
    let mut chars = s.chars();
    let mut out: String = match chars.next() {
        Some(c) if !is_a_name => c.to_uppercase().chain(chars).collect(),
        Some(_) => s.to_string(),
        None => return String::new(),
    };
    if !out.ends_with(['.', '!', '?', '…', '”']) {
        out.push('.');
    }
    out
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use deskmage_bench::rig::Rig;
    use deskmage_bench::sim::SimConfig;
    use deskmage_brain::task::{InstantRun, PlaybookRun, Task, TaskConfig, TaskUsage};
    use deskmage_core::playbook::{Args, Drift, Replay};
    use deskmage_core::runner::{BatchResult, StepError};
    use tokio::sync::mpsc;

    use super::*;

    #[test]
    fn a_name_at_the_start_of_a_sentence_stays_as_it_is() {
        for (said, want) in [
            ("the form is sent", "The form is sent."),
            ("7.3.11", "7.3.11."),
            (
                "invoice.pdf is in Documents",
                "invoice.pdf is in Documents.",
            ),
            ("ana@example.com", "ana@example.com."),
            ("done. All is set", "Done. All is set."),
            ("", ""),
        ] {
            assert_eq!(sentence(said), want);
        }
    }

    fn step(op: &'static str, doing: &str, outcome: StepOutcome) -> BatchEvent {
        BatchEvent::Step(StepReport {
            index: 0,
            op,
            tier: None,
            reason: String::new(),
            outcome,
            elapsed_us: 0,
            detail: None,
            aim: None,
            output: None,
            risk: None,
            acted_on: None,
            dropped_on: None,
            doing: doing.into(),
        })
    }

    fn report(outcome: TaskOutcome) -> TaskReport {
        TaskReport {
            request: "add Anna to my contacts".into(),
            outcome,
            playbook: None,
            instant: None,
            turns: Vec::new(),
            checks: Vec::new(),
            advice: Vec::new(),
            saved: None,
            usage: TaskUsage::default(),
            elapsed: Duration::from_millis(8240),
        }
    }

    fn told(style: Style, tell: impl FnOnce(&mut Teller<&mut Vec<u8>>)) -> String {
        let mut out = Vec::new();
        tell(&mut Teller::new(&mut out, style));
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_person_reads_each_step_and_how_it_ended() {
        let said = told(Style::plain(), |t| {
            t.progress(&Progress::Planning { turn: 1 }, true).unwrap();
            t.event(&step("open_app", "Opening Contacts", StepOutcome::Done))
                .unwrap();
            // Waiting is not worth a line, if it went well.
            t.event(&step("wait_for", "Waiting", StepOutcome::Done))
                .unwrap();
            t.progress(&Progress::Planning { turn: 2 }, false).unwrap();
            let error = StepError::NotFound("Add".into());
            t.event(&step(
                "press",
                "Pressing “Add”",
                StepOutcome::Failed { error },
            ))
            .unwrap();
            t.event(&BatchEvent::ConfirmPending {
                request_id: 1,
                step: 0,
                summary: "Press “Delete” in Contacts".into(),
                reason: "delete_data: \"Delete\"".into(),
                detail: "This deletes something.".into(),
            })
            .unwrap();
            t.event(&step("press", "Pressing “Delete”", StepOutcome::Denied))
                .unwrap();
            // What the model says at the end is told once, by the ending.
            let text = "Done: Anna is in your contacts".into();
            t.progress(&Progress::Note { text }, false).unwrap();
            t.ended(
                &report(TaskOutcome::Done {
                    summary: "Anna is in your contacts".into(),
                }),
                None,
            )
            .unwrap();
        });
        let lines: Vec<&str> = said.lines().collect();
        assert_eq!(
            lines,
            [
                "  ✓ Opening Contacts",
                "  ✗ Pressing “Add”: it is not there",
                "  ! Press “Delete” in Contacts?",
                "    This deletes something. Please answer on the card.",
                "  ✗ Pressing “Delete”: you did not approve it",
                "Anna is in your contacts. (1 step, 8.2 s)",
            ]
        );
    }

    #[test]
    fn thinking_goes_away_when_something_is_done() {
        let said = told(Style::colored(), |t| {
            t.progress(&Progress::Planning { turn: 1 }, false).unwrap();
            t.event(&step("press", "Pressing “OK”", StepOutcome::Done))
                .unwrap();
        });
        assert_eq!(
            said,
            "  \x1b[2mThinking…\x1b[0m\r\x1b[K  \x1b[32m✓\x1b[0m Pressing “OK”\n"
        );
    }

    #[test]
    fn what_did_not_go_well_says_why() {
        let end = |outcome, no_planner| {
            told(Style::plain(), |t| {
                t.ended(&report(outcome), no_planner).unwrap();
            })
        };
        let gave_up = || TaskOutcome::GaveUp {
            reason: "no playbook matches".into(),
        };
        assert_eq!(
            end(gave_up(), None),
            "Not done: no playbook matches (0 steps, 8.2 s)\n"
        );
        // Without a planner nothing was tried: it says how to get one.
        assert_eq!(
            end(gave_up(), Some("that needs a planning model.")),
            "Not done: that needs a planning model. (0 steps, 8.2 s)\n"
        );
        let question = "Which Anna do you mean?".into();
        assert_eq!(
            end(TaskOutcome::NeedsUser { question }, None),
            "Which Anna do you mean? (0 steps, 8.2 s)\n"
        );
        assert_eq!(
            end(TaskOutcome::Denied { turn: 1, step: 0 }, None),
            "Stopped at a step you did not approve. (0 steps, 8.2 s)\n"
        );
        let summary = String::new();
        assert_eq!(
            end(TaskOutcome::Done { summary }, None),
            "Done. (0 steps, 8.2 s)\n"
        );
        let unconfirmed = |summary: &str, p_done| TaskOutcome::Unconfirmed {
            summary: summary.into(),
            p_done,
        };
        assert_eq!(
            end(unconfirmed("Anna is in your contacts.", Some(0.1)), None),
            "Please check. The model says “Anna is in your contacts.”, but the screen does not \
             show it. (0 steps, 8.2 s)\n"
        );
        // It saw that by itself, and says what to look at.
        assert_eq!(
            end(unconfirmed("Please check that it was saved.", None), None),
            "Please check that it was saved. (0 steps, 8.2 s)\n"
        );
        let opened = "Firefox".into();
        assert_eq!(
            end(TaskOutcome::Unseen { opened }, None),
            "Firefox is open, but what it shows cannot be read. (0 steps, 8.2 s)\n"
        );
    }

    /// What the built-in rules did is told like any other step. That there
    /// is no such app is not: the request was about something else.
    #[tokio::test(start_paused = true)]
    async fn a_request_for_an_app_is_told_as_one_step_or_as_none() {
        let mut r = Rig::basic(SimConfig::default());
        r.start_frames();
        r.wait_frames(2).await;
        let (cfg, secrets) = (TaskConfig::default(), Args::new());
        let ask = async |request: &str| {
            let (tx, mut events) = mpsc::unbounded_channel();
            let task = Task {
                events: Some(tx),
                ..Task::new(&r.engine, &cfg, &secrets)
            };
            let mut report = task.run(request).await;
            drop(task);
            report.elapsed = Duration::from_millis(240);
            told(Style::plain(), |t| {
                while let Ok(e) = events.try_recv() {
                    t.event(&e).unwrap();
                }
                t.ended(&report, Some("that needs a planning model."))
                    .unwrap();
            })
        };
        assert_eq!(
            ask("open terminal").await,
            "  ✓ Opening terminal\nDone. (1 step, 0.2 s)\n"
        );
        assert_eq!(
            ask("open trip ideas").await,
            "Not done: no app here is called “trip ideas”. If it is something else, that needs \
             a planning model. (0 steps, 0.2 s)\n"
        );
    }

    /// The bar says only how it ended, so that has to say what went wrong.
    #[test]
    fn a_saved_task_and_a_rule_that_stopped_say_where_and_why() {
        let hangs = || PlatformError::Timeout("Finder does not answer".into());
        let drift = |check, error| {
            let mut r = report(TaskOutcome::GaveUp {
                reason: "playbook empty-the-trash stopped at step 1".into(),
            });
            r.playbook = Some(PlaybookRun {
                name: "empty-the-trash".into(),
                version: 1,
                trigger: "empty the trash".into(),
                skipped: None,
                replay: Some(Replay {
                    playbook: "empty-the-trash".into(),
                    version: 1,
                    outcome: ReplayOutcome::Drifted(Drift {
                        step: 0,
                        check,
                        error,
                        what: "open Finder".into(),
                        observation: None,
                    }),
                    batches: Vec::new(),
                    elapsed: Duration::ZERO,
                }),
            });
            r
        };
        let late = || StepError::Timeout {
            op: "open_app",
            ms: 5000,
        };
        assert_eq!(
            ending(&drift(false, hangs().into()), None),
            "stopped at step 1 (open Finder): Finder does not answer"
        );
        assert_eq!(
            ending(&drift(false, late()), None),
            "stopped at step 1 (open Finder): it took too long"
        );
        assert_eq!(
            ending(&drift(true, late()), None),
            "stopped after step 1 (open Finder): it took too long"
        );

        let by_rule = |error: StepError| {
            let mut r = report(TaskOutcome::Failed {
                error: error.to_string(),
            });
            r.instant = Some(InstantRun {
                rule: "open_app",
                batch: BatchResult {
                    id: "task-open_app".into(),
                    status: BatchStatus::Failed { step: 0, error },
                    steps: Vec::new(),
                    generation: 0,
                    delta: None,
                    observation: None,
                },
            });
            r
        };
        assert_eq!(
            ending(&by_rule(hangs().into()), None),
            "Finder does not answer"
        );

        // A planner took over, and what it says counts.
        let mut r = drift(false, late());
        r.outcome = TaskOutcome::Failed {
            error: "the planner timed out".into(),
        };
        assert_eq!(ending(&r, None), "the planner timed out");
    }

    /// How to set all of a time is for the model.
    #[test]
    fn a_part_of_a_time_says_only_what_it_takes() {
        let error = StepError::OnlyAPart {
            takes: "this takes AM or PM",
            whole: "Time".into(),
            example: "14:30",
        };
        let failed = StepOutcome::Failed { error };
        let said = told(Style::plain(), |t| {
            t.event(&step("set_value", "Filling in “AM/PM Time”", failed))
                .unwrap();
        });
        assert_eq!(said, "  ✗ Filling in “AM/PM Time”: this takes AM or PM\n");
    }

    #[test]
    fn a_long_error_is_cut() {
        let error = StepError::Tool("é".repeat(500));
        let said = told(Style::plain(), |t| {
            t.event(&step(
                "tool",
                "Using the shell tool",
                StepOutcome::Failed { error },
            ))
            .unwrap();
        });
        assert!(said.starts_with("  ✗ Using the shell tool: é") && said.ends_with("é…\n"));
        assert!(said.chars().count() < ERROR + 40, "{said}");
    }
}
