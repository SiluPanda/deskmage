//! Recording a task that went well as a playbook.

use std::collections::HashMap;
use std::sync::Arc;

use thiserror::Error;

use super::template::{Args, escape, form_encode, parameterize, percent_encode};
use super::{
    FORMAT, Field, MAX_PARAMS, Param, PlayStep, Playbook, StartsIn, Stats, action_strings,
    check_trigger, condition_strings, is_slug,
};
use crate::action::{Action, Batch, Condition, ElementQuerySpec, ExecMode, Target};
use crate::firewall::normalize::label_key;
use crate::firewall::{contains_card_number, known_secrets, secret_kind};
use crate::keys::{Key, Modifier};
use crate::runner::{ActedOn, BatchResult, StepOutcome};
use crate::snapshot::{Element, ElementSource, Role, Snapshot};

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum RecordError {
    #[error("nothing was done that a playbook could repeat")]
    Empty,
    #[error("{0:?} is not a playbook name: lowercase letters, digits and dashes")]
    BadName(String),
    #[error(
        "step {step} ({op}) acted on a spot with no name, text or description: a playbook \
         could not find it again"
    )]
    Unnamed { step: usize, op: &'static str },
    #[error("the task typed more than {MAX_PARAMS} different values")]
    TooManyParams,
    #[error(
        "step {step} wrote a text anew that was there already: a playbook would put the text of \
         that day back, whatever is there by then"
    )]
    OldText { step: usize },
    #[error(
        "a secret the task typed is also in a step that cannot hold a parameter (a tool's \
         arguments): the task is not recorded, so the secret is not written down"
    )]
    KeepsSecret,
    #[error("the recording is not a valid playbook: {0}")]
    Invalid(String),
}

#[derive(Clone, Debug)]
struct Taken {
    action: Action,
    acted_on: Option<ActedOn>,
    dropped_on: Option<ActedOn>,
}

#[derive(Clone, Debug)]
struct TakenBatch {
    mode: ExecMode,
    steps: Vec<Taken>,
    before: Option<Arc<Snapshot>>,
    after: Option<Arc<Snapshot>>,
}

/// A task being recorded: the steps it did, and the screen around each
/// batch.
#[derive(Clone, Debug)]
pub struct Recorder {
    goal: String,
    args: Args,
    batches: Vec<TakenBatch>,
    took_ms: Option<u64>,
}

/// A parameter found in the recording, with its value.
#[derive(Clone, Debug)]
struct Found {
    param: Param,
    value: String,
}

impl Recorder {
    /// Recording the task the user asked for in `goal`.
    pub fn new(goal: impl Into<String>) -> Self {
        Recorder {
            goal: goal.into(),
            args: Args::new(),
            batches: Vec::new(),
            took_ms: None,
        }
    }

    /// Values the task was given (when a playbook's replay is healed, its
    /// arguments): typed text equal to one becomes that parameter.
    pub fn with_args(mut self, args: Args) -> Self {
        self.args = args;
        self
    }

    /// How long the task took, end to end.
    pub fn took(&mut self, ms: u64) {
        self.took_ms = Some(ms);
    }

    /// A batch that ran: the steps it completed are recorded, with what
    /// they acted on. `before` and `after` are the screen around it: what
    /// appeared tells the replay what to wait for.
    pub fn batch(
        &mut self,
        batch: &Batch,
        result: &BatchResult,
        before: Option<Arc<Snapshot>>,
        after: Option<Arc<Snapshot>>,
    ) {
        if matches!(batch.mode, ExecMode::Guide | ExecMode::DryRun) {
            return;
        }
        let steps: Vec<Taken> = result
            .steps
            .iter()
            .filter(|r| r.outcome == StepOutcome::Done)
            .filter_map(|r| {
                let action = batch.actions.get(r.index)?;
                if matches!(action, Action::Observe {} | Action::Highlight { .. }) {
                    return None;
                }
                Some(Taken {
                    action: action.clone(),
                    acted_on: r.acted_on.as_deref().cloned(),
                    dropped_on: r.dropped_on.as_deref().cloned(),
                })
            })
            .collect();
        if !steps.is_empty() {
            self.batches.push(TakenBatch {
                mode: batch.mode,
                steps,
                before,
                after,
            });
        }
    }

