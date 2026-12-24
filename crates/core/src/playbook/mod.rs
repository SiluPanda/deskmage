//! Compiled playbooks ("muscle memory").
//!
//! A task that went well is kept as a playbook: its steps, with every
//! target kept as names and descriptions instead of refs or points, the
//! text that varies as parameters, and what must hold after each batch.
//! Asked for again, it is replayed at the speed of the machine, with no
//! model in the loop.
//!
//! * **Through the firewall, every time.** A replay is ordinary batches
//!   run by the engine: each step is classified again, Red steps wait for
//!   the user, and the decision gate checks Yellow ones. A playbook cannot
//!   say a step is safe: the format has no field for it, and unknown
//!   fields are refused.
//! * **Found again by name.** A target is kept as its label and role (in
//!   the accessibility tree or the page), the app it is in, and a
//!   description that quotes the label. When no element has the name, the
//!   grounding model and then on-device text recognition look for it.
//! * **Secrets never kept.** Text typed into a password, one-time-code or
//!   card field, or that looks like a key or a card number, becomes a
//!   secret parameter: it is asked for each time, and never written down.
//! * **Drift is handed back.** A target that is gone, or a check that
//!   fails, stops the replay there, with what went wrong and a fresh look
//!   at the screen, for the planner to finish the task and the playbook to
//!   be healed.

mod record;
mod replay;
mod store;
pub mod template;
mod trigger;

#[cfg(test)]
mod tests;

pub use record::{RecordError, Recorder};
pub use replay::{Drift, Replay, ReplayError, ReplayOutcome, replay};
pub use store::{Found, PlaybookStore, StoreError};
pub use template::Args;
pub use trigger::{check_trigger, match_trigger};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::action::{
    Action, Batch, Condition, ExecMode, MAX_BATCH_LEN, MAX_LABEL_LEN, MAX_TEXT_LEN, MAX_TIMEOUT_MS,
    Target,
};

/// The file format this version reads and writes.
pub const FORMAT: u32 = 1;
pub const MAX_STEPS: usize = 512;
pub const MAX_PARAMS: usize = 16;
pub const MAX_TRIGGERS: usize = 16;
pub const MAX_GOAL: usize = 1_000;
/// How long the check after a batch waits for the screen, by default.
pub const DEFAULT_WITHIN_MS: u32 = 5_000;

/// A recorded task.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Playbook {
    /// The file format ([`FORMAT`]).
    pub format: u32,
    /// Lowercase letters, digits and dashes: its file name.
    pub name: String,
    /// What it does, with its parameters as `{name}`.
    pub goal: String,
    /// Requests that run it, with parameters as words of their own
    /// (`search wikipedia for {topic}`). With none, it runs only by name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub triggers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<Param>,
    /// Where it starts. Absent when its first step opens the app or page
    /// itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starts_in: Option<StartsIn>,
    pub mode: ExecMode,
    pub steps: Vec<PlayStep>,
    /// 1 when recorded, one more each time it is healed.
    pub version: u32,
    #[serde(default)]
    pub stats: Stats,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Param {
    pub name: String,
    /// What it is: the field it was typed into.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub about: String,
    /// A password, code, key or card number: asked for each time, never
    /// kept.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
    /// The value it was recorded with (never a secret's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub example: Option<String>,
}

/// The app (and page) a playbook starts in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartsIn {
    pub app: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    /// For a page: its host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

/// One step: an action, with its targets as names, and what must hold
/// after it before the next step runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlayStep {
    pub action: Action,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub then: Vec<Condition>,
    #[serde(default = "default_within", skip_serializing_if = "is_default_within")]
    pub within_ms: u32,
}

fn default_within() -> u32 {
    DEFAULT_WITHIN_MS
}

fn is_default_within(ms: &u32) -> bool {
    *ms == DEFAULT_WITHIN_MS
}

impl PlayStep {
    pub fn new(action: Action) -> Self {
        PlayStep {
            action,
            then: Vec::new(),
            within_ms: DEFAULT_WITHIN_MS,
        }
    }