    /// Steps recorded so far.
    pub fn steps(&self) -> usize {
        self.batches.iter().map(|b| b.steps.len()).sum()
    }

    /// The playbook.
    pub fn finish(self, name: &str) -> Result<Playbook, RecordError> {
        if !is_slug(name) {
            return Err(RecordError::BadName(name.to_string()));
        }
        let made = self.make(&[])?;
        let goal = made.goal;
        let triggers = if check_trigger(&goal).is_ok() {
            vec![goal.clone()]
        } else {
            Vec::new()
        };
        let secrets = made.secrets;
        let p = Playbook {
            format: FORMAT,
            name: name.to_string(),
            goal,
            triggers,
            params: made.params,
            starts_in: made.starts_in,
            mode: made.mode,
            steps: made.steps,
            version: 1,
            stats: Stats {
                recorded_unix: now_unix(),
                recorded_ms: self.took_ms,
                ..Stats::default()
            },
        };
        p.validate()
            .map_err(|e| RecordError::Invalid(e.to_string()))?;
        check_kept(&p, &secrets)?;
        Ok(p)
    }

    /// `base` healed: its first `keep` steps (the ones its replay got
    /// through), then what was recorded here. `failed_check`: the replay
    /// stopped at the check after the last kept step, which is dropped.
    pub fn heal(
        self,
        base: &Playbook,
        keep: usize,
        failed_check: bool,
    ) -> Result<Playbook, RecordError> {
        let keep = keep.min(base.steps.len());
        let made = self.make(&base.params)?;
        let mut steps: Vec<PlayStep> = base.steps[..keep].to_vec();
        if let Some(last) = steps.last_mut() {
            if failed_check {
                last.then.clear();
            }
            if let Some(lead) = made.lead
                && !last.then.contains(&lead)
            {
                last.then.push(lead);
            }
        }
        steps.extend(made.steps);
        let mut params = base.params.clone();
        for p in made.params {
            if !params.iter().any(|q| q.name == p.name) {
                params.push(p);
            }
        }
        let mode = most([base.mode, made.mode]);
        let mut stats = base.stats.clone();
        stats.healed += 1;
        let p = Playbook {
            params,
            mode,
            steps,
            version: base.version + 1,
            stats,
            ..base.clone()
        };
        p.validate()
            .map_err(|e| RecordError::Invalid(e.to_string()))?;
        check_kept(&p, &made.secrets)?;
        Ok(p)
    }

    fn make(&self, known: &[Param]) -> Result<Made, RecordError> {
        let flat: Vec<&Taken> = self.batches.iter().flat_map(|b| &b.steps).collect();
        if flat.is_empty() {
            return Err(RecordError::Empty);
        }
        let params = self.params(&flat, known)?;
        let mut by_len: Vec<&Found> = params.iter().collect();
        by_len.sort_by_key(|f| std::cmp::Reverse(f.value.chars().count()));
        let secrets: Vec<&str> = params
            .iter()
            .filter(|f| f.param.secret)
            .map(|f| f.value.as_str())
            .collect();
        let tpl = |raw: &str, kind: Field| template_of(raw, kind, &by_len);

        let checks = |mut cs: Vec<Condition>| -> Vec<Condition> {
            cs.retain(|c| !mentions(c, &secrets));
            for c in &mut cs {
                let mut fields = Vec::new();
                condition_strings(c, &mut fields);
                for (f, kind) in fields {
                    *f = tpl(f, kind);
                }
            }
            cs
        };

        let mut steps: Vec<PlayStep> = Vec::new();
        let mut last = None;
        for (bi, tb) in self.batches.iter().enumerate() {
            let at = steps.len();
            for t in &tb.steps {
                if let Some(text) = rewritten(t, last.replace(&t.action), tb.before.as_deref())
                    && !by_len.iter().any(|p| p.value == *text)
                {
                    return Err(RecordError::OldText { step: steps.len() });
                }
                let mut a = t.action.clone();
                let keep = selectors(&mut a, t).ok_or(RecordError::Unnamed {
                    step: steps.len(),
                    op: t.action.op_name(),
                })?;
                if !keep {
                    continue;
                }
                for (f, kind) in action_strings(&mut a) {
                    *f = tpl(f, kind);
                }
                // Typed text that is a parameter's value is that parameter.
                if let Action::Type { text: f, .. } | Action::SetValue { value: f, .. } = &mut a
                    && let Some(p) = by_len.iter().find(|p| match &t.action {
                        Action::Type { text, .. } => *text == p.value,
                        Action::SetValue { value, .. } => *value == p.value,
                        _ => false,
                    })
                {
                    *f = format!("{{{}}}", p.param.name);
                }
                steps.push(PlayStep::new(a));
            }
            if steps.len() == at {
                continue;
            }
            // What tells the replay the batch has done its work: what
            // appeared or went away, and the next batch's first target.
            let mut then = derive(tb.before.as_deref(), tb.after.as_deref());
            if let Some(next) = self.batches.get(bi + 1).and_then(first_wait)
                && !then.contains(&next)
            {
                then.push(next);
            }
            if let Some(last) = steps.last_mut() {
                last.then = checks(then);
            }
        }
        if steps.is_empty() {
            return Err(RecordError::Empty);
        }
        let lead = self
            .batches
            .first()
            .and_then(first_wait)
            .and_then(|c| checks(vec![c]).pop());

        // The goal, with its parameters as slots (secrets scrubbed).
        let mut goal = escape(&self.goal);
        for f in &by_len {
            goal = parameterize(&goal, &f.value, &f.param.name, !f.param.secret);
        }

        // Where it starts: the app the steps before it opens one act in.
        let opens = flat
            .iter()
            .position(|t| matches!(t.action, Action::OpenApp { .. } | Action::Navigate { .. }))
            .unwrap_or(flat.len());
        let before_opening = &flat[..opens];
        let starts_in = match before_opening.iter().find_map(|t| t.acted_on.as_ref()) {
            Some(a) => Some(StartsIn {
                app: a.app.clone(),
                bundle_id: a.bundle_id.clone(),
                host: a.url.as_deref().and_then(host),
            }),
            // Keys go to the app in front; tools and waits need none.
            None if before_opening.iter().any(|t| {
                matches!(
                    t.action,
                    Action::Key { .. } | Action::Type { .. } | Action::Scroll { .. }
                )
            }) =>
            {
                let snap = self.batches[0].before.as_deref();
                snap.and_then(|s| s.apps.first()).map(|(_, a)| StartsIn {
                    app: a.name.clone(),
                    bundle_id: a.bundle_id.clone(),
                    host: a.url.as_deref().and_then(host),
                })
            }
            None => None,
        }
        .filter(|s| !s.app.trim().is_empty());
        let mode = most(self.batches.iter().map(|b| b.mode));
        let secrets = secrets.iter().map(|s| (*s).to_string()).collect();
        Ok(Made {
            secrets,
            goal,
            params: params.into_iter().map(|f| f.param).collect(),
            starts_in,
            mode,
            steps,
            lead,
        })
    }

    /// Typed text that varies: what the request said, what the task was
    /// given, and secrets (which are never kept).
    fn params(&self, flat: &[&Taken], known: &[Param]) -> Result<Vec<Found>, RecordError> {
        let goal = escape(&self.goal);
        // Values that may vary, what each is (its field), and whether it is
        // a secret.
        let mut values: Vec<(String, String, bool)> = Vec::new();
        for t in flat {
            match &t.action {
                Action::Type { text: value, .. } | Action::SetValue { value, .. } => {
                    let secret = t.acted_on.as_ref().is_some_and(|a| a.secret)
                        || secret_kind(value).is_some()
                        || contains_card_number(value);
                    values.push((value.clone(), field_name(t.acted_on.as_ref()), secret));
                }
                // A secret an address carries (`?key=AIza…`) is one too:
                // asked for each time, never kept.
                Action::Navigate { url } => {
                    for (value, about) in url_secrets(url) {
                        values.push((value, about, true));
                    }
                }
                _ => {}
            }
        }
        let mut out: Vec<Found> = Vec::new();
        for (value, about, secret) in &values {
            let (value, secret) = (value, *secret);
            if value.trim().is_empty() || out.iter().any(|f| f.value == *value) {
                continue;
            }
            let given = self
                .args
                .iter()
                .find(|(_, v)| *v == value)
                .map(|(k, _)| k.clone());
            let in_goal = parameterize(&goal, value, "x", true) != goal;
            if !(secret || in_goal || given.is_some()) {
                continue;
            }
            let about = about.clone();
            let name = match given {
                Some(n) => n,
                None => {
                    let taken = |n: &str| {
                        out.iter().any(|f| f.param.name == n)
                            || known.iter().any(|p| p.name == n)
                            || self.args.contains_key(n)
                    };
                    unique(&slug_name(&about, secret), taken)
                }
            };
            let secret = secret || known.iter().any(|p| p.name == name && p.secret);
            out.push(Found {
                param: Param {
                    name,
                    about,
                    secret,
                    example: (!secret).then(|| value.clone()),
                },
                value: value.clone(),
            });
            if out.len() > MAX_PARAMS {
                return Err(RecordError::TooManyParams);
            }
        }
        Ok(out)
    }
}