    /// A line about the step (templates as they are: never a secret).
    pub fn summary(&self) -> String {
        let t = |t: &Target| {
            let mut s = match (&t.label, &t.vla_hint) {
                (Some(l), _) => format!("“{l}”"),
                (None, Some(h)) => h.clone(),
                (None, None) => "?".into(),
            };
            if let Some(r) = &t.role {
                s.push_str(&format!(" ({r})"));
            }
            s
        };
        let a = &self.action;
        let what = match a {
            Action::Type { text, .. } => format!("type {}", clip(text, 60)),
            Action::SetValue { target, value } => {
                format!("set {} to {}", t(target), clip(value, 60))
            }
            Action::Key { combo, .. } => format!("press {combo}"),
            Action::Navigate { url } => format!("go to {}", clip(url, 80)),
            Action::OpenApp { name } => format!("open {name}"),
            Action::Drag { from, to, .. } => format!("drag {} to {}", t(from), t(to)),
            Action::Tool { tool } => format!("the {} tool", tool.name()),
            a => match a.target() {
                Some(target) => format!("{} {}", a.op_name(), t(target)),
                None => a.op_name().to_string(),
            },
        };
        what.replace('_', " ")
    }
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut c: String = s.chars().take(max).collect();
        c.push('…');
        c
    }
}

/// How a playbook has done.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stats {
    /// When it was recorded (seconds since 1970).
    #[serde(default)]
    pub recorded_unix: u64,
    /// How long the recorded task took, planner included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_ms: Option<u64>,
    #[serde(default)]
    pub runs: u32,
    #[serde(default)]
    pub completed: u32,
    #[serde(default)]
    pub drifted: u32,
    #[serde(default)]
    pub healed: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_unix: Option<u64>,
    /// How long its last complete replay took.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_replay_ms: Option<f64>,
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[error("{0}")]
pub struct PlaybookError(pub String);

/// Whether `s` can name a playbook (and its file).
pub fn is_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// A name for a playbook from its goal: `export-the-deck-as-a-pdf`.
pub fn slug_of(s: &str) -> String {
    let mut out = String::new();
    for w in s
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        if out.len() + w.len() + 1 > 48 {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(&w.to_ascii_lowercase());
    }
    if out.is_empty() {
        "playbook".into()
    } else {
        out
    }
}

/// What kind of text a templated field holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Field {
    Text,
    /// Values are percent-encoded into it.
    Url,
}

fn target_strings<'a>(t: &'a mut Target, out: &mut Vec<(&'a mut String, Field)>) {
    if let Some(l) = &mut t.label {
        out.push((l, Field::Text));
    }
    if let Some(h) = &mut t.vla_hint {
        out.push((h, Field::Text));
    }
}

fn condition_strings<'a>(c: &'a mut Condition, out: &mut Vec<(&'a mut String, Field)>) {
    match c {
        Condition::ElementExists(q) | Condition::ElementGone(q) => {
            if let Some(l) = &mut q.label {
                out.push((l, Field::Text));
            }
        }
        Condition::ValueEquals(v) => {
            target_strings(&mut v.target, out);
            out.push((&mut v.value, Field::Text));
        }
        Condition::Focused(t) => target_strings(t, out),
        Condition::TitleContains(s) => out.push((s, Field::Text)),
        Condition::UrlContains(s) => out.push((s, Field::Url)),
        Condition::AxChanged(_) | Condition::FrameDiffPct(_) | Condition::UiSettled(_) => {}
    }
}

/// The fields of an action that are templates in a playbook.
pub(crate) fn action_strings(a: &mut Action) -> Vec<(&mut String, Field)> {
    let mut out = Vec::new();
    match a {
        Action::Click { target, .. }
        | Action::FocusOrClick { target }
        | Action::Press { target }
        | Action::Focus { target }
        | Action::Highlight { target, .. } => target_strings(target, &mut out),
        Action::SetValue { target, value } => {
            target_strings(target, &mut out);
            out.push((value, Field::Text));
        }
        Action::Type { text, target, .. } => {
            out.push((text, Field::Text));
            if let Some(t) = target {
                target_strings(t, &mut out);
            }
        }
        Action::Key { target, .. } | Action::Scroll { target, .. } => {
            if let Some(t) = target {
                target_strings(t, &mut out);
            }
        }
        Action::Drag { from, to, .. } => {
            target_strings(from, &mut out);
            target_strings(to, &mut out);
        }
        Action::WaitFor { any, all, .. } | Action::Expect { any, all, .. } => {
            for c in any.iter_mut().chain(all.iter_mut()) {
                condition_strings(c, &mut out);
            }
        }
        Action::Navigate { url } => out.push((url, Field::Url)),
        Action::OpenApp { .. } | Action::Mute { .. } | Action::Observe {} | Action::Tool { .. } => {
        }
    }
    out
}