/// What [`Recorder::make`] makes.
struct Made {
    /// The secrets' values, to check none is kept.
    secrets: Vec<String>,
    goal: String,
    params: Vec<Param>,
    starts_in: Option<StartsIn>,
    mode: ExecMode,
    steps: Vec<PlayStep>,
    /// What to wait for before the first step (for a healed playbook).
    lead: Option<Condition>,
}

/// The last line of defense: no secret of four characters or more is
/// anywhere in what is written down, as typed or URL-encoded (shorter
/// ones would match by chance; they are slots wherever text can hold
/// one). Nor is anything that looks like a secret and was never a
/// parameter: a key or token known by its form in any text (a request, a
/// tool's call), a secret an address carries, a private key or a card
/// number in a tool's call.
fn check_kept(p: &Playbook, secrets: &[String]) -> Result<(), RecordError> {
    let mut kept = p.clone();
    kept.stats = Stats::default();
    let json = serde_json::to_string(&kept).unwrap_or_default();
    for s in secrets.iter().filter(|s| s.chars().count() >= 4) {
        let quoted = serde_json::to_string(s).unwrap_or_default();
        let inner = &quoted[1..quoted.len().saturating_sub(1).max(1)];
        let encoded = [percent_encode(s), form_encode(s)];
        if json.contains(inner)
            || encoded.iter().any(|e| json.contains(e.as_str()))
            || super::template::find_ci(&json, s).is_some()
        {
            return Err(RecordError::KeepsSecret);
        }
    }
    let value = serde_json::to_value(&kept).unwrap_or_default();
    if strings_of(&value)
        .iter()
        .any(|s| !known_secrets(s).is_empty() || !url_secrets(s).is_empty())
    {
        return Err(RecordError::KeepsSecret);
    }
    for step in &kept.steps {
        if let Action::Tool { tool } = &step.action {
            let call = serde_json::to_value(tool).unwrap_or_default();
            let private_key = |s: &str| s.contains("-----BEGIN") && s.contains("PRIVATE KEY");
            if strings_of(&call)
                .iter()
                .any(|s| private_key(s) || contains_card_number(s))
            {
                return Err(RecordError::KeepsSecret);
            }
        }
    }
    Ok(())
}

/// Every string in `v`.
fn strings_of(v: &serde_json::Value) -> Vec<&str> {
    match v {
        serde_json::Value::String(s) => vec![s.as_str()],
        serde_json::Value::Array(a) => a.iter().flat_map(strings_of).collect(),
        serde_json::Value::Object(o) => o.values().flat_map(strings_of).collect(),
        _ => Vec::new(),
    }
}

/// The secrets an address carries, and what each is: keys and tokens
/// known by their form anywhere in it, and the values of query or
/// fragment parameters named for one (`access_token=`, `api_key=`,
/// `sig=`) that look like one (12 or more characters, letters and
/// digits). A slot (`{name}`) is none.
pub(super) fn url_secrets(url: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = known_secrets(url)
        .into_iter()
        .map(|(v, kind)| (v, kind.to_string()))
        .collect();
    let Ok(u) = url::Url::parse(url) else {
        return out;
    };
    let named_secret = |name: &str| {
        const WORDS: &[&str] = &[
            "key",
            "apikey",
            "token",
            "secret",
            "password",
            "passwd",
            "pwd",
            "pass",
            "auth",
            "authorization",
            "signature",
            "sig",
            "session",
            "sessionid",
            "credential",
            "credentials",
            "otp",
        ];
        let lower = name.to_ascii_lowercase();
        let compact: String = lower.chars().filter(char::is_ascii_alphanumeric).collect();
        lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| WORDS.contains(&w))
            || [
                "key",
                "token",
                "secret",
                "password",
                "signature",
                "sessionid",
            ]
            .iter()
            .any(|w| compact.ends_with(w))
    };
    let looks_like_one = |v: &str| {
        v.chars().count() >= 12
            && v.chars().any(|c| c.is_ascii_digit())
            && v.chars().any(|c| c.is_ascii_alphabetic())
            && !v.contains('{')
    };
    let pairs = u.query_pairs().chain(
        u.fragment()
            .into_iter()
            .flat_map(|f| url::form_urlencoded::parse(f.as_bytes())),
    );
    for (name, value) in pairs {
        if named_secret(&name) && looks_like_one(&value) && !out.iter().any(|(v, _)| *v == *value) {
            out.push((value.into_owned(), name.into_owned()));
        }
    }
    out
}

/// The mode for steps that ran in `modes`: the one that may do the most.
fn most(modes: impl IntoIterator<Item = ExecMode>) -> ExecMode {
    let may = |m: &ExecMode| match m {
        ExecMode::Drive => 2,
        ExecMode::Auto => 1,
        _ => 0,
    };
    let most = modes.into_iter().max_by_key(may);
    most.unwrap_or_default()
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `raw` as a template: its parameters' values as slots. A field that is
/// a value is its slot. Other text gets a slot where a value of three
/// characters or more is a whole word, and a secret's wherever it is. In a
/// URL, values are looked for percent- or form-encoded.
fn template_of(raw: &str, kind: Field, by_len: &[&Found]) -> String {
    if kind == Field::Text
        && let Some(f) = by_len
            .iter()
            .find(|f| f.value == raw && (f.param.secret || f.value.chars().count() >= 3))
    {
        return format!("{{{}}}", f.param.name);
    }
    let mut s = escape(raw);
    for f in by_len {
        let forms = match kind {
            Field::Text => vec![f.value.clone()],
            Field::Url => {
                let mut v = vec![percent_encode(&f.value), form_encode(&f.value)];
                // A secret found in an address is there as written.
                if f.param.secret {
                    v.push(f.value.clone());
                }
                v.sort();
                v.dedup();
                v
            }
        };
        for form in forms {
            if f.param.secret {
                s = parameterize(&s, &form, &f.param.name, false);
            } else if f.value.chars().count() >= 3 {
                s = parameterize(&s, &form, &f.param.name, true);
            }
        }
    }
    s
}

/// Whether a check mentions one of `secrets`.
fn mentions(c: &Condition, secrets: &[&str]) -> bool {
    let mut c = c.clone();
    let mut fields = Vec::new();
    condition_strings(&mut c, &mut fields);
    fields.iter().any(|(f, _)| {
        secrets
            .iter()
            .any(|s| super::template::find_ci(f, s).is_some() || f.contains(s))
    })
}

/// The name of what text was typed into.
fn field_name(a: Option<&ActedOn>) -> String {
    a.map(|a| a.label.trim())
        .filter(|l| !l.is_empty())
        .unwrap_or("text")
        .to_string()
}

/// A parameter name from a field's name.
fn slug_name(about: &str, secret: bool) -> String {
    let mut s = String::new();
    for w in about
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        if !s.is_empty() {
            s.push('_');
        }
        s.push_str(&w.to_ascii_lowercase());
        if s.len() >= 24 {
            break;
        }
    }
    s.truncate(24);
    let s = s.trim_end_matches('_').to_string();
    if s.starts_with(|c: char| c.is_ascii_lowercase()) {
        s
    } else if secret {
        "secret".into()
    } else {
        "text".into()
    }
}

fn unique(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}_{n}"))
        .find(|n| !taken(n))
        .expect("an unused name")
}