/// Every target of an action, conditions' included.
pub(crate) fn action_targets(a: &mut Action) -> Vec<&mut Target> {
    let mut out = Vec::new();
    match a {
        Action::Click { target, .. }
        | Action::FocusOrClick { target }
        | Action::Press { target }
        | Action::Focus { target }
        | Action::SetValue { target, .. }
        | Action::Highlight { target, .. } => out.push(target),
        Action::Type { target, .. }
        | Action::Key { target, .. }
        | Action::Scroll { target, .. } => {
            if let Some(t) = target {
                out.push(t);
            }
        }
        Action::Drag { from, to, .. } => {
            out.push(from);
            out.push(to);
        }
        Action::WaitFor { any, all, .. } | Action::Expect { any, all, .. } => {
            out.extend(condition_targets(any));
            out.extend(condition_targets(all));
        }
        Action::Navigate { .. }
        | Action::OpenApp { .. }
        | Action::Mute { .. }
        | Action::Observe {}
        | Action::Tool { .. } => {}
    }
    out
}

fn condition_targets(cs: &mut [Condition]) -> Vec<&mut Target> {
    let mut out = Vec::new();
    for c in cs {
        match c {
            Condition::ValueEquals(v) => out.push(&mut v.target),
            Condition::Focused(t) => out.push(t),
            _ => {}
        }
    }
    out
}

/// A playbook, made ready to run: its batches, and where each of their
/// actions comes from.
#[derive(Clone, Debug)]
pub struct Compiled {
    pub batches: Vec<Batch>,
    /// For each batch, for each action: the playbook step, and whether it
    /// is that step's check.
    pub origin: Vec<Vec<(usize, bool)>>,
}

impl Playbook {
    fn param(&self, name: &str) -> Option<&Param> {
        self.params.iter().find(|p| p.name == name)
    }

    /// Check everything a replay relies on. A file that fails is never
    /// run.
    pub fn validate(&self) -> Result<(), PlaybookError> {
        let bad = |m: String| Err(PlaybookError(m));
        if self.format != FORMAT {
            return bad(format!(
                "format {} is not one this version reads ({FORMAT})",
                self.format
            ));
        }
        if !is_slug(&self.name) {
            return bad(format!(
                "{:?} is not a playbook name: lowercase letters, digits and dashes",
                self.name
            ));
        }
        if self.version == 0 {
            return bad("version starts at 1".into());
        }
        if !matches!(
            self.mode,
            ExecMode::Background | ExecMode::Drive | ExecMode::Auto
        ) {
            return bad("a playbook runs in background, drive or auto mode".into());
        }
        if self.params.len() > MAX_PARAMS {
            return bad(format!("more than {MAX_PARAMS} parameters"));
        }
        for (i, p) in self.params.iter().enumerate() {
            if !template::is_name(&p.name) {
                return bad(format!(
                    "{:?} is not a parameter name: lowercase letters, digits and `_`, from a letter",
                    p.name
                ));
            }
            if self.params[..i].iter().any(|q| q.name == p.name) {
                return bad(format!("{{{}}} is declared twice", p.name));
            }
            if p.secret && p.example.is_some() {
                return bad(format!(
                    "{{{}}} is a secret: its value is never kept",
                    p.name
                ));
            }
            if p.about.len() > MAX_LABEL_LEN
                || p.example.as_ref().is_some_and(|e| e.len() > MAX_TEXT_LEN)
            {
                return bad(format!("{{{}}}: too long", p.name));
            }
        }
        let declared = |s: &str, what: &str| -> Result<(), PlaybookError> {
            for n in template::slots(s).map_err(|e| PlaybookError(format!("{what}: {e}")))? {
                if self.param(n).is_none() {
                    return Err(PlaybookError(format!(
                        "{what}: {{{n}}} is not a declared parameter"
                    )));
                }
            }
            Ok(())
        };
        if self.goal.trim().is_empty() || self.goal.len() > MAX_GOAL {
            return bad(format!("the goal must be 1 to {MAX_GOAL} bytes"));
        }
        declared(&self.goal, "goal")?;
        if self.triggers.len() > MAX_TRIGGERS {
            return bad(format!("more than {MAX_TRIGGERS} triggers"));
        }
        for t in &self.triggers {
            check_trigger(t).map_err(|e| PlaybookError(format!("trigger {t:?}: {e}")))?;
            declared(t, &format!("trigger {t:?}"))?;
        }
        if self.steps.is_empty() || self.steps.len() > MAX_STEPS {
            return bad(format!("a playbook has 1 to {MAX_STEPS} steps"));
        }
        let sample: Args = self
            .params
            .iter()
            .map(|p| (p.name.clone(), p.name.clone()))
            .collect();
        for (i, s) in self.steps.iter().enumerate() {
            let at = |e: String| PlaybookError(format!("step {i}: {e}"));
            if matches!(s.action, Action::Observe {} | Action::Highlight { .. }) {
                return Err(at(format!(
                    "{} has no place in a playbook",
                    s.action.op_name()
                )));
            }
            let mut a = s.action.clone();
            for t in action_targets(&mut a) {
                if t.element.is_some() || t.point.is_some() {
                    return Err(at("refs and points belong to one screen: a playbook \
                                   finds its targets by name or description"
                        .into()));
                }
            }
            let mut then = s.then.clone();
            for t in condition_targets(&mut then) {
                if t.element.is_some() || t.point.is_some() {
                    return Err(at("a check finds its targets by name".into()));
                }
            }
            for (f, _) in action_strings(&mut a) {
                declared(f, &format!("step {i}"))?;
            }
            for c in &mut then {
                let mut fields = Vec::new();
                condition_strings(c, &mut fields);
                for (f, _) in fields {
                    declared(f, &format!("step {i}"))?;
                }
            }
            if s.within_ms == 0 || s.within_ms > MAX_TIMEOUT_MS {
                return Err(at(format!("within_ms must be 1..={MAX_TIMEOUT_MS}")));
            }
            // Filled with sample values, it must be a valid batch.
            let (filled, check) = fill_step(s, &sample).map_err(|e| at(e.to_string()))?;
            let mut actions = vec![filled];
            actions.extend(check);
            Batch {
                id: None,
                mode: self.mode,
                actions,
            }
            .validate()
            .map_err(|e| at(e.to_string()))?;
        }
        Ok(())
    }