/// The host of a URL as hosts are compared (the firewall's reading: a
/// browser's parse, lowercase, without the DNS root's trailing dot).
pub(super) fn host(url: &str) -> Option<String> {
    crate::firewall::url_host(url)
}

/// The selector a target is kept as: the name it was found by (and its
/// role and app), and a description that quotes it for when no element
/// has it. `None` when nothing names it.
fn selector(given: &Target, acted: Option<&ActedOn>) -> Option<Target> {
    let labelled = acted.filter(|a| !a.label.trim().is_empty());
    let (label, role) = match (labelled, acted) {
        (Some(a), _) => (Some(a.label.trim().to_string()), a.role.clone()),
        (None, Some(a)) => (a.recognized.clone(), None),
        (None, None) => (given.label.clone(), given.role.clone()),
    };
    let hint = given
        .vla_hint
        .clone()
        .or_else(|| acted.and_then(|a| a.described.clone()))
        .or_else(|| label.as_deref().map(|l| describe(l, role.as_deref())));
    if label.is_none() && hint.is_none() {
        return None;
    }
    let app = labelled
        .filter(|a| a.source != ElementSource::Cdp)
        .map(|a| a.bundle_id.clone().unwrap_or_else(|| a.app.clone()))
        .filter(|a| !a.trim().is_empty());
    Some(Target {
        element: None,
        label,
        role,
        point: None,
        vla_hint: hint,
        app,
    })
}

/// "the “Export” button": what a grounding model, or text recognition,
/// looks for when no element is named so.
fn describe(label: &str, role: Option<&str>) -> String {
    let label: String = label.chars().take(200).collect();
    match role.map(|r| r.replace('_', " ")) {
        Some(r) if !r.is_empty() && r != "other" => format!("the “{label}” {r}"),
        _ => format!("“{label}”"),
    }
}

/// What `t` wrote in the place of a text of several lines that was there, on
/// the screen `before` it or else by the looks of the new one. `last` is the
/// step that came before.
fn rewritten<'a>(
    t: &'a Taken,
    last: Option<&Action>,
    before: Option<&Snapshot>,
) -> Option<&'a String> {
    let all_chosen = matches!(last, Some(Action::Key { combo, .. })
        if combo.key == Key::Char('a')
            && (combo.mods.contains(Modifier::Command) || combo.mods.contains(Modifier::Control)));
    let new = match &t.action {
        Action::SetValue { value, .. } => value,
        Action::Type {
            text, clear_first, ..
        } if *clear_first || all_chosen => text,
        _ => return None,
    };
    let is = |e: &&Element| {
        let on = t.acted_on.as_ref();
        on.is_some_and(|on| on.role.as_deref() == Some(e.role.as_str()) && on.label == e.label)
    };
    let was: Vec<&Element> = before.map_or(Vec::new(), |s| s.elements.iter().filter(is).collect());
    let lines = |s: &str| s.trim().contains('\n');
    let text = match &was[..] {
        [] => lines(new),
        was => was.iter().any(|e| e.value.as_deref().is_some_and(lines)),
    };
    text.then_some(new)
}

/// Replace a recorded step's targets by selectors. `None` when one has
/// nothing to name it by; `Some(false)` when nothing is left of the step
/// (a wait for targets nothing names).
fn selectors(a: &mut Action, t: &Taken) -> Option<bool> {
    let main = |given: &mut Target, acted: Option<&ActedOn>| -> Option<()> {
        *given = selector(given, acted)?;
        Some(())
    };
    match a {
        Action::Click { target, .. }
        | Action::FocusOrClick { target }
        | Action::Press { target }
        | Action::Focus { target }
        | Action::SetValue { target, .. }
        | Action::Highlight { target, .. } => main(target, t.acted_on.as_ref())?,
        Action::Type { target, .. }
        | Action::Key { target, .. }
        | Action::Scroll { target, .. } => {
            if let Some(target) = target {
                main(target, t.acted_on.as_ref())?;
            }
        }
        Action::Drag { from, to, .. } => {
            main(from, t.acted_on.as_ref())?;
            main(to, t.dropped_on.as_ref())?;
        }
        Action::WaitFor { any, all, .. } | Action::Expect { any, all, .. } => {
            // A condition whose target nothing names cannot be checked
            // again: it is left out.
            for cs in [&mut *any, &mut *all] {
                cs.retain_mut(|c| match c {
                    Condition::ValueEquals(v) => {
                        selector(&v.target, None).map(|s| v.target = s).is_some()
                    }
                    Condition::Focused(target) => {
                        selector(target, None).map(|s| *target = s).is_some()
                    }
                    _ => true,
                });
            }
            if any.is_empty() && all.is_empty() {
                return Some(false);
            }
        }
        Action::Navigate { .. }
        | Action::OpenApp { .. }
        | Action::Mute { .. }
        | Action::Observe {}
        | Action::Tool { .. } => {}
    }
    Some(true)
}