    /// The batches to run, with `args` filled in.
    pub fn compile(&self, args: &Args) -> Result<Compiled, ReplayError> {
        self.validate()
            .map_err(|e| ReplayError::Invalid(e.to_string()))?;
        for p in &self.params {
            if args.get(&p.name).is_none_or(|v| v.is_empty()) {
                return Err(ReplayError::MissingParam(p.name.clone()));
            }
        }
        if let Some(k) = args.keys().find(|k| self.param(k).is_none()) {
            return Err(ReplayError::UnknownParam(k.clone()));
        }
        let mut batches: Vec<Batch> = Vec::new();
        let mut origin: Vec<Vec<(usize, bool)>> = Vec::new();
        for (i, s) in self.steps.iter().enumerate() {
            let (action, check) = fill_step(s, args).map_err(|e| ReplayError::Step {
                step: i,
                error: e.to_string(),
            })?;
            let n = 1 + usize::from(check.is_some());
            if batches
                .last()
                .is_none_or(|b| b.actions.len() + n > MAX_BATCH_LEN)
            {
                batches.push(Batch {
                    id: Some(format!("{}#{}", self.name, batches.len())),
                    mode: self.mode,
                    actions: Vec::new(),
                });
                origin.push(Vec::new());
            }
            let (b, o) = (
                batches.last_mut().expect("pushed"),
                origin.last_mut().expect("pushed"),
            );
            b.actions.push(action);
            o.push((i, false));
            if let Some(c) = check {
                b.actions.push(c);
                o.push((i, true));
            }
        }
        for (i, b) in batches.iter().enumerate() {
            b.validate().map_err(|e| ReplayError::Step {
                step: origin[i].first().map_or(0, |o| o.0),
                error: e.to_string(),
            })?;
        }
        Ok(Compiled { batches, origin })
    }
}

/// A step's action and check, with `args` filled in.
fn fill_step(s: &PlayStep, args: &Args) -> Result<(Action, Option<Action>), PlaybookError> {
    let fill_all = |fields: Vec<(&mut String, Field)>| -> Result<(), PlaybookError> {
        for (f, kind) in fields {
            *f = template::fill(f, args, kind == Field::Url)
                .map_err(|e| PlaybookError(e.to_string()))?;
        }
        Ok(())
    };
    let mut action = s.action.clone();
    fill_all(action_strings(&mut action))?;
    let check = if s.then.is_empty() {
        None
    } else {
        let mut all = s.then.clone();
        let mut fields = Vec::new();
        for c in &mut all {
            condition_strings(c, &mut fields);
        }
        fill_all(fields)?;
        Some(Action::Expect {
            any: Vec::new(),
            all,
            timeout_ms: s.within_ms,
        })
    };
    Ok((action, check))
}