/// What to wait for before a batch's first step: its target, when an
/// element was found under that name.
fn first_wait(b: &TakenBatch) -> Option<Condition> {
    let first = b.steps.first()?;
    first.action.target()?;
    let a = first.acted_on.as_ref()?;
    let label = a.label.trim();
    if label.is_empty() || a.role.is_none() {
        return None;
    }
    Some(Condition::ElementExists(ElementQuerySpec {
        label: Some(label.to_string()),
        role: a.role.clone(),
        exact: true,
    }))
}

/// What shows that a batch did its work: the page's host, if it changed,
/// and the most telling element that appeared (or else went away).
fn derive(before: Option<&Snapshot>, after: Option<&Snapshot>) -> Vec<Condition> {
    let Some(after) = after else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let host_of = |s: &Snapshot| {
        s.apps
            .iter()
            .find_map(|(_, a)| a.url.as_deref().and_then(host))
    };
    if let Some(h) = host_of(after)
        && before.and_then(host_of).as_ref() != Some(&h)
    {
        out.push(Condition::UrlContains(h));
    }
    if let Some(before) = before {
        let spec = |e: &Element| ElementQuerySpec {
            label: Some(e.label.trim().to_string()),
            role: Some(e.role.as_str().to_string()),
            exact: true,
        };
        if let Some(e) = notable(after, before, appears) {
            out.push(Condition::ElementExists(spec(e)));
        } else if let Some(e) = notable(before, after, goes) {
            out.push(Condition::ElementGone(spec(e)));
        }
    }
    out
}

/// How telling an element of a role is when it appears: lower is more.
/// Only the structure of an app counts. Rows, links and text show content,
/// which a replay with other values changes.
fn appears(r: &Role) -> Option<u8> {
    Some(match r {
        Role::Dialog => 0,
        Role::Window => 1,
        Role::Button => 2,
        Role::TextField | Role::SearchField | Role::TextArea => 3,
        Role::Tab | Role::MenuItem | Role::CheckBox | Role::RadioButton | Role::PopUpButton => 4,
        Role::Heading => 5,
        _ => return None,
    })
}

/// What going away tells: a dialog or window closed.
fn goes(r: &Role) -> Option<u8> {
    Some(match r {
        Role::Dialog => 0,
        Role::Window => 1,
        _ => return None,
    })
}

/// The most telling element of `a` that `b` does not have: named (with no
/// digits, which change on their own: counts, times), and the only one of
/// its role and name in `a`.
fn notable<'a>(
    a: &'a Snapshot,
    b: &Snapshot,
    rank: fn(&Role) -> Option<u8>,
) -> Option<&'a Element> {
    let counts = |s: &Snapshot| {
        let mut m: HashMap<(Role, String), usize> = HashMap::new();
        for e in &s.elements {
            *m.entry((e.role.clone(), label_key(&e.label))).or_default() += 1;
        }
        m
    };
    let (in_a, in_b) = (counts(a), counts(b));
    a.elements
        .iter()
        .filter(|e| {
            let l = e.label.trim();
            !l.is_empty() && l.chars().count() <= 80 && !l.chars().any(|c| c.is_ascii_digit())
        })
        .filter_map(|e| rank(&e.role).map(|r| (r, e)))
        .filter(|(_, e)| {
            let k = (e.role.clone(), label_key(&e.label));
            in_a.get(&k) == Some(&1) && !in_b.contains_key(&k)
        })
        .min_by_key(|(r, _)| *r)
        .map(|(_, e)| e)
}
