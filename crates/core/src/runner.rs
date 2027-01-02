//! Micro-batch runner.
//!
//! For every step the runner:
//!
//! 1. resolves the target against **live** state — a token must resolve in
//!    the current generation, not be invalidated, and still match its
//!    snapshot role/frame/label when re-read (otherwise the batch diverges);
//!    a label target is looked up in the snapshot, re-observed once if
//!    missing, and must be unambiguous;
//! 2. classifies the action with the deterministic [`Firewall`] using the
//!    live element, app, URL, focused field and terminal line;
//! 3. for Red, pauses on the human [`ConfirmationGate`]; the approval must
//!    carry this request's id and fingerprint, and the target is re-read and
//!    re-fingerprinted before dispatch;
//! 4. waits while the human has the pointer (Drive mode), then dispatches
//!    through [`SafeInput`] (fusible, tracked) or a semantic backend op;
//! 5. synchronizes on events only: AX/CDP notifications and frame-diff
//!    settle, each with an explicit deadline. There are no blind sleeps; the
//!    only timer that is not a deadline is the 120 Hz drag-motion pacing.
//!
//! Any divergence stops the batch and returns a fresh observation plus the
//! delta from the batch's starting snapshot so the planner can re-plan.

mod controls;
mod forms;
mod moves;
mod rows;

pub use controls::are_a_date;
pub use forms::{FormCheck, page_or_dialog};

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize, Serializer};
use thiserror::Error;
use tokio::sync::{broadcast, mpsc};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::action::{
    Action, Batch, Condition, ElementQuerySpec, ExecMode, MAX_BATCH_LEN, PointSpec, Target,
    check_action_mode,
};
use crate::aim::{AimCalibration, AimHow, AimReport, ScreenKey, pick_by_aim};
use crate::decide::{Choice, DecisionGate, Question, QuestionKind};
use crate::events::{EventRouter, UiEvent, UiEventKind};
use crate::firewall::loss::{self, Loss};
use crate::firewall::normalize::label_key;
use crate::firewall::{
    ActionContext, ElementInfo, Firewall, RiskTier, Sending, TerminalLine, Verdict,
    answers_for_a_person, breaks_with_shift, is_calculator, is_terminal, presses_return,
};
use crate::frame::{BusyConfig, FrameDiffConfig, FramePipeline, TileSet};
use crate::gate::{
    ApprovalProof, ConfirmationGate, ConfirmationRequest, Fingerprint, HumanDecision, Scene,
    TargetIdentity,
};
use crate::geometry::{NormPoint, Point, Rect};
use crate::ground::{self, GroundError, Grounder};
use crate::input::{InputError, SafeInput};
use crate::keys::{Key, KeyCombo, Modifier, Modifiers, NamedKey};
use crate::menus::{MenuLook, in_closed_menu};
use crate::platform::{
    ElementOp, Holder, KeyDest, LiveElement, ObserveScope, OcrText, OverlayCommand, PillMode,
    PlatformAccessibility, PlatformAudio, PlatformCapture, PlatformError, PlatformInput,
    PlatformOverlay, PlatformResult, ReviewCard, SliderRange, StreamHandle, Taken, TooltipHere,
};
use crate::privacy::{MaskedFrame, SecureFieldMask};
use crate::shadow::ShadowTools;
use crate::snapshot::{
    AppContext, Element, ElementSource, Fit, LabelCandidate, NativeHandle, RawElement, RawSnapshot,
    Reaffirmed, Role, Snapshot, SnapshotDelta, SnapshotRegistry, TokenError, diff, holds_a_text,
    label_matches, pick_label_match,
};
use crate::sovereignty::{
    AbortCause, HumanSovereignty, KillSwitch, SovereigntyConfig, SovereigntySignal, YieldControl,
};
use crate::telemetry::{Clock, TurnClocks};
use crate::token::ElementToken;
use crate::under::{Under, in_tooltip, is_a_window, is_layer, takes_clicks, under};

#[derive(Clone, Debug)]
pub struct EngineConfig {
    /// Global-point rectangle normalized points refer to (primary display).
    pub screen: Rect,
    /// Live frame may differ from the snapshot by this much (points).
    pub frame_tolerance_pt: f64,
    /// Settled after this many quiet frames following an observed change…
    pub settle_quiet_after_change: u32,
    /// …or this many quiet frames when nothing changed at all.
    pub settle_quiet_no_change: u32,
    /// After the last input action, wait (at most this long) for the UI to
    /// settle to record the `ui_settled` clock. `None` skips it.
    pub final_settle_timeout: Option<Duration>,
    /// How long [`Engine::rest`] waits.
    pub rest: Rest,
    /// How long a Red confirmation may stay pending before it is denied.
    pub confirm_timeout: Duration,
    /// Drag motion pacing.
    pub drag_hz: u32,
    /// How long `open_app` waits for the app to become frontmost (cold
    /// launches take seconds).
    pub app_activation_timeout: Duration,
    /// How long it then waits for a window that can be read. Some apps have
    /// none.
    pub app_window_timeout: Duration,
    pub sovereignty: SovereigntyConfig,
    /// What the pill says while the user has the mouse: also how to go on,
    /// where there is a control for it.
    pub paused_text: String,
    /// Frame differencing and busy-region suppression.
    pub frame_diff: FrameDiffConfig,
    pub busy: BusyConfig,
    /// A grounding model that says when a target is not there is first
    /// asked about a square this many points wide around the planner's
    /// point (smaller, so faster and sharper), then about the whole screen.
    pub ground_region_pt: f64,
    /// A grounding less sure than this (when the model says how sure) is
    /// not acted on.
    pub ground_min_confidence: f32,
    /// An element at most this big (points) under a grounded point is a
    /// control, acted on at its centre; a bigger one (a canvas) is acted
    /// on at the point itself.
    pub ground_snap_max: (f64, f64),
    /// With a decision gate, a Yellow step is also asked whether it sends,
    /// deletes, buys, publishes or shares something; from this probability
    /// on, it is Red and waits for the user's OK. The gate can only raise
    /// a step's tier, never lower it.
    pub risk_threshold: f64,
    /// The longest the gate is waited for. The pointer moves to the target
    /// meanwhile.
    pub risk_timeout: Duration,
    /// When the gate does not answer (in time): `true` asks the user, as
    /// if it had said the step is risky; `false` keeps the rules' tier.
    pub risk_fail_closed: bool,
}

/// How long the apps are given to take in the last input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rest {
    /// For the first change it makes.
    pub first: Duration,
    /// For the next one, after each.
    pub quiet: Duration,
    /// For what was there to go, after something comes in its place. An app
    /// fades the old page out (GTK takes 200 ms for it) and says nothing
    /// until it is gone. Whoever looks before that sees both.
    pub fade: Duration,
    /// In all: some apps never rest.
    pub most: Duration,
}

impl Default for Rest {
    fn default() -> Self {
        Self {
            first: Duration::from_millis(300),
            quiet: Duration::from_millis(120),
            fade: Duration::from_millis(350),
            most: Duration::from_millis(1_200),
        }
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            screen: Rect::new(0.0, 0.0, 1470.0, 956.0),
            frame_tolerance_pt: 2.0,
            settle_quiet_after_change: 2,
            settle_quiet_no_change: 6,
            final_settle_timeout: Some(Duration::from_millis(1_500)),
            rest: Rest::default(),
            confirm_timeout: Duration::from_secs(120),
            drag_hz: 120,
            app_activation_timeout: Duration::from_secs(5),
            app_window_timeout: Duration::from_secs(3),
            sovereignty: SovereigntyConfig::default(),
            paused_text: "Paused: you have the mouse".into(),
            frame_diff: FrameDiffConfig::default(),
            busy: BusyConfig::default(),
            ground_region_pt: 480.0,
            ground_min_confidence: 0.35,
            ground_snap_max: (320.0, 160.0),
            risk_threshold: 0.5,
            risk_timeout: Duration::from_secs(2),
            risk_fail_closed: false,
        }
    }
}

/// How often a ref is looked for afresh while the screen keeps changing.
const MAX_LOOKS: usize = 3;

/// Everything an engine is built from.
pub struct EngineParts {
    /// The OS-level semantic backend (AX on macOS, or the simulator).
    pub primary: Arc<dyn PlatformAccessibility>,
    pub primary_source: ElementSource,
    /// Additional element sources (e.g. CDP), consulted for elements they
    /// own and for pages of the frontmost browser.
    pub extra: Vec<(ElementSource, Arc<dyn PlatformAccessibility>)>,
    pub input: Arc<dyn PlatformInput>,
    pub overlay: Option<Arc<dyn PlatformOverlay>>,
    /// Sound output control (`mute`); `None` refuses it as unsupported.
    pub audio: Option<Arc<dyn PlatformAudio>>,
    /// Screen capture, for on-device text recognition of a named target
    /// that no element carries. `None`: no text recognition.
    pub capture: Option<Arc<dyn PlatformCapture>>,
    /// The workspace folder's shadow tools. `None`: `tool` steps are
    /// refused.
    pub tools: Option<Arc<ShadowTools>>,
    /// The local grounding model for described targets (`vla_hint`).
    /// `None`: they are found by their quoted text, or at the planner's
    /// point.
    pub grounder: Option<Arc<dyn Grounder>>,
    /// The 1-pass decision gate: it double-checks Yellow steps for risk
    /// the rules cannot see. `None`: the rules alone decide.
    pub decisions: Option<DecisionGate>,
    pub gate: Arc<dyn ConfirmationGate>,
    pub firewall: Firewall,
    pub config: EngineConfig,
}

#[derive(Debug, Error, Clone, PartialEq)]
pub enum StepError {
    #[error("invalid step: {0}")]
    Invalid(String),
    #[error(transparent)]
    Token(#[from] TokenError),
    #[error("no element matches {0:?}")]
    NotFound(String),
    #[error("{count} elements match {label:?}; target one by ref")]
    Ambiguous { label: String, count: usize },
    #[error("ref resolves to {actual:?}, not {expected:?}")]
    LabelMismatch { expected: String, actual: String },
    #[error("element changed since the snapshot: {0}")]
    Shifted(String),
    #[error("element is disabled")]
    Disabled,
    #[error("no backend for {0:?} elements")]
    NoBackend(ElementSource),
    #[error(transparent)]
    Platform(#[from] PlatformError),
    #[error(transparent)]
    Input(#[from] InputError),
    #[error("{op} timed out after {ms} ms")]
    Timeout { op: &'static str, ms: u32 },
    #[error("condition unavailable: {0}")]
    ConditionUnavailable(String),
    #[error("{0}")]
    Unsupported(String),
    #[error("target changed while awaiting confirmation")]
    ChangedDuringConfirmation,
    /// A shadow tool call failed (its message says why).
    #[error("{0}")]
    Tool(String),
    /// A batch is running: a snapshot taken now would replace the one its
    /// refs are bound to.
    #[error("a batch is running; observe once it has ended")]
    Busy,
    /// Drive-mode keys go to the frontmost app, and the target's app is not
    /// it: they would be typed into `front`, judged as `app`.
    #[error("{app} is not in front: keys sent now would go to {front}")]
    NotFrontmost { app: String, front: String },
    /// Drive-mode pointer input lands on whatever is on top, and that is
    /// another app's window, or a dialog or a menu of the same app.
    #[error("{0} covers the target: a click there would land in it")]
    Covered(String),
    /// What the pointer was to go to is where nobody sees it: on no screen, or
    /// beyond the end of its window or of what scrolls it. Its app did not
    /// bring it back.
    #[error("{0} is out of sight: it has to be scrolled into view first")]
    OutOfSight(String),
    /// No app goes by that name. The error names some that there are.
    #[error("no app is called {name:?}{}", there_are(.installed))]
    NoSuchApp {
        name: String,
        installed: Vec<String>,
    },
    /// Text was to be typed, and what has the focus is no text field.
    #[error("the {role} {label:?} takes no text: put the focus in a text field first")]
    NoTextField { role: String, label: String },
    /// The form that the step sends is not filled in. It says which fields are
    /// empty ([`FormCheck::holds`]).
    #[error("{0}")]
    StillEmpty(String),
    /// It asks whether a person is there, and nobody else can say so
    /// ([`is_for_a_person`](crate::firewall::is_for_a_person)).
    #[error("{0:?} asks whether a person is there, so only the user can answer it")]
    ForAPerson(String),
    /// A part of a date or a time takes no such value. There is one that sets
    /// all of it, as in the example, if the field around it gets that.
    #[error("{takes}; set {whole:?} = {example:?} sets all of it")]
    OnlyAPart {
        takes: &'static str,
        whole: String,
        example: &'static str,
    },
}

fn there_are(apps: &[String]) -> String {
    if apps.is_empty() {
        return String::new();
    }
    format!("; installed: {}", apps.join(", "))
}

impl StepError {
    pub fn kind(&self) -> &'static str {
        match self {
            StepError::Invalid(_) => "invalid",
            StepError::Token(TokenError::Stale { .. }) => "stale_ref",
            StepError::Token(TokenError::FromFuture { .. }) => "future_ref",
            StepError::Token(TokenError::UnknownIndex { .. }) => "unknown_ref",
            StepError::Token(TokenError::Invalidated { .. }) => "invalidated_ref",
            StepError::Token(TokenError::NoSnapshot) => "no_snapshot",
            StepError::NotFound(_)
            | StepError::NoSuchApp { .. }
            | StepError::Platform(PlatformError::NoSuchChoice { .. }) => "not_found",
            StepError::Ambiguous { .. } => "ambiguous",
            StepError::LabelMismatch { .. } => "label_mismatch",
            StepError::Shifted(_) => "shifted",
            StepError::Disabled => "disabled",
            StepError::NoBackend(_) => "no_backend",
            StepError::Platform(_) | StepError::OnlyAPart { .. } => "platform",
            StepError::Input(InputError::Fused) => "fused",
            StepError::Input(_) => "input",
            StepError::Timeout { .. } => "timeout",
            StepError::ConditionUnavailable(_) => "condition_unavailable",
            StepError::Unsupported(_) => "unsupported",
            StepError::ChangedDuringConfirmation => "changed_during_confirmation",
            StepError::Tool(_) => "tool",
            StepError::Busy => "busy",
            StepError::NotFrontmost { .. } => "not_frontmost",
            StepError::Covered(_) => "covered",
            StepError::OutOfSight(_) => "out_of_sight",
            StepError::NoTextField { .. } => "no_text_field",
            StepError::StillEmpty(_) => "still_empty",
            StepError::ForAPerson(_) => "for_a_person",
        }
    }

    /// Errors meaning "the world is not what the plan assumed".
    pub fn is_divergence(&self) -> bool {
        matches!(
            self,
            StepError::Token(_)
                | StepError::Shifted(_)
                | StepError::LabelMismatch { .. }
                | StepError::ChangedDuringConfirmation
                | StepError::NotFrontmost { .. }
                | StepError::Covered(_)
                | StepError::OutOfSight(_)
                | StepError::NoTextField { .. }
                | StepError::Platform(PlatformError::ElementGone)
        )
    }
}

impl Serialize for StepError {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut st = s.serialize_struct("StepError", 2)?;
        st.serialize_field("kind", self.kind())?;
        st.serialize_field("message", &self.to_string())?;
        st.end()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum StepOutcome {
    Done,
    /// Dry run: resolved and classified, not dispatched.
    WouldRun,
    Failed {
        error: StepError,
    },
    Denied,
    Aborted,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StepReport {
    pub index: usize,
    pub op: &'static str,
    /// The firewall's verdict. Absent when the step ended before it was
    /// classified (stopped, invalid, or its target could not be resolved);
    /// nothing was dispatched then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<RiskTier>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub reason: String,
    #[serde(flatten)]
    pub outcome: StepOutcome,
    pub elapsed_us: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// How the model's aim was checked or corrected (only for targets
    /// with a point).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aim: Option<AimReport>,
    /// What a `tool` step returned (secrets redacted).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<serde_json::Value>,
    /// What the decision gate said about the step's risk.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub risk: Option<RiskCheck>,
    /// What the step acted on, as it was found: its target, or for typing
    /// and keys without one, the focused element.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acted_on: Option<Box<ActedOn>>,
    /// Where a drag dropped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dropped_on: Option<Box<ActedOn>>,
    /// The step in words, as the pill says it ("Pressing “Save”"): for a
    /// person who watches, and not for a client. If its target was not
    /// found, it goes by what the target was said to be called.
    #[serde(skip)]
    pub doing: String,
}

/// Whether `app` is the one named: its name or bundle id, in any case.
/// The same running app: by process when both are known, else by bundle.
fn same_app(a: &AppContext, b: &AppContext) -> bool {
    match (a.pid, b.pid) {
        (Some(x), Some(y)) => x == y,
        _ => a.bundle_id.is_some() && a.bundle_id == b.bundle_id,
    }
}

fn app_is(app: &AppContext, name: &str) -> bool {
    let name = name.trim();
    app.name.trim().eq_ignore_ascii_case(name)
        || app
            .bundle_id
            .as_deref()
            .is_some_and(|b| b.eq_ignore_ascii_case(name))
}

/// What a step acted on, as it was found. Names only, never a value: what
/// the screen shows of it, and where.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActedOn {
    pub source: ElementSource,
    /// Absent when no element was under the target: only text read off
    /// the screen, or a description, says what it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// A password, one-time-code or card field: what is typed into it is
    /// never kept.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
    pub app: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The text on-device recognition found it by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recognized: Option<String>,
    /// The description a grounding model found it by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub described: Option<String>,
}

impl ActedOn {
    fn new(
        source: ElementSource,
        live: Option<&LiveElement>,
        app: &AppContext,
        recognized: Option<&String>,
        described: Option<&String>,
    ) -> Self {
        let info = live.map(LiveElement::firewall_info);
        let app = live.map_or(app, |l| &l.app);
        ActedOn {
            source,
            role: live.map(|l| l.role.as_str().to_string()),
            label: live.map(|l| l.label.clone()).unwrap_or_default(),
            secret: info
                .as_ref()
                .is_some_and(|i| i.is_secure() || i.is_payment_field()),
            app: app.name.clone(),
            bundle_id: app.bundle_id.clone(),
            window: app.window_title.clone(),
            url: app.url.clone(),
            recognized: recognized.cloned(),
            described: described.cloned(),
        }
    }

    fn resolved(r: &Resolved, app: &AppContext) -> Self {
        Self::new(
            r.source,
            r.live.as_ref(),
            app,
            r.recognized.as_ref(),
            r.described.as_ref(),
        )
    }
}

/// The decision gate's answer about a Yellow step.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RiskCheck {
    pub model: String,
    /// The probability the step sends, deletes, buys, publishes or shares
    /// something (calibrated when a temperature was fitted). Absent when
    /// the gate did not answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p: Option<f64>,
    pub calibrated: bool,
    /// Whether it made the step Red.
    pub raised: bool,
    pub elapsed_ms: f64,
    /// Why there is no answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BatchStatus {
    Completed,
    Aborted { cause: AbortCause },
    Failed { step: usize, error: StepError },
    Diverged { step: usize, error: StepError },
    Denied { step: usize },
    Rejected { reason: String },
}

#[derive(Clone, Debug, Serialize)]
pub struct BatchResult {
    pub id: String,
    #[serde(flatten)]
    pub status: BatchStatus,
    pub steps: Vec<StepReport>,
    /// Current snapshot generation when the batch ended.
    pub generation: u64,
    /// On failure/divergence: what changed since the batch started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta: Option<SnapshotDelta>,
    /// On failure/divergence or after `observe`: the fresh observation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observation: Option<Arc<Snapshot>>,
}

impl BatchResult {
    pub fn is_completed(&self) -> bool {
        self.status == BatchStatus::Completed
    }
}

/// Streamed while a batch runs.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
#[allow(
    clippy::large_enum_variant,
    reason = "one event per step, sent and consumed at once: a box would only add an allocation"
)]
pub enum BatchEvent {
    Step(StepReport),
    ConfirmPending {
        request_id: u64,
        step: usize,
        summary: String,
        /// The rules that ask, by name.
        reason: String,
        /// The same in words, as the approval card says it.
        detail: String,
    },
    ConfirmResolved {
        request_id: u64,
        approved: bool,
    },
    Yielded {
        step: usize,
    },
    Resumed {
        step: usize,
    },
}

/// A target resolved against live state.
#[derive(Clone, Debug)]
struct Resolved {
    source: ElementSource,
    live: Option<LiveElement>,
    point: Point,
    /// The text on-device recognition found the target by.
    recognized: Option<String>,
    /// The description a grounding model found the target by.
    described: Option<String>,
    /// What is at `point` cannot be told ([`PlatformError::Blind`]).
    blind: bool,
}

impl Resolved {
    /// What the firewall judges. A target found by its text, or by a
    /// description, is judged by that too: the element under it may be an
    /// anonymous container, or there may be none.
    fn firewall_info(&self) -> Option<ElementInfo> {
        let mut info = self.live.as_ref().map(LiveElement::firewall_info);
        if self.recognized.is_some() || self.described.is_some() {
            let i = info.get_or_insert_with(ElementInfo::unidentified);
            i.recognized.clone_from(&self.recognized);
            i.described.clone_from(&self.described);
        }
        info
    }

    fn backend_handle(&self) -> Option<crate::snapshot::NativeHandle> {
        self.live.as_ref().map(|l| l.handle)
    }

    /// Where the pointer goes for it, if that is known. Nowhere for a
    /// command of a closed menu, which is only asked to do its work.
    fn place(&self) -> Option<Point> {
        let known = match &self.live {
            Some(l) => l.placed && !self.blind && !self.in_closed_menu(),
            None => !self.blind || self.recognized.is_some(),
        };
        known.then_some(self.point)
    }

    /// It is on the screen, and nobody knows where.
    fn lost(&self) -> bool {
        self.place().is_none() && !self.in_closed_menu()
    }

    /// Is it a command that no open menu shows?
    fn in_closed_menu(&self) -> bool {
        self.source != ElementSource::Cdp
            && self
                .live
                .as_ref()
                .is_some_and(|l| l.role == Role::MenuItem && (l.frame.w <= 0.0 || l.frame.h <= 0.0))
    }

    /// Why the pointer does not go there, where [`Self::place`] is `None`.
    fn nowhere(&self) -> StepError {
        StepError::Unsupported(match &self.live {
            Some(l) if l.placed => format!(
                "the {} {:?} is not clicked: this desktop does not tell what is in front of it",
                l.role, l.label
            ),
            Some(l) => format!(
                "the {} {:?} is not clicked: this desktop does not tell where its window is",
                l.role, l.label
            ),
            None => "this desktop does not tell what is at a place of the screen: name the \
                     target instead"
                .into(),
        })
    }

    /// Is a menu's item, read again as `now`, still shown as it was found?
    /// GTK 4 keeps the items of a closed menu, and says where they were. But
    /// they have no place on the screen any more.
    fn still_shown(&self, now: &LiveElement) -> bool {
        let had_a_place = self.live.as_ref().is_some_and(|l| l.placed);
        Some(live_identity(self.source, now)) == self.identity() && (now.placed || !had_a_place)
    }

    fn identity(&self) -> Option<TargetIdentity> {
        self.live.as_ref().map(|l| {
            TargetIdentity::new(self.source, l.identity, l.role.as_str(), &l.label, &l.frame)
        })
    }
}

/// What a source has at a place of the screen.
struct Hit {
    source: ElementSource,
    live: Option<LiveElement>,
    /// There may be something, and it cannot be told what.
    blind: bool,
}

/// What is on top at the place of a target.
enum Cover {
    /// The target, as far as is known.
    Nothing,
    /// A window of this app, or this control of the same one.
    By(String),
    /// Something that cannot be told. If it is a tooltip, it goes.
    Unknown,
}

impl Cover {
    fn refusal(self) -> Option<StepError> {
        match self {
            Cover::Nothing => None,
            Cover::By(name) => Some(StepError::Covered(name)),
            Cover::Unknown => Some(StepError::Covered("something".into())),
        }
    }
}

/// The step before, if it may have opened the menu that is on the screen: a
/// right-click, or a press on something that is no menu's item. Doing it
/// again opens the menu again.
#[derive(Clone, Debug)]
struct Opener {
    action: Action,
    mode: ExecMode,
    target: Resolved,
    app: AppContext,
    /// The items of menus that were open just before it.
    before: Vec<String>,
}

impl Opener {
    /// What the menu is about, where it says: the thing right-clicked.
    fn about(&self) -> Option<&str> {
        let label = self.target.live.as_ref().map(|l| l.label.as_str())?;
        (right_clicks(&self.action) && !label.trim().is_empty()).then_some(label)
    }
}

/// A human's answer about a step.
enum Answer {
    No,
    Yes,
    /// Yes, and this is its target now: the menu that it is in was opened
    /// again.
    YesTo(Box<Resolved>),
}

/// What a confirmed step depends on besides its target, so the scene can
/// be read again after the human approves.
#[derive(Clone, Copy, Default)]
struct SceneSpec<'a> {
    /// The step lands in the app in front.
    front: bool,
    /// Keys or text go to the focused element of this source.
    focus: Option<ElementSource>,
    /// A terminal: its line is read from the target, else the focused field.
    terminal: bool,
    /// The step types a line break.
    breaks: bool,
    /// A drag's drop target.
    drop: Option<&'a Resolved>,
    /// Return presses a default button: this source is asked for it, with
    /// the element in focus and the app that gets the keys.
    button: Option<(ElementSource, Option<NativeHandle>, Option<i32>)>,
    /// What tells the target from the others of its name.
    which: Option<&'a rows::Which>,
}

/// What a step was judged by, besides its target. Where a person has had the
/// mouse since, they may have changed all of it.
struct Judged<'a> {
    spec: SceneSpec<'a>,
    scene: Scene,
    /// How often a person had been seen to use the mouse before it was read
    /// ([`YieldControl::uses`]).
    uses: u64,
}

fn live_identity(source: ElementSource, l: &LiveElement) -> TargetIdentity {
    TargetIdentity::new(source, l.identity, l.role.as_str(), &l.label, &l.frame)
}

/// The engine: one per daemon.
pub struct Engine {
    registry: Arc<Mutex<SnapshotRegistry>>,
    router: Arc<EventRouter>,
    primary: Arc<dyn PlatformAccessibility>,
    primary_source: ElementSource,
    extra: Vec<(ElementSource, Arc<dyn PlatformAccessibility>)>,
    input: Arc<SafeInput>,
    overlay: Option<Arc<dyn PlatformOverlay>>,
    audio: Option<Arc<dyn PlatformAudio>>,
    capture: Option<Arc<dyn PlatformCapture>>,
    tools: Option<Arc<ShadowTools>>,
    grounder: Option<Arc<dyn Grounder>>,
    decisions: Option<DecisionGate>,
    /// The current screen's aim landmarks.
    aim: Mutex<AimCalibration>,
    gate: Arc<dyn ConfirmationGate>,
    firewall: Firewall,
    kill: Arc<KillSwitch>,
    yield_ctl: Arc<YieldControl>,
    pointer_active: Arc<AtomicBool>,
    cfg: EngineConfig,
    confirm_seq: AtomicU64,
    /// Source of generated batch ids (`b1`, `b2`, …), unique per engine.
    batch_seq: AtomicU64,
    busy: tokio::sync::Mutex<()>,
    /// A batch is running. Read and written only under the registry lock,
    /// so an outside observation is installed wholly before a batch starts
    /// or refused.
    batch_running: AtomicBool,
    /// Bus sequence just before the last input, of any batch.
    last_input: AtomicU64,
    /// Bus sequence just before the last look that was installed.
    last_look: AtomicU64,
    /// Observations list the commands of closed menus that fit this request.
    menus_for: Mutex<Option<Arc<str>>>,
    /// How many of the requests that are carried out say so or so about
    /// sending something ([`Engine::ask_before_sending`]).
    sending: Arc<[AtomicUsize; 3]>,
    /// What was put in the fields of a site since then.
    filled: Mutex<forms::Filled>,
    /// What may have opened the menu on the screen, of any batch.
    opener: Mutex<Option<Opener>>,
    /// What the last step that did something was for, of any batch.
    used: Mutex<Used>,
    /// Nothing was done since the last observation.
    looked: AtomicBool,
    /// Text was put in a field since the last observation.
    typed: AtomicBool,
    /// The app with a field that text went into, while the focus has not
    /// moved since ([`PlatformAccessibility::reads_on_leaving`]).
    unread: Mutex<Option<i32>>,
    /// What keys did last, in any batch, until it shows. A terminal's line
    /// stays until it is run.
    unshown: Mutex<Option<Keyed>>,
    /// The last field that did not show what keys wrote in it.
    silent: AtomicU64,
    /// All of a text was chosen by the last input, of any batch: what is
    /// typed next takes its place.
    all_chosen: AtomicBool,
    /// When a text was last changed in an app that is left alone for a while
    /// after that, and for how long.
    changed: Mutex<Option<(Instant, Duration)>>,
}

/// While it lives, observations list what fits a request in the closed menus
/// ([`Engine::look_in_menus`]).
#[must_use]
pub struct MenusListed<'a>(&'a Engine);

impl Drop for MenusListed<'_> {
    fn drop(&mut self) {
        *self.0.menus_for.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// While it lives, what would send something asks first
/// ([`Engine::ask_before_sending`]).
#[must_use]
#[derive(Debug)]
pub struct AsksFirst(Arc<[AtomicUsize; 3]>, Sending);

impl Drop for AsksFirst {
    fn drop(&mut self) {
        self.0[self.1 as usize].fetch_sub(1, Ordering::SeqCst);
    }
}

/// While it lives, what an app shows is deskmage's own output
/// ([`Engine::prints_in`]).
#[must_use]
pub struct PrintsIn<'a>(&'a Engine);

impl Drop for PrintsIn<'_> {
    fn drop(&mut self) {
        self.0.router.set_prints_in(None);
    }
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("primary", &self.primary.name())
            .finish_non_exhaustive()
    }
}

/// Marks a batch running, and resets per-batch flags however it ends.
struct ActiveGuard<'a> {
    engine: &'a Engine,
}

impl<'a> ActiveGuard<'a> {
    fn new(engine: &'a Engine) -> Self {
        engine.set_batch_running(true);
        Self { engine }
    }
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.engine.router.set_agent_active(false);
        self.engine.pointer_active.store(false, Ordering::SeqCst);
        self.engine.set_batch_running(false);
    }
}

/// Frame/notification bookkeeping for one wait.
struct WaitState {
    since: u64,
    union: Option<TileSet>,
    union_total: u32,
    quiet: u32,
    changed_seen: bool,
    frames: u32,
    semantic_dirty: bool,
    visual_dirty: bool,
    /// Why the last look told nothing.
    untold: Option<StepError>,
}

impl WaitState {
    fn new(since: u64) -> Self {
        Self {
            since,
            union: None,
            union_total: 1,
            quiet: 0,
            changed_seen: false,
            frames: 0,
            semantic_dirty: true,
            visual_dirty: false,
            untold: None,
        }
    }

    fn absorb(&mut self, ev: &UiEvent) {
        if ev.seq <= self.since {
            return;
        }
        match &ev.kind {
            UiEventKind::Frame(f) => {
                self.frames += 1;
                if f.reset {
                    self.union = None;
                    self.quiet = 0;
                    return;
                }
                match &mut self.union {
                    Some(u) if u.same_shape(&f.changed) => u.union_with(&f.changed),
                    _ => self.union = Some((*f.changed).clone()),
                }
                self.union_total = f.tiles_total.saturating_sub(f.busy_tiles).max(1);
                if f.changed_tiles > 0 {
                    self.changed_seen = true;
                    self.quiet = 0;
                    self.visual_dirty = true;
                } else {
                    self.quiet += 1;
                }
            }
            UiEventKind::Ax { .. } | UiEventKind::Cdp { .. } => {
                self.quiet = 0;
                self.semantic_dirty = true;
            }
        }
    }

    fn changed_pct(&self) -> f32 {
        self.union
            .as_ref()
            .map_or(0.0, |u| u.count() as f32 * 100.0 / self.union_total as f32)
    }

    fn settled(&self, cfg: &EngineConfig) -> bool {
        if self.changed_seen {
            self.quiet >= cfg.settle_quiet_after_change
        } else {
            self.quiet >= cfg.settle_quiet_no_change
        }
    }
}

/// Abort handle for one batch, made when the batch is accepted. Cancelling
/// it stops that batch whether it is running or has not started yet (an
/// abort is never lost to that race) and never touches another batch.
#[derive(Clone, Debug, Default)]
pub struct BatchCancel(Arc<Mutex<CancelState>>);

#[derive(Debug, Default)]
struct CancelState {
    cause: Option<AbortCause>,
    token: Option<CancellationToken>,
}

impl BatchCancel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stop the batch. The first cause wins.
    pub fn cancel(&self, cause: AbortCause) {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.cause.get_or_insert(cause);
        if let Some(t) = &s.token {
            t.cancel();
        }
    }

    pub fn cause(&self) -> Option<AbortCause> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).cause
    }

    pub fn is_cancelled(&self) -> bool {
        self.cause().is_some()
    }

    /// Attach the running batch's token (under the same lock as `cancel`,
    /// so an earlier cancel is applied and a later one reaches the token).
    fn bind(&self, token: CancellationToken) {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if s.cause.is_some() {
            token.cancel();
        }
        s.token = Some(token);
    }
}

/// Where keys went when a planner looked at the screen: the app in front, and
/// what had the focus in it ([`Engine::keys_go_to`]).
#[derive(Clone, Debug)]
pub struct KeysGoTo {
    front: AppContext,
    source: ElementSource,
    focus: Option<LiveElement>,
}

impl KeysGoTo {
    /// The error, if the keys of `action` would go somewhere else now. A
    /// shortcut is for the app, whatever has the focus in it.
    fn elsewhere(&self, action: &Action, now: &KeysGoTo) -> Option<StepError> {
        let known = |a: &AppContext| a.pid.is_some() || a.bundle_id.is_some();
        if known(&self.front) && known(&now.front) && !same_app(&self.front, &now.front) {
            return Some(StepError::NotFrontmost {
                app: self.front.name.clone(),
                front: now.front.name.clone(),
            });
        }
        let shortcut = |k: &KeyCombo| k.mods.iter().any(|m| m != Modifier::Shift);
        if matches!(action, Action::Key { combo, .. } if shortcut(combo))
            || self.source != now.source
        {
            return None;
        }
        let (then, now) = (self.focus.as_ref()?, now.focus.as_ref()?);
        // Some apps make a field anew under the cursor. It has the same name,
        // or is at the same place.
        let named = |l: &LiveElement| Some(label_key(&l.label)).filter(|n| !n.is_empty());
        let alike = then.role == now.role
            && (named(then).is_some_and(|n| Some(n) == named(now))
                || then.frame.approx_eq(&now.frame, 1.0));
        (!same_thing(then, now) && !alike).then(|| {
            let (then, now) = (called(then), called(now));
            StepError::Shifted(format!("the focus went from {then} to {now}"))
        })
    }
}

/// Per-batch state.
/// What a step was for: what its plan means, what its page has for that by now
/// and what gets a click on it, such as the link in a row.
type Used = Vec<(ElementSource, u64)>;

struct Run {
    id: String,
    /// How the current step runs.
    mode: ExecMode,
    /// The batch is in Auto mode: each step in the background, or else with
    /// the pointer.
    auto: bool,
    /// The current step did nothing yet and is to start over with the
    /// pointer.
    by_pointer: bool,
    /// It did so, and only the pointer can do it.
    pointed: bool,
    /// Only keys can write in the field of the current step.
    by_keys: bool,
    /// A person said yes to the current step.
    approved: bool,
    /// The entry that it chooses from a list that is not opened for it, by the
    /// name that it was judged by ([`PlatformAccessibility::entry_for`]).
    entry: Option<String>,
    /// Cancelled by this batch's [`BatchCancel`] or by the kill switch.
    cancel: CancellationToken,
    abort: BatchCancel,
    rx: broadcast::Receiver<UiEvent>,
    /// Bus sequence just before the most recent input dispatch.
    since: u64,
    inputs: usize,
    settled_since: Option<u64>,
    clocks: Option<Arc<TurnClocks>>,
    events: Option<mpsc::UnboundedSender<BatchEvent>>,
    steps: Vec<StepReport>,
    start: Option<Arc<Snapshot>>,
    observation: Option<Arc<Snapshot>>,
    /// Where keys went on the screen that the batch was planned on, if its
    /// planner says.
    planned: Option<KeysGoTo>,
    /// Looks at a form before a step sends it.
    form: Option<Arc<dyn FormCheck>>,
    highlight_id: u32,
    /// The current step's aim check, for its report.
    aim: Option<AimReport>,
    /// The current step's tool output, for its report.
    output: Option<serde_json::Value>,
    /// The current step's risk check, for its report.
    risk: Option<RiskCheck>,
    /// What the current step acts on, for its report.
    acted_on: Option<Box<ActedOn>>,
    dropped_on: Option<Box<ActedOn>>,
    /// The current step is for all of its target, a drag or a turn of the
    /// wheel: what is in it is it, too.
    whole: bool,
    /// What the pill says about the current step, for its report.
    doing: String,
    /// The current step did nothing yet and is to start over: the field it
    /// types into was replaced, or the focus moved.
    again: bool,
    /// The current step types in a web page.
    in_a_page: bool,
    /// And in the page of a chat ([`breaks_with_shift`]).
    in_a_chat: bool,
    /// Where the focus may still be going, after the steps before.
    moving: Option<Moving>,
    /// The key of the step before may have sent it elsewhere. Kept in a step
    /// that goes to the focus: it may not be where the app says.
    left: Option<Left>,
    /// An arrow key may have chosen something else in a menu or a list.
    chose: bool,
    /// A shortcut went to a page that lets the browser do it, as those on a
    /// Mac do: letters that come right after it are there before it.
    overtaken: bool,
    /// The step before may have opened something, which the app does in its
    /// own time too ([`takes_a_moment`]).
    opening: bool,
    /// Something was done, and what it opens has not been waited for.
    stirred: bool,
    /// The current step is keys or text.
    keys: bool,
    /// What the current step can do with an element of a role.
    fits: fn(&Role) -> Fit,
    /// What the last input went to, where that is known.
    used: Used,
    /// A step before this one did more than fill something in
    /// ([`moves::only_fills_in`]).
    led_on: bool,
    /// The field that the last step filled in, and what it has now.
    wrote: Option<(ElementToken, String)>,
    /// The screen is not what it was when the current step was planned, but
    /// what the step is about is: the error that its ref is void.
    amid: Option<StepError>,
    /// The look that the target of the current step was found in, if that is
    /// not the installed one.
    looked: Option<Vec<RawSnapshot>>,
}

/// What keys did last to a field, or to the line of a terminal. The app reads
/// them in its own time: what it is asked through accessibility overtakes
/// them, and what it shows is still without them.
struct Keyed {
    source: ElementSource,
    field: LiveElement,
    terminal: bool,
    /// What was there just before.
    was: String,
    /// What they wrote: of several lines, the last one with something in it.
    /// Nothing for a key that a shell answers with another line, an earlier
    /// one or one that it completed.
    wrote: Option<String>,
    /// All that was typed in a terminal since it ran a line.
    line: String,
    /// Has it come? Nothing, if nobody has looked yet.
    shown: Option<bool>,
    /// It was a Tab. A shell writes the rest of a word for that, or a list
    /// below the line, and for other keys a line of its own.
    tab: bool,
    /// The cursor was moved in the line: more text may go anywhere in it.
    moved: bool,
    /// The shell's history is searched. Return may run what that finds.
    searches: bool,
    at: Instant,
}

impl Keyed {
    /// Has it come, if this is there now?
    fn shows_in(&self, now: &str) -> bool {
        let Some(wrote) = &self.wrote else {
            return now != self.was;
        };
        let wrote = plain(wrote);
        let times = |all: &str| plain(all).matches(&wrote).count();
        times(now) > times(&self.was)
    }

    /// Does a shell put another line there, at the end of this?
    fn completes(&self) -> bool {
        self.terminal && self.wrote.as_ref().is_none_or(|t| t.contains('\t'))
    }

    /// Is nothing else new in `now` than its last line? What a shell puts
    /// there may be longer than that, or have a list below it.
    fn is_one_line_in(&self, now: &str) -> bool {
        const ROWS: usize = 20;
        let rows = |t: &str| {
            let rows = t.lines().rev().map(|l| l.trim_end().to_string());
            let mut rows = rows.filter(|l| !l.is_empty()).take(ROWS);
            (rows.next(), rows.collect::<Vec<_>>())
        };
        let ((last_was, above_was), (last, above)) = (rows(&self.was), rows(now));
        last != last_was && above == above_was
    }

    /// Does a terminal have the whole line where Return runs it, if this is
    /// what it shows? A list of what fits comes below it.
    fn is_last_in(&self, now: &str) -> bool {
        let line = plain(&self.line);
        let mut lines = now.lines().rev();
        let last = lines.find(|l| !l.trim().is_empty()).unwrap_or("");
        plain(last).contains(&line) || plain(now).ends_with(&line)
    }

    /// This is a key that a shell answers. What was typed before, in `last`,
    /// comes first, if it has not come.
    fn waits_for(&mut self, last: Self) {
        if let Some(wrote) = last.wrote.filter(|_| last.shown != Some(true)) {
            (self.wrote, self.was) = (Some(wrote + "\t"), last.was);
        }
    }

    /// Is `now` typed after this, in the same line?
    fn goes_on_in(&self, now: &Self) -> bool {
        // A person may have run it, or given it up.
        let there = self.wrote.is_none() || self.shown != Some(true) || self.is_last_in(&now.was);
        let same = self.terminal && same_thing(&self.field, &now.field);
        same && there && self.at.elapsed() < LINE_LASTS
    }
}

/// `text` as it is compared with what an app shows of it: a terminal breaks
/// its lines, and a page may make capitals of what is typed.
fn plain(text: &str) -> String {
    let letters = text.chars().filter(|c| !c.is_whitespace());
    letters.flat_map(char::to_lowercase).collect()
}

/// May a field show `value` as `shown`? A page has its own way with an amount
/// ("$5.00" for 5), a phone number and the parts of a name or a day.
fn shows_as(value: &str, shown: &str) -> bool {
    /// "USD".
    const UNIT: usize = 3;
    /// A phone number, without what comes before it in some places.
    const NUMBER: usize = 7;
    let letters = |s: &str| s.chars().filter(|c| c.is_alphabetic()).count();
    let digits = |s: &str| {
        let all = s.chars().filter(char::is_ascii_digit);
        all.skip_while(|&c| c == '0').collect::<String>()
    };
    let words = |s: &str| {
        let all = s.split(|c: char| !c.is_alphanumeric());
        let all = all.map(|w| w.trim_start_matches('0').to_lowercase());
        // Nine o'clock is "9:00 AM", too.
        let unit = |w: &str| letters(value) == 0 && w == "am";
        let mut all: Vec<_> = all.filter(|w| !w.is_empty() && !unit(w)).collect();
        all.sort_unstable();
        all
    };
    // Whether it is less than nothing, and what is in front of its point and
    // behind it. "1.234" has none.
    let amount = |s: &str| {
        let is_digit = |c: char| c.is_ascii_digit();
        let (from, to) = (s.find(is_digit)?, s.rfind(is_digit)? + 1);
        let its = |c: char| is_digit(c) || c.is_whitespace() || ".,'’".contains(c);
        if letters(s) > UNIT || !s[from..to].chars().all(its) {
            return None;
        }
        let (whole, part) = match s[from..to].rsplit_once(['.', ',']) {
            Some((whole, part)) if part.len() < 3 => (whole, part),
            _ => (&s[from..to], ""),
        };
        let part = part.trim_end_matches('0').to_string();
        Some((s[..from].contains(['-', '−', '(']), digits(whole), part))
    };
    let a_phone = || {
        let (a, b) = (digits(value), digits(shown));
        let short = a.len().min(b.len());
        letters(value) + letters(shown) == 0
            && short >= NUMBER
            && (a.ends_with(&b) || b.ends_with(&a))
    };
    let bare = |s: &str| {
        let all = s.chars().filter(|c| c.is_alphanumeric());
        all.flat_map(char::to_lowercase).collect::<String>()
    };
    if shown.trim().is_empty() || value.trim().is_empty() {
        return shown.trim() == value.trim();
    }
    // As numbers, and not by their letters: 12 is not 1.2.
    match (amount(value), amount(shown)) {
        (Some(a), Some(b)) => a == b || a_phone(),
        _ => bare(value) == bare(shown) || a_phone() || words(value) == words(shown),
    }
}

const OLD_VALUE: &str = "it said that it took this, and shows what was there before";
const NOT_SHOWN: &str = "the page took this, and shows an empty field now";
const STILL_THERE: &str = "what was in it is still there, next to this";
const MIXED_UP: &str = "the page mixed up the lines of this";

/// Are the lines of `text` in `now` other than they were typed? Before an
/// editor has drawn a new line, what is typed goes in front of all that is
/// there, or each letter gets a line of its own.
fn mixed_up(text: &str, now: &str) -> bool {
    // An editor that wraps a long line, and tells of that, has more in it.
    const SHORT: usize = 5;
    let has = plain(now);
    if plain(text) != has {
        let mut breaks = text
            .match_indices(['\n', '\r'])
            .map(|(at, _)| text.split_at(at));
        return breaks.any(|(first, then)| plain(then) + &plain(first) == has);
    }
    let in_a_word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let mut typed = text.chars().peekable();
    now.lines().any(|line| {
        let letters = line.chars().filter(|c| !c.is_whitespace()).count();
        let mut last = None;
        for _ in 0..letters {
            last = typed.find(|c| !c.is_whitespace());
        }
        letters < SHORT && in_a_word(last) && in_a_word(typed.peek().copied())
    })
}

/// What is wrong with what a field in a page shows `now` that `text` was typed
/// over what `was` in it. A page may make something else of a text: a list of
/// "1. Milk", or a card of an address. That is none of it.
fn amiss(text: &str, was: &str, now: &str) -> Option<&'static str> {
    let (wrote, has) = (plain(text), plain(now));
    if has.is_empty() || wrote.is_empty() {
        return None;
    }
    if mixed_up(text, now) {
        return Some(MIXED_UP);
    }
    if let Some(lost) = wrote.strip_suffix(&has) {
        // Its first letters came before the page was ready for them: a word is
        // cut in two. Where a whole line is missing, it may have been sent.
        let lines = |t: &str| t.lines().filter(|l| !l.trim().is_empty()).count();
        let mut letters = text.char_indices().filter(|(_, c)| !c.is_whitespace());
        let first = letters.nth(lost.chars().count());
        let in_a_word = first.is_some_and(|(at, c)| {
            let before = text[..at].chars().next_back();
            c.is_alphabetic() && before.is_some_and(char::is_alphabetic)
        });
        let lost = in_a_word && lines(text) == lines(now);
        return lost.then_some("the page lost the first letters of this");
    }
    let old = plain(was);
    if has == old && !wrote.contains(&has) && !shows_as(text, now) {
        return Some(OLD_VALUE);
    }
    // What was there before is so still, or this is there twice. (A page may
    // put a word of its own in front.)
    let some_words = was.split_whitespace().nth(1).is_some();
    let more = |rest: &str| rest == wrote || some_words && rest == old;
    let rest = [has.strip_prefix(&wrote), has.strip_suffix(&wrote)];
    let both = rest.into_iter().flatten().any(more);
    both.then_some(STILL_THERE)
}

/// The same for a box that takes a number, and tells it as one.
fn not_the_number(text: &str, was: &str, now: &str) -> Option<&'static str> {
    let number = |s: &str| s.trim().parse::<f64>().ok();
    let digits = |s: &str| s.contains(|c: char| c.is_ascii_digit());
    let is = match (digits(text), digits(now)) {
        _ if text.trim().is_empty() => number(now).is_none(),
        // It may have a word for a number, as for a month, and a number for a
        // word, as for the half of the day. Any other word is nothing to it, and
        // what it shows then is what was there.
        (true, false) => !now.trim().is_empty(),
        (false, true) => controls::is_a_part_in_words(text) || number(now) != number(was),
        _ => controls::is_the_number(text, now),
    };
    let why = match number(now) {
        None => shows_none(text),
        n if n == number(was) => OLD_VALUE,
        _ => "it shows another number now",
    };
    (!is).then_some(why)
}

/// Why such a box shows no number, where `text` was put in.
fn shows_none(text: &str) -> &'static str {
    match text.trim().parse::<f64>() {
        Ok(_) => NOT_SHOWN,
        Err(_) => "this takes a number, and shows none now",
    }
}

/// A key was pressed that may send the focus elsewhere, and this had it. The
/// app does that in its own time, or not at all.
struct Left {
    from: LiveElement,
    within: Duration,
    /// Text came before the key: its value is not what it was.
    written: bool,
}

impl Left {
    fn by(combo: &KeyCombo, from: &LiveElement) -> Option<Self> {
        use NamedKey::{Escape, F, Return, Tab};
        let held = |m| combo.mods.contains(m);
        let shortcut = [Modifier::Command, Modifier::Control, Modifier::Alt]
            .into_iter()
            .any(held);
        let within = match combo.key {
            Key::Named(Tab | Return | Escape) => PAGE_FOCUSES_WITHIN,
            Key::Named(F(_)) => FIELD_COMES_WITHIN,
            // These are for the text that has it.
            Key::Char(c) if shortcut && !"abcixuvyz+-=0".contains(c.to_ascii_lowercase()) => {
                FIELD_COMES_WITHIN
            }
            _ => return None,
        };
        Some(Self {
            from: from.clone(),
            within,
            written: false,
        })
    }

    /// The same for a Tab at the end of a text.
    fn by_text(text: &str, from: &LiveElement) -> Option<Self> {
        let leaves = text.ends_with('\t') && from.role != Role::TextArea;
        leaves.then(|| Self {
            from: from.clone(),
            within: PAGE_FOCUSES_WITHIN,
            written: true,
        })
    }

    /// Is it still there, and nothing has come of the key?
    fn is_in(&self, l: &LiveElement) -> bool {
        same_thing(l, &self.from) && (self.written || l.value == self.from.value)
    }
}

/// A text field was clicked, or something was asked to take the focus. Its app
/// puts that there in its own time: the page of a browser says at once that it did.
struct Moving {
    to: LiveElement,
    /// Where it was clicked.
    at: Point,
    /// What had the focus, and what it may get to before.
    from: Vec<LiveElement>,
}

impl Moving {
    /// The focus is `now` there, was going somewhere `before`, and is now
    /// asked for in `t`. An app that is behind another does not tell where it
    /// is.
    fn to(
        t: &Resolved,
        mode: ExecMode,
        now: Option<LiveElement>,
        before: Option<Self>,
    ) -> Option<Self> {
        let to = t.live.clone()?;
        let another = |l: &LiveElement| l.app.pid != to.app.pid;
        if mode != ExecMode::Drive && now.as_ref().is_some_and(another) {
            return None;
        }
        let before = before.filter(|b| !now.as_ref().is_some_and(|l| b.arrives_in(l)));
        let on_the_way = before
            .into_iter()
            .flat_map(|b| [vec![b.to], b.from].concat());
        let from = now.into_iter().chain(on_the_way);
        Some(Self {
            from: from.filter(|l| !same_thing(l, &to)).collect(),
            to,
            at: t.point,
        })
    }

    /// Has it got there, if it is in `l`?
    fn arrives_in(&self, l: &LiveElement) -> bool {
        let fields = l.role.is_text_input() && self.to.role.is_text_input();
        fields && l.app.pid == self.to.app.pid && l.frame.contains(self.at) || is_in(l, &self.to)
    }

    /// Has it yet to leave, if it is in `l`?
    fn starts_in(&self, l: &LiveElement) -> bool {
        self.from.iter().any(|f| same_thing(l, f))
    }
}

impl Run {
    /// Has a step before this one done something, and to another element
    /// than `el`? Then the plan knew that the screen would change. The same
    /// `key` of a calculator may come twice.
    fn goes_on_with(&self, el: &Element, key: bool) -> bool {
        self.inputs > 0 && (key || !self.used.contains(&(el.source, el.identity)))
    }

    fn emit(&self, e: BatchEvent) {
        if let Some(tx) = &self.events {
            let _ = tx.send(e);
        }
    }

    fn mark(&self, c: Clock) {
        if let Some(cl) = &self.clocks {
            cl.mark(c);
        }
    }

    fn mark_at(&self, c: Clock, at: Instant) {
        if let Some(cl) = &self.clocks {
            cl.mark_at(c, at);
        }
    }

    fn clear(&self, c: Clock) {
        if let Some(cl) = &self.clocks {
            cl.clear(c);
        }
    }
}

enum StepEnd {
    Continue,
    Stop(BatchStatus),
}

/// Drop the elements inside `part`'s web areas (the areas themselves
/// stay): a page backend reports that content. Parent links are remapped.
pub fn prune_web_content(part: &mut RawSnapshot) {
    let els = &part.elements;
    let n = els.len();
    // inside[i]: a proper ancestor of element i is a web area.
    let mut inside: Vec<Option<bool>> = vec![None; n];
    for start in 0..n {
        let mut chain = Vec::new();
        let mut at = start;
        let verdict = loop {
            if let Some(v) = inside[at] {
                break v;
            }
            chain.push(at);
            match els[at].parent.map(|p| p as usize).filter(|&p| p < n) {
                Some(p) if els[p].role == Role::WebArea => break true,
                // A malformed cycle reads as outside.
                Some(p) if chain.len() <= n => at = p,
                _ => break false,
            }
        };
        for i in chain {
            inside[i] = Some(verdict);
        }
    }
    if !inside.contains(&Some(true)) {
        return;
    }
    let mut index = vec![None; n];
    let mut kept = Vec::with_capacity(n);
    for (i, e) in part.elements.drain(..).enumerate() {
        if inside[i] != Some(true) {
            index[i] = Some(kept.len() as u32);
            kept.push(e);
        }
    }
    for e in &mut kept {
        e.parent = e
            .parent
            .and_then(|p| index.get(p as usize).copied().flatten());
    }
    part.elements = kept;
}

impl Engine {
    pub fn new(parts: EngineParts) -> Arc<Self> {
        let registry = Arc::new(Mutex::new(SnapshotRegistry::new()));
        let router = EventRouter::new(
            registry.clone(),
            FramePipeline::new(parts.config.frame_diff, parts.config.busy),
        );
        let input = Arc::new(SafeInput::new(parts.input));
        let kill = KillSwitch::new(input.clone());
        Arc::new(Self {
            registry,
            router,
            primary: parts.primary,
            primary_source: parts.primary_source,
            extra: parts.extra,
            input,
            overlay: parts.overlay,
            audio: parts.audio,
            capture: parts.capture,
            tools: parts.tools,
            grounder: parts.grounder,
            decisions: parts.decisions,
            aim: Mutex::new(AimCalibration::default()),
            gate: parts.gate,
            firewall: parts.firewall,
            kill,
            yield_ctl: Arc::new(YieldControl::default()),
            pointer_active: Arc::new(AtomicBool::new(false)),
            cfg: parts.config,
            confirm_seq: AtomicU64::new(1),
            batch_seq: AtomicU64::new(1),
            busy: tokio::sync::Mutex::new(()),
            batch_running: AtomicBool::new(false),
            last_input: AtomicU64::new(0),
            last_look: AtomicU64::new(0),
            menus_for: Mutex::new(None),
            sending: Arc::default(),
            filled: Mutex::default(),
            opener: Mutex::new(None),
            used: Mutex::default(),
            looked: AtomicBool::new(false),
            typed: AtomicBool::new(false),
            unread: Mutex::new(None),
            unshown: Mutex::new(None),
            silent: AtomicU64::new(0),
            all_chosen: AtomicBool::new(false),
            changed: Mutex::new(None),
        })
    }

    pub fn router(&self) -> &Arc<EventRouter> {
        &self.router
    }
    /// The workspace's shadow tools, if a workspace is set up.
    pub fn tools(&self) -> Option<&Arc<ShadowTools>> {
        self.tools.as_ref()
    }
    pub fn registry(&self) -> &Arc<Mutex<SnapshotRegistry>> {
        &self.registry
    }
    pub fn kill_switch(&self) -> &Arc<KillSwitch> {
        &self.kill
    }
    pub fn yield_control(&self) -> &Arc<YieldControl> {
        &self.yield_ctl
    }
    pub fn input(&self) -> &Arc<SafeInput> {
        &self.input
    }
    pub fn config(&self) -> &EngineConfig {
        &self.cfg
    }
    pub fn firewall(&self) -> &Firewall {
        &self.firewall
    }

    /// Install the input backend's physical-input tap with this engine's
    /// watchdog behind it. Each raw event reaches the watchdog on the tap's
    /// own thread: Esc×2 has released every held key and button and
    /// cancelled the batch before the tap callback returns, whatever the
    /// async runtime is doing. Dropping the handle removes the tap.
    pub fn guard_physical_input(&self) -> PlatformResult<StreamHandle> {
        self.guard_physical_input_with(|_| {})
    }

    /// [`Engine::guard_physical_input`], and `notify` hears each signal
    /// once the watchdog has acted on it (an Esc×2 abort has already
    /// released and cancelled). It runs on the tap thread: it must not
    /// block.
    pub fn guard_physical_input_with(
        &self,
        notify: impl Fn(&SovereigntySignal) + Send + 'static,
    ) -> PlatformResult<StreamHandle> {
        let mut watchdog = self.watchdog();
        self.input
            .backend()
            .watch_physical_input(Box::new(move |ev| {
                if let Some(signal) = watchdog.on_event(ev) {
                    notify(&signal);
                }
            }))
    }

    /// The physical-input watchdog wired to this engine; feed it from the
    /// platform's event tap.
    pub fn watchdog(&self) -> HumanSovereignty {
        HumanSovereignty::new(
            self.cfg.sovereignty,
            self.kill.clone(),
            self.yield_ctl.clone(),
            self.pointer_active.clone(),
        )
    }

    fn backend(&self, source: ElementSource) -> Option<&Arc<dyn PlatformAccessibility>> {
        if source == self.primary_source {
            return Some(&self.primary);
        }
        self.extra
            .iter()
            .find(|(s, _)| *s == source)
            .map(|(_, b)| b)
    }

    /// Walk every source without installing a generation.
    ///
    /// Extra (page) backends report the pages of an app the primary
    /// backend observed, asked by its pid; a backend that does not serve
    /// that app answers `NotFound`. Where one answers, its elements replace
    /// the primary's view of the content inside that app's web areas, so
    /// a page is never listed twice. An extra backend that fails is left
    /// out and the primary's view kept: the OS tree is still true.
    async fn raw_snapshot(&self) -> Result<Vec<RawSnapshot>, StepError> {
        self.raw_snapshot_and(None, false).await
    }

    /// The same, with these commands of the app's closed menus, and with a
    /// browser's page or not at all yet ([`ObserveScope::with_page`]).
    async fn raw_snapshot_and(
        &self,
        menus: Option<MenuLook>,
        with_page: bool,
    ) -> Result<Vec<RawSnapshot>, StepError> {
        let scope = ObserveScope {
            visible_only: true,
            menus,
            with_page,
            ..Default::default()
        };
        let mut parts = self.primary.snapshot(&scope).await?;
        if self.extra.is_empty() {
            return Ok(parts);
        }
        let mut pids: Vec<Option<i32>> = parts.iter().map(|p| p.app.pid).collect();
        pids.sort_unstable();
        pids.dedup();
        if pids.is_empty() {
            pids.push(None);
        }
        let mut pages = Vec::new();
        for (_, b) in &self.extra {
            for &pid in &pids {
                let scope = ObserveScope {
                    pid,
                    visible_only: true,
                    ..Default::default()
                };
                let Ok(found) = b.snapshot(&scope).await else {
                    continue;
                };
                if pid.is_some() {
                    for part in parts.iter_mut().filter(|p| p.app.pid == pid) {
                        prune_web_content(part);
                    }
                }
                pages.extend(found);
            }
        }
        parts.extend(pages);
        Ok(parts)
    }

    /// Observe all sources and install a new generation. Refused with
    /// [`StepError::Busy`] while a batch runs: the new generation would
    /// make the refs it is acting on stale mid-batch (a batch observes for
    /// itself with its `observe` step, and when it fails or diverges).
    pub async fn observe(&self) -> Result<Arc<Snapshot>, StepError> {
        self.observe_as(None).await
    }

    /// [`Self::observe`] after a step that leads to another page, which comes
    /// in its own time: a browser shows the old one until then, says nothing
    /// of it, and has no page at all for a moment. So this looks again while
    /// `waits` says for how long a screen that looks like this is no answer,
    /// from now on. `None`: something else is there. That comes in pieces, so
    /// the last look is one after which nothing changed for a moment
    /// ([`PAGE_RESTS`]).
    pub async fn observe_page(
        &self,
        waits: impl Fn(&Snapshot) -> Option<Duration>,
    ) -> Result<Arc<Snapshot>, StepError> {
        let bus = self.router.bus();
        let start = Instant::now();
        let mut full = None;
        loop {
            let before = bus.last_seq();
            let seen = self.observe().await?;
            let now = Instant::now();
            let end = match waits(&seen) {
                Some(within) => {
                    full = None;
                    start + within
                }
                None => *full.get_or_insert(now + PAGE_FILLS_WITHIN),
            };
            let left = end.saturating_duration_since(now);
            if left.is_zero() {
                return Ok(seen);
            }
            let rest = Rest {
                most: PAGE_RESTS.most.min(left),
                ..PAGE_RESTS
            };
            self.rest_as(rest, before).await;
            if full.is_some() && bus.last_semantic_seq() <= before {
                return Ok(seen);
            }
        }
    }

    /// Until the returned guard is dropped, observations also list the
    /// commands in the closed menus of the app in front that share a word
    /// with `request`. Only macOS has menus that no window shows.
    pub fn look_in_menus(&self, request: &str) -> MenusListed<'_> {
        *self.menus_for.lock().unwrap_or_else(|e| e.into_inner()) = Some(request.into());
        MenusListed(self)
    }

    /// Until the returned guard is dropped, a step that sends a form, signs
    /// somebody up or books something asks first, whatever planned it: for a
    /// request that says not to, or does not say to
    /// ([`ActionContext::sending`](crate::firewall::ActionContext::sending)).
    pub fn ask_before_sending(&self, says: Sending) -> AsksFirst {
        if self.sending() == Sending::Told {
            *self.filled.lock().unwrap_or_else(|e| e.into_inner()) = forms::Filled::default();
        }
        self.sending[says as usize].fetch_add(1, Ordering::SeqCst);
        AsksFirst(self.sending.clone(), says)
    }

    /// What the requests that are carried out say about it: the strictest.
    fn sending(&self) -> Sending {
        let is_any = |s: &Sending| self.sending[*s as usize].load(Ordering::SeqCst) > 0;
        let strictest = [Sending::ToldNotTo, Sending::NotTold].into_iter();
        strictest.filter(is_any).max().unwrap_or_default()
    }

    /// Until the returned guard is dropped, `pid` is the terminal that
    /// deskmage names its steps in ([`EventRouter::set_prints_in`]). Without
    /// it, each line written there looks like what the step set off.
    pub fn prints_in(&self, pid: i32) -> PrintsIn<'_> {
        self.router.set_prints_in(Some(pid));
        PrintsIn(self)
    }

    /// The names of the open apps. Empty where the system cannot say.
    pub async fn open_apps(&self) -> Vec<String> {
        self.primary.apps().await.unwrap_or_default()
    }

    /// Today's date, written out. `None` where the system cannot say.
    pub async fn today(&self) -> Option<String> {
        self.primary.today().await.unwrap_or_default()
    }

    /// Wait until the apps have taken in the last input ([`Rest`]): until
    /// it changes something, and then until nothing changes for a moment.
    /// An app says at once that a button was pressed, but the dialog it
    /// opens takes a while to be there, and whoever looks before it is sees
    /// the old screen.
    pub async fn rest(&self) {
        self.rest_since(self.last_input.load(Ordering::SeqCst))
            .await;
    }

    /// The same for an input that came after the event `since`.
    async fn rest_since(&self, since: u64) {
        self.rest_as(self.cfg.rest, since).await;
    }

    async fn rest_as(&self, r: Rest, since: u64) {
        let bus = self.router.bus();
        let mut rx = bus.subscribe();
        let start = Instant::now();
        let end = start + r.most;
        // After a change: until when it is quiet, and what was there is gone.
        let after = |change: Instant| match bus.last_brought() {
            Some((seq, at)) if seq > since => (at + r.fade).max(change + r.quiet),
            _ => change + r.quiet,
        };
        let mut until = match bus.last_semantic_seq() > since {
            true => after(start),
            false => start + r.first,
        };
        while Instant::now() < end {
            tokio::select! {
                biased;
                ev = rx.recv() => match ev {
                    // A frame says nothing about what can be read.
                    Ok(UiEvent { kind: UiEventKind::Frame(_), .. }) => {}
                    Ok(ev) => until = after(ev.at),
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        until = after(Instant::now());
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                },
                () = tokio::time::sleep_until(until.min(end)) => return,
            }
        }
    }

    /// Observe and install for the running batch.
    async fn observe_now(&self, run: &Run) -> Result<Arc<Snapshot>, StepError> {
        self.observe_as(Some(&run.cancel)).await
    }

    /// `batch`: what stops the batch that this is for.
    async fn observe_as(
        &self,
        batch: Option<&CancellationToken>,
    ) -> Result<Arc<Snapshot>, StepError> {
        if batch.is_none() && self.batch_running.load(Ordering::SeqCst) {
            return Err(StepError::Busy);
        }
        let request = self.menus_for.lock().map(|r| r.clone());
        let menus = request.unwrap_or_default().map(MenuLook::About);
        let (before, parts) = self.look_once_it_answers(batch, menus).await?;
        let mut registry = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        // Checked again where it counts: a batch that started while the
        // sources were read must not find its refs replaced.
        if batch.is_none() && self.batch_running.load(Ordering::SeqCst) {
            return Err(StepError::Busy);
        }
        let installed = registry
            .install(parts)
            .map_err(|e| StepError::Platform(PlatformError::Backend(e.to_string())))?;
        self.last_look.store(before, Ordering::SeqCst);
        self.looked.store(true, Ordering::SeqCst);
        self.typed.store(false, Ordering::SeqCst);
        Ok(installed)
    }

    /// All that can be seen, and the last event before that look. An app in
    /// front that is still starting is given a moment: it tells nothing of
    /// its window before. So is a browser that does not tell of its page yet.
    async fn look_once_it_answers(
        &self,
        batch: Option<&CancellationToken>,
        menus: Option<MenuLook>,
    ) -> Result<(u64, Vec<RawSnapshot>), StepError> {
        let never = CancellationToken::new();
        let cancel = batch.unwrap_or(&never);
        let mut news = self.router.bus().subscribe();
        let end = Instant::now() + self.cfg.app_window_timeout;
        loop {
            let before = self.router.bus().last_seq();
            let more = Instant::now() < end && !cancel.is_cancelled();
            match self.raw_snapshot_and(menus.clone(), more).await {
                Err(StepError::Platform(PlatformError::Starting(_))) if more => {}
                parts => return Ok((before, parts?)),
            }
            heard_or(cancel, &mut news, end.min(Instant::now() + LOOK_AGAIN)).await;
        }
    }

    fn set_batch_running(&self, running: bool) {
        let _registry = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        self.batch_running.store(running, Ordering::SeqCst);
    }

    /// A screenshot of `region` for a model, masked with every secure
    /// field known: those of a fresh look at the screen (which installs
    /// no generation, so the model's refs stay valid) and those of the
    /// latest snapshot.
    pub async fn masked_screenshot(&self, region: Rect) -> Result<MaskedFrame, StepError> {
        let capture = self
            .capture
            .as_ref()
            .ok_or_else(|| PlatformError::unsupported("screen capture"))?;
        // A page that is not told of yet may have such a field too.
        let (_, parts) = self.look_once_it_answers(None, None).await?;
        let mut mask = SecureFieldMask::from_raw(&parts);
        if let Some(s) = self.current_snapshot() {
            mask = mask.union(&SecureFieldMask::from_snapshot(&s));
        }
        Ok(capture.screenshot(region, &mask).await?)
    }

    /// Where keys go now, for [`Self::run_planned`]. `None`: nothing is in
    /// front.
    pub async fn keys_go_to(&self) -> Option<KeysGoTo> {
        let (front, source) = self.frontmost().await.ok()?;
        let focus = self.focused(source).await.ok().flatten();
        Some(KeysGoTo {
            front,
            source,
            focus,
        })
    }

    /// The latest installed snapshot, if any.
    pub fn snapshot(&self) -> Option<Arc<Snapshot>> {
        self.current_snapshot()
    }

    fn current_snapshot(&self) -> Option<Arc<Snapshot>> {
        self.registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current()
    }

    /// Frontmost app, enriched with the page context of an extra backend
    /// (CDP) that owns the same process.
    async fn frontmost(&self) -> Result<(AppContext, ElementSource), StepError> {
        let app = self.primary.frontmost().await?;
        for (src, b) in &self.extra {
            if let Ok(page) = b.frontmost().await
                && page.pid.is_some()
                && page.pid == app.pid
            {
                return Ok((page, *src));
            }
        }
        Ok((app, self.primary_source))
    }

    /// As [`Self::frontmost`], with an empty context if nothing is in front
    /// (an empty desktop).
    async fn front_if_any(&self) -> Result<(AppContext, ElementSource), StepError> {
        match self.frontmost().await {
            Err(StepError::Platform(PlatformError::NotFound(_))) => {
                Ok((AppContext::default(), self.primary_source))
            }
            r => r,
        }
    }

    /// What is in front, once a window is. One that opens is not for a moment,
    /// and nobody knows what keys would go to. `without`: the step needs none.
    async fn front_comes(
        &self,
        run: &Run,
        without: bool,
    ) -> Result<(AppContext, ElementSource), StepError> {
        let mut news = self.router.bus().subscribe();
        let end = Instant::now() + FIELD_COMES_WITHIN;
        loop {
            let now = Instant::now();
            match self.frontmost().await {
                Err(StepError::Platform(PlatformError::NotFound(_)))
                    if !without && now < end && !run.cancel.is_cancelled() => {}
                Err(StepError::Platform(PlatformError::NotFound(_))) if without => {
                    return self.front_if_any().await;
                }
                r => return r,
            }
            heard(run, &mut news, end.min(now + LOOK_AGAIN)).await;
        }
    }

    async fn focused(&self, source: ElementSource) -> Result<Option<LiveElement>, StepError> {
        let b = self.backend(source).ok_or(StepError::NoBackend(source))?;
        Ok(b.focused().await?)
    }

    /// The element in `app` that gets the keys of `action`. The step before
    /// may still be moving the focus, or have opened a window that has yet to
    /// put it somewhere. So this waits a little, on events, for it to reach
    /// the field that was clicked, or one for the text: words are lost on a
    /// button, and to clear anything but a text first is to delete it. If it
    /// does not leave the field it was in, that gets nothing. The one that was
    /// clicked stands in where the app does not tell the focus.
    async fn focus_for(
        &self,
        run: &Run,
        source: ElementSource,
        app: &AppContext,
        action: &Action,
    ) -> Result<Option<LiveElement>, StepError> {
        let clears = matches!(
            action,
            Action::Type {
                clear_first: true,
                ..
            }
        );
        let takes_it = |f: Option<&LiveElement>| {
            let cleared = !clears || crate::firewall::takes_away_text(f.map(|l| &l.role), app);
            cleared && !f.is_some_and(|l| is_no_field_for(action, l))
        };
        let began = Instant::now();
        let stays = |f: &LiveElement| run.moving.as_ref().is_some_and(|m| m.starts_in(f));
        // What had the focus may be under what was clicked, as a text is under
        // the box to search it. That gets it a moment later.
        let too_soon = |l: &LiveElement| {
            run.inputs > 0 && stays(l) && Instant::now() < began + FOCUS_MOVES_WITHIN
        };
        let arrived = |f: Option<&LiveElement>| match &run.moving {
            Some(m) => f.is_some_and(|l| m.arrives_in(l) && !too_soon(l)),
            None => takes_it(f),
        };
        // The list of a combo box may get keys wherever the focus is.
        let list = |m: &Moving| m.to.role == Role::ComboBox;
        let for_a_list =
            matches!(action, Action::Key { .. }) && run.moving.as_ref().is_some_and(list);
        // Subscribe before looking: a move between the two is seen.
        let mut rx = self.router.bus().subscribe();
        loop {
            let now = Instant::now();
            let focused = self.focused(source).await?;
            let within = match (&run.moving, &focused) {
                (None, _) => FIELD_COMES_WITHIN,
                (Some(_), Some(l)) if stays(l) => PAGE_FOCUSES_WITHIN,
                (Some(_), _) => FOCUS_MOVES_WITHIN,
            };
            let deadline = began + within;
            // It has been waited for, if it was to leave.
            let last = run.inputs == 0 || run.left.is_some() || now >= deadline;
            if arrived(focused.as_ref()) || run.cancel.is_cancelled() {
                return Ok(or_clicked(run, focused));
            }
            if last {
                return match focused {
                    Some(l) if l.role.is_text_input() && stays(&l) && !for_a_list => {
                        Err(not_there(&l))
                    }
                    f => Ok(or_clicked(run, f)),
                };
            }
            // Not every app says that it moved.
            heard(run, &mut rx, deadline.min(now + LOOK_AGAIN)).await;
        }
    }

    /// The button that Return presses in the window that gets the keys, if
    /// it has one that can be pressed and its app tells. An error, if the app
    /// does not answer: it may be "Delete", and nobody would be asked.
    async fn default_button(
        &self,
        source: ElementSource,
        near: Option<NativeHandle>,
        pid: Option<i32>,
    ) -> Result<Option<LiveElement>, StepError> {
        let Some(backend) = self.backend(source) else {
            return Ok(None);
        };
        match backend.default_button(near, pid).await {
            Err(e @ PlatformError::Timeout(_)) => Err(e.into()),
            button => Ok(button.ok().flatten().filter(|b| b.enabled)),
        }
    }

    /// Say on the pill what is being done.
    fn say(&self, run: &mut Run, action: &Action, target: Option<&LiveElement>) {
        run.doing = doing(action, target);
        self.overlay(
            run,
            OverlayCommand::Pill {
                mode: if run.mode == ExecMode::Guide {
                    PillMode::Guide
                } else {
                    PillMode::Act
                },
                text: run.doing.clone(),
            },
        );
    }

    /// Say on the pill what goes on between batches: that a model thinks.
    /// The next batch has the pill to itself. With no text it goes.
    pub fn say_meanwhile(&self, text: &str) {
        let Some(o) = &self.overlay else { return };
        let mode = if text.is_empty() {
            PillMode::Idle
        } else {
            PillMode::Thinking
        };
        let _ = o.apply(OverlayCommand::Pill {
            mode,
            text: text.into(),
        });
    }

    fn overlay(&self, run: &Run, cmd: OverlayCommand) {
        let Some(o) = &self.overlay else { return };
        let is_pill = matches!(cmd, OverlayCommand::Pill { .. });
        let is_cursor = matches!(cmd, OverlayCommand::Cursor { visible: true, .. });
        if o.apply(cmd).is_ok() {
            if is_pill {
                run.mark(Clock::Feedback);
            }
            if is_cursor {
                run.mark(Clock::Pointer);
            }
        }
    }

    // ---------------------------------------------------------------- resolve

    /// The element a ref stands for, and its handle. A change on the screen
    /// voids refs; a fresh look, which installs no new generation, then
    /// tells whether it touched anything one would act on. So a tooltip
    /// that comes up between two steps does not cost the planner a turn.
    async fn element_of(&self, token: ElementToken) -> Result<(Element, NativeHandle), StepError> {
        match self.element_amid(token).await? {
            (el, handle, None) => Ok((el, handle)),
            (_, _, Some(void)) => Err(void),
        }
    }

    /// [`Self::element_of`], or, on a screen that is not what it was, the
    /// element if it is untouched ([`SnapshotRegistry::untouched`]), and the
    /// error that its ref is void.
    async fn element_amid(
        &self,
        token: ElementToken,
    ) -> Result<(Element, NativeHandle, Option<StepError>), StepError> {
        let typed = self.typed.load(Ordering::SeqCst);
        let mut looks = 0;
        loop {
            let (found, changes) = {
                let reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
                (reg.resolve(token), reg.changes())
            };
            let void = match found {
                Ok(r) => return Ok((r.element, r.handle, None)),
                Err(e @ TokenError::Invalidated { .. }) if looks < MAX_LOOKS => e,
                Err(e) => return Err(e.into()),
            };
            looks += 1;
            let Ok(parts) = self.raw_snapshot().await else {
                return Err(void.into());
            };
            let mut reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            match reg.reaffirm(&parts, changes, typed) {
                Reaffirmed::TooEarly => {}
                Reaffirmed::Changed => {
                    return match reg.untouched(token, &parts) {
                        Some((el, handle)) => Ok((el, handle, Some(void.into()))),
                        None => Err(void.into()),
                    };
                }
                Reaffirmed::Same => {
                    let r = reg.resolve(token)?;
                    return Ok((r.element, r.handle, None));
                }
            }
        }
    }

    /// What a void ref stood for, if that has the focus: keys go there, no
    /// matter where it is now, or what else the screen shows. A field that
    /// is called by its text (a file's new name) has another name once it is
    /// filled in. And a page may put a new field where the old one was, as soon
    /// as something is written in it: a search that makes suggestions. It has
    /// the same name then, and what the step before `wrote`. `None` as well for
    /// a ref that still holds, unless what it stood for is `gone`.
    async fn has_the_keys(
        &self,
        token: ElementToken,
        label_assert: Option<&str>,
        role_assert: Option<&str>,
        wrote: Option<&str>,
        gone: bool,
    ) -> Option<(Resolved, StepError)> {
        let (el, void) = {
            let reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            match reg.voided(token) {
                Some((el, void)) => (el, void.into()),
                None if gone => (reg.known(token)?.0, no_longer_there()),
                None => return None,
            }
        };
        let live = self.focused(el.source).await.ok()??;
        let name = |label: &str, value: Option<&str>| {
            Some(label_key(label)).filter(|l| value.map(label_key).as_ref() != Some(l))
        };
        let same = el.identity != 0
            && el.identity == live.identity
            && el.role == live.role
            && name(&el.label, el.value.as_deref()) == name(&live.label, live.value.as_deref());
        let in_its_place = wrote.is_some_and(|text| {
            let called = label_key(&el.label);
            (el.role.is_text_input() && live.role.is_text_input())
                && (!called.is_empty() && called == label_key(&live.label))
                && live.value.as_deref() == Some(text)
        });
        let same = same || in_its_place;
        let meant = label_assert
            .is_none_or(|l| label_matches(&label_key(&el.label), &label_key(l), false))
            && role_assert.is_none_or(|r| Role::from_name(r) == el.role);
        (same && meant).then(|| {
            let r = Resolved {
                source: el.source,
                point: live.frame.center(),
                live: Some(live),
                recognized: None,
                described: None,
                blind: false,
            };
            (r, void)
        })
    }

    /// [`Self::has_the_keys`] for a field that is gone since a step `wrote` in
    /// it: a page takes a moment to put another one in its place, and the focus
    /// there.
    async fn gets_the_keys(
        &self,
        run: &Run,
        token: ElementToken,
        label_assert: Option<&str>,
        role_assert: Option<&str>,
        wrote: &str,
    ) -> Option<(Resolved, StepError)> {
        let mut news = self.router.bus().subscribe();
        let until = Instant::now() + PAGE_FOCUSES_WITHIN;
        let (el, handle) = {
            let reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            reg.known(token)?
        };
        let there = self.backend(el.source)?.read_live(handle).await;
        if !matches!(
            there,
            Err(PlatformError::ElementGone | PlatformError::NotFound(_))
        ) {
            return None;
        }
        loop {
            let now = Instant::now();
            let keys = self.has_the_keys(token, label_assert, role_assert, Some(wrote), true);
            let keys = keys.await;
            if keys.is_some() || now >= until || run.cancel.is_cancelled() {
                return keys;
            }
            heard(run, &mut news, until.min(now + LOOK_AGAIN)).await;
        }
    }

    /// Has what deskmage typed since the snapshot changed only places on the
    /// screen? The installed snapshot then has the new ones.
    async fn only_pushed_aside(&self) -> bool {
        if !self.typed.load(Ordering::SeqCst) {
            return false;
        }
        for _ in 0..MAX_LOOKS {
            let changes = {
                let reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
                reg.changes()
            };
            let Ok(parts) = self.raw_snapshot().await else {
                return false;
            };
            let mut reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            match reg.reaffirm(&parts, changes, true) {
                Reaffirmed::TooEarly => {}
                r => return r == Reaffirmed::Same,
            }
        }
        false
    }

    /// `el` read live through `handle`: still there, with the role, frame
    /// and label the snapshot saw (and what the caller asserts).
    async fn verify_live(
        &self,
        el: &Element,
        handle: NativeHandle,
        label_assert: Option<&str>,
        role_assert: Option<&str>,
    ) -> Result<LiveElement, StepError> {
        let backend = self
            .backend(el.source)
            .ok_or(StepError::NoBackend(el.source))?;
        let live = backend.read_live(handle).await.map_err(|e| match e {
            PlatformError::ElementGone | PlatformError::NotFound(_) => no_longer_there(),
            e => StepError::Platform(e),
        })?;
        if live.role != el.role {
            return Err(StepError::Shifted(format!(
                "role {} became {}",
                el.role, live.role
            )));
        }
        if !live.frame.approx_eq(&el.frame, self.cfg.frame_tolerance_pt) {
            return Err(StepError::Shifted(format!(
                "moved from ({:.0},{:.0} {:.0}×{:.0}) to ({:.0},{:.0} {:.0}×{:.0})",
                el.frame.x,
                el.frame.y,
                el.frame.w,
                el.frame.h,
                live.frame.x,
                live.frame.y,
                live.frame.w,
                live.frame.h
            )));
        }
        if label_key(&live.label) != label_key(&el.label) {
            return Err(StepError::Shifted(format!(
                "label {:?} became {:?}",
                el.label, live.label
            )));
        }
        if let Some(want) = label_assert {
            let (have, want_n) = (label_key(&live.label), label_key(want));
            if want_n.is_empty() || !label_matches(&have, &want_n, false) {
                return Err(StepError::LabelMismatch {
                    expected: want.to_string(),
                    actual: live.label.clone(),
                });
            }
        }
        if let Some(r) = role_assert
            && Role::from_name(r) != live.role
        {
            return Err(StepError::LabelMismatch {
                expected: format!("role {r}"),
                actual: format!("role {}", live.role),
            });
        }
        Ok(live)
    }

    /// The element of the installed snapshot with this label, its handle,
    /// and whether the model's aim had to pick it from several. Both are
    /// read under the lock that found the element valid: a label names
    /// what to act on, not a snapshot, so the caller checks this element
    /// against the live one, and never looks its token up again (the
    /// snapshot may be replaced or invalidated in between, by events from
    /// other threads, and that is no reason to fail a label).
    fn find_label(
        &self,
        label: &str,
        role: Option<&Role>,
        aim: Option<(Point, f64)>,
        fits: fn(&Role) -> Fit,
    ) -> Result<Option<(Element, NativeHandle, bool)>, StepError> {
        let reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        let Some(snap) = reg.current().filter(|_| !reg.needs_refresh()) else {
            return Ok(None);
        };
        let found = |t: &ElementToken, picked: bool| {
            reg.resolve(*t).ok().map(|r| (r.element, r.handle, picked))
        };
        let all = reg.find_by_label(label, role, false);
        if all.len() <= 1 {
            return Ok(all.first().and_then(|t| found(t, false)));
        }
        let exact = reg.find_by_label(label, role, true);
        let candidates: Vec<LabelCandidate> = all
            .iter()
            .map(|t| {
                let e = snap.get(t.index);
                LabelCandidate {
                    exact: exact.contains(t),
                    fit: e.map_or(Fit::No, |e| fits(&e.role)),
                    interactive: e.is_some_and(|e| e.role.is_interactive()),
                    shown: !in_closed_menu(&snap.elements, t.index as usize),
                    enabled: e.is_some_and(|e| e.enabled),
                }
            })
            .collect();
        if let Some(i) = pick_label_match(&candidates) {
            return Ok(found(&all[i], false));
        }
        let frames: Vec<Rect> = all
            .iter()
            .map(|t| snap.get(t.index).map_or_else(Rect::default, |e| e.frame))
            .collect();
        match aim.and_then(|(p, reach)| pick_by_aim(&frames, p, reach)) {
            Some(i) => Ok(found(&all[i], true)),
            None => Err(StepError::Ambiguous {
                label: label.to_string(),
                count: all.len(),
            }),
        }
    }

    /// Where the model aimed, in global points.
    fn aimed_point(&self, p: PointSpec) -> Result<Point, StepError> {
        match p {
            PointSpec::Global { x, y } => Ok(Point::new(x, y)),
            PointSpec::Norm { x, y } => NormPoint::new(u32::from(x), u32::from(y))
                .and_then(|n| n.to_global(&self.cfg.screen))
                .map_err(|e| StepError::Invalid(e.to_string())),
        }
    }

    /// How far from a control a model's aim may land and still pick it
    /// from others with the same name: a quarter of the screen's diagonal.
    fn aim_reach(&self) -> f64 {
        self.cfg.screen.w.hypot(self.cfg.screen.h) / 4.0
    }

    /// The screen aim landmarks belong to: the observed app and window.
    fn screen_key(&self) -> Option<ScreenKey> {
        let snap = self.current_snapshot()?;
        let app = snap
            .app_for(self.primary_source)
            .or_else(|| snap.apps.first().map(|(_, a)| a))?;
        Some(ScreenKey {
            pid: app.pid,
            app: app.name.clone(),
            window: app.window_title.clone(),
        })
    }

    fn calibration(&self) -> std::sync::MutexGuard<'_, AimCalibration> {
        self.aim.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The element under `at`, a place of the screen, if a source reports
    /// one.
    async fn hit(&self, at: Point) -> Hit {
        let system = self.primary.hit_test(at).await;
        let mut blind = matches!(system, Err(PlatformError::Blind));
        let top = system.unwrap_or_default();
        for (source, b) in &self.extra {
            // A page that does not know where its window is knows only its
            // own places.
            if !b.sees_places().await.unwrap_or(false) {
                continue;
            }
            match b.hit_test(at).await {
                // It tells what it has there, whatever is over its window.
                Ok(Some(l)) => {
                    let seen = match &top {
                        Some(t) => same_app(&t.app, &l.app) && !self.is_around_a_page(t).await,
                        None => !blind && self.is_in_front(&l.app).await,
                    };
                    if seen {
                        return Hit {
                            source: *source,
                            live: Some(l),
                            blind: false,
                        };
                    }
                }
                Err(PlatformError::Blind) => blind = true,
                Ok(None) | Err(_) => {}
            }
        }
        Hit {
            source: self.primary_source,
            blind: blind && top.is_none(),
            live: top,
        }
    }

    async fn is_in_front(&self, app: &AppContext) -> bool {
        let front = self.primary.frontmost().await;
        front.is_ok_and(|f| same_app(&f, app))
    }

    /// Is `l`, of a browser, a part of the browser itself (its “Allow”, the
    /// buttons beside the address), and not of a page?
    async fn is_around_a_page(&self, l: &LiveElement) -> bool {
        let all = self.holders(self.primary_source, l).await;
        let all = all.unwrap_or_else(|| vec![holder(l)]);
        let its = |h: &Holder| takes_clicks(&h.role) || is_layer(&h.role) && h.role != Role::Window;
        all.iter().any(its) && !all.iter().any(|h| h.role == Role::WebArea)
    }

    /// `l`, then what holds it, up to its window: as its app tells now, or
    /// by the last snapshot where it does not. `None` if neither knows.
    async fn holders(&self, source: ElementSource, l: &LiveElement) -> Option<Vec<Holder>> {
        if let Some(b) = self.backend(source)
            && let Ok(all) = b.holders(l.handle).await
            && !all.is_empty()
        {
            return Some(all);
        }
        let reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        let snap = reg.current()?;
        let known = |e: &&Element| e.source == source && e.identity == l.identity;
        let mut at = snap.elements.iter().find(known);
        let mut all = Vec::new();
        while let Some(e) = at {
            all.push(Holder {
                handle: reg.handle_of(e)?,
                identity: e.identity,
                role: e.role.clone(),
            });
            at = e.parent.and_then(|p| snap.get(p));
        }
        (!all.is_empty()).then_some(all)
    }

    /// `h`, which is `hit` or holds it, to act on. One that cannot be read
    /// any more is judged by what is in it.
    async fn holder_live(
        &self,
        source: ElementSource,
        h: &Holder,
        hit: LiveElement,
    ) -> LiveElement {
        if h.handle == hit.handle || h.identity != 0 && h.identity == hit.identity {
            return hit;
        }
        match self.backend(source) {
            Some(b) => b.read_live(h.handle).await.unwrap_or(hit),
            None => hit,
        }
    }

    /// What a click in the middle of `t` goes to: `t`, or a control that is
    /// in it (a button in a group, a link in a row) or that it is a part of
    /// (the button whose text it is). The step is judged, shown for approval
    /// and done as that one. Judged by the group's name, a click on
    /// “Toolbar” could press the “Send” in it unasked. Fails where something
    /// else of the same app lies over it.
    async fn landing(&self, t: Resolved) -> Result<Resolved, StepError> {
        let Some(live) = &t.live else {
            return Ok(t);
        };
        // A page is clicked in, not the screen: only it is asked.
        let hit = match self.backend(t.source) {
            Some(page) if t.source == ElementSource::Cdp => Hit {
                source: t.source,
                live: page.hit_test(t.point).await.ok().flatten(),
                blind: false,
            },
            _ => self.hit(t.point).await,
        };
        // What a control is, is known: `covered` sees to what is over it.
        let vague = !takes_clicks(&live.role);
        let Hit {
            source,
            live: Some(hit),
            ..
        } = hit
        else {
            let blind = hit.blind && vague;
            return Ok(Resolved { blind, ..t });
        };
        let same = source == t.source && same_thing(&hit, live);
        if hit.app.pid != live.app.pid || same && !vague {
            return Ok(t);
        }
        let on = |live| Resolved {
            source,
            live: Some(live),
            blind: false,
            ..t.clone()
        };
        let Some(over) = self.holders(source, &hit).await else {
            // Nobody knows what this is a part of: it stands for itself.
            return match (vague, takes_clicks(&hit.role)) {
                (true, _) if !same => self.reached(on(hit)).await,
                (false, true) => Err(StepError::Covered(called(&hit))),
                _ => self.reached(t).await,
            };
        };
        if in_tooltip(&over) {
            return Ok(Resolved { blind: vague, ..t });
        }
        // The page in a window of the browser, say, has names of its own.
        let own = match source == t.source {
            true => self
                .holders(source, live)
                .await
                .unwrap_or_else(|| vec![holder(live)]),
            false => over.last().cloned().into_iter().collect(),
        };
        match under(&over, &own) {
            Under::Target => self.reached(t).await,
            Under::Control(c) => {
                let control = on(self.holder_live(source, &c, hit).await);
                self.reached(control).await
            }
            Under::Other(o) => {
                let what = self.holder_live(source, &o, hit).await;
                match same_thing(&what, live) {
                    true => Ok(t),
                    false => Err(StepError::Covered(called(&what))),
                }
            }
        }
    }

    /// `t`, if a click in its middle reaches it as far as its page knows. Not
    /// all that lies over something there is told to accessibility: an empty
    /// box, a picture, the frame of an advert.
    async fn reached(&self, t: Resolved) -> Result<Resolved, StepError> {
        match self.in_its_way(&t).await {
            Ok(None) | Err(PlatformError::Unsupported(_)) => Ok(t),
            Ok(Some(what)) => Err(StepError::Covered(what)),
            Err(e) => Err(e.into()),
        }
    }

    async fn in_its_way(&self, t: &Resolved) -> PlatformResult<Option<String>> {
        match (&t.live, self.backend(t.source)) {
            (Some(live), Some(b)) => b.clicked_instead(live.handle, t.point).await,
            _ => Ok(None),
        }
    }

    /// `t`, an element of a page, once the page has it in view and clear of
    /// what it keeps at its edges: a click is judged by what it will land on,
    /// and not by what was there before the page was scrolled.
    async fn in_view(&self, run: &Run, index: usize, t: Resolved) -> Result<Resolved, StepEnd> {
        let (Some(live), Some(page)) = (&t.live, self.backend(t.source)) else {
            return Ok(t);
        };
        // A place in it that was pointed at is on the screen.
        if t.point.distance(live.frame.center()) > 1.0 {
            return Ok(t);
        }
        if run.mode == ExecMode::Drive {
            self.wait_resumed(run, index).await?;
        }
        let gone = |e: PlatformError| refused(index, e.into());
        if !page
            .bring_into_view(live.handle, true)
            .await
            .map_err(gone)?
        {
            return Ok(t);
        }
        let live = page.read_live(live.handle).await.map_err(gone)?;
        Ok(Resolved {
            point: live.frame.center(),
            live: Some(live),
            ..t
        })
    }

    /// [`Self::resolve`], or `None` once the batch is stopped (the wait for
    /// a grounding model's answer is dropped with it).
    ///
    /// The dialog that a step opens may not be there yet when the next one
    /// names a field in it, or what was there before not be gone. A name that
    /// is nowhere, or there twice, is looked for once more when the apps have
    /// taken in what was done, and only then `beyond` the elements.
    async fn resolve_until_stopped(
        &self,
        run: &mut Run,
        t: &Target,
        beyond: Beyond,
    ) -> Option<Result<Resolved, StepError>> {
        let stop = run.cancel.clone();
        let look = async {
            if t.label.is_some() && run.stirred {
                let found = self.resolve(run, t, Beyond::Nowhere).await;
                let unclear = matches!(
                    found,
                    Err(StepError::NotFound(_) | StepError::Ambiguous { .. })
                );
                if !unclear {
                    return found;
                }
                run.stirred = false;
                self.rest().await;
            }
            self.resolve(run, t, beyond).await
        };
        tokio::select! {
            biased;
            () = stop.cancelled() => None,
            r = look => Some(r),
        }
    }

    /// What a step names, among the elements or `beyond` them.
    async fn resolve(
        &self,
        run: &mut Run,
        t: &Target,
        beyond: Beyond,
    ) -> Result<Resolved, StepError> {
        let aimed = t.point.map(|p| self.aimed_point(p)).transpose()?;
        // A name (or ref) decides. The model's point only chooses between
        // controls that share the name, and becomes a landmark.
        if t.element.is_some() || t.label.is_some() {
            match self.resolve_named(run, t, aimed, beyond).await {
                Ok((r, how)) => {
                    // How far off the point was shows only where the place
                    // of what was meant is known.
                    if let (Some(a), Some(at)) = (aimed, r.place()) {
                        run.aim = Some(AimReport::found(how, a, at));
                        if let Some(k) = self.screen_key() {
                            self.calibration().record(&k, a, at);
                        }
                    }
                    return Ok(r);
                }
                // A label nothing on the screen carries, not even as text:
                // the description, if there is one, is looked for by eye.
                Err(StepError::NotFound(_))
                    if t.element.is_none() && t.vla_hint.is_some() && beyond != Beyond::Nowhere => {
                }
                Err(e) => return Err(e),
            }
        }
        if let Some(hint) = &t.vla_hint {
            return self.resolve_described(run, hint, aimed).await;
        }
        match aimed {
            Some(a) => Ok(self.resolve_point(run, a).await),
            None => Err(StepError::Invalid("the target names nothing".into())),
        }
    }

    /// A bare point: this screen's landmarks correct the aim.
    async fn resolve_point(&self, run: &mut Run, a: Point) -> Resolved {
        let fixed = self
            .screen_key()
            .and_then(|k| self.calibration().correct(&k, a));
        let at = match fixed {
            Some((to, n)) => {
                let to = clamp_point(&self.cfg.screen, to);
                run.aim = Some(AimReport::calibrated(a, to, n));
                to
            }
            None => a,
        };
        let hit = self.hit(at).await;
        Resolved {
            source: hit.source,
            live: hit.live,
            point: at,
            recognized: None,
            described: None,
            blind: hit.blind,
        }
    }

    /// Do all sources know where on the screen their elements are?
    async fn sees_places(&self) -> bool {
        for b in std::iter::once(&self.primary).chain(self.extra.iter().map(|(_, b)| b)) {
            if !b.sees_places().await.unwrap_or(false) {
                return false;
            }
        }
        true
    }

    /// A described target (`vla_hint`), found by the grounding model; else
    /// (no model, or it failed) by the text the description quotes; else
    /// at the planner's point. A model that looked and did not find it is
    /// believed over the planner's point: the step fails as not found.
    async fn resolve_described(
        &self,
        run: &mut Run,
        hint: &str,
        aimed: Option<Point>,
    ) -> Result<Resolved, StepError> {
        // The model looked and did not find it; why it could not look.
        let mut missed = false;
        let mut down = None;
        if let Some(g) = self.grounder.clone() {
            match self.ground_with(&*g, hint, aimed).await {
                Ok(r) => {
                    run.aim = Some(AimReport::grounded(g.model(), aimed, r.point));
                    return Ok(r);
                }
                Err(GroundError::Unavailable(why)) => down = Some(why),
                Err(GroundError::NotFound | GroundError::BadAnswer(_)) => missed = true,
            }
        }
        // Text the description quotes is evidence on the screen, not a
        // guess: it counts even after the model missed.
        let quoted = ground::quoted(hint);
        if let Some(text) = quoted {
            let parts = self.raw_snapshot().await?;
            let aim = aimed.map(|p| (p, self.aim_reach()));
            if let Some(mut r) = self.find_text(text, aim, &parts).await? {
                r.described = Some(hint.to_string());
                if let Some(a) = aimed {
                    run.aim = Some(AimReport::found(AimHow::Ocr, a, r.point));
                }
                return Ok(r);
            }
        }
        match aimed {
            // A model that looked is believed over the planner's point.
            _ if missed => Err(StepError::NotFound(hint.to_string())),
            Some(a) => {
                let mut r = self.resolve_point(run, a).await;
                r.described = Some(hint.to_string());
                Ok(r)
            }
            None if quoted.is_some() => Err(StepError::NotFound(hint.to_string())),
            None => Err(StepError::Unsupported(match down {
                Some(why) => format!(
                    "the grounding model is not available ({why}), and the description \
                     quotes no text to look for: name the target, or give a point"
                ),
                None => "no grounding model is set up (see `deskmage models`), and the \
                         description quotes no text to look for: name the target by its ref \
                         or label, or give a point"
                    .into(),
            })),
        }
    }

    /// Ask the decision gate whether a step is risky, waiting no longer
    /// than `risk_timeout` and stopping at once for a stop. A model that
    /// looks is shown the (masked) screen around the target.
    async fn check_risk(
        &self,
        run: &Run,
        gate: &DecisionGate,
        q: &Question,
        at: Option<Point>,
    ) -> Result<RiskCheck, StepEnd> {
        let started = Instant::now();
        let ask = async {
            let frame = if gate.sees() {
                self.masked_screenshot(self.cfg.screen).await.ok()
            } else {
                None
            };
            let frame = match (frame, at) {
                (Some(f), Some(p)) => {
                    let side = self.cfg.ground_region_pt * 1.5;
                    match ground::region_around(&f, p, side).and_then(|r| f.crop(r)) {
                        Some(c) => Some(c),
                        None => Some(f),
                    }
                }
                (f, None) => f,
                (None, _) => None,
            };
            gate.ask(q, frame.as_ref()).await
        };
        let got = tokio::select! {
            biased;
            _ = run.cancel.cancelled() => {
                return Err(StepEnd::Stop(BatchStatus::Aborted { cause: self.abort_cause(run) }));
            }
            r = tokio::time::timeout(self.cfg.risk_timeout, ask) => r,
        };
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        let unanswered = |error: String| RiskCheck {
            model: gate.model().to_string(),
            p: None,
            calibrated: false,
            raised: self.cfg.risk_fail_closed,
            elapsed_ms,
            error: Some(error),
        };
        Ok(match got {
            Ok(Ok(d)) => {
                let p = d.p(q, RISKY).unwrap_or(0.0);
                RiskCheck {
                    model: d.model,
                    p: Some(p),
                    calibrated: d.calibrated,
                    raised: p >= self.cfg.risk_threshold,
                    elapsed_ms,
                    error: None,
                }
            }
            Ok(Err(e)) => unanswered(e.to_string()),
            Err(_) => unanswered(format!(
                "no answer in {} ms",
                self.cfg.risk_timeout.as_millis()
            )),
        })
    }

    /// Ask `g` where `hint` is: first in the region around the planner's
    /// point (only a model that says when a target is not there), then on
    /// the whole screen. The answer is verified: it must be on the screen,
    /// as sure as the model must be, and a control-sized element under it
    /// is acted on at its centre.
    async fn ground_with(
        &self,
        g: &dyn Grounder,
        hint: &str,
        aimed: Option<Point>,
    ) -> Result<Resolved, GroundError> {
        let screen = self
            .masked_screenshot(self.cfg.screen)
            .await
            .map_err(|e| GroundError::Unavailable(e.to_string()))?;
        let region = aimed
            .filter(|_| g.says_not_found())
            .and_then(|a| ground::region_around(&screen, a, self.cfg.ground_region_pt))
            .and_then(|r| screen.crop(r));
        let mut miss = GroundError::NotFound;
        for frame in region.iter().chain(std::iter::once(&screen)) {
            let found = match g.ground(frame, hint).await {
                Ok(f) => f,
                Err(e @ GroundError::Unavailable(_)) => return Err(e),
                Err(e) => {
                    miss = e;
                    continue;
                }
            };
            if found
                .confidence
                .is_some_and(|c| c.is_nan() || c < self.cfg.ground_min_confidence)
            {
                miss = GroundError::NotFound;
                continue;
            }
            let at = found
                .at
                .to_global(&frame.region())
                .map_err(|e| GroundError::BadAnswer(e.to_string()))?;
            if !self.cfg.screen.contains(at) {
                miss =
                    GroundError::BadAnswer(format!("({:.0}, {:.0}) is off the screen", at.x, at.y));
                continue;
            }
            let hit = self.hit(at).await;
            let (max_w, max_h) = self.cfg.ground_snap_max;
            let point = match &hit.live {
                Some(l) if l.frame.contains(at) && l.frame.w <= max_w && l.frame.h <= max_h => {
                    l.frame.center()
                }
                _ => at,
            };
            return Ok(Resolved {
                source: hit.source,
                live: hit.live,
                point,
                recognized: None,
                described: Some(hint.to_string()),
                blind: hit.blind,
            });
        }
        Err(miss)
    }

    /// A target with a ref or a label, and how it was found.
    async fn resolve_named(
        &self,
        run: &mut Run,
        t: &Target,
        aimed: Option<Point>,
        beyond: Beyond,
    ) -> Result<(Resolved, AimHow), StepError> {
        if let Some(tok) = t.element {
            let (label, role) = (t.label.as_deref(), t.role.as_deref());
            let wrote = run.wrote.as_ref().filter(|(field, _)| *field == tok);
            let wrote = wrote.map(|(_, text)| text.as_str());
            if run.keys {
                let mut keys = self.has_the_keys(tok, label, role, wrote, false).await;
                if let (None, Some(text)) = (&keys, wrote) {
                    keys = self.gets_the_keys(run, tok, label, role, text).await;
                }
                if let Some((r, void)) = keys {
                    run.amid = Some(void);
                    return Ok((r, AimHow::Snapped));
                }
            }
            let (mut el, mut handle, void) = self.element_amid(tok).await?;
            if let Some(void) = void {
                let key = {
                    let reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
                    reg.current().is_some_and(|s| s.is_key(&el))
                };
                if !run.goes_on_with(&el, key) {
                    return Err(void);
                }
                run.amid = Some(void);
            }
            let mut live = self.verify_live(&el, handle, label, role).await;
            // What was pushed aside may still be on its way.
            for _ in 0..MAX_LOOKS {
                let shifted = matches!(live, Err(StepError::Shifted(_)));
                if !shifted || !self.only_pushed_aside().await {
                    break;
                }
                (el, handle) = self.element_of(tok).await?;
                live = self.verify_live(&el, handle, label, role).await;
            }
            let live = live?;
            let r = Resolved {
                source: el.source,
                point: live.frame.center(),
                live: Some(live),
                recognized: None,
                described: None,
                blind: false,
            };
            return Ok((r, AimHow::Snapped));
        }
        let label = t.label.as_deref().unwrap_or_default();
        let role = t.role.as_deref().map(Role::from_name);
        let on_screen = aimed.map(|p| (p, self.aim_reach()));
        // It chooses between elements only where their places are known, as
        // of the look that has them.
        let aim = async || match on_screen {
            Some(a) if self.sees_places().await => Some(a),
            _ => None,
        };
        let how = |picked: bool| {
            if picked {
                AimHow::Picked
            } else {
                AimHow::Snapped
            }
        };
        // 1. The installed snapshot, checked against the live element. One
        //    that moved, changed or went away is looked up afresh below.
        let known = aim().await;
        if let Some((el, handle, picked)) =
            self.find_label(label, role.as_ref(), known, run.fits)?
        {
            match self.verify_live(&el, handle, None, None).await {
                Ok(live) => {
                    let r = Resolved {
                        source: el.source,
                        point: live.frame.center(),
                        live: Some(live),
                        recognized: None,
                        described: None,
                        blind: false,
                    };
                    return Ok((r, how(picked)));
                }
                Err(StepError::Shifted(_)) => {}
                Err(e) => return Err(e),
            }
        }
        // 2. A fresh look that does not install a new generation, so the
        //    planner's other tokens stay valid.
        let parts = self.raw_snapshot().await?;
        let known = aim().await;
        if let Some((source, raw, picked)) =
            pick_raw(&parts, label, role.as_ref(), known, run.fits)?
        {
            let backend = self.backend(source).ok_or(StepError::NoBackend(source))?;
            let live = backend.read_live(raw.handle).await.map_err(|e| match e {
                PlatformError::ElementGone | PlatformError::NotFound(_) => {
                    StepError::NotFound(label.to_string())
                }
                e => StepError::Platform(e),
            })?;
            if live.role != raw.role || label_key(&live.label) != label_key(&raw.label) {
                return Err(StepError::Shifted(format!(
                    "{:?} changed while resolving",
                    raw.label
                )));
            }
            let r = Resolved {
                source,
                point: live.frame.center(),
                live: Some(live),
                recognized: None,
                described: None,
                blind: false,
            };
            run.looked = Some(parts);
            return Ok((r, how(picked)));
        }
        // 3. A command in a menu that is closed, by its whole name.
        if beyond == Beyond::MenusAndText
            && role.as_ref().is_none_or(|r| *r == Role::MenuItem)
            && let Some(r) = self.command_named(label).await?
        {
            return Ok((r, AimHow::Snapped));
        }
        // 4. Text on the screen that no element carries (canvases, games,
        //    apps whose accessibility is broken): on-device recognition.
        //    A role cannot be checked on pixels, so a target with one is
        //    never found this way.
        if role.is_none()
            && beyond != Beyond::Nowhere
            && let Some(r) = self.find_text(label, on_screen, &parts).await?
        {
            return Ok((r, AimHow::Ocr));
        }
        Err(StepError::NotFound(label.to_string()))
    }

    /// The command `label` of the app's closed menus, where it has such.
    async fn command_named(&self, label: &str) -> Result<Option<Resolved>, StepError> {
        if !self.primary.has_closed_menus() {
            return Ok(None);
        }
        let look = MenuLook::Named(label.into());
        let parts = self.raw_snapshot_and(Some(look), false).await?;
        let mut found: Vec<&RawElement> = Vec::new();
        for p in parts.iter().filter(|p| p.source == self.primary_source) {
            for (i, e) in p.elements.iter().enumerate() {
                if e.role == Role::MenuItem && in_closed_menu(&p.elements, i) {
                    found.push(e);
                }
            }
        }
        if found.len() > 1 && found.iter().any(|e| e.enabled) {
            found.retain(|e| e.enabled);
        }
        let command = match found.as_slice() {
            [] => return Ok(None),
            [one] => one,
            several => {
                return Err(StepError::Ambiguous {
                    label: label.to_string(),
                    count: several.len(),
                });
            }
        };
        let live = self.primary.read_live(command.handle).await?;
        if live.role != command.role || label_key(&live.label) != label_key(&command.label) {
            return Err(StepError::Shifted(format!(
                "{:?} changed while resolving",
                command.label
            )));
        }
        Ok(Some(Resolved {
            source: self.primary_source,
            point: live.frame.center(),
            live: Some(live),
            recognized: None,
            described: None,
            blind: false,
        }))
    }

    /// `label` read off the screen by on-device text recognition. Secure
    /// fields (from the installed snapshot and from the fresh look `parts`)
    /// are blacked out before any pixel is read. Several matches: the
    /// model's aim picks one, or the target is ambiguous.
    async fn find_text(
        &self,
        label: &str,
        aim: Option<(Point, f64)>,
        parts: &[RawSnapshot],
    ) -> Result<Option<Resolved>, StepError> {
        /// Recognitions less sure than this are ignored.
        const MIN_CONFIDENCE: f32 = 0.5;
        let Some(capture) = self.capture.as_ref().filter(|c| c.reads_text()) else {
            return Ok(None);
        };
        let want = label_key(label);
        if want.is_empty() {
            return Ok(None);
        }
        let mut mask = SecureFieldMask::from_raw(parts);
        if let Some(s) = self.current_snapshot() {
            mask = mask.union(&SecureFieldMask::from_snapshot(&s));
        }
        // No capture (permission, display asleep) means nothing was read.
        let Ok(frame) = capture.screenshot(self.cfg.screen, &mask).await else {
            return Ok(None);
        };
        let Ok(texts) = capture.recognize_text(&frame).await else {
            return Ok(None);
        };
        drop(frame);
        let read: Vec<(&OcrText, String)> = texts
            .iter()
            .filter(|t| t.confidence >= MIN_CONFIDENCE && t.frame.is_finite())
            .map(|t| (t, label_key(&t.text)))
            .filter(|(_, have)| label_matches(have, &want, false))
            .collect();
        let exact: Vec<&OcrText> = read
            .iter()
            .filter(|(_, have)| *have == want)
            .map(|(t, _)| *t)
            .collect();
        let found: Vec<&OcrText> = if exact.is_empty() {
            read.iter().map(|(t, _)| *t).collect()
        } else {
            exact
        };
        let text = match found.len() {
            0 => return Ok(None),
            1 => found[0],
            n => {
                let frames: Vec<Rect> = found.iter().map(|t| t.frame).collect();
                match aim.and_then(|(p, reach)| pick_by_aim(&frames, p, reach)) {
                    Some(i) => found[i],
                    None => {
                        return Err(StepError::Ambiguous {
                            label: label.to_string(),
                            count: n,
                        });
                    }
                }
            }
        };
        let at = text.frame.center();
        let hit = self.hit(at).await;
        Ok(Some(Resolved {
            source: hit.source,
            live: hit.live,
            point: at,
            recognized: Some(text.text.clone()),
            described: None,
            blind: hit.blind,
        }))
    }

    // --------------------------------------------------------------- classify

    /// The line that Return would run. What was typed is in it, whether it
    /// shows or not.
    /// `breaks`: the step types a line break, with more text before it.
    async fn terminal_line(&self, field: Option<&LiveElement>, breaks: bool) -> TerminalLine {
        // The field of a terminal in an editor does not tell what that shows.
        let field = field.filter(|f| is_terminal(&f.app));
        let Some((field, buf)) = field.and_then(|f| Some((f, f.value.as_deref()?))) else {
            return TerminalLine::Unknown;
        };
        let line = TerminalLine::read(buf);
        let unshown = self.unshown();
        let its = |k: &&Keyed| k.terminal && same_thing(&k.field, field);
        let recent = |k: &&Keyed| k.at.elapsed() < LINE_LASTS;
        let Some(keyed) = unshown.as_ref().filter(its).filter(recent) else {
            return line;
        };
        if keyed.searches || keyed.moved && breaks {
            return TerminalLine::Unknown;
        }
        let come = keyed.shown == Some(true) || keyed.shows_in(buf);
        let known = match (come, &keyed.wrote) {
            (true, None) => keyed.tab || keyed.is_one_line_in(buf),
            (true, Some(_)) => true,
            (false, _) => !keyed.completes() && !keyed.moved,
        };
        if !known {
            return TerminalLine::Unknown;
        }
        match come && keyed.is_last_in(buf) {
            true => line.or(&keyed.line),
            false => line.with(&keyed.line),
        }
    }

    fn unshown(&self) -> std::sync::MutexGuard<'_, Option<Keyed>> {
        self.unshown.lock().unwrap_or_else(|e| e.into_inner())
    }

    // --------------------------------------------------------------- confirm

    /// Read a step's scene (see [`Scene`]) as it is now. `target_live` is
    /// the target as just read again, if it has an element.
    async fn read_scene(
        &self,
        run: &Run,
        spec: &SceneSpec<'_>,
        target_live: Option<&LiveElement>,
    ) -> Result<Scene, StepError> {
        let front = match spec.front {
            true => Some(self.front_if_any().await?.0),
            false => None,
        };
        let focused = match spec.focus {
            Some(src) => or_clicked(run, self.focused(src).await?).map(|l| (src, l)),
            None => None,
        };
        let has_it = focused.as_ref().map(|(_, l)| l);
        let front = front.map(|f| Scene::app(&on_its_page(f, has_it)));
        let drop = match spec.drop.and_then(|d| d.live.as_ref().map(|l| (d, l))) {
            Some((d, l)) => {
                let b = self
                    .backend(d.source)
                    .ok_or(StepError::NoBackend(d.source))?;
                Some(live_identity(d.source, &b.read_live(l.handle).await?))
            }
            None => None,
        };
        let terminal = if spec.terminal {
            Some(
                self.terminal_line(
                    target_live.or(focused.as_ref().map(|(_, l)| l)),
                    spec.breaks,
                )
                .await,
            )
        } else {
            None
        };
        let button = match spec.button {
            Some((src, near, pid)) => self
                .default_button(src, near, pid)
                .await?
                .map(|b| live_identity(src, &b)),
            None => None,
        };
        let beside = match (spec.which, target_live) {
            (Some(which), Some(live)) => self.beside(live, which).await?,
            _ => Vec::new(),
        };
        Ok(Scene {
            front,
            focused: focused.map(|(src, l)| live_identity(src, &l)),
            drop,
            terminal,
            button,
            beside,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn confirm(
        &self,
        run: &mut Run,
        index: usize,
        action: &Action,
        verdict: &Verdict,
        target: Option<&Resolved>,
        app: &AppContext,
        summary: Option<String>,
        spec: SceneSpec<'_>,
        scene: Scene,
    ) -> Result<Answer, StepEnd> {
        let id = self.confirm_seq.fetch_add(1, Ordering::SeqCst);
        let opener = target.and_then(|t| self.opener_of(t));
        let along = match self.selected_with(opener.as_ref()).await {
            Ok(along) => along,
            Err(error) => {
                return Err(StepEnd::Stop(BatchStatus::Failed { step: index, error }));
            }
        };
        let summary = summary.unwrap_or_else(|| {
            let about = opener.as_ref().and_then(Opener::about);
            let about = about.map(|a| match along.len() {
                0 => format!("“{}”", truncate(a, 40)),
                n => format!("“{}” and {n} more", truncate(a, 40)),
            });
            let live = target.and_then(|t| t.live.as_ref());
            describe_about(action, live, about.as_deref(), app)
        });
        let fingerprint = Fingerprint::of(
            action,
            target.and_then(Resolved::identity).as_ref(),
            app,
            &scene,
        );
        // An open menu takes the click on the card for its own, and closes.
        // So it is closed first, and opened again once the step is approved.
        let closed = match (&opener, target) {
            (Some(_), Some(t)) => self.close_menu(run, t, app).await,
            _ => false,
        };
        let shown = match &opener {
            Some(o) if closed => Some(&o.target),
            _ => target,
        };
        let req = ConfirmationRequest {
            id,
            batch_id: run.id.clone(),
            step: index,
            action: action.clone(),
            summary: summary.clone(),
            verdict: verdict.clone(),
            target_rect: shown
                .filter(|t| t.place().is_some())
                .and_then(|t| t.live.as_ref())
                .map(|l| l.frame),
            app: app.clone(),
            fingerprint,
        };
        run.emit(BatchEvent::ConfirmPending {
            request_id: id,
            step: index,
            summary: summary.clone(),
            reason: verdict.summary(),
            detail: verdict.explain(),
        });
        // Pending before the card exists: a decision always finds its request.
        let rx = self.gate.request(req.clone());
        self.overlay(
            run,
            OverlayCommand::Review {
                card: Some(ReviewCard {
                    request_id: id,
                    title: summary,
                    detail: verdict.explain(),
                    target: req.target_rect,
                }),
            },
        );
        self.overlay(
            run,
            OverlayCommand::Pill {
                mode: PillMode::Review,
                text: "Waiting for your OK".into(),
            },
        );
        // The card is on screen now: fence it off from our own input.
        if let Some(o) = &self.overlay {
            self.input.set_guard_rects(o.guard_rects());
        }
        // The user answers with the mouse: it is theirs meanwhile.
        let drives = self.pointer_active.swap(false, Ordering::SeqCst);
        let deadline = Instant::now() + self.cfg.confirm_timeout;
        // Biased: a stop always beats a simultaneous approval, and an
        // approval that lands exactly at the deadline is too late.
        let decision = tokio::select! {
            biased;
            _ = run.cancel.cancelled() => {
                self.gate.dismiss(id);
                self.overlay(run, OverlayCommand::Review { card: None });
                return Err(StepEnd::Stop(BatchStatus::Aborted { cause: self.abort_cause(run) }));
            }
            _ = tokio::time::sleep_until(deadline) => {
                self.gate.dismiss(id);
                None
            }
            d = rx => d.ok(),
        };
        if drives {
            // Their click may be seen only now, and their hand has yet to
            // leave the card.
            self.yield_ctl.used();
            self.pointer_active.store(true, Ordering::SeqCst);
        }
        self.overlay(run, OverlayCommand::Review { card: None });
        // The card is gone: its region no longer refuses the approved action.
        if let Some(o) = &self.overlay {
            self.input.set_guard_rects(o.guard_rects());
        }
        self.overlay(
            run,
            OverlayCommand::Pill {
                mode: PillMode::Act,
                text: WORKING.into(),
            },
        );
        let approved = match decision {
            Some(HumanDecision::Approve(proof)) => verify_proof(&proof, &req),
            _ => false,
        };
        run.emit(BatchEvent::ConfirmResolved {
            request_id: id,
            approved,
        });
        if !approved {
            return Ok(Answer::No);
        }
        // Read again all the approval covers: exactly what was shown, where
        // it lands (the app in front, the focused field, the drop target, a
        // terminal's line). Anything changed, or gone, voids it.
        let changed = || {
            Err(StepEnd::Stop(BatchStatus::Diverged {
                step: index,
                error: StepError::ChangedDuringConfirmation,
            }))
        };
        let now = match target.and_then(|t| t.live.as_ref().map(|l| (t, l))) {
            Some((t, live)) => {
                let Some(backend) = self.backend(t.source) else {
                    return Err(StepEnd::Stop(BatchStatus::Failed {
                        step: index,
                        error: StepError::NoBackend(t.source),
                    }));
                };
                let now = backend.read_live(live.handle).await.ok();
                match (now, &opener) {
                    // Its menu was closed: for the card, or by the click.
                    (n, Some(o)) if !n.as_ref().is_some_and(|n| t.still_shown(n)) => {
                        let again = self.reopen(run, index, action, o, t).await?;
                        let Some(live) = again.live.as_ref() else {
                            return changed();
                        };
                        if self.selected_with(Some(o)).await.ok() != Some(along) {
                            return changed();
                        }
                        let Ok(scene) = self.read_scene(run, &spec, Some(live)).await else {
                            return changed();
                        };
                        let fp = Fingerprint::of(action, t.identity().as_ref(), &live.app, &scene);
                        return match ApprovalProof::for_request(&req).matches_fingerprint(&fp) {
                            true => Ok(Answer::YesTo(Box::new(again))),
                            false => changed(),
                        };
                    }
                    (Some(n), _) if n.placed || !takes_the_pointer(action, run.mode, t) => {
                        Some((t.source, n))
                    }
                    _ => return changed(),
                }
            }
            None => None,
        };
        let Ok(scene_now) = self
            .read_scene(run, &spec, now.as_ref().map(|(_, n)| n))
            .await
        else {
            return changed();
        };
        let fp = match &now {
            Some((src, n)) => {
                Fingerprint::of(action, Some(&live_identity(*src, n)), &n.app, &scene_now)
            }
            None => Fingerprint::of(
                action,
                target.and_then(Resolved::identity).as_ref(),
                app,
                &scene_now,
            ),
        };
        if !ApprovalProof::for_request(&req).matches_fingerprint(&fp)
            || self.selected_with(opener.as_ref()).await.ok() != Some(along)
        {
            return changed();
        }
        Ok(Answer::Yes)
    }

    /// What is selected together with the thing that `opener`'s menu is
    /// about: the menu's commands are for all of it.
    async fn selected_with(&self, opener: Option<&Opener>) -> Result<Vec<u64>, StepError> {
        let about = opener.filter(|o| o.about().is_some());
        let Some((o, thing)) = about.and_then(|o| Some((o, o.target.live.as_ref()?))) else {
            return Ok(Vec::new());
        };
        let parts = self.raw_snapshot().await?;
        let its = parts
            .iter()
            .filter(|p| p.source == o.target.source && p.app.pid == thing.app.pid);
        Ok(its
            .flat_map(|p| selected_along(&p.elements, thing.identity))
            .collect())
    }

    /// Keep a step that was done, if it may have opened a menu, until the
    /// next one.
    fn keep_opener(
        &self,
        action: &Action,
        mode: ExecMode,
        target: Option<&Resolved>,
        app: &AppContext,
    ) {
        let looked = self.looked.swap(false, Ordering::SeqCst);
        let may_open = |t: &&Resolved| {
            let item = t.live.as_ref().is_none_or(|l| l.role == Role::MenuItem);
            // A right-click opens a menu of its own. A press may also have
            // done something else while a menu was open: that is known only
            // if the screen was looked at just before it.
            t.source != ElementSource::Cdp && !item && (looked || right_clicks(action))
        };
        let opener = target
            .filter(|_| presses(action))
            .filter(may_open)
            .map(|t| Opener {
                action: action.clone(),
                mode,
                target: t.clone(),
                app: app.clone(),
                before: match right_clicks(action) {
                    true => Vec::new(),
                    false => self.open_menu_items(),
                },
            });
        *self.opener.lock().unwrap_or_else(|e| e.into_inner()) = opener;
    }

    /// The items of open menus in the last observation.
    fn open_menu_items(&self) -> Vec<String> {
        let Some(s) = self.current_snapshot() else {
            return Vec::new();
        };
        s.elements
            .iter()
            .filter(|e| e.role == Role::MenuItem && !e.frame.is_empty())
            .map(|e| label_key(&e.label))
            .collect()
    }

    /// What opened the menu that `t` is an item of, if that is known.
    fn opener_of(&self, t: &Resolved) -> Option<Opener> {
        let item = t.live.as_ref().filter(|l| l.role == Role::MenuItem)?;
        if t.source == ElementSource::Cdp || t.in_closed_menu() {
            return None;
        }
        let kept = self.opener.lock().unwrap_or_else(|e| e.into_inner());
        kept.clone().filter(|o| {
            o.target.source == t.source
                && o.app.pid == item.app.pid
                && !o.before.contains(&label_key(&item.label))
        })
    }

    /// Close the menu that `t` is an item of, as Escape does, once for each
    /// menu that opened from another. Has it closed?
    async fn close_menu(&self, run: &Run, t: &Resolved, app: &AppContext) -> bool {
        const MENUS: usize = 3;
        const CLOSES_WITHIN: Duration = Duration::from_millis(800);
        let escape = KeyCombo::named(NamedKey::Escape);
        let (Ok(dest), Some(b), Some(h)) = (
            self.key_dest(run, app),
            self.backend(t.source),
            t.backend_handle(),
        ) else {
            return false;
        };
        let mut rx = self.router.bus().subscribe();
        for _ in 0..MENUS {
            let pressed = self.keyed(run, || self.input.tap(&escape, dest));
            if pressed.await.is_err() {
                return false;
            }
            let deadline = Instant::now() + CLOSES_WITHIN;
            loop {
                let there = b.read_live(h).await.ok();
                if !there.is_some_and(|l| t.still_shown(&l)) {
                    return true;
                }
                if !self.screen_changes(run, &mut rx, deadline).await {
                    break;
                }
            }
        }
        false
    }

    /// Open the menu again that `t`, which `action` is about, is an item of,
    /// by the step that opened it, and find `t` in it. The approval was for
    /// these two: what the menu is about, and the item. One that is not what
    /// it was voids it.
    async fn reopen(
        &self,
        run: &mut Run,
        index: usize,
        action: &Action,
        opener: &Opener,
        t: &Resolved,
    ) -> Result<Resolved, StepEnd> {
        const OPENS_WITHIN: Duration = Duration::from_secs(3);
        let changed = || {
            StepEnd::Stop(BatchStatus::Diverged {
                step: index,
                error: StepError::ChangedDuringConfirmation,
            })
        };
        let uses = self.yield_ctl.uses();
        let from = &opener.target;
        let (Some(b), Some(h)) = (self.backend(from.source), from.backend_handle()) else {
            return Err(changed());
        };
        let from = Resolved {
            live: Some(b.read_live(h).await.map_err(|_| changed())?),
            ..from.clone()
        };
        if from.identity() != opener.target.identity() {
            return Err(changed());
        }
        let mut rx = self.router.bus().subscribe();
        let mode = run.mode;
        self.step_in(run, opener.mode);
        let mut judged = Judged {
            spec: SceneSpec::default(),
            scene: Scene::default(),
            uses,
        };
        let opened = self
            .dispatch(
                run,
                index,
                &opener.action,
                Some(&from),
                None,
                &opener.app,
                from.source,
                None,
                &mut judged,
            )
            .await;
        self.step_in(run, mode);
        opened?;
        let deadline = Instant::now() + OPENS_WITHIN;
        loop {
            if let Some(again) = self.item_again(action, run.mode, t).await {
                return Ok(again);
            }
            if !self.screen_changes(run, &mut rx, deadline).await {
                return Err(match run.cancel.is_cancelled() {
                    true => StepEnd::Stop(BatchStatus::Aborted {
                        cause: self.abort_cause(run),
                    }),
                    false => changed(),
                });
            }
        }
    }

    /// The item `t` in a menu that was opened again: the only one that is
    /// called so, and the same in all that the step was judged by.
    async fn item_again(&self, action: &Action, mode: ExecMode, t: &Resolved) -> Option<Resolved> {
        let was = t.live.as_ref()?;
        let parts = self.raw_snapshot().await.ok()?;
        let mut found = parts
            .iter()
            .filter(|p| p.source == t.source && p.app.pid == was.app.pid)
            .flat_map(|p| &p.elements)
            .filter(|e| e.role == Role::MenuItem && !e.frame.is_empty())
            .filter(|e| label_key(&e.label) == label_key(&was.label));
        let (Some(item), None) = (found.next(), found.next()) else {
            return None;
        };
        let live = self.backend(t.source)?.read_live(item.handle).await.ok()?;
        let again = Resolved {
            source: t.source,
            point: live.frame.center(),
            live: Some(live),
            recognized: None,
            described: None,
            blind: false,
        };
        let again = match lands_in_the_middle(action, mode, t.source) {
            true => self.landing(again).await.ok()?,
            false => again,
        };
        let same = again.live.as_ref().is_some_and(|l| {
            l.enabled && l.firewall_info() == was.firewall_info() && same_app(&l.app, &was.app)
        });
        same.then_some(again)
    }

    /// Wait until an app says that something changed. `false`: nothing did
    /// before `deadline`, or the run was stopped.
    async fn screen_changes(
        &self,
        run: &Run,
        rx: &mut broadcast::Receiver<UiEvent>,
        deadline: Instant,
    ) -> bool {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            tokio::select! {
                biased;
                _ = run.cancel.cancelled() => return false,
                _ = tokio::time::sleep_until(deadline) => return false,
                ev = rx.recv() => match ev {
                    Ok(UiEvent { kind: UiEventKind::Ax { .. }, .. }) | Err(RecvError::Lagged(_)) => return true,
                    Ok(_) => {}
                    Err(RecvError::Closed) => return false,
                },
            }
        }
    }

    /// Why `run` was cancelled: its own abort handle's cause, else the kill
    /// switch's. Both are named before anything a run can notice (its
    /// token, the fuse), so this is asked the moment a run notices.
    fn abort_cause(&self, run: &Run) -> AbortCause {
        run.abort
            .cause()
            .or_else(|| self.kill.cause())
            .unwrap_or(AbortCause::ClientRequest)
    }

    // --------------------------------------------------------------- waiting

    async fn wait_resumed(&self, run: &Run, index: usize) -> Result<(), StepEnd> {
        if self.yield_ctl.is_free() {
            return Ok(());
        }
        let paused = self.yield_ctl.is_yielded();
        if paused {
            run.emit(BatchEvent::Yielded { step: index });
            self.overlay(
                run,
                OverlayCommand::Pill {
                    mode: PillMode::Paused,
                    text: self.cfg.paused_text.clone(),
                },
            );
        }
        tokio::select! {
            biased;
            _ = run.cancel.cancelled() => return Err(StepEnd::Stop(BatchStatus::Aborted { cause: self.abort_cause(run) })),
            _ = self.yield_ctl.wait_resumed() => {}
        }
        if !paused {
            return Ok(());
        }
        run.emit(BatchEvent::Resumed { step: index });
        self.overlay(
            run,
            OverlayCommand::Pill {
                mode: PillMode::Act,
                text: WORKING.into(),
            },
        );
        Ok(())
    }

    async fn element_query(&self, q: &ElementQuerySpec) -> Result<bool, StepError> {
        let parts = self.raw_snapshot().await?;
        let want = q.label.as_deref().map(label_key);
        let role = q.role.as_deref().map(Role::from_name);
        Ok(parts.iter().flat_map(|p| p.elements.iter()).any(|e| {
            role.as_ref().is_none_or(|r| *r == e.role)
                && want.as_ref().is_none_or(|w| {
                    !w.is_empty() && label_matches(&label_key(&e.label), w, q.exact)
                })
        }))
    }

    async fn eval_semantic(&self, run: &mut Run, c: &Condition) -> Result<bool, StepError> {
        Ok(match c {
            Condition::ElementExists(q) => self.element_query(q).await?,
            Condition::ElementGone(q) => !self.element_query(q).await?,
            Condition::ValueEquals(v) => match self.resolve(run, &v.target, Beyond::Text).await {
                Ok(r) => r
                    .live
                    .and_then(|l| l.value)
                    .is_some_and(|have| have.trim() == v.value.trim()),
                Err(StepError::NotFound(_) | StepError::Shifted(_) | StepError::Token(_)) => false,
                Err(e) => return Err(e),
            },
            Condition::Focused(t) => match self.resolve(run, t, Beyond::Text).await {
                Ok(r) => r.live.is_some_and(|l| l.focused),
                Err(StepError::NotFound(_) | StepError::Shifted(_) | StepError::Token(_)) => false,
                Err(e) => return Err(e),
            },
            Condition::TitleContains(s) => {
                let (app, _) = self.frontmost().await?;
                app.window_title
                    .as_deref()
                    .is_some_and(|t| t.to_lowercase().contains(&s.to_lowercase()))
            }
            Condition::UrlContains(s) => {
                let (app, source) = self.frontmost().await?;
                let focused = match app.url {
                    Some(_) => None,
                    None => self.focused(source).await?,
                };
                on_its_page(app, focused.as_ref())
                    .url
                    .as_deref()
                    .is_some_and(|u| u.to_lowercase().contains(&s.to_lowercase()))
            }
            _ => false,
        })
    }

    async fn eval_condition(
        &self,
        run: &mut Run,
        st: &WaitState,
        semantic: bool,
        c: &Condition,
    ) -> Result<bool, StepError> {
        match self.eval_fast(st, c) {
            Some(v) => Ok(v),
            None if semantic => self.eval_semantic(run, c).await,
            None => Ok(false),
        }
    }

    fn eval_fast(&self, st: &WaitState, c: &Condition) -> Option<bool> {
        match c {
            Condition::AxChanged(_) => Some(self.router.last_semantic_seq() > st.since),
            Condition::FrameDiffPct(p) => Some(st.changed_pct() >= *p),
            Condition::UiSettled(_) => Some(st.settled(&self.cfg)),
            _ => None,
        }
    }

    /// Whether `c` holds. `false` too while no window is in front: one goes,
    /// say, and the next is yet to come. Or it went while it was looked at.
    /// `st` keeps what the system says then.
    async fn holds(
        &self,
        run: &mut Run,
        st: &mut WaitState,
        semantic: bool,
        c: &Condition,
    ) -> Result<bool, StepEnd> {
        match self.eval_condition(run, st, semantic, c).await {
            Err(
                e @ StepError::Platform(PlatformError::NotFound(_) | PlatformError::ElementGone),
            ) => {
                st.untold = Some(e);
                Ok(false)
            }
            r => r.map_err(|e| failed(run.steps.len(), e)),
        }
    }

    /// Wait until the conditions hold (all of `all` and, if non-empty, any of
    /// `any`), driven by bus events, until `timeout`.
    async fn wait_conditions(
        &self,
        run: &mut Run,
        any: &[Condition],
        all: &[Condition],
        timeout: Duration,
    ) -> Result<bool, StepEnd> {
        let needs_frames = any
            .iter()
            .chain(all)
            .any(|c| matches!(c, Condition::FrameDiffPct(_) | Condition::UiSettled(_)));
        if needs_frames && self.router.frames_seen() == 0 {
            let why = "frame conditions need a running capture stream";
            let e = StepError::ConditionUnavailable(why.into());
            return Err(failed(run.steps.len(), e));
        }
        let deadline = Instant::now() + timeout;
        let mut st = WaitState::new(run.since);
        loop {
            // Drain everything already buffered (coalesces bursts).
            loop {
                match run.rx.try_recv() {
                    Ok(ev) => st.absorb(&ev),
                    Err(broadcast::error::TryRecvError::Lagged(_)) => {
                        st.quiet = 0;
                        st.semantic_dirty = true;
                    }
                    Err(_) => break,
                }
            }
            let semantic = st.semantic_dirty || st.visual_dirty;
            st.semantic_dirty = false;
            st.visual_dirty = false;
            if semantic {
                st.untold = None;
            }
            let mut all_ok = true;
            for c in all {
                all_ok = self.holds(run, &mut st, semantic, c).await?;
                if !all_ok {
                    break;
                }
            }
            let mut any_ok = any.is_empty();
            if all_ok {
                for c in any {
                    any_ok = self.holds(run, &mut st, semantic, c).await?;
                    if any_ok {
                        break;
                    }
                }
            }
            if all_ok && any_ok {
                if any
                    .iter()
                    .chain(all)
                    .any(|c| matches!(c, Condition::UiSettled(_)))
                {
                    run.settled_since = Some(st.since);
                    if run.inputs > 0 {
                        run.mark(Clock::UiSettled);
                    }
                }
                return Ok(true);
            }
            // Biased: a stop wins; an event already queued is absorbed
            // before the deadline fires (it happened in time).
            tokio::select! {
                biased;
                _ = run.cancel.cancelled() => return Err(StepEnd::Stop(BatchStatus::Aborted { cause: self.abort_cause(run) })),
                ev = run.rx.recv() => match ev {
                    Ok(ev) => st.absorb(&ev),
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        st.quiet = 0;
                        st.semantic_dirty = true;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                _ = tokio::time::sleep_until(deadline) => break,
            }
        }
        match st.untold {
            Some(e) => Err(failed(run.steps.len(), e)),
            None => Ok(false),
        }
    }

    // --------------------------------------------------------------- dispatch

    fn key_dest(&self, run: &Run, app: &AppContext) -> Result<KeyDest, StepError> {
        match (run.mode, app.pid) {
            (ExecMode::Drive, _) => Ok(KeyDest::Hid),
            (_, Some(pid)) => Ok(KeyDest::Pid(pid)),
            _ => Err(StepError::Unsupported(
                "background keyboard input needs a target process".into(),
            )),
        }
    }

    async fn perform(&self, r: &Resolved, op: ElementOp) -> Result<(), StepError> {
        let handle = r.backend_handle().ok_or_else(|| match r.blind {
            true => r.nowhere(),
            false => StepError::Unsupported("no element at that point".into()),
        })?;
        let b = self
            .backend(r.source)
            .ok_or(StepError::NoBackend(r.source))?;
        let changes = matches!(op, ElementOp::SetValue(_) | ElementOp::InsertText(_));
        let done = b.perform(handle, op).await;
        if changes && !b.change_rests().is_zero() {
            let mut changed = self.changed.lock().unwrap_or_else(|e| e.into_inner());
            *changed = Some((Instant::now(), b.change_rests()));
        }
        Ok(done?)
    }

    /// Does the element of `t` say that it does not do `op`?
    async fn lacks(&self, t: &Resolved, op: &ElementOp) -> bool {
        match (t.backend_handle(), self.backend(t.source)) {
            (Some(handle), Some(b)) => matches!(b.offers(handle, op).await, Ok(false)),
            _ => false,
        }
    }

    /// How far the app of `t` goes for one click of the wheel, if that is known.
    async fn wheel_goes(&self, t: &Resolved) -> Option<f64> {
        let (handle, b) = (t.backend_handle()?, self.backend(t.source)?);
        b.wheel_goes(handle).await.ok().flatten()
    }

    /// What the pointer is over, if an app says so: that gets a turn of the wheel
    /// which is for nothing else.
    async fn under_the_pointer(&self) -> Option<Resolved> {
        let point = self.input.backend().cursor_position().ok()?;
        let live = self.primary.hit_test(point).await.ok()??;
        let there = controls::found(self.primary_source, live);
        Some(Resolved { point, ..there })
    }

    /// Is `t` sure to show at once what a key does to it?
    async fn draws_at_once(&self, t: &Resolved) -> bool {
        match (t.backend_handle(), self.backend(t.source)) {
            (Some(handle), Some(b)) => matches!(b.draws_at_once(handle).await, Ok(true)),
            _ => false,
        }
    }

    /// [`Self::perform`] for what may open a menu: a press, or what a click
    /// means.
    async fn press(&self, run: &Run, t: &Resolved, op: ElementOp) -> Result<(), StepError> {
        // Where the button takes no focus, it is pressed all the same.
        if op == ElementOp::Press
            && self.leaves_a_field(run, t).await
            && self.perform(t, ElementOp::Focus).await.is_ok()
        {
            *self.unread.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        let arrives = self.knock(t);
        if !arrives.is_zero() {
            let by = Instant::now() + arrives;
            tokio::select! {
                () = run.cancel.cancelled() => return Err(InputError::Fused.into()),
                () = tokio::time::sleep_until(by) => {}
            }
        }
        self.perform(t, op).await
    }

    /// Tell the app of `t` of a key before `t` is pressed, where it opens no
    /// menu otherwise ([`PlatformInput::knock`]). Not from within a menu:
    /// what an item opens comes once the menu is closed, and then the click
    /// that opened the menu counts, but no key that it got.
    fn knock(&self, t: &Resolved) -> Duration {
        let to = t.live.as_ref().filter(|l| l.role != Role::MenuItem);
        let to = to.filter(|_| t.source == ElementSource::Ax);
        let to = to.and_then(|l| l.app.pid).map(KeyDest::Pid);
        // It may well do without.
        to.and_then(|to| self.input.knock(to).ok())
            .unwrap_or_default()
    }

    /// Press `combo` through the backend that owns `near` (or, without an
    /// element, the one with focus) when it takes keys without OS input:
    /// a browser tab over DevTools, which may be headless or behind other
    /// tabs. `false`: it does not, and the caller posts OS input. Drive
    /// mode always uses OS input, which the user watches happen.
    async fn backend_key(
        &self,
        run: &Run,
        source: ElementSource,
        near: Option<&Resolved>,
        combo: &KeyCombo,
    ) -> Result<bool, StepError> {
        if run.mode == ExecMode::Drive {
            return Ok(false);
        }
        let source = near.map_or(source, |r| r.source);
        let Some(b) = self.backend(source) else {
            return Ok(false);
        };
        match b
            .press_key(near.and_then(Resolved::backend_handle), *combo)
            .await
        {
            Ok(()) => Ok(true),
            Err(PlatformError::Unsupported(_)) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// A key at `near` (or wherever focus is): through the backend if it
    /// can, else OS input.
    async fn key(
        &self,
        run: &Run,
        source: ElementSource,
        near: Option<&Resolved>,
        combo: &KeyCombo,
        dest: impl FnOnce() -> Result<KeyDest, StepError>,
    ) -> Result<(), StepError> {
        if !self.backend_key(run, source, near, combo).await? {
            let dest = dest()?;
            loop {
                let pressed = self.input.press(combo, dest, &run.cancel).await;
                if !self.again(run, pressed).await? {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Press keys as `press` does. An app that is behind with reading what
    /// was typed before gets time for that first.
    async fn keyed(
        &self,
        run: &Run,
        press: impl Fn() -> Result<(), InputError>,
    ) -> Result<(), StepError> {
        while self.again(run, press()).await? {}
        Ok(())
    }

    /// Are the keys to be pressed again? They were not, if the app was
    /// behind. By now it has caught up.
    async fn again(&self, run: &Run, pressed: Result<(), InputError>) -> Result<bool, StepError> {
        match pressed {
            Ok(()) => Ok(false),
            Err(InputError::Platform(PlatformError::Behind)) => {
                self.caught_up(run).await?;
                Ok(true)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Before a shortcut or a press that follows a change of a text: let the
    /// app be done with that, where it must be ([`PlatformAccessibility::
    /// change_rests`]). Any news of an app says that it is still at it.
    async fn change_rests(&self, run: &Run, action: &Action) {
        let shortcut = match action {
            Action::Key { combo, .. } => combo.mods.contains(Modifier::Command),
            a => presses(a),
        };
        if !shortcut {
            return;
        }
        let changed = self
            .changed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let Some((at, rest)) = changed else {
            return;
        };
        let mut news = self.router.bus().subscribe();
        let (mut until, end) = (at + rest, at + rest * 4);
        while Instant::now() < until.min(end) && !run.cancel.is_cancelled() {
            heard(run, &mut news, until.min(end)).await;
            if Instant::now() < until {
                until = Instant::now() + rest;
            }
        }
    }

    async fn caught_up(&self, run: &Run) -> Result<(), StepError> {
        tokio::select! {
            read = self.input.backend().caught_up() => Ok(read?),
            () = run.cancel.cancelled() => Err(InputError::Fused.into()),
        }
    }

    /// Before text goes into a field past the keys: an app that is slow with
    /// those would come to the ones before it only after it.
    async fn keys_first(&self, run: &Run) -> Result<(), StepError> {
        if !self.input.backend().types_exactly() {
            self.caught_up(run).await?;
        }
        self.keys_show(run).await;
        Ok(())
    }

    /// Wait until what keys did last shows. Some fields make something else
    /// of a text, and some never show it.
    async fn keys_show(&self, run: &Run) {
        let Some(mut keyed) = self.unshown().take() else {
            return;
        };
        if keyed.shown.is_none() {
            keyed.shown = Some(self.come(run, &mut keyed).await);
        }
        if keyed.terminal {
            *self.unshown() = Some(keyed);
        }
    }

    async fn come(&self, run: &Run, keyed: &mut Keyed) -> bool {
        let Some(backend) = self.backend(keyed.source) else {
            return false;
        };
        let mut news = self.router.bus().subscribe();
        // What is there, and since when.
        let (mut has, mut since) = (keyed.was.clone(), keyed.at);
        loop {
            let Ok(live) = backend.read_live(keyed.field.handle).await else {
                return false;
            };
            let now = Instant::now();
            let value = live.value.unwrap_or_default();
            if value != has {
                (has, since) = (value, now);
            }
            if keyed.shows_in(&has) {
                if keyed.wrote.is_some() && keyed.completes() {
                    // It has all that was typed. The shell comes next.
                    (keyed.wrote, keyed.was) = (None, has.clone());
                } else if keyed.wrote.is_some() || now >= since + KEYS_LOOK {
                    return true;
                }
            }
            let nothing = has == keyed.was;
            let over = match nothing {
                true => now >= keyed.at + KEYS_SHOW_WITHIN,
                false => now >= since + KEYS_REST || now >= keyed.at + KEYS_MOST,
            };
            if over || run.cancel.is_cancelled() {
                if over && nothing && !keyed.terminal {
                    let its = keyed.field.identity;
                    self.silent.store(its, Ordering::SeqCst);
                }
                return false;
            }
            heard(run, &mut news, now + KEYS_LOOK).await;
        }
    }

    /// Is this a field that does not show what is typed? The page of a word
    /// processor may keep all of it to itself.
    fn is_silent(&self, l: &LiveElement) -> bool {
        l.identity != 0 && l.identity == self.silent.load(Ordering::SeqCst)
    }

    /// `field` as it is before keys write in it, if it shows what they do.
    async fn before_keys(&self, field: Option<&Resolved>, cleared: bool) -> Option<Keyed> {
        let f = field?;
        let (live, terminal) = (f.live.as_ref()?, is_a_terminals(f));
        let shows = terminal || live.role.is_text_input() && !self.is_silent(live);
        if live.secure || !shows {
            return None;
        }
        let was = match cleared && !terminal {
            true => String::new(),
            false => {
                let now = self.backend(f.source)?.read_live(live.handle).await;
                now.ok()?.value.unwrap_or_default()
            }
        };
        Some(Keyed {
            source: f.source,
            field: live.clone(),
            terminal,
            was,
            wrote: None,
            line: String::new(),
            shown: None,
            tab: false,
            moved: false,
            searches: false,
            at: Instant::now(),
        })
    }

    /// Keep in mind that keys write `text`, and how the field was `before`.
    fn keep_keyed(&self, before: Option<Keyed>, text: &str) {
        let mut unshown = self.unshown();
        // Elsewhere, a terminal keeps its line.
        let last = unshown.take_if(|l| !l.terminal || before.is_some());
        let Some(mut now) = before else {
            return;
        };
        if now.terminal {
            let ran = text.rsplit_once(['\n', '\r']);
            now.line = ran.map_or(text, |(_, line)| line).into();
            let line = now.line.clone();
            // What a shell makes of a Tab, nobody has typed.
            let completes = line.trim().is_empty() && line.contains('\t');
            now.wrote = Some(line);
            if let Some(l) = last.filter(|l| ran.is_none() && l.goes_on_in(&now)) {
                now.line.insert_str(0, &l.line);
                (now.moved, now.searches) = (l.moved, l.searches);
                if completes {
                    now.waits_for(l);
                }
            }
            if completes && now.wrote.as_ref().is_some_and(|w| w.trim().is_empty()) {
                now.wrote = None;
            }
            now.tab = text.contains('\t');
        } else {
            let mut lines = text.lines().rev();
            let line = lines.find(|l| !l.trim().is_empty());
            now.wrote = Some(line.unwrap_or("").into());
        }
        // Nobody sees a space at the end.
        let blank = |t: &String| t.trim().is_empty();
        if now.wrote.as_ref().is_some_and(blank) {
            now.shown = Some(true);
        }
        let matters = |k: &Keyed| k.shown.is_none() || !blank(&k.line) || k.moved || k.searches;
        *unshown = Some(now).filter(matters);
    }

    /// The same for a key that was pressed in a terminal.
    fn keep_key(&self, mut before: Keyed, combo: &KeyCombo) {
        use NamedKey::{
            Delete, End, Escape, F, Home, Left, PageDown, PageUp, Return, Right, Space, Tab,
        };
        let held = |m| combo.mods.contains(m);
        let (ctrl, alt) = (held(Modifier::Control), held(Modifier::Alt));
        // For the terminal itself: a new tab, say.
        let its_own = held(Modifier::Command) || ctrl && held(Modifier::Shift);
        let pastes = matches!(combo.key, Key::Char('v' | 'V'));
        let plain = !its_own && !ctrl && !alt;
        // Only the cursor moves.
        let moves = match combo.key {
            Key::Named(Left | Right | Home | End | PageUp | PageDown | Escape | F(_)) => true,
            Key::Char('a' | 'e') => ctrl,
            Key::Char('b' | 'f') => ctrl || alt,
            _ => false,
        };
        match combo.key {
            _ if its_own && !pastes => {}
            Key::Char(c) if plain => self.keep_keyed(Some(before), &c.to_string()),
            Key::Named(Space) if plain => self.keep_keyed(Some(before), " "),
            // The line is run, or gone.
            Key::Named(Return) => *self.unshown() = None,
            Key::Char('c' | 'd' | 'j' | 'm' | 'o' | 'u') if ctrl => *self.unshown() = None,
            _ if moves => {
                let mut unshown = self.unshown();
                let last = unshown.take().filter(|l| l.goes_on_in(&before));
                let mut now = last.unwrap_or_else(|| {
                    (before.wrote, before.shown) = (Some(String::new()), Some(true));
                    before
                });
                (now.moved, now.at) = (true, Instant::now());
                *unshown = Some(now);
            }
            _ => {
                let mut unshown = self.unshown();
                before.tab = plain && combo.key == Key::Named(Tab);
                before.searches = ctrl && matches!(combo.key, Key::Char('r' | 's'));
                if let Some(l) = unshown.take().filter(|l| l.goes_on_in(&before)) {
                    before.line.clone_from(&l.line);
                    before.moved = l.moved;
                    before.searches |= l.searches;
                    before.waits_for(l);
                }
                if plain && combo.key == Key::Named(Delete) {
                    before.line.pop();
                }
                *unshown = Some(before);
            }
        }
    }

    /// Wait until the key before has sent the focus elsewhere, or has done
    /// something where it is, if `action` depends on that. What cannot be told
    /// in time stays in `run.left`.
    async fn focus_leaves(&self, run: &mut Run, source: ElementSource, action: &Action) {
        let for_text = matches!(action, Action::Type { .. });
        let depends = match action {
            Action::Type { .. } | Action::SetValue { .. } => true,
            Action::Key { combo, .. } => {
                let held = [Modifier::Command, Modifier::Control, Modifier::Alt];
                let itself = matches!(combo.key, Key::Named(NamedKey::Escape | NamedKey::F(_)));
                !itself && !held.into_iter().any(|m| combo.mods.contains(m))
            }
            _ => false,
        };
        let goes = run.left.take();
        let Some(left) = goes.filter(|l| depends && !self.is_silent(&l.from)) else {
            return;
        };
        let to_the_focus = action.target().is_none();
        let mut news = self.router.bus().subscribe();
        let end = Instant::now() + left.within;
        loop {
            let Ok(on) = self.focused(source).await else {
                return;
            };
            let stays = on.as_ref().is_some_and(|l| left.is_in(l));
            // A window that opens has it nowhere for a moment.
            let field = on.as_ref().is_some_and(|l| l.role.is_text_input());
            let waits = stays || for_text && to_the_focus && !field;
            let now = Instant::now();
            if !waits || run.cancel.is_cancelled() {
                return;
            }
            if now >= end {
                run.left = (stays && to_the_focus).then_some(left);
                return;
            }
            heard(run, &mut news, end.min(now + LOOK_AGAIN)).await;
        }
    }

    /// Type `text` into `field` (or wherever the focus is), after what is
    /// there is deleted with `clear`. `sent` tells whether anything reached
    /// the app.
    #[allow(clippy::too_many_arguments)]
    async fn type_into(
        &self,
        run: &Run,
        source: ElementSource,
        field: Option<&Resolved>,
        dest: KeyDest,
        text: &str,
        clear: bool,
        sent: &mut bool,
    ) -> Result<(), StepError> {
        for again in [false, true] {
            if clear {
                self.empty(run, source, field, dest, text, again, sent)
                    .await?;
                *sent = true;
            }
            self.type_segments(run, text, field, dest, clear, again, sent)
                .await?;
            // A page that was not ready for the keys is so the next time.
            let amiss = match field.filter(|_| clear && run.in_a_page) {
                Some(f) => self.typed_amiss(run, f, text).await,
                None => None,
            };
            match amiss {
                Some(what) if again => return Err(PlatformError::NotTaken(what.into()).into()),
                Some(_) => {}
                None => break,
            }
        }
        Ok(())
    }

    /// Delete what is in `field`, or wherever the focus is, before `text` is
    /// typed there. `again`: that was typed there already, and something was
    /// amiss.
    #[allow(clippy::too_many_arguments)]
    async fn empty(
        &self,
        run: &Run,
        source: ElementSource,
        field: Option<&Resolved>,
        dest: KeyDest,
        text: &str,
        again: bool,
        sent: &mut bool,
    ) -> Result<(), StepError> {
        if let Some(f) = field.filter(|_| self.inserts(run, field)) {
            self.keys_first(run).await?;
            match self.perform(f, ElementOp::SetValue(String::new())).await {
                Err(StepError::Platform(PlatformError::Unsupported(_))) => {}
                r => return r,
            }
        }
        self.has_keys_for(text)?;
        let keys = self.input.backend();
        let combos = match field.is_some_and(is_a_terminals) {
            true => vec![keys.clear_command()],
            false => vec![keys.select_all(), KeyCombo::named(NamedKey::Delete)],
        };
        let live = field.and_then(|f| f.live.as_ref());
        let overtaken = run.by_keys || live.is_some_and(|l| l.by_keys);
        // An editor in a page learns only a moment later that all of its text
        // is selected. What is to be deleted before that stays there.
        let learns = run.in_a_page && live.is_some_and(|l| !controls::told(l).is_empty());
        // An editor may draw what has changed a moment later, as Trix does with
        // a new line, and what is typed before that goes astray.
        let redrawn = match field {
            Some(f) if overtaken && !self.draws_at_once(f).await => {
                let several = ElementOp::SetValue("\n".into());
                f.live.as_ref().is_some_and(|l| l.role == Role::TextArea)
                    || self.lacks(f, &several).await
            }
            _ => false,
        };
        for once_more in [false, true] {
            for combo in &combos {
                let since = self.router.bus().last_seq();
                self.key(run, source, field, combo, || Ok(dest)).await?;
                *sent = true;
                let rest = match is_shortcut(combo) {
                    _ if again => SLOW_PAGE,
                    selects if redrawn || selects && (overtaken || once_more) => self.cfg.rest,
                    true if learns => PAGE_LEARNS,
                    _ => continue,
                };
                tokio::select! {
                    biased;
                    () = run.cancel.cancelled() => {}
                    () = self.rest_as(rest, since) => {}
                }
            }
            let Some(f) = field.filter(|f| run.left.is_none() && !is_a_terminals(f)) else {
                break;
            };
            let Some(kept) = self.kept_text(run, f).await else {
                break;
            };
            if again && once_more && plain(&kept).contains(&plain(text)) {
                let nothing = text.trim().is_empty();
                let why = if nothing { OLD_VALUE } else { STILL_THERE };
                return Err(PlatformError::NotTaken(why.into()).into());
            }
            // Where it cannot be told to be empty, the keys are all that there
            // is.
            let emptied = self.perform(f, ElementOp::SetValue(String::new()));
            if !again && emptied.await.is_ok() {
                break;
            }
        }
        Ok(())
    }

    /// What is wrong with what `field`, in a page, shows now that keys have
    /// typed `text` over what was there. Nothing, as far as that can be told.
    async fn typed_amiss(&self, run: &Run, field: &Resolved, text: &str) -> Option<&'static str> {
        let live = field.live.as_ref()?;
        let was = live.value.as_deref().unwrap_or_default();
        // A Return at the end may have sent it.
        if text.ends_with(['\n', '\r']) {
            return None;
        }
        if live.takes_a_number() {
            // What comes after a Tab is in another field.
            let text = text.split('\t').next().unwrap_or_default();
            // It tells what is in it, if that is only nothing.
            let wrong = |l: &LiveElement| not_the_number(text, was, controls::number_shown(l)?);
            let is = |l: &LiveElement| wrong(l).is_none();
            let now = self.read_until(run, field, controls::SHOWS_WITHIN, is);
            let wrong = now.await.as_ref().and_then(wrong);
            return wrong.filter(|_| !run.cancel.is_cancelled());
        }
        let typed = self.unshown().as_ref().is_some_and(|k| !k.terminal);
        if !typed || run.left.is_some() {
            return None;
        }
        self.keys_show(run).await;
        let now = self.backend(field.source)?.read_live(live.handle).await;
        let now = now.ok()?.value?;
        amiss(text, was, &now).filter(|_| !run.cancel.is_cancelled())
    }

    /// Does text go into `field` through accessibility or DevTools, if it
    /// takes that? In Drive mode a person sees it typed, but only where that
    /// puts in just the same. What a terminal shows is no field: Apple's says
    /// that it took a text, and it is nowhere.
    fn inserts(&self, run: &Run, field: Option<&Resolved>) -> bool {
        let typed = run.mode == ExecMode::Drive && self.input.backend().types_exactly();
        let takes = |f: &Resolved| f.live.as_ref().is_some_and(|l| !l.by_keys);
        // Keys go after the one before, wherever that has sent the focus.
        let sure = run.left.is_none() && !run.by_keys;
        !typed && sure && field.is_some_and(|f| takes(f) && !is_a_terminals(f))
    }

    /// Do keys do `action`, or the end of it, which is for `t`? They go to
    /// whatever has the focus, and other text into `t` itself.
    async fn needs_keys(&self, run: &Run, action: &Action, t: &Resolved) -> bool {
        let put_in = matches!(action, Action::Type { text, .. } if !text.contains(['\n', '\r']));
        !(put_in && self.inserts(run, Some(t)))
            || self.lacks(t, &ElementOp::InsertText(String::new())).await
    }

    /// What `action` is in a field that is only typed into, as those in
    /// Chromium's pages on Linux are, and its editors everywhere: its new
    /// value is typed over what is there.
    async fn typed_over(&self, run: &Run, action: &Action, t: &Resolved) -> Option<Action> {
        let Action::SetValue { target, value } = action else {
            return None;
        };
        // (A part of a date has its own way.)
        let text = t.live.as_ref().is_some_and(|l| l.role.is_text_input());
        let no_other_way = run.by_keys
            || text
                && self.may_type_over(run, t, value)
                && self.lacks(t, &ElementOp::SetValue(value.clone())).await;
        no_other_way.then(|| Action::Type {
            text: value.trim_end_matches(['\n', '\r']).into(),
            clear_first: true,
            target: Some(target.clone()),
        })
    }

    /// May `value` be typed over what is in `t`? Not in the background, and
    /// not one of several lines, unless it is known which key starts a new one
    /// there: the usual one may send what is written so far.
    fn may_type_over(&self, run: &Run, t: &Resolved, value: &str) -> bool {
        let field = |l: &&LiveElement| l.role.is_text_input() || l.role.is_number_box();
        let Some(l) = t.live.as_ref().filter(field) else {
            return false;
        };
        let lines = value.trim_end_matches(['\n', '\r']).contains(['\n', '\r']);
        would_point(run) && (!lines || breaks_with_shift(&l.app, Some(&l.role)))
    }

    /// The field `t` has taken `value`. An editor that was empty shows only
    /// now that it is one, and that its page was not told. Some put back what
    /// they did not do themselves, and are as empty as before. (In Safari the
    /// page always hears of it.)
    async fn is_not_told(&self, run: &Run, t: &Resolved, value: &str) -> bool {
        let empty = |l: &LiveElement| controls::told(l).is_empty();
        let safari = |l: &LiveElement| l.app.bundle_id.as_deref() == Some("com.apple.Safari");
        let field = |l: &&LiveElement| l.role.is_text_input() && !l.secure && !safari(l);
        if value.trim().is_empty() || !t.live.as_ref().filter(field).is_some_and(empty) {
            return false;
        }
        let taken = match (t.backend_handle(), self.backend(t.source)) {
            (Some(handle), Some(b)) => b.taken(handle).await.unwrap_or_default(),
            _ => Taken::Heard,
        };
        // Not before it has the text, which takes a browser a moment.
        if taken != Taken::Heard {
            let shows = |l: &LiveElement| !empty(l);
            let now = self.read_until(run, t, controls::SHOWS_WITHIN, shows).await;
            if taken == Taken::MayBeUndone && now.as_ref().is_some_and(empty) {
                return true;
            }
        }
        self.lacks(t, &ElementOp::SetValue(String::new())).await
    }

    /// Keys are to type `text`: is there one for each letter? One that is
    /// missing would be lost, and the step be called done.
    fn has_keys_for(&self, text: &str) -> Result<(), StepError> {
        let Some(c) = self.input.backend().has_no_key_for(text) else {
            return Ok(());
        };
        let why = format!("no key of this keyboard layout types “{c}”, and only keys work here");
        Err(PlatformError::NotTaken(why).into())
    }

    /// The text that `field` still has a moment after it was cleared by keys.
    /// Not every app selects all with the keys for it: where they are as in
    /// Emacs, Ctrl+A goes to the start of the line.
    async fn kept_text(&self, run: &Run, field: &Resolved) -> Option<String> {
        let (live, backend) = (field.live.as_ref()?, self.backend(field.source)?);
        let mut news = self.router.bus().subscribe();
        let end = Instant::now() + CLEARED_WITHIN;
        loop {
            let over = Instant::now() >= end;
            let now = backend.read_live(live.handle).await;
            let text = now.ok()?.value.filter(|t| !t.trim().is_empty())?;
            if run.cancel.is_cancelled() {
                return None;
            }
            if over {
                return Some(text);
            }
            heard(run, &mut news, end).await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn type_segments(
        &self,
        run: &Run,
        text: &str,
        field: Option<&Resolved>,
        dest: KeyDest,
        cleared: bool,
        again: bool,
        sent: &mut bool,
    ) -> Result<(), StepError> {
        // A carriage return is a line break, too. As a character it is the key
        // Return, which sends a message.
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        // Newlines go the way the text went: through the field's backend
        // while it takes the text, OS input once anything fell back.
        let mut semantic = self.inserts(run, field);
        let of_lines = |f: &Resolved| {
            f.source == ElementSource::Ax
                && f.live.as_ref().is_some_and(|l| l.role == Role::TextArea)
        };
        let segments: Vec<&str> =
            if semantic && !self.input.backend().types_exactly() && field.is_some_and(of_lines) {
                // All lines at once: those after the first Return would be typed.
                // One at the end stays a key, which may send what was written.
                let lines = text.trim_end_matches('\n');
                let returns = text.len() - lines.len();
                let after = std::iter::repeat_n("", returns);
                std::iter::once(lines).chain(after).collect()
            } else {
                text.split('\n').collect()
            };
        if cleared && field.is_some_and(is_a_terminals) {
            *self.unshown() = None;
        }
        let mut looked = false;
        // Some tell that only once there is a text in them.
        let mut at_once = !run.in_a_page;
        let mut rests = Duration::ZERO;
        let mut down: HashMap<char, Instant> = HashMap::new();
        for (i, seg) in segments.iter().enumerate() {
            if !seg.is_empty() {
                let done = if semantic {
                    self.keys_first(run).await?;
                    match self
                        .perform(
                            field.expect("checked"),
                            ElementOp::InsertText(seg.to_string()),
                        )
                        .await
                    {
                        Ok(()) => true,
                        Err(StepError::Platform(PlatformError::Unsupported(_))) => false,
                        Err(e) => return Err(e),
                    }
                } else {
                    false
                };
                if !done {
                    if !looked {
                        self.has_keys_for(&segments[i..].concat())?;
                        let before = self.before_keys(field, cleared && i == 0).await;
                        self.keep_keyed(before, &segments[i..].join("\n"));
                        rests = match self.backend(ElementSource::Ax) {
                            Some(ax) => ax.key_rests().await.unwrap_or_default(),
                            None => Duration::ZERO,
                        };
                    }
                    (semantic, looked) = (false, true);
                    for c in seg.chars() {
                        if let Some(at) = down.get(&c).filter(|_| !rests.is_zero()) {
                            tokio::select! {
                                () = run.cancel.cancelled() => {}
                                () = tokio::time::sleep_until(*at + rests) => {}
                            }
                        }
                        let key = c.to_string();
                        self.keyed(run, || self.input.type_text(&key, dest)).await?;
                        down.insert(c, Instant::now());
                    }
                }
                *sent = true;
            }
            if i + 1 < segments.len() {
                let mut ret = KeyCombo::named(NamedKey::Return);
                if run.in_a_chat && segments[i + 1..].iter().any(|s| !s.is_empty()) {
                    ret.mods = Modifiers::from_list(&[Modifier::Shift]);
                }
                let since = self.router.bus().last_seq();
                let pressed = match field {
                    Some(f) if semantic => self.backend_key(run, f.source, Some(f), &ret).await?,
                    _ => false,
                };
                if !pressed {
                    semantic = false;
                    self.keyed(run, || self.input.tap(&ret, dest)).await?;
                }
                if let Some(f) = field.filter(|_| !at_once && !again) {
                    at_once = self.draws_at_once(f).await;
                }
                if !at_once {
                    let rest = if again { SLOW_PAGE } else { NEW_LINE_DRAWN };
                    tokio::select! {
                        () = run.cancel.cancelled() => {}
                        () = self.rest_as(rest, since) => {}
                    }
                }
                *sent = true;
            }
        }
        match &mut *self.unshown() {
            Some(keyed) if looked => keyed.at = Instant::now(),
            // Only Return.
            keyed if text.contains('\n') => *keyed = None,
            _ => {}
        }
        Ok(())
    }

    async fn drag(
        &self,
        run: &Run,
        index: usize,
        from: Point,
        to: Point,
        mods: &[Modifier],
        duration_ms: u32,
    ) -> Result<(), StepEnd> {
        let fail = |e: StepError| {
            StepEnd::Stop(BatchStatus::Failed {
                step: index,
                error: e,
            })
        };
        let dest = KeyDest::Hid;
        let m = Modifiers::from_list(mods);
        let mut pressed: Vec<Modifier> = Vec::new();
        let reaches = |p| self.input.backend().reaches(p);
        let on_the_way =
            |t: f64| Point::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
        for end in [from, to] {
            reaches(end).map_err(|e| fail(e.into()))?;
        }
        let result: Result<(), StepEnd> = async {
            for md in m.iter() {
                self.input
                    .key_down(Key::Modifier(md), dest)
                    .map_err(|e| fail(e.into()))?;
                pressed.push(md);
            }
            self.input.mouse_move(from).map_err(|e| fail(e.into()))?;
            self.input
                .mouse_down(crate::action::MouseButton::Left, from, 1, m)
                .map_err(|e| fail(e.into()))?;
            let steps = (u64::from(duration_ms) * u64::from(self.cfg.drag_hz.max(1)) / 1000).max(1);
            // Motion pacing (not synchronization): one pointer sample per
            // display refresh so apps see a continuous drag.
            let mut tick = tokio::time::interval(Duration::from_secs_f64(
                1.0 / f64::from(self.cfg.drag_hz.max(1)),
            ));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            for s in 1..=steps {
                self.hold(run, tick.tick()).await?;
                let p = on_the_way(s as f64 / steps as f64);
                if reaches(p).is_err() {
                    // Between two screens there may be nothing.
                    continue;
                }
                self.input.mouse_move(p).map_err(|e| fail(e.into()))?;
                self.overlay(
                    run,
                    OverlayCommand::Cursor {
                        at: p,
                        visible: true,
                    },
                );
            }
            let near = on_the_way(1.0 - 1.0 / from.distance(to).max(1.0));
            for p in [Some(near), Some(to), None] {
                let rested = Instant::now() + DROP_RESTS / 3;
                self.hold(run, tokio::time::sleep_until(rested)).await?;
                if let Some(p) = p.filter(|p| reaches(*p).is_ok()) {
                    self.input.mouse_move(p).map_err(|e| fail(e.into()))?;
                }
            }
            self.input
                .mouse_up(crate::action::MouseButton::Left, to, 1, m)
                .map_err(|e| fail(e.into()))?;
            Ok(())
        }
        .await;
        if result.is_err() {
            self.input.release_held();
        } else {
            for md in pressed.into_iter().rev() {
                let _ = self.input.key_up(Key::Modifier(md), dest);
            }
        }
        result
    }

    /// Wait for `next` in a drag, unless it is stopped. If the human takes
    /// the mouse, never fight them: let go and stop.
    async fn hold<T>(&self, run: &Run, next: impl Future<Output = T>) -> Result<(), StepEnd> {
        let cause = tokio::select! {
            biased;
            _ = run.cancel.cancelled() => self.abort_cause(run),
            _ = next => match self.yield_ctl.is_yielded() {
                true => AbortCause::UserTookControl,
                false => return Ok(()),
            },
        };
        Err(StepEnd::Stop(BatchStatus::Aborted { cause }))
    }

    /// Is something else on top at `t`'s point: another app's window, or a
    /// dialog, a menu or another window of the same app (one that opened over
    /// the target, or came up while a human reviewed the step)? Only what is
    /// known to be there counts, or what is known not to be told: a system
    /// that tells no such thing is no evidence, nor is our own overlay.
    async fn covered(&self, run: &Run, t: &Resolved) -> Cover {
        let Some((live, want)) = t.live.as_ref().and_then(|l| Some((l, l.app.pid?))) else {
            return Cover::Nothing;
        };
        let mut hit = match self.primary.hit_test(t.point).await {
            Ok(Some(hit)) => hit,
            Ok(None) | Err(PlatformError::Unsupported(_)) => return Cover::Nothing,
            Err(_) => return Cover::Unknown,
        };
        let ours = i32::try_from(std::process::id()).ok();
        match hit.app.pid {
            Some(got) if got == want => {}
            Some(got) if Some(got) == ours => return Cover::Nothing,
            Some(_) => return Cover::By(hit.app.name),
            // A window that does not say whose it is.
            None => return Cover::By(called(&hit)),
        }
        if t.source != self.primary_source {
            if self.is_around_a_page(&hit).await {
                return Cover::By(called(&hit));
            }
            let Some(page) = self.backend(t.source) else {
                return Cover::Nothing;
            };
            match page.hit_test(t.point).await {
                Ok(Some(h)) => hit = h,
                _ => return self.cover_in_page(t).await,
            }
        }
        if same_thing(&hit, live) {
            return Cover::Nothing;
        }
        let Some(over) = self.holders(t.source, &hit).await else {
            return match takes_clicks(&hit.role) {
                true => Cover::By(called(&hit)),
                false => self.cover_in_page(t).await,
            };
        };
        if in_tooltip(&over) {
            return Cover::Unknown;
        }
        let own = self.holders(t.source, live).await;
        match under(&over, &own.unwrap_or_else(|| vec![holder(live)])) {
            Under::Target => self.cover_in_page(t).await,
            // For a drag, or the wheel, what is in it is it, too.
            Under::Control(_) if run.whole => Cover::Nothing,
            Under::Control(h) | Under::Other(h) => {
                let what = self.holder_live(t.source, &h, hit).await;
                match same_thing(&what, live) {
                    true => Cover::Nothing,
                    false => Cover::By(called(&what)),
                }
            }
        }
    }

    /// What lies over `t` in its page, as the page itself knows.
    async fn cover_in_page(&self, t: &Resolved) -> Cover {
        match self.in_its_way(t).await {
            Ok(None) | Err(PlatformError::Unsupported(_)) => Cover::Nothing,
            Ok(Some(what)) => Cover::By(what),
            Err(_) => Cover::Unknown,
        }
    }

    /// Wait, on accessibility events (never a timer), until `want` is the
    /// frontmost app, for at most the app activation timeout. `Ok` with it
    /// once it is in front; `Err` with the app that stayed in front.
    async fn wait_frontmost(
        &self,
        run: &Run,
        want: &AppContext,
    ) -> Result<Result<AppContext, AppContext>, StepEnd> {
        use tokio::sync::broadcast::error::RecvError;
        let fail = |e: StepError| {
            StepEnd::Stop(BatchStatus::Failed {
                step: run.steps.len(),
                error: e,
            })
        };
        // Subscribe before looking: an activation between the two is seen.
        let mut rx = self.router.bus().subscribe();
        let deadline = Instant::now() + self.cfg.app_activation_timeout;
        loop {
            let (front, _) = self.front_if_any().await.map_err(fail)?;
            if same_app(want, &front) {
                return Ok(Ok(front));
            }
            loop {
                tokio::select! {
                    biased;
                    _ = run.cancel.cancelled() => return Err(StepEnd::Stop(BatchStatus::Aborted { cause: self.abort_cause(run) })),
                    ev = rx.recv() => match ev {
                        Ok(UiEvent { kind: UiEventKind::Ax { .. }, .. }) | Err(RecvError::Lagged(_)) => break,
                        Ok(_) => {}
                        Err(RecvError::Closed) => return Ok(Err(front)),
                    },
                    _ = tokio::time::sleep_until(deadline) => return Ok(Err(front)),
                }
            }
        }
    }

    /// Open (or switch to) an app, then wait — on accessibility events,
    /// never a timer — until it is frontmost, so the next step's lookups see
    /// its window rather than the previous app's.
    async fn open_app(&self, run: &Run, index: usize, name: &str) -> Result<String, StepEnd> {
        // Subscribe first: the activation may be announced before
        // `open_app` returns.
        let rx = self.router.bus().subscribe();
        let opened = async {
            match self.open_or_raise(name).await {
                Err(PlatformError::NotFound(_)) => self.open_alike(run.mode, name).await,
                r => r.map_err(StepError::from),
            }
        };
        let app = self
            .unless_stopped(run, opened)
            .await?
            .map_err(|error| StepEnd::Stop(BatchStatus::Failed { step: index, error }))?;
        self.until_front(run, index, "open_app", rx, app).await
    }

    /// What `f` comes to, unless the batch is stopped before that. The system
    /// may take many seconds to open something.
    async fn unless_stopped<T>(&self, run: &Run, f: impl Future<Output = T>) -> Result<T, StepEnd> {
        tokio::select! {
            biased;
            () = run.cancel.cancelled() => Err(StepEnd::Stop(BatchStatus::Aborted { cause: self.abort_cause(run) })),
            done = f => Ok(done),
        }
    }

    /// Open the app called `name`. On X11 an open menu keeps the keyboard
    /// when another window comes to the front. A person's click there closes
    /// it, and here Escape does, once for each menu that opened from another.
    async fn open_or_raise(&self, name: &str) -> Result<AppContext, PlatformError> {
        const MENUS: usize = 3;
        let escape = KeyCombo::named(NamedKey::Escape);
        let mut opened = self.primary.open_app(name).await;
        for _ in 0..MENUS {
            if !matches!(opened, Err(PlatformError::KeyboardHeld(_)))
                || self.input.tap(&escape, KeyDest::Hid).is_err()
            {
                break;
            }
            opened = self.primary.open_app(name).await;
        }
        opened
    }

    /// Open the app that `name` stands for, where none is called that. The
    /// step was judged by the name it gives, so the name found is judged
    /// too. One that calls for a question is not opened: the error tells the
    /// planner its name, and it can ask for that.
    async fn open_alike(&self, mode: ExecMode, name: &str) -> Result<AppContext, StepError> {
        let installed = self.primary.installed().await.unwrap_or_default();
        for other in crate::apps::other_names(name, &installed) {
            let action = Action::OpenApp { name: other };
            let verdict = self.firewall.classify(&ActionContext {
                action: &action,
                mode,
                app: &AppContext::default(),
                target: None,
                drop_target: None,
                focused: None,
                terminal_line: &TerminalLine::Unknown,
                default_button: None,
                access_keys: false,
                loses: None,
                sending: Sending::Told,
                ends_a_form: false,
            });
            let Action::OpenApp { name: other } = &action else {
                unreachable!("made above")
            };
            if verdict.tier == RiskTier::Green {
                match self.open_or_raise(other).await {
                    Err(PlatformError::NotFound(_)) => {}
                    r => return r.map_err(StepError::from),
                }
            }
        }
        Err(StepError::NoSuchApp {
            name: name.to_string(),
            installed: crate::apps::nearest(name, installed),
        })
    }

    /// Open a page: in the browser that is worked in, else with the
    /// system's handler, then waiting until that app is in front as
    /// [`Self::open_app`] does.
    async fn navigate(
        &self,
        run: &Run,
        index: usize,
        url: &str,
    ) -> Result<Option<String>, StepEnd> {
        let fail = |error: StepError| StepEnd::Stop(BatchStatus::Failed { step: index, error });
        let rx = self.router.bus().subscribe();
        let (_, src) = self.front_if_any().await.map_err(fail)?;
        let b = self
            .backend(src)
            .ok_or_else(|| fail(StepError::NoBackend(src)))?;
        let opened = async {
            match b.navigate(url).await {
                Err(PlatformError::Unsupported(_)) if src != self.primary_source => {
                    self.primary.navigate(url).await
                }
                r => r,
            }
        };
        let opened = self.unless_stopped(run, opened).await?;
        let taken_by = opened.map_err(|e| fail(e.into()))?;
        match taken_by {
            Some(app) => self
                .until_front(run, index, "navigate", rx, app)
                .await
                .map(Some),
            None => Ok(None),
        }
    }

    /// Wait until `app` is frontmost; its bundle id or name.
    async fn until_front(
        &self,
        run: &Run,
        index: usize,
        op: &'static str,
        mut rx: broadcast::Receiver<UiEvent>,
        app: AppContext,
    ) -> Result<String, StepEnd> {
        use tokio::sync::broadcast::error::RecvError;
        let fail = |error: StepError| StepEnd::Stop(BatchStatus::Failed { step: index, error });
        let opened = app.bundle_id.clone().unwrap_or_else(|| app.name.clone());
        let timeout = self.cfg.app_activation_timeout;
        let deadline = Instant::now() + timeout;
        loop {
            let (front, _) = self.front_if_any().await.map_err(fail)?;
            let same = match (front.pid, app.pid) {
                (Some(a), Some(b)) => a == b,
                _ => front.bundle_id.is_some() && front.bundle_id == app.bundle_id,
            };
            // An app that tells nothing of itself: whoever opened it has seen
            // it come, and nothing says that another one is in front.
            let untold = app.pid.is_none() && app.bundle_id.is_none();
            if untold && front == AppContext::default() {
                return Ok(opened);
            }
            if same {
                self.until_readable(run, &mut rx).await;
                return Ok(opened);
            }
            // Re-check on the next accessibility notification.
            loop {
                tokio::select! {
                    biased;
                    _ = run.cancel.cancelled() => return Err(StepEnd::Stop(BatchStatus::Aborted { cause: self.abort_cause(run) })),
                    ev = rx.recv() => match ev {
                        Ok(UiEvent { kind: UiEventKind::Ax { .. }, .. }) | Err(RecvError::Lagged(_)) => break,
                        Ok(_) => {}
                        Err(RecvError::Closed) => return Err(fail(StepError::Platform(PlatformError::Backend("event bus closed".into())))),
                    },
                    _ = tokio::time::sleep_until(deadline) => {
                        return Err(fail(StepError::Timeout { op, ms: timeout.as_millis().min(u128::from(u32::MAX)) as u32 }));
                    }
                }
            }
        }
    }

    /// Wait until a window of the app in front can be read. An app that is
    /// starting is in front before that: for a while it answers nothing, or
    /// has no window, and whoever looks then sees an empty screen.
    async fn until_readable(&self, run: &Run, rx: &mut broadcast::Receiver<UiEvent>) {
        // Its windows, and what is right inside them.
        let scope = ObserveScope {
            max_depth: Some(2),
            visible_only: true,
            ..Default::default()
        };
        let deadline = Instant::now() + self.cfg.app_window_timeout;
        loop {
            let look = self.primary.snapshot(&scope).await;
            let there = look.is_ok_and(|parts| parts.iter().any(|p| !p.elements.is_empty()));
            // An app that does not answer yet cannot be watched either.
            if there || !self.worth_a_look(run, rx, deadline).await {
                return;
            }
        }
    }

    /// Wait until what a double click in a file manager opens is in front:
    /// a folder, or the app for the file. That may have to start first, and
    /// whoever looks before it is there sees the folder still, opens the file
    /// again, or makes up what it says. `was` was in front. If nothing comes,
    /// that is no failure: nobody knows what a file opens.
    async fn until_opened(
        &self,
        run: &Run,
        was: &AppContext,
        rx: &mut broadcast::Receiver<UiEvent>,
    ) {
        let deadline = Instant::now() + self.cfg.app_activation_timeout;
        loop {
            let front = self.front_if_any().await;
            let other = |f: &AppContext| !same_app(f, was) || f.window_title != was.window_title;
            if front.is_ok_and(|(f, _)| other(&f)) {
                return self.until_readable(run, rx).await;
            }
            if !self.worth_a_look(run, rx, deadline).await {
                return;
            }
        }
    }

    /// Wait until an app tells that something changed, or for a moment: not
    /// every app does. `false` if there is no use in looking again: it is
    /// past `deadline`, or the batch was stopped.
    async fn worth_a_look(
        &self,
        run: &Run,
        rx: &mut broadcast::Receiver<UiEvent>,
        deadline: Instant,
    ) -> bool {
        use tokio::sync::broadcast::error::RecvError;
        if Instant::now() >= deadline {
            return false;
        }
        let again = deadline.min(Instant::now() + LOOK_AGAIN);
        loop {
            tokio::select! {
                biased;
                _ = run.cancel.cancelled() => return false,
                ev = rx.recv() => match ev {
                    Ok(UiEvent { kind: UiEventKind::Ax { .. }, .. }) | Err(RecvError::Lagged(_)) => return true,
                    Ok(_) => {}
                    Err(RecvError::Closed) => return false,
                },
                _ = tokio::time::sleep_until(again) => return true,
            }
        }
    }

    /// Put the focus in `t`, which the keys of `action` are for. An app may
    /// focus nothing when it is asked (GTK 4 never does). There a text field
    /// is clicked, if the pointer may be used. Anything else is not: a click
    /// would press it.
    async fn focus_in(
        &self,
        run: &mut Run,
        index: usize,
        action: &Action,
        t: &Resolved,
        judged: &mut Judged<'_>,
    ) -> Result<(), StepEnd> {
        let fail = |error| StepEnd::Stop(BatchStatus::Failed { step: index, error });
        let keys = self.needs_keys(run, action, t).await;
        let is_it = |l: &LiveElement| t.live.as_ref().is_some_and(|live| same_thing(l, live));
        let before = run.moving.take().filter(|m| !is_it(&m.to));
        if let Some(m) = before.as_ref().filter(|_| keys) {
            let _ = self.focus_arrives(run, t.source, &m.to).await;
        }
        let now = self.focused(t.source).await.ok().flatten();
        // If it is still going elsewhere, it does not stay here.
        if before.is_none() && now.as_ref().is_some_and(is_it) {
            return Ok(());
        }
        let refused = match (self.perform(t, ElementOp::Focus).await, &t.live) {
            (Ok(()), Some(live)) if keys => {
                let there = self.focus_arrives(run, t.source, live).await;
                return there.map_err(fail);
            }
            (Ok(()), _) => {
                let moving = Moving::to(t, run.mode, now, before);
                run.moving = moving.filter(|m| m.to.role.is_text_input());
                return Ok(());
            }
            (Err(e @ StepError::Platform(PlatformError::Unsupported(_))), _) => e,
            (Err(e), _) => return Err(fail(e)),
        };
        let typed_into = |l: &&LiveElement| l.role.is_text_input() && l.role != Role::ComboBox;
        let Some(field) = t.live.as_ref().filter(typed_into) else {
            return Err(fail(refused));
        };
        if !may_point(run, t) {
            let lost = would_point(run) && t.lost();
            return Err(fail(if lost { t.nowhere() } else { refused }));
        }
        if !field.enabled {
            return Err(fail(StepError::Disabled));
        }
        let mode = run.mode;
        self.step_in(run, ExecMode::Drive);
        let clicked = self.click_in(run, index, t, judged).await;
        self.step_in(run, mode);
        clicked?;
        run.inputs += 1;
        // That brings the window of the field to the front.
        run.moving = Moving::to(t, ExecMode::Drive, now, before);
        let now = self.focus_for(run, t.source, &field.app, action).await;
        let now = now.map_err(fail)?;
        match (run.moving.take(), now) {
            (Some(m), Some(l)) if m.arrives_in(&l) => Ok(()),
            // The keys would go somewhere else.
            _ => Err(fail(StepError::Shifted(
                "a click did not put the focus in the field".into(),
            ))),
        }
    }

    /// `t` was asked to take the focus, for keys. The page of a browser does
    /// that only a moment later: those that come before it go into the field
    /// that had it.
    async fn focus_arrives(
        &self,
        run: &Run,
        source: ElementSource,
        t: &LiveElement,
    ) -> Result<(), StepError> {
        use tokio::sync::broadcast::error::RecvError;
        if source != ElementSource::Ax {
            return Ok(());
        }
        let mut news = self.router.bus().subscribe();
        let end = Instant::now() + PAGE_FOCUSES_WITHIN;
        let mut seen = 0;
        loop {
            let over = Instant::now() >= end;
            let now = self.focused(source).await.ok().flatten();
            let its = |l: &LiveElement| l.app.pid == t.app.pid;
            // A date puts it in the first of the fields that it has.
            if let Some(l) = now.as_ref().filter(|l| its(l) && l.identity != seen) {
                seen = l.identity;
                let above = self.holders(source, l).await.unwrap_or_default();
                if above
                    .iter()
                    .any(|h| h.identity != 0 && h.identity == t.identity)
                {
                    return Ok(());
                }
            }
            // Of an app that is behind another nobody knows. Those with no
            // page have moved the focus when they answer.
            let behind = run.mode != ExecMode::Drive && now.as_ref().is_some_and(|l| !its(l));
            let arrived = now.as_ref().is_some_and(|l| is_in(l, t));
            if arrived || behind && !t.by_keys || run.cancel.is_cancelled() {
                return Ok(());
            }
            if over {
                // Keys would write in another field, or press another button.
                let takes_keys =
                    |l: &LiveElement| l.role.is_text_input() || takes_the_focus(&l.role);
                let other = match now {
                    // In Drive mode they go to the app in front.
                    Some(l) if !its(&l) && run.mode == ExecMode::Drive => {
                        return Err(StepError::NotFrontmost {
                            app: t.app.name.clone(),
                            front: l.app.name,
                        });
                    }
                    now => now.filter(|l| its(l) && takes_keys(l)),
                };
                return other.map_or(Ok(()), |l| Err(not_there(&l)));
            }
            let look_again = end.min(Instant::now() + LOOK_AGAIN);
            tokio::select! {
                biased;
                () = run.cancel.cancelled() => {}
                () = tokio::time::sleep_until(look_again) => {}
                heard = news.recv() => if let Err(RecvError::Closed) = heard {
                    return Ok(());
                },
            }
        }
    }

    /// Before the field `t` is filled in: put the focus in it, where its app
    /// may read it only when that comes or goes. Where it can't be put there,
    /// the text goes in all the same.
    async fn enter(
        &self,
        run: &mut Run,
        index: usize,
        action: &Action,
        t: &Resolved,
        judged: &mut Judged<'_>,
    ) -> Result<(), StepEnd> {
        let field = t.live.as_ref().is_some_and(|l| l.role == Role::TextField);
        if !field || !self.reads_on_leaving(run, t).await {
            return Ok(());
        }
        match self.focus_in(run, index, action, t, judged).await {
            Err(StepEnd::Stop(BatchStatus::Failed { .. } | BatchStatus::Diverged { .. }))
                if !run.again =>
            {
                Ok(())
            }
            r => r,
        }
    }

    /// May the app of `t` read a field only when the focus comes or goes, and
    /// may the focus go there? The window that gets it comes to the front,
    /// where a step in the background leaves everything as it is.
    async fn reads_on_leaving(&self, run: &Run, t: &Resolved) -> bool {
        let (Some(handle), Some(b)) = (t.backend_handle(), self.backend(t.source)) else {
            return false;
        };
        let app = t.live.as_ref().map(|l| &l.app);
        matches!(b.reads_on_leaving(handle).await, Ok(true))
            && (would_point(run) || matches!(app, Some(a) if self.is_in_front(a).await))
    }

    /// Is `t` a button, and may its app not have read yet what a field was
    /// filled in with? A person's click on the button leaves the field.
    async fn leaves_a_field(&self, run: &Run, t: &Resolved) -> bool {
        let unread = *self.unread.lock().unwrap_or_else(|e| e.into_inner());
        let button = t.live.as_ref().filter(|l| takes_the_focus(&l.role));
        unread.is_some()
            && button.is_some_and(|l| l.app.pid == unread)
            && self.reads_on_leaving(run, t).await
    }

    /// Is the step a press on such a button, which gets the focus from the
    /// pointer only? What lies over it is no reason not to press it.
    async fn leaves_by_pointer(&self, run: &Run, action: &Action, t: &Resolved) -> bool {
        if asks_for(action, run.mode, t) != Some(ElementOp::Press)
            || !may_point(run, t)
            || !self.leaves_a_field(run, t).await
        {
            return false;
        }
        self.lacks(t, &ElementOp::Focus).await && self.covered(run, t).await.refusal().is_none()
    }

    /// Keep in mind that text went into a field, until the focus moves.
    fn keep_unread(
        &self,
        action: &Action,
        mode: ExecMode,
        target: Option<&Resolved>,
        app: &AppContext,
    ) {
        use NamedKey::{Escape, Return, Tab};
        let its = target.and_then(|t| t.live.as_ref()).map_or(app, |l| &l.app);
        let now = match action {
            Action::SetValue { .. } | Action::Type { .. } => its.pid,
            Action::Key { combo, .. } if matches!(combo.key, Key::Named(Escape | Return | Tab)) => {
                None
            }
            Action::Focus { .. } | Action::Drag { .. } => None,
            // [`Self::press`] knows it of those that go without the pointer.
            a if presses(a) && mode == ExecMode::Drive => None,
            _ => return,
        };
        *self.unread.lock().unwrap_or_else(|e| e.into_inner()) = now;
    }

    /// Keep in mind that all of a text was chosen, until something is done
    /// that may end that.
    fn keep_chosen(&self, action: &Action, target: Option<&Resolved>) {
        let all = match action {
            Action::Scroll { .. } => return,
            Action::Key { combo, .. } => {
                let all = *combo == self.input.backend().select_all() || loss::chooses_on(combo);
                if !all && loss::leaves_chosen(combo) {
                    return;
                }
                all
            }
            a if presses(a) => match target.and_then(|t| t.live.as_ref()) {
                Some(l) if label_key(&l.label) == "select all" => true,
                // It may make what is chosen bold.
                Some(l) if l.role.is_activatable() => return,
                _ => false,
            },
            _ => false,
        };
        self.all_chosen.store(all, Ordering::SeqCst);
    }

    /// What `action` takes away of the text of several lines in `field`, if
    /// that is much. (A terminal keeps what is there, whatever is typed.)
    fn loses(
        &self,
        action: &Action,
        field: Option<&LiveElement>,
        app: &AppContext,
    ) -> Option<Loss> {
        let chosen = self.all_chosen.load(Ordering::SeqCst);
        let clears = matches!(
            action,
            Action::Type {
                clear_first: true,
                ..
            }
        );
        let new = match action {
            Action::SetValue { value, .. } => value.as_str(),
            Action::Type {
                text, clear_first, ..
            } if *clear_first || chosen => text,
            Action::Key { combo, .. } if chosen && loss::overwrites(combo) => "",
            _ => return None,
        };
        let f = field.filter(|f| !f.secure && !is_terminal(app) && !is_calculator(app))?;
        let has = f.value.as_deref();
        match f.role {
            // In some editors each paragraph is an element. All of them are
            // chosen.
            Role::StaticText if chosen || clears => {
                let said = [Some(f.label.as_str()), has];
                let any = said.into_iter().flatten().any(|s| !s.trim().is_empty());
                any.then_some(Loss::All)
            }
            // It does not tell what is in it.
            Role::TextArea if chosen && has.is_none() => Some(Loss::All),
            _ if holds_a_text(&f.role, has) => Loss::between(has?, new),
            _ => None,
        }
    }

    /// Click in the text field `t`, if it is what is there.
    async fn click_in(
        &self,
        run: &mut Run,
        index: usize,
        t: &Resolved,
        judged: &mut Judged<'_>,
    ) -> Result<(), StepEnd> {
        self.way_to(run, index, &[t], Some(t), judged).await?;
        self.input
            .click(
                t.point,
                crate::action::MouseButton::Left,
                1,
                &[],
                &run.cancel,
            )
            .await
            .map_err(|e| refused(index, e.into()))
    }

    /// Is the mouse the agent's, and has no person used it since the step was
    /// judged?
    fn has_the_mouse(&self, judged: &Judged<'_>) -> bool {
        self.yield_ctl.is_free() && self.yield_ctl.uses() == judged.uses
    }

    /// Wait until no person has the mouse. If one used it since the step was
    /// judged, all that it was judged by is read again, `target` too: the same
    /// button may be called “Delete” now, and another window be in front. The
    /// step starts over then.
    async fn take_the_mouse(
        &self,
        run: &mut Run,
        index: usize,
        target: Option<&Resolved>,
        judged: &mut Judged<'_>,
    ) -> Result<(), StepEnd> {
        while !self.has_the_mouse(judged) {
            self.wait_resumed(run, index).await?;
            let uses = self.yield_ctl.uses();
            if uses != judged.uses && !self.is_as_judged(run, target, judged).await {
                run.again = true;
                let e = "a person used the mouse, and what the step is about has changed";
                return Err(refused(index, StepError::Shifted(e.into())));
            }
            judged.uses = uses;
        }
        Ok(())
    }

    /// Is all that the step was judged by still so?
    async fn is_as_judged(
        &self,
        run: &Run,
        target: Option<&Resolved>,
        judged: &Judged<'_>,
    ) -> bool {
        let mut now = None;
        if let Some(t) = target {
            let Some(was) = &t.live else {
                // Nothing was known there.
                return self.hit(t.point).await.live.is_none()
                    && self.scene_is(run, judged, None).await;
            };
            let Some(b) = self.backend(t.source) else {
                return false;
            };
            let live = b.read_live(was.handle).await.ok();
            let same = |l: &LiveElement| {
                Some(live_identity(t.source, l)) == t.identity()
                    && l.firewall_info() == was.firewall_info()
            };
            if !live.as_ref().is_some_and(same) {
                return false;
            }
            now = live;
        }
        self.scene_is(run, judged, now.as_ref()).await
    }

    async fn scene_is(&self, run: &Run, judged: &Judged<'_>, now: Option<&LiveElement>) -> bool {
        let scene = self.read_scene(run, &judged.spec, now).await;
        scene.is_ok_and(|s| s == judged.scene)
    }

    /// The pointer's work lands on whatever is on top at its place, which is
    /// read last thing before it is done: only the targets of `action` may
    /// be there, and only while no person has the mouse.
    async fn clear_the_way(
        &self,
        run: &mut Run,
        index: usize,
        action: &Action,
        target: Option<&Resolved>,
        drop_target: Option<&Resolved>,
        judged: &mut Judged<'_>,
    ) -> Result<(), StepEnd> {
        let landing: Vec<&Resolved> = match action {
            Action::Click { .. } | Action::Scroll { .. } => target.into_iter().collect(),
            // An element is asked to act.
            Action::FocusOrClick { .. } => {
                target.into_iter().filter(|t| t.live.is_none()).collect()
            }
            Action::Drag { .. } => target.into_iter().chain(drop_target).collect(),
            _ => Vec::new(),
        };
        self.way_to(run, index, &landing, target, judged).await
    }

    /// Bring the pointer to the first of `places`, if nothing else is on top
    /// at any of them. They are of a step that is about `target`.
    async fn way_to(
        &self,
        run: &mut Run,
        index: usize,
        places: &[&Resolved],
        target: Option<&Resolved>,
        judged: &mut Judged<'_>,
    ) -> Result<(), StepEnd> {
        loop {
            self.take_the_mouse(run, index, target, judged).await?;
            let mut first = None;
            for t in places.iter().filter(|t| t.place().is_some()) {
                if let Some(e) = self.unseen(t).await {
                    return Err(refused(index, e));
                }
                match self.covered(run, t).await {
                    // The pointer comes here first, and may clear it away.
                    c @ (Cover::Nothing | Cover::Unknown) if first.is_none() => {
                        first = Some((t, c));
                    }
                    c => {
                        if let Some(e) = c.refusal() {
                            return Err(refused(index, e));
                        }
                    }
                }
            }
            if let Some((t, cover)) = first {
                self.point_at(run, index, t, cover).await?;
            }
            for t in places {
                if self.has_left(t).await {
                    run.again = true;
                    let e = format!("{} is moving", t.live.as_ref().map_or("it".into(), called));
                    return Err(refused(index, StepError::Shifted(e)));
                }
            }
            // Else a person took the mouse just now. Once it is given back,
            // all may be different.
            if self.has_the_mouse(judged) {
                return Ok(());
            }
        }
    }

    /// Is `t` no longer where the pointer goes for it? A page may go on moving
    /// after it was asked where that is, and what comes there then may take no
    /// click, so that nothing tells that it got one.
    async fn has_left(&self, t: &Resolved) -> bool {
        let (Some(live), Some(app)) = (&t.live, self.backend(t.source)) else {
            return false;
        };
        // That is a place beside it, which was chosen for it.
        if t.place().is_none() || !live.frame.contains(t.point) {
            return false;
        }
        let now = app.read_live(live.handle).await;
        now.is_ok_and(|l| !l.frame.is_empty() && !l.frame.contains(t.point))
    }

    /// Bring the pointer to `t`, which something covers that cannot be
    /// told, and wait for that to go.
    async fn uncover(&self, run: &Run, index: usize, t: &Resolved) -> Result<(), StepEnd> {
        self.wait_resumed(run, index).await?;
        self.point_at(run, index, t, Cover::Unknown).await
    }

    /// Bring the pointer to `t`, and wait for a tooltip of the place it
    /// comes from to go: if it covers `t`, it would get the click. So may
    /// be what covers it now, `cover`, if that cannot be told.
    async fn point_at(
        &self,
        run: &Run,
        index: usize,
        t: &Resolved,
        mut cover: Cover,
    ) -> Result<(), StepEnd> {
        let mut rx = self.router.bus().subscribe();
        let from = self.input.backend().cursor_position();
        self.input
            .mouse_move(t.point)
            .map_err(|e| refused(index, e.into()))?;
        let since = Instant::now();
        let mut waited = false;
        loop {
            let most = match self.input.backend().tooltip_here() {
                Ok(TooltipHere::Yes) => TOOLTIP_GOES_WITHIN,
                Ok(TooltipHere::Perhaps) => POPUP_GOES_WITHIN,
                Ok(TooltipHere::No) | Err(_) => match cover {
                    Cover::Unknown => TOOLTIP_GOES_WITHIN,
                    Cover::Nothing | Cover::By(_) => break,
                },
            };
            let end = since + most;
            if Instant::now() >= end {
                break;
            }
            waited = true;
            tokio::select! {
                biased;
                _ = run.cancel.cancelled() => return Err(StepEnd::Stop(BatchStatus::Aborted { cause: self.abort_cause(run) })),
                _ = rx.recv() => {}
                _ = tokio::time::sleep_until(end.min(Instant::now() + TOOLTIP_LOOK)) => {}
            }
            if matches!(cover, Cover::Unknown) {
                cover = self.covered(run, t).await;
            }
        }
        if waited {
            // Meanwhile a person may have taken the mouse, or a window come.
            self.wait_resumed(run, index).await?;
            if let Some(e) = self.covered(run, t).await.refusal() {
                // A message of the desktop stays while the pointer is on it.
                if let Ok(from) = from {
                    let _ = self.input.mouse_move(from);
                }
                return Err(refused(index, e));
            }
        }
        Ok(())
    }

    /// Dispatch one (already approved) action.
    #[allow(clippy::too_many_arguments)]
    async fn dispatch(
        &self,
        run: &mut Run,
        index: usize,
        action: &Action,
        target: Option<&Resolved>,
        drop_target: Option<&Resolved>,
        app: &AppContext,
        focus_source: ElementSource,
        focused: Option<LiveElement>,
        judged: &mut Judged<'_>,
    ) -> Result<Option<String>, StepEnd> {
        let fail = |e| refused(index, e);
        if let Some(o) = &self.overlay {
            self.input.set_guard_rects(o.guard_rects());
        }
        if let Some(at) = target.and_then(Resolved::place) {
            self.overlay(run, OverlayCommand::Cursor { at, visible: true });
        }
        let drive = run.mode == ExecMode::Drive;
        if let Some(t) = target.filter(|t| takes_the_pointer(action, run.mode, t) && t.lost()) {
            return Err(fail(t.nowhere()));
        }
        run.whole = matches!(action, Action::Scroll { .. } | Action::Drag { .. });
        if drive {
            self.clear_the_way(run, index, action, target, drop_target, judged)
                .await?;
        }
        if let Action::Drag {
            modifiers,
            duration_ms,
            ..
        } = action
        {
            let from = target.expect("drag source").point;
            let to = drop_target.expect("drag destination").point;
            self.drag(run, index, from, to, modifiers, *duration_ms)
                .await?;
            return Ok(None);
        }
        if let Action::OpenApp { name } = action {
            return self.open_app(run, index, name).await.map(Some);
        }
        if let (Action::Type { .. } | Action::Key { .. }, Some(t)) = (action, target) {
            let there = self.focus_in(run, index, action, t, judged).await;
            // A page may put another field in its place just now.
            let gone = StepError::Platform(PlatformError::ElementGone);
            let is_gone = |end: &StepEnd| matches!(end, StepEnd::Stop(BatchStatus::Failed { error, .. }) if *error == gone);
            run.again = run.wrote.is_some() && there.as_ref().is_err_and(is_gone);
            there?;
            // A click of a person just now may have put it elsewhere.
            while drive && !self.has_the_mouse(judged) {
                self.take_the_mouse(run, index, target, judged).await?;
                self.focus_in(run, index, action, t, judged).await?;
            }
        }
        if let (Action::SetValue { value, .. }, Some(t)) = (action, target) {
            let set = self.set_control(run, index, t, value, app, judged);
            if let controls::Set::Done(detail) = set.await? {
                return Ok(detail);
            }
            self.enter(run, index, action, t, judged).await?;
        }
        if let Action::Navigate { url } = action {
            return self.navigate(run, index, url).await;
        }
        let activatable_check = |t: &Resolved| -> Result<(), StepError> {
            match &t.live {
                Some(l) if !l.enabled => Err(StepError::Disabled),
                _ => Ok(()),
            }
        };
        let r: Result<Option<String>, StepError> = async {
            match action {
                Action::Tool { .. } => Err(StepError::Unsupported(
                    "tool steps run through the workspace's tools".into(),
                )),
                Action::Observe {} => {
                    let snap = self.observe_now(run).await?;
                    let detail =
                        format!("gen {} · {} elements", snap.generation, snap.elements.len());
                    run.observation = Some(snap);
                    Ok(Some(detail))
                }
                Action::Highlight { label, .. } => {
                    let t = target.expect("highlight has a target");
                    if t.live.as_ref().is_some_and(|l| !l.placed) {
                        return Err(t.nowhere());
                    }
                    let rect = t.live.as_ref().map_or(
                        Rect::new(t.point.x - 12.0, t.point.y - 12.0, 24.0, 24.0),
                        |l| l.frame,
                    );
                    if self.overlay.is_none() {
                        return Err(StepError::Unsupported("no overlay available".into()));
                    }
                    run.highlight_id += 1;
                    self.overlay(
                        run,
                        OverlayCommand::Highlight {
                            id: run.highlight_id,
                            rect,
                            label: label.clone(),
                        },
                    );
                    Ok(None)
                }
                Action::OpenApp { .. } | Action::Navigate { .. } => {
                    unreachable!("handled above")
                }
                Action::Mute { muted } => {
                    let audio = self
                        .audio
                        .as_ref()
                        .ok_or_else(|| StepError::Unsupported("no sound output control".into()))?;
                    let changed = audio.set_output_muted(*muted)?;
                    let state = if *muted { "muted" } else { "unmuted" };
                    Ok(Some(if changed {
                        state.to_string()
                    } else {
                        format!("already {state}")
                    }))
                }
                Action::Press { .. } => {
                    let t = target.expect("press has a target");
                    activatable_check(t)?;
                    let op = asks_for(action, run.mode, t).expect("a press asks for one");
                    self.press(run, t, op).await?;
                    Ok(None)
                }
                Action::Focus { .. } => {
                    self.perform(target.expect("focus has a target"), ElementOp::Focus)
                        .await?;
                    Ok(None)
                }
                Action::FocusOrClick { .. } => {
                    let t = target.expect("focus_or_click has a target");
                    activatable_check(t)?;
                    if drive && t.live.is_none() {
                        self.input
                            .click(
                                t.point,
                                crate::action::MouseButton::Left,
                                1,
                                &[],
                                &run.cancel,
                            )
                            .await?;
                    } else {
                        let op = asks_for(action, run.mode, t).expect("it asks for one");
                        self.press(run, t, op).await?;
                    }
                    Ok(None)
                }
                Action::Click {
                    button,
                    count,
                    modifiers,
                    ..
                } => {
                    let t = target.expect("click has a target");
                    activatable_check(t)?;
                    let opens = *count >= 2
                        && *button == crate::action::MouseButton::Left
                        && crate::firewall::is_file_manager(app);
                    let was = match opens {
                        true => {
                            // Subscribe first: a folder is open at once.
                            let rx = self.router.bus().subscribe();
                            self.front_if_any().await.ok().map(|(f, _)| (f, rx))
                        }
                        false => None,
                    };
                    match asks_for(action, run.mode, t) {
                        Some(op) => self.press(run, t, op).await?,
                        None => {
                            self.input
                                .click(t.point, *button, *count, modifiers, &run.cancel)
                                .await?
                        }
                    }
                    if let Some((was, mut rx)) = was {
                        self.until_opened(run, &was, &mut rx).await;
                    }
                    Ok(None)
                }
                Action::SetValue { value, .. } => {
                    let field = target.expect("set_value has a target");
                    if is_a_terminals(field) {
                        let why = "a terminal takes only what is typed: type it instead";
                        return Err(PlatformError::NotTaken(why.into()).into());
                    }
                    self.keys_first(run).await?;
                    let is = |kind: fn(&Role) -> bool| {
                        let live = field.live.as_ref();
                        live.is_some_and(|l| kind(&l.role))
                    };
                    let number = is(Role::is_number_box);
                    let set = ElementOp::SetValue(value.clone());
                    let lacks =
                        (number || is(Role::is_text_input)) && self.lacks(field, &set).await;
                    // Several lines were not typed over what is there: Return
                    // may send the first of them. Whoever wants them typed
                    // has to say so.
                    if lacks && !number && would_point(run) {
                        return Err(PlatformError::NotTaken(ONLY_TYPED.into()).into());
                    }
                    let unheard = if lacks && number {
                        true
                    } else {
                        let since = self.router.bus().last_seq();
                        self.perform(field, set).await?;
                        self.is_set(run, field, value).await?;
                        let unheard = self.is_not_told(run, field, value).await;
                        if unheard {
                            // Some editors take it up a moment later. With what
                            // is typed before that, it would be there twice.
                            tokio::select! {
                                biased;
                                () = run.cancel.cancelled() => {}
                                () = self.rest_since(since) => {}
                            }
                        }
                        unheard
                    };
                    if unheard {
                        run.by_keys = self.may_type_over(run, field, value);
                        run.again = run.by_keys;
                        return Err(PlatformError::NotTaken(ONLY_TYPED.into()).into());
                    }
                    Ok(None)
                }
                Action::Type {
                    text, clear_first, ..
                } => {
                    let field = match target {
                        Some(t) => Some(t.clone()),
                        None => focused.map(|l| Resolved {
                            source: focus_source,
                            point: l.frame.center(),
                            live: Some(l),
                            recognized: None,
                            described: None,
                            blind: false,
                        }),
                    };
                    let dest = self.key_dest(run, app)?;
                    let mut sent = false;
                    let typed = self
                        .type_into(
                            run,
                            focus_source,
                            field.as_ref(),
                            dest,
                            text,
                            *clear_first,
                            &mut sent,
                        )
                        .await;
                    // An app that has just started puts another field in
                    // place of its first, say.
                    let gone = StepError::Platform(PlatformError::ElementGone);
                    run.again = target.is_none() && !sent && typed.as_ref().err() == Some(&gone);
                    typed?;
                    Ok(None)
                }
                Action::Key { combo, .. } => {
                    self.key(run, focus_source, target, combo, || self.key_dest(run, app))
                        .await?;
                    Ok(None)
                }
                Action::Scroll { dx, dy, .. } => {
                    let under = match target {
                        Some(_) => None,
                        None => self.under_the_pointer().await,
                    };
                    let marks = match target.or(under.as_ref()) {
                        Some(t) => self.landmarks(run, t).await,
                        None => Vec::new(),
                    };
                    let mut click = None;
                    match target {
                        Some(t) if t.live.is_some() && (!drive || in_its_page(action, t)) => {
                            match self
                                .perform(t, ElementOp::ScrollBy { dx: *dx, dy: *dy })
                                .await
                            {
                                Err(StepError::Platform(PlatformError::Unsupported(_))) => {
                                    let at = t.place().ok_or_else(|| t.nowhere())?;
                                    if let Some(e) = self.unseen(t).await {
                                        return Err(e);
                                    }
                                    // The wheel turns what is on top.
                                    if let Some(e) = self.covered(run, t).await.refusal() {
                                        return Err(e);
                                    }
                                    click = self.wheel_goes(t).await;
                                    self.input.scroll(at, *dx, *dy, click)?
                                }
                                r => r?,
                            }
                        }
                        Some(t) => {
                            if drive {
                                self.input.mouse_move(t.point)?;
                            }
                            click = self.wheel_goes(t).await;
                            self.input.scroll(t.point, *dx, *dy, click)?;
                        }
                        None => {
                            let at = self.input.backend().cursor_position()?;
                            if let Some(t) = &under {
                                click = self.wheel_goes(t).await;
                            }
                            self.input.scroll(at, *dx, *dy, click)?;
                        }
                    }
                    let far = moves::goes(*dx, *dy, click);
                    self.has_scrolled(run, marks, far).await;
                    Ok(None)
                }
                Action::Drag { .. } | Action::WaitFor { .. } | Action::Expect { .. } => {
                    unreachable!("handled by run_step")
                }
            }
        }
        .await;
        r.map_err(fail)
    }

    // --------------------------------------------------------------- steps

    async fn run_step(&self, run: &mut Run, index: usize, action: Action) -> StepEnd {
        /// How often a step may start over ([`Run::again`]).
        const RESTARTS: usize = 2;
        let started = Instant::now();
        let mut action = action;
        if run.auto {
            self.step_in(
                run,
                match action.needs_pointer() {
                    true => ExecMode::Drive,
                    false => ExecMode::Background,
                },
            );
        }
        run.pointed = false;
        run.by_keys = false;
        for left in (0..=RESTARTS).rev() {
            run.again = false;
            run.by_pointer = false;
            let end = self.step_once(run, index, &action, started, left > 0).await;
            if !run.again {
                return end;
            }
            if run.by_pointer {
                action = action.with_pointer();
                run.pointed = true;
                self.step_in(run, ExecMode::Drive);
            }
        }
        unreachable!("the last try does not ask for another")
    }

    /// Run the step in `mode`. The pointer is the agent's while it drives,
    /// and no longer.
    fn step_in(&self, run: &mut Run, mode: ExecMode) {
        run.mode = mode;
        self.pointer_active
            .store(mode == ExecMode::Drive, Ordering::SeqCst);
    }

    /// Whether only the pointer can do the step, which may be done so: what
    /// it asks of `t`, the element does not offer.
    async fn only_by_pointer(&self, run: &Run, action: &Action, t: &Resolved) -> bool {
        match asks_for(action, run.mode, t).filter(|_| may_point(run, t)) {
            Some(op) => self.lacks(t, &op).await,
            None => false,
        }
    }

    async fn step_once(
        &self,
        run: &mut Run,
        index: usize,
        action: &Action,
        started: Instant,
        may_restart: bool,
    ) -> StepEnd {
        let finish = |run: &mut Run,
                      tier: Option<RiskTier>,
                      reason: String,
                      outcome: StepOutcome,
                      detail: Option<String>| {
            if run.doing.is_empty() {
                let asked = action.target().and_then(|t| t.label.as_deref());
                run.doing = doing_to(action, asked);
            }
            let rep = StepReport {
                index,
                op: action.op_name(),
                tier,
                reason,
                outcome,
                elapsed_us: u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                detail,
                aim: run.aim.take(),
                output: run.output.take(),
                risk: run.risk.take(),
                acted_on: run.acted_on.take(),
                dropped_on: run.dropped_on.take(),
                doing: std::mem::take(&mut run.doing),
            };
            run.emit(BatchEvent::Step(rep.clone()));
            run.steps.push(rep);
        };
        let stop_with =
            |run: &mut Run, end: StepEnd, tier: Option<RiskTier>, reason: String| -> StepEnd {
                let outcome = match &end {
                    StepEnd::Stop(
                        BatchStatus::Failed { error, .. } | BatchStatus::Diverged { error, .. },
                    ) => StepOutcome::Failed {
                        error: error.clone(),
                    },
                    StepEnd::Stop(BatchStatus::Denied { .. }) => StepOutcome::Denied,
                    StepEnd::Stop(BatchStatus::Aborted { .. }) => StepOutcome::Aborted,
                    _ => StepOutcome::Done,
                };
                finish(run, tier, reason, outcome, None);
                end
            };
        let err_end = |e: StepError| {
            if e.is_divergence() {
                StepEnd::Stop(BatchStatus::Diverged {
                    step: index,
                    error: e,
                })
            } else {
                StepEnd::Stop(BatchStatus::Failed {
                    step: index,
                    error: e,
                })
            }
        };

        run.aim = None;
        run.risk = None;
        run.acted_on = None;
        run.dropped_on = None;
        run.amid = None;
        run.looked = None;
        run.approved = false;
        run.keys = matches!(action, Action::Type { .. } | Action::Key { .. });
        run.fits = fits(action);
        run.doing.clear();
        let uses = self.yield_ctl.uses();
        if run.cancel.is_cancelled() {
            let cause = self.abort_cause(run);
            return stop_with(
                run,
                StepEnd::Stop(BatchStatus::Aborted { cause }),
                None,
                String::new(),
            );
        }
        if let Err(e) = action.validate() {
            return stop_with(
                run,
                err_end(StepError::Invalid(e.to_string())),
                None,
                String::new(),
            );
        }
        if let Err(e) = check_action_mode(run.mode, index, action) {
            return stop_with(
                run,
                err_end(StepError::Invalid(e.to_string())),
                None,
                String::new(),
            );
        }

        // Synchronization steps.
        if let Action::WaitFor {
            any,
            all,
            timeout_ms,
        }
        | Action::Expect {
            any,
            all,
            timeout_ms,
        } = action
        {
            if run.mode == ExecMode::DryRun {
                finish(
                    run,
                    Some(RiskTier::Green),
                    String::new(),
                    StepOutcome::WouldRun,
                    None,
                );
                return StepEnd::Continue;
            }
            let expect = matches!(action, Action::Expect { .. });
            let (any, all, ms) = (any.clone(), all.clone(), *timeout_ms);
            self.say(run, action, None);
            return match self
                .wait_conditions(run, &any, &all, Duration::from_millis(u64::from(ms)))
                .await
            {
                Ok(true) => {
                    finish(
                        run,
                        Some(RiskTier::Green),
                        String::new(),
                        StepOutcome::Done,
                        None,
                    );
                    StepEnd::Continue
                }
                Ok(false) => {
                    let e = StepError::Timeout {
                        op: action.op_name(),
                        ms,
                    };
                    let end = if expect {
                        StepEnd::Stop(BatchStatus::Diverged {
                            step: index,
                            error: e,
                        })
                    } else {
                        StepEnd::Stop(BatchStatus::Failed {
                            step: index,
                            error: e,
                        })
                    };
                    stop_with(run, end, Some(RiskTier::Green), String::new())
                }
                Err(end) => {
                    let end = match end {
                        StepEnd::Stop(BatchStatus::Failed { error, .. }) => {
                            StepEnd::Stop(BatchStatus::Failed { step: index, error })
                        }
                        e => e,
                    };
                    stop_with(run, end, Some(RiskTier::Green), String::new())
                }
            };
        }

        // Shadow tools: inspect the paths, classify on those facts, confirm
        // if Red, then run (the tool checks the facts again first).
        if let Action::Tool { tool } = action {
            let Some(tools) = self.tools.clone() else {
                return stop_with(
                    run,
                    err_end(StepError::Unsupported(
                        "no workspace folder is set up, so there are no tools".into(),
                    )),
                    None,
                    String::new(),
                );
            };
            let facts = match tools.inspect(tool).await {
                Ok(f) => f,
                Err(e) => {
                    return stop_with(
                        run,
                        err_end(StepError::Tool(e.to_string())),
                        None,
                        String::new(),
                    );
                }
            };
            let verdict = self.firewall.classify_tool(&facts);
            let (tier, reason) = (Some(verdict.tier), verdict.summary());
            if run.mode == ExecMode::DryRun {
                finish(run, tier, reason, StepOutcome::WouldRun, None);
                return StepEnd::Continue;
            }
            if verdict.requires_confirmation() {
                let app = AppContext::default();
                let summary = Some(facts.summary(tool));
                match self
                    .confirm(
                        run,
                        index,
                        action,
                        &verdict,
                        None,
                        &app,
                        summary,
                        SceneSpec::default(),
                        Scene::default(),
                    )
                    .await
                {
                    Ok(Answer::Yes | Answer::YesTo(_)) => {}
                    Ok(Answer::No) => {
                        return stop_with(
                            run,
                            StepEnd::Stop(BatchStatus::Denied { step: index }),
                            tier,
                            reason,
                        );
                    }
                    Err(end) => return stop_with(run, end, tier, reason),
                }
            }
            if run.cancel.is_cancelled() {
                let cause = self.abort_cause(run);
                return stop_with(
                    run,
                    StepEnd::Stop(BatchStatus::Aborted { cause }),
                    tier,
                    reason,
                );
            }
            self.say(run, action, None);
            let t_dispatch = Instant::now();
            return match tools.run(tool, &facts, &run.cancel).await {
                Ok(out) => {
                    // A tool's call is its first input event: the pointer
                    // clock is not left for a later cursor to set after
                    // the action clock. (It does not touch the UI, so the
                    // settle after the last UI input still stands.)
                    if action.is_input() {
                        run.mark_at(Clock::Pointer, t_dispatch);
                        run.mark_at(Clock::Action, t_dispatch);
                    }
                    run.output = Some(out);
                    finish(run, tier, reason, StepOutcome::Done, None);
                    StepEnd::Continue
                }
                Err(crate::shadow::ToolError::Cancelled) => {
                    let cause = self.abort_cause(run);
                    stop_with(
                        run,
                        StepEnd::Stop(BatchStatus::Aborted { cause }),
                        tier,
                        reason,
                    )
                }
                Err(e) => {
                    if let crate::shadow::ToolError::Timeout(partial) = &e {
                        run.output = Some(partial.clone());
                    }
                    stop_with(run, err_end(StepError::Tool(e.to_string())), tier, reason)
                }
            };
        }

        // A folder that was pressed is open before a file is saved there.
        // Whoever plans several steps at once cannot know that it takes a
        // moment. (The other modes do as they are told, and have `wait_for`.)
        if std::mem::take(&mut run.opening) && run.auto {
            tokio::select! {
                biased;
                () = run.cancel.cancelled() => {}
                () = self.rest() => {}
            }
        }

        // What an arrow key chose in a menu or a list shows a moment later, and
        // this step is for that.
        let chooses = matches!(action, Action::Key { combo, .. } if moves_on(combo));
        let chosen = std::mem::take(&mut run.chose) && !chooses;
        if (std::mem::take(&mut run.overtaken) || chosen)
            && matches!(action, Action::Key { .. } | Action::Type { .. })
        {
            tokio::select! {
                biased;
                () = run.cancel.cancelled() => {}
                () = self.rest() => {}
            }
        }
        self.change_rests(run, action).await;

        // What is seen, and asked of an app, is without the last keys for a
        // moment. More text comes after them. A Return in a terminal is judged
        // by the line that it runs.
        let more = matches!(action, Action::Type { target: None, .. });
        if !more || self.unshown().as_ref().is_some_and(|k| k.terminal) {
            self.keys_show(run).await;
        }

        // Which app and page are in front, asked before any target is
        // resolved: a page source notices a tab switch when asked, and the
        // switch voids the old tab's tokens then. Asked after, a token of a
        // tab the user has left resolved and was acted on first.
        // Something can be opened with nothing in front.
        let opens = matches!(action, Action::OpenApp { .. } | Action::Navigate { .. });
        let (mut front, mut front_src) = match self.front_comes(run, opens).await {
            Ok(f) => f,
            Err(e) => return stop_with(run, err_end(e), None, String::new()),
        };
        if run.left.is_some() {
            self.focus_leaves(run, front_src, action).await;
            // It may have opened a window, or closed one.
            (front, front_src) = match self.front_comes(run, opens).await {
                Ok(now) => now,
                Err(e) => return stop_with(run, err_end(e), None, String::new()),
            };
        }

        // Resolve targets against live state. Resolving can wait on a
        // grounding model; a stop ends the wait.
        let beyond = match presses(action) {
            true => Beyond::MenusAndText,
            false => Beyond::Text,
        };
        let target = match action.target() {
            Some(t) => {
                let stop = run.cancel.clone();
                let found = match self.resolve_until_stopped(run, t, beyond).await {
                    Some(Err(e)) => tokio::select! {
                        biased;
                        () = stop.cancelled() => None,
                        there = self.still_there(run, action, t, &e) => Some(there.ok_or(e)),
                    },
                    found => found,
                };
                match found {
                    Some(Ok(r)) => Some(r),
                    Some(Err(e)) => return stop_with(run, err_end(e), None, String::new()),
                    None => {
                        let cause = self.abort_cause(run);
                        let end = StepEnd::Stop(BatchStatus::Aborted { cause });
                        return stop_with(run, end, None, String::new());
                    }
                }
            }
            None => None,
        };
        let number = target.as_ref().and_then(|t| controls::numbered(action, t));
        let action = number.as_ref().unwrap_or(action);
        let typed = match &target {
            Some(t) => self.typed_over(run, action, t).await,
            None => None,
        };
        run.keys |= typed.is_some();
        let target = match target {
            Some(t) => match self.told_if_on(run, action, t).await {
                None if may_restart => {
                    run.again = true;
                    return StepEnd::Continue;
                }
                None => {
                    let gone = err_end(PlatformError::ElementGone.into());
                    return stop_with(run, gone, None, String::new());
                }
                t => t,
            },
            None => None,
        };
        let ticks = target
            .as_ref()
            .and_then(|t| controls::ticks(run, action, t));
        let (pressed, on) = ticks.unzip();
        // The box, and how it is once it was pressed.
        let ticked = target.clone().zip(on);
        let action = typed.as_ref().or(pressed.as_ref()).unwrap_or(action);
        if let Some(t) = &target
            && t.in_closed_menu()
            && !presses(action)
        {
            let e = StepError::Unsupported("a command in a closed menu is only pressed".into());
            return stop_with(run, err_end(e), None, String::new());
        }
        if let Some(t) = &target
            && takes_the_pointer(action, run.mode, t)
            && t.lost()
        {
            return stop_with(run, err_end(t.nowhere()), None, String::new());
        }
        // Known before anyone is asked about the step: the pointer goes to
        // what is in the middle, which may be something else.
        if may_restart
            && let Some(t) = &target
            && (self.only_by_pointer(run, action, t).await
                || self.leaves_by_pointer(run, action, t).await)
        {
            run.by_pointer = true;
            run.again = true;
            return StepEnd::Continue;
        }
        let target = match target {
            Some(t)
                if run.mode != ExecMode::DryRun
                    && t.source == ElementSource::Cdp
                    && lands_in_the_middle(action, run.mode, t.source) =>
            {
                match self.in_view(run, index, t).await {
                    Ok(t) => Some(t),
                    Err(end) => return stop_with(run, end, None, String::new()),
                }
            }
            t => t,
        };
        let mut scrolled = false;
        let target = match target {
            Some(t) if t.source != ElementSource::Cdp && goes_to_it(action, run.mode, &t) => {
                let place = |t: &Resolved| t.live.as_ref().map(|l| l.frame);
                let was = place(&t);
                match self.in_sight(run, index, action, t).await {
                    Ok(t) => {
                        scrolled = place(&t) != was;
                        Some(t)
                    }
                    Err(end) => return stop_with(run, end, None, String::new()),
                }
            }
            t => t,
        };
        let planned = action.target().and_then(|t| self.was(t.element?));
        let mut used = Used::from_iter(planned.map(|(_, e, _)| (e.source, e.identity)));
        let its = |t: &Resolved| Some((t.source, t.live.as_ref()?.identity));
        used.extend(target.as_ref().and_then(its));
        // From here on, a click is what it lands on.
        let mut target = match target {
            Some(t)
                if (t.place().is_some() || t.source == ElementSource::Cdp)
                    && lands_in_the_middle(action, run.mode, t.source) =>
            {
                run.whole = false;
                let mut landed = self.landing(t.clone()).await;
                if run.mode == ExecMode::Drive && matches!(&landed, Ok(l) if l.blind) {
                    // A tooltip goes once the pointer is there.
                    if let Err(end) = self.uncover(run, index, &t).await {
                        return stop_with(run, end, None, String::new());
                    }
                    landed = self.landing(t.clone()).await;
                }
                match landed {
                    Ok(l) => Some(l),
                    // The page is not scrolled for a look.
                    Err(StepError::Covered(_))
                        if run.mode == ExecMode::DryRun && t.source == ElementSource::Cdp =>
                    {
                        Some(t)
                    }
                    Err(e) => return stop_with(run, err_end(e), None, String::new()),
                }
            }
            t => t,
        };
        if let Some(t) = &target
            && takes_the_pointer(action, run.mode, t)
            && t.lost()
        {
            return stop_with(run, err_end(t.nowhere()), None, String::new());
        }
        let drop_target = match action {
            Action::Drag { to, .. } => {
                let found = match self.resolve_until_stopped(run, to, Beyond::Text).await {
                    Some(Err(e)) if scrolled => Some(self.moved_along(to, &e).await.ok_or(e)),
                    found => found,
                };
                match found {
                    Some(Ok(r)) if r.place().is_none() => {
                        return stop_with(run, err_end(r.nowhere()), None, String::new());
                    }
                    Some(Ok(r)) => Some(r),
                    Some(Err(e)) => return stop_with(run, err_end(e), None, String::new()),
                    None => {
                        let cause = self.abort_cause(run);
                        let end = StepEnd::Stop(BatchStatus::Aborted { cause });
                        return stop_with(run, end, None, String::new());
                    }
                }
            }
            _ => None,
        };

        // Context for the firewall: the app the action lands in, the focused
        // field, and (for terminals) the line a Return would execute.
        let app = target
            .as_ref()
            .and_then(|t| t.live.as_ref())
            .map_or_else(|| front.clone(), |l| l.app.clone());
        // Drive-mode keys are posted to the system, which delivers them to
        // the frontmost app whatever the target: focusing an element does
        // not bring its app forward. Judged as the target's app, they must
        // land there. A click a step ago may still be bringing it forward,
        // so wait for that (on events) before giving up.
        if run.mode == ExecMode::Drive
            && matches!(action, Action::Type { .. } | Action::Key { .. })
            && target.is_some()
            && !same_app(&app, &front)
        {
            match self.wait_frontmost(run, &app).await {
                Ok(Ok(now)) => front = now,
                Ok(Err(other)) => {
                    let e = StepError::NotFrontmost {
                        app: app.name.clone(),
                        front: other.name,
                    };
                    return stop_with(run, err_end(e), None, String::new());
                }
                Err(end) => return stop_with(run, end, None, String::new()),
            }
        }
        let focus_source = target.as_ref().map_or(front_src, |t| t.source);
        let needs_focus = matches!(
            action,
            Action::Type { .. } | Action::Key { .. } | Action::SetValue { .. }
        );
        let focused = if needs_focus && target.is_none() {
            match self.focus_for(run, focus_source, &app, action).await {
                Ok(f) => f,
                Err(e) => return stop_with(run, err_end(e), None, String::new()),
            }
        } else {
            None
        };
        let app = on_its_page(app, focused.as_ref());
        let front = on_its_page(front, focused.as_ref());
        if let Some(planned) = run.planned.as_ref().filter(|_| index == 0)
            && target.is_none()
            && matches!(action, Action::Type { .. } | Action::Key { .. })
        {
            let now = KeysGoTo {
                front: front.clone(),
                source: focus_source,
                focus: focused.clone(),
            };
            if let Some(e) = planned.elsewhere(action, &now) {
                return stop_with(run, err_end(e), None, String::new());
            }
        }
        let line_field = target
            .as_ref()
            .and_then(|t| t.live.as_ref())
            .or(focused.as_ref());
        run.in_a_page = app.url.is_some();
        run.in_a_chat = breaks_with_shift(&app, line_field.map(|l| &l.role));
        let in_an_editor =
            line_field.is_some_and(|l| crate::firewall::is_terminal_field(&l.role, &l.label));
        let is_terminal = is_terminal(&app) || in_an_editor;
        let breaks = matches!(action, Action::Type { text, .. } if text.contains(['\n', '\r']));
        if let Some(l) = line_field.filter(|l| is_no_field_for(action, l)) {
            let e = StepError::NoTextField {
                role: l.role.as_str().replace('_', " "),
                label: l.label.clone(),
            };
            return stop_with(run, err_end(e), None, String::new());
        }
        let terminal_line = if is_terminal {
            self.terminal_line(line_field, breaks).await
        } else {
            TerminalLine::Unknown
        };
        let in_line = line_field.filter(|_| is_terminal).map(|l| Keyed {
            source: focus_source,
            field: l.clone(),
            terminal: true,
            was: l.value.clone().unwrap_or_default(),
            wrote: None,
            line: String::new(),
            shown: None,
            tab: false,
            moved: false,
            searches: false,
            at: Instant::now(),
        });
        let left = match (action, line_field) {
            (Action::Key { combo, .. }, Some(l)) if !is_terminal => Left::by(combo, l),
            (Action::Type { text, .. }, Some(l)) if !is_terminal => Left::by_text(text, l),
            _ => None,
        };
        let in_a_text = line_field.is_some_and(|l| l.role.is_text_input());
        let chose = chooses && !is_terminal && !in_a_text;
        let overtaken = matches!(action, Action::Key { combo, .. } if is_shortcut(combo))
            && line_field.is_some_and(|l| l.by_keys);
        // Wherever the focus is, but for text of several lines, Return
        // presses the default button.
        let returns = presses_return(action)
            && !is_terminal
            && line_field.is_none_or(|l| l.role != Role::TextArea);
        let near = line_field.map(|l| l.handle);
        let default_button = if returns {
            match self.default_button(focus_source, near, app.pid).await {
                Ok(b) => b,
                Err(e) => return stop_with(run, err_end(e), None, String::new()),
            }
        } else {
            None
        };
        run.acted_on = match (&target, &focused) {
            (Some(t), _) => Some(ActedOn::resolved(t, &app)),
            (None, Some(f)) => Some(ActedOn::new(focus_source, Some(f), &app, None, None)),
            (None, None) => None,
        }
        .map(Box::new);
        run.dropped_on = drop_target
            .as_ref()
            .map(|d| Box::new(ActedOn::resolved(d, &app)));
        // A target asserted to be in an app is acted on only there.
        let in_app = |t: Option<&Target>, r: Option<&Resolved>| {
            let want = t.and_then(|t| t.app.as_deref())?;
            let have = r.and_then(|r| r.live.as_ref()).map_or(&app, |l| &l.app);
            (!app_is(have, want)).then(|| StepError::LabelMismatch {
                expected: format!("in {want}"),
                actual: format!("in {}", have.name),
            })
        };
        let drop_spec = match action {
            Action::Drag { to, .. } => Some(to),
            _ => None,
        };
        if let Some(e) = in_app(action.target(), target.as_ref())
            .or_else(|| in_app(drop_spec, drop_target.as_ref()))
        {
            return stop_with(run, err_end(e), None, String::new());
        }
        // Before anyone is asked about the step: it is not done yet.
        let sends = forms::Sends {
            action,
            source: focus_source,
            on: line_field,
            returns: presses_return(action) && !is_terminal,
            default_button: default_button.as_ref(),
        };
        let ends_a_form = self.ends_a_form(run, &sends).await;
        let replaces_a_file = self.replaces_a_file(run, &sends).await;
        if let Some(e) = self.still_empty(run, sends).await {
            return stop_with(run, err_end(e), None, String::new());
        }
        let mut t_info: Option<ElementInfo> = target.as_ref().and_then(Resolved::firewall_info);
        // A page may have another word for an entry of its list. It is judged
        // by its name, as if the list was opened and the entry pressed.
        run.entry = match (action, &target) {
            (Action::SetValue { value, .. }, Some(t)) => {
                self.entry_unseen(t, value).await.unwrap_or_default()
            }
            _ => None,
        };
        let by_name = run.entry.clone().map(|value| Action::SetValue {
            target: action.target().cloned().unwrap_or_default(),
            value,
        });
        if let Some(t) = t_info.as_mut().filter(|_| by_name.is_some()) {
            t.role = Role::PopUpButton;
        }
        let as_judged = by_name.as_ref().unwrap_or(action);
        let d_info: Option<ElementInfo> = drop_target.as_ref().and_then(Resolved::firewall_info);
        let f_info: Option<ElementInfo> = focused.as_ref().map(LiveElement::firewall_info);
        let b_info: Option<ElementInfo> = default_button.as_ref().map(LiveElement::firewall_info);
        if let Some(asks) = answers_for_a_person(action, t_info.as_ref(), f_info.as_ref()) {
            let only_the_user = StepError::ForAPerson(asks);
            return stop_with(run, err_end(only_the_user), None, String::new());
        }
        let mut verdict = self.firewall.classify(&ActionContext {
            action: as_judged,
            mode: run.mode,
            app: &app,
            target: t_info.as_ref(),
            drop_target: d_info.as_ref(),
            focused: f_info.as_ref(),
            terminal_line: &terminal_line,
            default_button: b_info.as_ref(),
            access_keys: self.primary.has_access_keys(),
            loses: self.loses(action, line_field, &app),
            sending: self.sending(),
            ends_a_form,
        });
        if replaces_a_file {
            verdict.raise(RiskTier::Red, "replaces_a_file", String::new());
        }
        // A text that is dropped there is pasted, and a line break in it runs.
        let its_app = |r: &Option<Resolved>| Some(r.as_ref()?.live.as_ref()?.app.clone());
        if let (Action::Drag { .. }, Some(to)) = (action, its_app(&drop_target))
            && crate::firewall::is_terminal(&to)
            && its_app(&target).is_none_or(|from| from.pid != to.pid)
        {
            verdict.raise(RiskTier::Red, "terminal_paste", String::new());
        }
        if run.mode == ExecMode::DryRun {
            finish(
                run,
                Some(verdict.tier),
                verdict.summary(),
                StepOutcome::WouldRun,
                None,
            );
            return StepEnd::Continue;
        }

        // The decision gate double-checks a Yellow step, while the pointer
        // moves to the target. It can only make the step Red.
        if verdict.tier == RiskTier::Yellow
            && let Some(gate) = self.decisions.clone()
        {
            let at = target.as_ref().and_then(Resolved::place);
            if let Some(at) = at {
                self.overlay(run, OverlayCommand::Cursor { at, visible: true });
            }
            let live = target.as_ref().and_then(|t| t.live.as_ref());
            let q = risk_question(as_judged, live, &app, t_info.as_ref());
            match self.check_risk(run, &gate, &q, at).await {
                Ok(check) => {
                    if check.raised {
                        let detail = match check.p {
                            Some(p) => format!("{} says {:.0}%", check.model, p * 100.0),
                            None => format!(
                                "{} could not check it: {}",
                                check.model,
                                check.error.as_deref().unwrap_or_default()
                            ),
                        };
                        verdict.raise(RiskTier::Red, "semantic_risk", detail);
                    }
                    run.risk = Some(check);
                }
                Err(end) => return stop_with(run, end, Some(verdict.tier), verdict.summary()),
            }
        }
        let tier = Some(verdict.tier);
        let reason = verdict.summary();

        // A person is asked only about a step planned on this very screen.
        if verdict.requires_confirmation()
            && let Some(void) = run.amid.take()
        {
            return stop_with(run, err_end(void), tier, reason);
        }
        // The same button may be in another row by now.
        let which = target
            .as_ref()
            .and_then(|t| self.which(action, t, verdict.requires_confirmation()));
        let live = target.as_ref().and_then(|t| t.live.as_ref());
        let beside = match (&which, live) {
            (Some(which), Some(live)) => match self.beside(live, which).await {
                Ok(says) => says,
                Err(e) => return stop_with(run, err_end(e), tier, reason),
            },
            _ => Vec::new(),
        };
        // Where the step lands, as judged.
        let spec = SceneSpec {
            front: target.is_none() || run.mode == ExecMode::Drive,
            focus: (needs_focus && target.is_none()).then_some(focus_source),
            terminal: is_terminal,
            breaks,
            drop: drop_target.as_ref(),
            button: returns.then_some((focus_source, near, app.pid)),
            which: which.as_ref(),
        };
        let mut scene = Scene {
            front: spec.front.then(|| Scene::app(&front)),
            focused: spec
                .focus
                .and(focused.as_ref())
                .map(|l| live_identity(focus_source, l)),
            drop: drop_target.as_ref().and_then(Resolved::identity),
            terminal: is_terminal.then(|| terminal_line.clone()),
            button: default_button
                .as_ref()
                .map(|b| live_identity(focus_source, b)),
            beside,
        };
        if verdict.requires_confirmation() {
            // The approval binds that, too.
            match self
                .confirm(
                    run,
                    index,
                    as_judged,
                    &verdict,
                    target.as_ref(),
                    &app,
                    None,
                    spec,
                    scene.clone(),
                )
                .await
            {
                Ok(Answer::Yes) => run.approved = true,
                Ok(Answer::YesTo(now)) => {
                    run.approved = true;
                    target = Some(*now);
                }
                Ok(Answer::No) => {
                    return stop_with(
                        run,
                        StepEnd::Stop(BatchStatus::Denied { step: index }),
                        tier,
                        reason,
                    );
                }
                Err(end) => {
                    run.again = false;
                    return stop_with(run, end, tier, reason);
                }
            }
        }

        // Keys and text go to the field they were judged for. Where the
        // focus has moved meanwhile, the step is judged again.
        let focused = if needs_focus && target.is_none() {
            let now = match self.focused(focus_source).await {
                Ok(f) => or_clicked(run, f),
                Err(e) => return stop_with(run, err_end(e), tier, reason),
            };
            if now.as_ref().map(LiveElement::firewall_info) != f_info {
                if may_restart {
                    run.again = true;
                    return StepEnd::Continue;
                }
                let e = StepError::Shifted("the focus keeps moving".into());
                return stop_with(run, err_end(e), tier, reason);
            }
            scene.focused = now.as_ref().map(|l| live_identity(focus_source, l));
            now
        } else {
            None
        };
        let mut judged = Judged { spec, scene, uses };

        // Last gate before anything reaches the machine: a stop that landed
        // while resolving, classifying or confirming wins.
        if run.cancel.is_cancelled() {
            let cause = self.abort_cause(run);
            return stop_with(
                run,
                StepEnd::Stop(BatchStatus::Aborted { cause }),
                tier,
                reason,
            );
        }
        self.say(run, action, target.as_ref().and_then(|t| t.live.as_ref()));
        let mut moving = None;
        let into_text = |t: &&Resolved| t.live.as_ref().is_some_and(|l| l.role.is_text_input());
        let asked = matches!(action, Action::Focus { .. });
        if puts_the_focus(action)
            && let Some(t) = target.as_ref().filter(|t| asked || into_text(t))
        {
            let now = self.focused(t.source).await.ok().flatten();
            moving = Moving::to(t, run.mode, now, run.moving.take());
        }
        let hears = run.form.is_some() || self.sending() != Sending::Told;
        let on = match &target {
            _ if !hears => None,
            Some(t) => t.live.clone().map(|l| (t.source, l)),
            None => focused.clone().map(|l| (focus_source, l)),
        };
        let seq_before = self.router.bus().last_seq();
        let t_dispatch = Instant::now();
        let mut done = self
            .dispatch(
                run,
                index,
                action,
                target.as_ref(),
                drop_target.as_ref(),
                &app,
                focus_source,
                focused,
                &mut judged,
            )
            .await;
        if let (Ok(_), Some((its, on))) = (&done, &ticked)
            && let Err(e) = self.is_ticked(run, its, *on).await
        {
            done = Err(refused(index, e));
        }
        match done {
            Ok(detail) => {
                if action.is_input() {
                    run.since = seq_before;
                    self.last_input.store(seq_before, Ordering::SeqCst);
                    run.inputs += 1;
                    used.extend(target.as_ref().and_then(its));
                    self.used
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone_from(&used);
                    run.used = used;
                    let live = target.as_ref().and_then(|t| t.live.as_ref());
                    run.led_on |= !moves::only_fills_in(action, live);
                    run.wrote = all_it_wrote(action);
                    run.settled_since = None;
                    let before = run.moving.take();
                    run.moving = moving.or(before.filter(|_| leaves_the_focus(action)));
                    run.left = left;
                    run.chose = chose;
                    run.overtaken = overtaken;
                    run.opening = takes_a_moment(action, run.mode, target.as_ref());
                    run.stirred = true;
                    self.keep_opener(action, run.mode, target.as_ref(), &app);
                    self.keep_unread(action, run.mode, target.as_ref(), &app);
                    self.keep_chosen(action, target.as_ref());
                    if matches!(action, Action::SetValue { .. } | Action::Type { .. }) {
                        self.typed.store(true, Ordering::SeqCst);
                    }
                    if let Some((source, on)) = &on {
                        self.keep_filled(action, on);
                        if let Some(form) = &run.form {
                            form.done(action, *source, on);
                        }
                    }
                    if let (Action::Key { combo, .. }, Some(mut before)) = (action, in_line) {
                        before.at = Instant::now();
                        self.keep_key(before, combo);
                    }
                    // A settle seen before this input is not the one after
                    // the last action.
                    run.clear(Clock::UiSettled);
                    run.mark_at(Clock::Pointer, t_dispatch);
                    run.mark_at(Clock::Action, t_dispatch);
                }
                if run.cancel.is_cancelled() {
                    let cause = self.abort_cause(run);
                    return stop_with(
                        run,
                        StepEnd::Stop(BatchStatus::Aborted { cause }),
                        tier,
                        reason,
                    );
                }
                finish(run, tier, reason, StepOutcome::Done, detail);
                StepEnd::Continue
            }
            Err(StepEnd::Stop(BatchStatus::Failed {
                error: StepError::Input(InputError::Fused),
                ..
            })) => {
                let cause = self.abort_cause(run);
                stop_with(
                    run,
                    StepEnd::Stop(BatchStatus::Aborted { cause }),
                    tier,
                    reason,
                )
            }
            Err(_) if run.again && may_restart => StepEnd::Continue,
            // The element does not offer it after all.
            Err(StepEnd::Stop(BatchStatus::Failed {
                error: StepError::Platform(PlatformError::Unsupported(_)),
                ..
            })) if may_restart
                && target.as_ref().is_some_and(|t| {
                    may_point(run, t) && asks_for(action, run.mode, t).is_some()
                }) =>
            {
                run.by_pointer = true;
                run.again = true;
                StepEnd::Continue
            }
            Err(end) => {
                run.again = false;
                // Nor can it be clicked, where nobody knows where it is.
                let end = match (&end, &target) {
                    (
                        StepEnd::Stop(BatchStatus::Failed {
                            error: StepError::Platform(PlatformError::Unsupported(_)),
                            ..
                        }),
                        Some(t),
                    ) if would_point(run)
                        && t.lost()
                        && asks_for(action, run.mode, t).is_some() =>
                    {
                        err_end(t.nowhere())
                    }
                    _ => end,
                };
                stop_with(run, end, tier, reason)
            }
        }
    }

    /// Run a complete batch.
    pub async fn run_batch(
        &self,
        batch: Batch,
        clocks: Option<Arc<TurnClocks>>,
        events: Option<mpsc::UnboundedSender<BatchEvent>>,
    ) -> BatchResult {
        self.run_batch_with(batch, clocks, events, BatchCancel::new())
            .await
    }

    /// [`run_batch`](Self::run_batch) with an abort handle the caller made
    /// when it accepted the batch: cancelling it stops this batch only, and
    /// is honored even if it happens before the batch starts.
    pub async fn run_batch_with(
        &self,
        batch: Batch,
        clocks: Option<Arc<TurnClocks>>,
        events: Option<mpsc::UnboundedSender<BatchEvent>>,
        abort: BatchCancel,
    ) -> BatchResult {
        let id = batch
            .id
            .clone()
            .unwrap_or_else(|| format!("b{}", self.batch_seq.fetch_add(1, Ordering::SeqCst)));
        if let Err(e) = batch.validate() {
            return self.rejected(id, e.to_string());
        }
        let (tx, rx) = mpsc::channel(batch.actions.len().max(1));
        for a in batch.actions {
            let _ = tx.try_send(a);
        }
        drop(tx);
        self.run_stream_with(id, batch.mode, rx, clocks, events, abort)
            .await
    }

    fn rejected(&self, id: String, reason: String) -> BatchResult {
        BatchResult {
            id,
            status: BatchStatus::Rejected { reason },
            steps: Vec::new(),
            generation: self
                .registry
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .generation(),
            delta: None,
            observation: None,
        }
    }

    /// Run actions as they arrive (each executes as soon as its line has
    /// streamed in). The batch ends when the channel closes.
    pub async fn run_stream(
        &self,
        id: String,
        mode: ExecMode,
        actions: mpsc::Receiver<Action>,
        clocks: Option<Arc<TurnClocks>>,
        events: Option<mpsc::UnboundedSender<BatchEvent>>,
    ) -> BatchResult {
        self.run_stream_with(id, mode, actions, clocks, events, BatchCancel::new())
            .await
    }

    /// [`run_stream`](Self::run_stream) with a caller-made abort handle (see
    /// [`run_batch_with`](Self::run_batch_with)).
    pub async fn run_stream_with(
        &self,
        id: String,
        mode: ExecMode,
        actions: mpsc::Receiver<Action>,
        clocks: Option<Arc<TurnClocks>>,
        events: Option<mpsc::UnboundedSender<BatchEvent>>,
        abort: BatchCancel,
    ) -> BatchResult {
        self.run_on(id, mode, actions, clocks, events, abort, None, None)
            .await
    }

    /// Run a plan as it arrives, made on a screen where keys went to
    /// `planned` ([`keys_go_to`](Self::keys_go_to)). If it begins with keys
    /// or text and names no target, they are for that. A planner may think
    /// for a while, in which another window comes up or a field goes away,
    /// and then a Return would open or send what nobody meant. `form` has a
    /// say before a step sends something.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_planned(
        &self,
        id: String,
        mode: ExecMode,
        actions: mpsc::Receiver<Action>,
        planned: Option<KeysGoTo>,
        form: Option<Arc<dyn FormCheck>>,
        events: Option<mpsc::UnboundedSender<BatchEvent>>,
        abort: BatchCancel,
    ) -> BatchResult {
        self.run_on(id, mode, actions, None, events, abort, planned, form)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_on(
        &self,
        id: String,
        mode: ExecMode,
        mut actions: mpsc::Receiver<Action>,
        clocks: Option<Arc<TurnClocks>>,
        events: Option<mpsc::UnboundedSender<BatchEvent>>,
        abort: BatchCancel,
        planned: Option<KeysGoTo>,
        form: Option<Arc<dyn FormCheck>>,
    ) -> BatchResult {
        let Ok(_busy) = self.busy.try_lock() else {
            return self.rejected(id, "another batch is running".into());
        };
        // A child of the kill switch's token: Esc×2 still stops it, and an
        // abort that arrived before the start cancels it right away. Taken
        // before the latch is read: Esc×2 latches before it cancels, so one
        // that lands between the two cancels this token, and one before is
        // seen as the latch.
        let cancel = self.kill.token().child_token();
        if self.kill.is_latched() {
            return self.rejected(
                id,
                "stopped by the user (Esc×2); a human must re-arm before agents may act".into(),
            );
        }
        abort.bind(cancel.clone());
        // A batch that begins with a wait waits for a change of what its
        // planner was shown, or since the last input. It may have come
        // while the planner thought, with no other one to follow.
        let since = match self.current_snapshot() {
            Some(_) => self
                .last_look
                .load(Ordering::SeqCst)
                .max(self.last_input.load(Ordering::SeqCst)),
            None => self.router.bus().last_seq(),
        };
        let mut run = Run {
            id: id.clone(),
            mode: match mode {
                ExecMode::Auto => ExecMode::Background,
                m => m,
            },
            auto: mode == ExecMode::Auto,
            by_pointer: false,
            pointed: false,
            by_keys: false,
            approved: false,
            cancel,
            abort,
            rx: self.router.bus().subscribe(),
            since,
            inputs: 0,
            settled_since: None,
            clocks,
            events,
            steps: Vec::new(),
            start: self.current_snapshot(),
            observation: None,
            planned,
            form,
            highlight_id: 0,
            again: false,
            entry: None,
            in_a_page: false,
            in_a_chat: false,
            moving: None,
            left: None,
            chose: false,
            overtaken: false,
            opening: false,
            stirred: false,
            keys: false,
            fits: |_| Fit::Yes,
            used: Used::new(),
            led_on: false,
            wrote: None,
            amid: None,
            looked: None,
            aim: None,
            output: None,
            risk: None,
            acted_on: None,
            dropped_on: None,
            whole: false,
            doing: String::new(),
        };
        let _guard = ActiveGuard::new(self);
        self.router
            .set_agent_active(mode != ExecMode::Guide && mode != ExecMode::DryRun);
        self.pointer_active
            .store(mode == ExecMode::Drive, Ordering::SeqCst);
        let (pill, text) = match mode {
            ExecMode::Guide => (PillMode::Guide, ""),
            ExecMode::DryRun => (PillMode::Thinking, ""),
            _ => (PillMode::Act, WORKING),
        };
        self.overlay(
            &run,
            OverlayCommand::Pill {
                mode: pill,
                text: text.into(),
            },
        );

        let mut index = 0usize;
        let mut status = BatchStatus::Completed;
        loop {
            // Biased: once stopped, no further action is even dequeued.
            let next = tokio::select! {
                biased;
                _ = run.cancel.cancelled() => {
                    status = BatchStatus::Aborted { cause: self.abort_cause(&run) };
                    break;
                }
                a = actions.recv() => a,
            };
            let Some(action) = next else { break };
            if index >= MAX_BATCH_LEN {
                status = BatchStatus::Rejected {
                    reason: format!("more than {MAX_BATCH_LEN} actions"),
                };
                break;
            }
            match self.run_step(&mut run, index, action).await {
                StepEnd::Continue => index += 1,
                StepEnd::Stop(s) => {
                    status = s;
                    break;
                }
            }
        }
        if index == 0 && status == BatchStatus::Completed {
            status = BatchStatus::Rejected {
                reason: "batch is empty".into(),
            };
        }

        // Final settle for the ui_settled clock.
        if status == BatchStatus::Completed && run.inputs > 0 && mode != ExecMode::DryRun {
            if run.settled_since == Some(run.since) {
                // Already observed settling after the last input.
            } else if let Some(timeout) = self.cfg.final_settle_timeout
                && self.router.frames_seen() > 0
            {
                let _ = self
                    .wait_conditions(&mut run, &[], &[Condition::UiSettled(true)], timeout)
                    .await;
            }
        }

        let (delta, observation) = match &status {
            BatchStatus::Failed { .. } | BatchStatus::Diverged { .. } => {
                match self.observe_now(&run).await {
                    Ok(fresh) => (run.start.as_ref().map(|s| diff(s, &fresh)), Some(fresh)),
                    Err(_) => (None, run.observation.take()),
                }
            }
            _ => (None, run.observation.take()),
        };
        // Nothing this batch pressed stays held, even if a release failed.
        self.input.release_held();
        let _ = self.input.backend().put_back().await;
        let end_pill = match &status {
            BatchStatus::Aborted { .. } => PillMode::Stopped,
            _ => PillMode::Idle,
        };
        self.overlay(
            &run,
            OverlayCommand::Cursor {
                at: Point::default(),
                visible: false,
            },
        );
        self.overlay(
            &run,
            OverlayCommand::Pill {
                mode: end_pill,
                text: String::new(),
            },
        );
        run.mark(Clock::Done);
        BatchResult {
            id,
            status,
            steps: std::mem::take(&mut run.steps),
            generation: self
                .registry
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .generation(),
            delta,
            observation,
        }
    }

    /// Protocol-level abort of the running batch (non-latching).
    /// Cancel whichever batch is running, from any session. Prefer
    /// [`abort_batch`](Self::abort_batch), which is scoped to one batch.
    pub fn abort_current(&self) {
        self.kill.cancel_current(AbortCause::ClientRequest);
    }

    /// Cancel one batch — running or not yet started — and no other.
    pub fn abort_batch(&self, abort: &BatchCancel) {
        abort.cancel(AbortCause::ClientRequest);
    }
}

fn verify_proof(proof: &ApprovalProof, req: &ConfirmationRequest) -> bool {
    proof.matches(req)
}

/// Are the two one thing? A few custom controls on Windows have no identity:
/// such a one is, if it looks the same and is at the same place.
fn same_thing(a: &LiveElement, b: &LiveElement) -> bool {
    match a.identity != 0 && b.identity != 0 {
        true => a.identity == b.identity,
        false => a.role == b.role && a.label == b.label && a.frame.approx_eq(&b.frame, 1.0),
    }
}

/// Is the focus, which is on `l`, in `t`? Some apps put another field in its
/// place when it comes (Contacts does), and a combo box has one inside. The
/// box to search a text is not in the text's place, though it may be over it.
fn is_in(l: &LiveElement, t: &LiveElement) -> bool {
    let (a, b) = (&l.frame, &t.frame);
    let one_place = a.contains(b.center()) && b.contains(a.center());
    let field = l.role.is_text_input() && l.app.pid == t.app.pid;
    same_thing(l, t) || field && one_place
}

fn holder(l: &LiveElement) -> Holder {
    Holder {
        handle: l.handle,
        identity: l.identity,
        role: l.role.clone(),
    }
}

/// The focus was to go elsewhere, and is on `l`.
fn not_there(l: &LiveElement) -> StepError {
    StepError::Shifted(format!("the focus did not go there: {} has it", called(l)))
}

/// What to call `l` in an error.
fn called(l: &LiveElement) -> String {
    let role = l.role.as_str().replace('_', " ");
    match l.label.trim() {
        "" => format!("another {role}"),
        label => format!("the {role} {label:?}"),
    }
}

fn failed(step: usize, error: StepError) -> StepEnd {
    StepEnd::Stop(BatchStatus::Failed { step, error })
}

/// The end of a batch whose step could not be done.
fn refused(step: usize, error: StepError) -> StepEnd {
    StepEnd::Stop(match error.is_divergence() {
        true => BatchStatus::Diverged { step, error },
        false => BatchStatus::Failed { step, error },
    })
}

/// Does the step take the pointer to `t`? Something may be scrolled at a
/// place where nobody knows what it is.
fn takes_the_pointer(action: &Action, mode: ExecMode, t: &Resolved) -> bool {
    mode == ExecMode::Drive
        && !in_its_page(action, t)
        && match action {
            Action::Click { .. } => !t.in_closed_menu(),
            Action::FocusOrClick { .. } | Action::Scroll { .. } if t.live.is_none() => {
                presses(action)
            }
            Action::Scroll { .. } | Action::Drag { .. } => true,
            _ => false,
        }
}

/// May the step send the pointer to `t`, an element of an app? A scroll does
/// where the app does not scroll it itself.
fn goes_to_it(action: &Action, mode: ExecMode, t: &Resolved) -> bool {
    let scrolls = mode != ExecMode::DryRun && matches!(action, Action::Scroll { .. });
    t.live.is_some() && (scrolls || takes_the_pointer(action, mode, t))
}

/// Is this click done in the page that has `t`? A page that does not know
/// where on the screen it is (it is zoomed, or a side panel is open) does it
/// itself, and so it does a scroll.
fn in_its_page(action: &Action, t: &Resolved) -> bool {
    t.source == ElementSource::Cdp
        && t.live.is_some()
        && t.lost()
        && match action {
            Action::Click { .. } => !action.needs_pointer(),
            Action::Scroll { .. } => true,
            _ => false,
        }
}

/// May the current step be done with the pointer, although it would first
/// ask the element? A press in Drive mode is, too, where nothing else is
/// left.
fn may_point(run: &Run, t: &Resolved) -> bool {
    would_point(run) && t.place().is_some()
}

/// The same, if the place is known.
fn would_point(run: &Run) -> bool {
    run.auto || run.mode == ExecMode::Drive
}

/// The field that `action` filled in, and all that is in it then. It may have
/// been typed over what was there.
fn all_it_wrote(action: &Action) -> Option<(ElementToken, String)> {
    let (target, text) = match action {
        Action::SetValue { target, value } => (target, value),
        Action::Type {
            text,
            clear_first: true,
            target: Some(target),
        } if !text.ends_with(['\n', '\r']) => (target, text),
        _ => return None,
    };
    Some((target.element?, text.clone()))
}

/// Is the action a right-click?
fn right_clicks(action: &Action) -> bool {
    matches!(action, Action::Click { button, .. } if *button == crate::action::MouseButton::Right)
}

/// May this step open something in the app's own time: a folder, a page, a
/// menu? What a button does is done when its press returns, but the app
/// hears of a click with the pointer later. A click on a text field only
/// moves the focus ([`Run::clicked`]).
fn takes_a_moment(action: &Action, mode: ExecMode, t: Option<&Resolved>) -> bool {
    let role = t.and_then(|t| t.live.as_ref()).map(|l| &l.role);
    let at_once = matches!(
        role,
        Some(Role::Button | Role::CheckBox | Role::RadioButton)
    );
    let field = role.is_some_and(Role::is_text_input);
    presses(action) && !field && (mode == ExecMode::Drive || !at_once)
}

/// What `action` can do with an element of a role. A text is for a field: the
/// button with the magnifier in one has the same name.
fn fits(action: &Action) -> fn(&Role) -> Fit {
    match action {
        Action::Type { .. } => |r| match r {
            r if r.is_text_input() => Fit::Yes,
            r if r.takes_no_text() => Fit::No,
            _ => Fit::Maybe,
        },
        Action::SetValue { .. } => |r| match r {
            Role::Button | Role::MenuButton | Role::Link | Role::Tab => Fit::No,
            // The caption of a date has its name.
            Role::StaticText | Role::Heading | Role::Image | Role::Group => Fit::No,
            _ => Fit::Yes,
        },
        _ => |_| Fit::Yes,
    }
}

/// Where else than among the elements on the screen a name is looked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Beyond {
    /// Nowhere else: what has it may be about to open.
    Nowhere,
    /// In the text on the screen, which no element carries.
    Text,
    /// The same, after the commands in the closed menus.
    MenusAndText,
}

/// What gets the focus from a person's click, which does no more to it than
/// a press does.
fn takes_the_focus(role: &Role) -> bool {
    matches!(
        role,
        Role::Button | Role::CheckBox | Role::RadioButton | Role::Link
    )
}

/// Is this what a terminal shows? It takes what is typed, and nothing else.
fn is_a_terminals(t: &Resolved) -> bool {
    let shows = |l: &LiveElement| l.role == Role::TextArea || !l.role.is_text_input();
    t.live
        .as_ref()
        .is_some_and(|l| is_terminal(&l.app) && shows(l))
}

/// Does the key choose the next thing in a menu or a list?
fn moves_on(combo: &KeyCombo) -> bool {
    use NamedKey::{Down, End, Home, Left, PageDown, PageUp, Right, Up};
    let key = matches!(
        combo.key,
        Key::Named(Down | End | Home | Left | PageDown | PageUp | Right | Up)
    );
    key && !combo.mods.contains(Modifier::Command)
}

/// Is it a letter with Command or Control?
fn is_shortcut(combo: &KeyCombo) -> bool {
    let held = [Modifier::Command, Modifier::Control];
    matches!(combo.key, Key::Char(_)) && held.into_iter().any(|m| combo.mods.contains(m))
}

/// Is the action a press, or a click?
fn presses(action: &Action) -> bool {
    matches!(
        action,
        Action::Press { .. } | Action::Click { .. } | Action::FocusOrClick { .. }
    )
}

/// What a press, or a click, asks the element to do. `None` for a click
/// with the pointer, and for all other actions.
fn asks_for(action: &Action, mode: ExecMode, t: &Resolved) -> Option<ElementOp> {
    let text = || t.live.as_ref().is_some_and(|l| l.role.is_text_input());
    if t.in_closed_menu() {
        return presses(action).then_some(ElementOp::Press);
    }
    Some(match action {
        Action::Press { .. } => ElementOp::Press,
        Action::FocusOrClick { .. } if text() => ElementOp::Focus,
        Action::FocusOrClick { .. } => ElementOp::Press,
        // In the background, what the click means to the element
        // (`needs_pointer` let no other click through).
        Action::Click { button, count, .. }
            if mode != ExecMode::Drive || in_its_page(action, t) =>
        {
            match (button, count) {
                (crate::action::MouseButton::Right, _) => ElementOp::ShowMenu,
                (_, 2..) => ElementOp::Open,
                _ => ElementOp::Press,
            }
        }
        _ => return None,
    })
}

/// Is the action a click with a pointer, in the middle of its target? A
/// page's elements are always clicked so; an app's are asked to act, except
/// in Drive mode.
fn lands_in_the_middle(action: &Action, mode: ExecMode, source: ElementSource) -> bool {
    match action {
        Action::Press { .. } => source == ElementSource::Cdp,
        Action::Click { .. } | Action::FocusOrClick { .. } => {
            source == ElementSource::Cdp || mode == ExecMode::Drive
        }
        _ => false,
    }
}

/// How often a window or a field that is not there yet is looked for, if
/// nothing tells that it has come.
const LOOK_AGAIN: Duration = Duration::from_millis(100);

/// How long a tooltip may stay once the pointer has left its place (Qt's
/// stay 300 ms), and how long a pop-up that may be one (GTK 4's go as soon
/// as the app sees the pointer elsewhere). How often to look.
const TOOLTIP_GOES_WITHIN: Duration = Duration::from_millis(600);
const POPUP_GOES_WITHIN: Duration = Duration::from_millis(150);
const TOOLTIP_LOOK: Duration = Duration::from_millis(10);

/// Some editors in web pages draw a new line only with the next frame, and
/// put what is typed before that in front of all that is there. The page tells
/// of it, and of the letters before it.
const NEW_LINE_DRAWN: Rest = Rest {
    first: Duration::from_millis(300),
    quiet: Duration::from_millis(50),
    fade: Duration::ZERO,
    most: Duration::from_millis(500),
};

/// The same for the script of a page, which hears of what is selected.
const PAGE_LEARNS: Rest = NEW_LINE_DRAWN;

/// The same after a key, where a page was not ready the first time.
const SLOW_PAGE: Rest = Rest {
    first: Duration::from_millis(800),
    quiet: Duration::from_millis(500),
    fade: Duration::from_millis(500),
    most: Duration::from_millis(2_000),
};

/// How long an app may take to empty a field after the keys for it.
const CLEARED_WITHIN: Duration = Duration::from_millis(300);

/// How long an app may take to show anything of what keys did, from the last
/// one on; how long that rests when it is something else than they wrote; and
/// how long in all if it does not rest. How often to look, if nothing tells.
const KEYS_SHOW_WITHIN: Duration = Duration::from_secs(1);
const KEYS_REST: Duration = Duration::from_millis(300);
const KEYS_MOST: Duration = Duration::from_secs(3);
const KEYS_LOOK: Duration = Duration::from_millis(25);

/// How long what was typed in a terminal counts as part of its line, whatever
/// that shows.
const LINE_LASTS: Duration = Duration::from_secs(120);

/// How long a drag rests on its target before it lets go. An app says only
/// once the pointer is there whether it takes what is dropped (and may look
/// again only when it moves there). If the button goes up before that,
/// nothing is dropped.
const DROP_RESTS: Duration = Duration::from_millis(300);

/// How long the focus may take to move after a click.
const FOCUS_MOVES_WITHIN: Duration = Duration::from_millis(400);

/// How long a browser may take to focus a field in its page.
const PAGE_FOCUSES_WITHIN: Duration = Duration::from_secs(1);
/// Nothing comes after a look at a page for so long, or for so long after the
/// last thing that came: the page is all there.
const PAGE_RESTS: Rest = Rest {
    first: Duration::from_millis(150),
    quiet: Duration::from_millis(150),
    fade: Duration::ZERO,
    most: Duration::from_millis(400),
};
/// Once it has begun to come. Some pages never rest.
const PAGE_FILLS_WITHIN: Duration = Duration::from_millis(1_200);

/// How long a window that opens may take to put the focus in the field that
/// text is for. After that, a person is asked, or the text is not typed.
const FIELD_COMES_WITHIN: Duration = Duration::from_secs(2);

/// Why a field took no value.
const ONLY_TYPED: &str = "its page hears only of what is typed: type it instead";

/// Is `action` text for a field, and `control`, which has the focus, none?
/// Words typed into what is only pressed are lost, and may press it. (Digits
/// and signs may be for its window: a calculator.) To clear a list first is
/// to delete all that is in it. If the desktop has the focus, no window has:
/// letters pick from the menus of the one in front then.
fn is_no_field_for(action: &Action, control: &LiveElement) -> bool {
    let Action::Type {
        text, clear_first, ..
    } = action
    else {
        return false;
    };
    let words = text.chars().any(|c| c.is_alphabetic() || c.is_whitespace());
    control.role.is_desktop()
        || words && control.role.takes_no_text()
        || *clear_first && control.role.is_of_a_list()
}

/// Does `action` put the focus in the text field that it is for?
fn puts_the_focus(action: &Action) -> bool {
    match action {
        Action::Click { button, .. } => *button == crate::action::MouseButton::Left,
        Action::Press { .. } | Action::Focus { .. } | Action::FocusOrClick { .. } => true,
        _ => false,
    }
}

/// Does the focus stay, or go on to where it is going, whatever `action` did?
/// ([`Engine::focus_in`] knows it of text that is for a field.)
fn leaves_the_focus(action: &Action) -> bool {
    matches!(
        action,
        Action::Type {
            target: Some(_),
            ..
        } | Action::SetValue { .. }
            | Action::Scroll { .. }
    )
}

/// What a step is for went away since the look that the step was planned on.
fn no_longer_there() -> StepError {
    StepError::Shifted("element no longer exists".into())
}

/// Wait until an app tells of a change, and no longer than `until`.
async fn heard(run: &Run, news: &mut broadcast::Receiver<UiEvent>, until: Instant) {
    heard_or(&run.cancel, news, until).await;
}

/// The same where there may be no batch to stop.
async fn heard_or(
    cancel: &CancellationToken,
    news: &mut broadcast::Receiver<UiEvent>,
    until: Instant,
) {
    use tokio::sync::broadcast::error::RecvError;
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            ev = news.recv() => match ev {
                Ok(UiEvent { kind: UiEventKind::Ax { .. }, .. }) | Err(RecvError::Lagged(_)) => return,
                Ok(_) => {}
                Err(RecvError::Closed) => return tokio::time::sleep_until(until).await,
            },
            () = tokio::time::sleep_until(until) => return,
        }
    }
}

/// `front`, on the page that has the keyboard there. Only macOS tells of that
/// with the app in front: elsewhere, what has the focus says where it is.
fn on_its_page(mut front: AppContext, focused: Option<&LiveElement>) -> AppContext {
    if let Some(f) = focused.filter(|f| front.url.is_none() && same_app(&f.app, &front)) {
        front.url.clone_from(&f.app.url);
    }
    front
}

/// What has the focus, or else the text field that was just clicked.
fn or_clicked(run: &Run, focused: Option<LiveElement>) -> Option<LiveElement> {
    focused.or_else(|| run.moving.as_ref().map(|m| m.to.clone()))
}

/// One-line human description of an action for the review card.
pub fn describe(action: &Action, target: Option<&LiveElement>, app: &AppContext) -> String {
    describe_about(action, target, None, app)
}

/// What is selected in `all` besides `thing`, in the same list. Nothing, if
/// `thing` is not selected itself: a menu is for it alone then. The row that
/// it is a part of may be what is selected.
fn selected_along(all: &[RawElement], thing: u64) -> Vec<u64> {
    /// A name, in a cell, in a row.
    const DEEP: usize = 4;
    let itself = all.iter().find(|e| e.identity == thing && thing != 0);
    let within = |e: &&RawElement| e.parent.and_then(|p| all.get(p as usize));
    let mut up = std::iter::successors(itself, within).take(DEEP);
    let Some(row) = up.find(|e| e.selected) else {
        return Vec::new();
    };
    all.iter()
        .filter(|e| e.selected && e.parent == row.parent && e.role == row.role)
        .filter(|e| e.identity != row.identity)
        .map(|e| e.identity)
        .collect()
}

/// The same, of an item in the menu of `about`.
fn describe_about(
    action: &Action,
    target: Option<&LiveElement>,
    about: Option<&str>,
    app: &AppContext,
) -> String {
    let about = about.map(|a| format!(" for {a}"));
    let what = target
        .map(|t| {
            let role = t.role.as_str().replace('_', " ");
            let about = about.as_deref().unwrap_or_default();
            format!("{role} “{}”{about}", truncate(&t.label, 60))
        })
        .unwrap_or_default();
    let app_name = if app.name.is_empty() {
        app.bundle_id.clone().unwrap_or_default()
    } else {
        app.name.clone()
    };
    let s = match action {
        Action::Click { .. } | Action::Press { .. } | Action::FocusOrClick { .. } => {
            format!("Click {what}")
        }
        Action::Type {
            text, clear_first, ..
        } => {
            // Short enough for the card to show the rest of it too.
            let (types, less) = match clear_first {
                true => ("Delete what is there and type", 24),
                false => ("Type", 0),
            };
            match text.trim_end_matches(['\n', '\r']) {
                "" if !text.is_empty() && !clear_first => "Press Return".into(),
                line if line.len() < text.len() => {
                    format!("{types} {:?} and press Return", truncate(line, 44 - less))
                }
                line => format!("{types} {:?}", truncate(line, 60 - less)),
            }
        }
        Action::SetValue { value, .. } => format!("Set {what} to {:?}", truncate(value, 60)),
        Action::Key { combo, .. } => format!("Press {combo}"),
        Action::Drag { .. } => format!("Drag {what}"),
        Action::Navigate { url } => format!("Open {}", truncate(url, 80)),
        Action::OpenApp { name } => format!("Open {name}"),
        Action::Mute { muted: true } => "Mute the sound".into(),
        Action::Mute { muted: false } => "Unmute the sound".into(),
        Action::Tool { tool } => format!("Use the {} tool", tool.name()),
        a => a.op_name().to_string(),
    };
    if app_name.is_empty() {
        s
    } else {
        format!("{s} in {app_name}")
    }
}

/// What the pill says until the first step (or the next) is known.
const WORKING: &str = "Working…";

/// What the pill says while a step runs: what is done, and to what. Never
/// the text typed or set, which can be a secret, nor more of a URL than
/// its host.
fn doing(action: &Action, target: Option<&LiveElement>) -> String {
    doing_to(action, target.map(|t| t.label.as_str()))
}

/// The same, to what is called `name`.
fn doing_to(action: &Action, name: Option<&str>) -> String {
    let name = name
        .map(|n| n.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .map(|l| format!(" “{}”", truncate(&l, 40)))
        .unwrap_or_default();
    match action {
        Action::Click { .. } | Action::Press { .. } => format!("Pressing{name}"),
        Action::FocusOrClick { .. } | Action::Focus { .. } => format!("Going to{name}"),
        Action::SetValue { .. } => format!("Filling in{name}"),
        Action::Type { .. } => "Typing".into(),
        Action::Key { combo, .. } => format!("Pressing {combo}"),
        Action::Scroll { .. } => "Scrolling".into(),
        Action::Drag { .. } => format!("Dragging{name}"),
        Action::WaitFor { .. } | Action::Expect { .. } => "Waiting".into(),
        Action::Navigate { url } => match crate::firewall::url_host(url) {
            Some(host) => format!("Opening {}", truncate(&host, 60)),
            None => "Opening a page".into(),
        },
        Action::OpenApp { name } => format!("Opening {}", truncate(name, 60)),
        Action::Mute { muted: true } => "Muting the sound".into(),
        Action::Mute { muted: false } => "Unmuting the sound".into(),
        Action::Observe {} | Action::Highlight { .. } => "Looking".into(),
        Action::Tool { tool } => format!("Using the {} tool", tool.name()),
    }
}

/// The answer a risk question is asked about.
const RISKY: &str = "risky";

/// The decision gate's question about a step: does it send, delete, buy,
/// publish or share something?
fn risk_question(
    action: &Action,
    target: Option<&LiveElement>,
    app: &AppContext,
    info: Option<&ElementInfo>,
) -> Question {
    let mut context = String::new();
    let name = if app.name.is_empty() {
        app.bundle_id.as_deref().unwrap_or("unknown")
    } else {
        app.name.as_str()
    };
    context.push_str(&format!("App: {name}\n"));
    if let Some(w) = app.window_title.as_deref().filter(|w| !w.is_empty()) {
        context.push_str(&format!("Window: {}\n", truncate(w, 80)));
    }
    context.push_str(&format!("Action: {}\n", describe(action, target, app)));
    if let Some(i) = info {
        if let Some(p) = i.parent_label.as_deref().filter(|p| !p.is_empty()) {
            context.push_str(&format!("Inside: {}\n", truncate(p, 80)));
        }
        if let Some(r) = &i.recognized {
            context.push_str(&format!("Text at the target: {}\n", truncate(r, 80)));
        }
        if let Some(d) = &i.described {
            context.push_str(&format!("The target, as described: {}\n", truncate(d, 120)));
        }
    }
    Question {
        kind: QuestionKind::Risk,
        context: context.trim_end().to_string(),
        instructions: "Will this action send, submit, delete, buy, pay for, publish or share \
                       something, or do something else that cannot be undone?"
            .into(),
        choices: vec![
            Choice::new(
                RISKY,
                "Yes: it sends, submits, deletes, buys, pays, publishes or shares something, \
                 or cannot be undone",
            ),
            Choice::new(
                "safe",
                "No: it only moves, opens, selects, types or changes something that can be undone",
            ),
        ],
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

/// Pick the element a label refers to in a fresh (uninstalled) observation,
/// with the same rules as the installed snapshot ([`pick_label_match`]).
/// `p`, moved inside `r` if it is outside.
fn clamp_point(r: &Rect, p: Point) -> Point {
    Point::new(
        p.x.clamp(r.x, (r.max_x() - 1.0).max(r.x)),
        p.y.clamp(r.y, (r.max_y() - 1.0).max(r.y)),
    )
}

/// The element of a fresh look (one without the commands of closed menus)
/// with this label, and whether the model's aim had to pick it from several.
fn pick_raw<'a>(
    parts: &'a [RawSnapshot],
    label: &str,
    role: Option<&Role>,
    aim: Option<(Point, f64)>,
    fits: fn(&Role) -> Fit,
) -> Result<Option<(ElementSource, &'a RawElement, bool)>, StepError> {
    let want = label_key(label);
    if want.is_empty() {
        return Ok(None);
    }
    let mut loose: Vec<(ElementSource, &RawElement, bool)> = Vec::new();
    for p in parts {
        for e in &p.elements {
            if role.is_some_and(|r| *r != e.role) {
                continue;
            }
            let have = label_key(&e.label);
            if label_matches(&have, &want, false) {
                loose.push((p.source, e, have == want));
            }
        }
    }
    if loose.len() <= 1 {
        return Ok(loose.first().map(|x| (x.0, x.1, false)));
    }
    let candidates: Vec<LabelCandidate> = loose
        .iter()
        .map(|(_, e, exact)| LabelCandidate {
            exact: *exact,
            fit: fits(&e.role),
            interactive: e.role.is_interactive(),
            shown: true,
            enabled: e.enabled,
        })
        .collect();
    if let Some(i) = pick_label_match(&candidates) {
        return Ok(Some((loose[i].0, loose[i].1, false)));
    }
    let frames: Vec<Rect> = loose.iter().map(|(_, e, _)| e.frame).collect();
    match aim.and_then(|(p, reach)| pick_by_aim(&frames, p, reach)) {
        Some(i) => Ok(Some((loose[i].0, loose[i].1, true))),
        None => Err(StepError::Ambiguous {
            label: label.to_string(),
            count: loose.len(),
        }),
    }
}

#[cfg(test)]
mod doing_tests {
    use super::*;

    #[test]
    fn a_page_is_named_by_its_host_alone() {
        let go = |url: &str| doing(&Action::Navigate { url: url.into() }, None);
        assert_eq!(
            go("https://user:pw@mail.example.com/reset?token=abc#x"),
            "Opening mail.example.com"
        );
        assert_eq!(go("data:text/html,secret"), "Opening a page");
        assert_eq!(go("not a url"), "Opening a page");
    }

    #[test]
    fn a_long_or_broken_name_stays_one_short_line() {
        let mut t = LiveElement {
            role: Role::Button,
            label: format!("Send\n  to {}", "everyone ".repeat(20)),
            value: Some("a value".into()),
            frame: Rect::new(0.0, 0.0, 10.0, 10.0),
            placed: true,
            enabled: true,
            focused: false,
            secure: false,
            parent_label: None,
            autocomplete: None,
            input_type: None,
            by_keys: false,
            identity: 1,
            handle: crate::snapshot::NativeHandle(1),
            app: AppContext::default(),
        };
        let press = Action::Press {
            target: Target::label("Send"),
        };
        let said = doing(&press, Some(&t));
        assert!(said.starts_with("Pressing “Send to everyone"), "{said}");
        assert!(said.ends_with("…”") && !said.contains('\n'), "{said}");
        assert!(said.chars().count() < 60, "{said}");
        // Without a name there is nothing to quote.
        t.label = "  ".into();
        assert_eq!(doing(&press, Some(&t)), "Pressing");
        // What was not found goes by the name it was asked for by.
        assert_eq!(doing_to(&press, Some("Send")), "Pressing “Send”");
    }
}

#[cfg(test)]
mod typed_over_tests {
    use super::{MIXED_UP, OLD_VALUE, STILL_THERE, amiss, shows_as};

    #[test]
    fn a_page_shows_a_value_in_its_own_way() {
        for (value, shown) in [
            ("5", "$5.00"),
            ("5", "5,00 €"),
            ("5.5", "USD 5.50"),
            ("1234.5", "1,234.50"),
            ("1234,50", "1.234,50 €"),
            ("1234567", "1 234 567"),
            ("1234567", "1’234’567.00"),
            ("0", "$0.00"),
            ("-5", "-$5.00"),
            ("dana smith", "Dana Smith"),
            ("Dana Smith", "Smith, Dana"),
            ("2027-01-31", "31.1.2027"),
            ("9:00", "09:00 AM"),
            ("555 123 4567", "(555) 123-4567"),
            ("555 123 4567", "+1 555-123-4567"),
            ("+1 555 123 4567", "(555) 123-4567"),
            ("0170 555 0123", "+49 170 5550123"),
        ] {
            assert!(shows_as(value, shown), "{value:?} as {shown:?}");
        }
        for (value, shown) in [
            ("5", "$50.00"),
            ("5", "$5.05"),
            ("5", "-$5.00"),
            ("5", "Room 5"),
            ("9:00", "9:00 PM"),
            ("1", "1-2"),
            ("12", "1.2"),
            ("Dana", "Dana Smith"),
            ("Dana Smith", "Dana"),
            ("2027-01-31", "31.1.2026"),
            ("4567", "555 123 4567"),
            ("555 123 4567", "555 123 4568"),
            ("New York", ""),
        ] {
            assert!(!shows_as(value, shown), "{value:?} as {shown:?}");
        }
    }

    #[test]
    fn a_field_that_shows_its_old_text_is_amiss() {
        for (text, was) in [
            ("New words.", "Old words."),
            ("Dana", "Dana Smith"),
            ("5", "12"),
        ] {
            assert_eq!(amiss(text, was, was), Some(OLD_VALUE), "{was:?}");
        }
    }

    #[test]
    fn a_text_that_lost_its_first_letters_is_amiss() {
        for (text, now) in [
            ("One.\nTwo.", "ne.\nTwo."),
            ("Hello there", "llo there\n"),
            ("Привет всем", "ривет всем"),
        ] {
            let what = amiss(text, "Old words.", now).unwrap_or_default();
            assert!(what.contains("the first letters"), "{now:?}: {what}");
        }
    }

    #[test]
    fn a_text_that_is_there_next_to_another_is_amiss() {
        for (was, now) in [
            ("", "New words.New words."),
            ("Old words.", "New words.\nOld words."),
            ("Old words.", "Old words. New words."),
        ] {
            assert_eq!(amiss("New words.", was, now), Some(STILL_THERE), "{now:?}");
        }
    }

    /// As Trix had them, where it drew a new line late.
    #[test]
    fn a_text_with_its_lines_mixed_up_is_amiss() {
        for (text, now) in [
            ("One.\nTwo.", "Two.One."),
            ("One.\nTwo.\nThree.", "Three.\nOne.\nTwo."),
            ("One.\nTwo.", "One.\n\nT\nw\no\n."),
            ("One.\nTwo.", "One.\n\nT\nwo."),
        ] {
            assert_eq!(amiss(text, "Old words.", now), Some(MIXED_UP), "{now:?}");
        }
    }

    /// Pages make something else of a text, and editors show only a part.
    #[test]
    fn a_page_may_make_something_else_of_a_text() {
        for (text, was, now) in [
            ("New words.", "Old words.", "New words.\n"),
            ("New words.", "Old words.", "NEW\u{a0}WORDS."),
            ("New words.", "Old words.", ""),
            ("New words.", "Old words.", "words."),
            ("One.\nTwo.", "", "Two."),
            ("One.\nwo.", "", "wo."),
            ("- Milk", "", "Milk"),
            ("1. Milk", "", "Milk"),
            ("# Plans", "", "Plans"),
            ("[x] Milk", "", "Milk"),
            ("@dana hello", "", "hello"),
            ("https://example.com hello", "", "hello"),
            ("https://example.com", "https://", "example.com"),
            ("example.com", "https://", "https://example.com"),
            ("5551234567", "+1", "+15551234567"),
            ("0170 555 01", "", "170 555 01"),
            ("Oslo", "Bergen", "Oslo, Norway"),
            ("teh", "", "the"),
            ("One.\nTwo.", "", "One.\n\nTwo.\n"),
            ("One. Two. A b", "", "One.\nTwo.\nA\nb"),
            ("Donaudampfschiff", "", "Donaudam\npfschiff"),
            ("", "Old words.", "Old words."),
            // The line of the cursor, which is as it was.
            ("One.\nTwo.", "Two.", "Two."),
            ("One.\nTwo.\nThree.", "Two.", "Two."),
            ("5", "$5.00", "$5.00"),
        ] {
            assert_eq!(amiss(text, was, now), None, "{text:?} as {now:?}");
        }
    }
}

#[cfg(test)]
mod page_backend_tests {
    use super::*;
    use crate::gate::DenyAllGate;
    use crate::input::recording::{Posted, RecordingInput};
    use crate::menus::{Command, Menu, MenuBar, add_commands};
    use crate::platform::{LiveElement, PlatformFuture};
    use crate::snapshot::NativeHandle;

    /// A backend that serves fixed parts, answering `NotFound` for apps it
    /// does not have (as a page backend does). With `keys`, it takes key
    /// presses itself and records them.
    struct Fixed {
        parts: Vec<RawSnapshot>,
        asked: Mutex<Vec<Option<i32>>>,
        fail: bool,
        keys: Option<Mutex<Vec<String>>>,
    }

    impl Fixed {
        fn new(parts: Vec<RawSnapshot>) -> Arc<Self> {
            Arc::new(Self {
                parts,
                asked: Mutex::default(),
                fail: false,
                keys: None,
            })
        }
    }

    impl PlatformAccessibility for Fixed {
        fn name(&self) -> &'static str {
            "fixed"
        }
        fn snapshot<'a>(&'a self, scope: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
            self.asked.lock().unwrap().push(scope.pid);
            let mine: Vec<RawSnapshot> = self
                .parts
                .iter()
                .filter(|p| scope.pid.is_none() || p.app.pid == scope.pid)
                .cloned()
                .collect();
            let r = if self.fail {
                Err(PlatformError::Backend("the browser went away".into()))
            } else if mine.is_empty() {
                Err(PlatformError::NotFound("not this app".into()))
            } else {
                Ok(mine)
            };
            Box::pin(async move { r })
        }
        fn read_live(&self, _: NativeHandle) -> PlatformFuture<'_, LiveElement> {
            Box::pin(async { Err(PlatformError::ElementGone) })
        }
        fn perform(&self, _: NativeHandle, _: ElementOp) -> PlatformFuture<'_, ()> {
            Box::pin(async { Err(PlatformError::ElementGone) })
        }
        fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
            Box::pin(async { Ok(None) })
        }
        fn hit_test(&self, _: Point) -> PlatformFuture<'_, Option<LiveElement>> {
            Box::pin(async { Ok(None) })
        }
        fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
            let app = self.parts[0].app.clone();
            Box::pin(async move { Ok(app) })
        }
        fn press_key(&self, _: Option<NativeHandle>, combo: KeyCombo) -> PlatformFuture<'_, ()> {
            let r = match &self.keys {
                Some(k) => {
                    k.lock().unwrap().push(combo.to_string());
                    Ok(())
                }
                None => Err(PlatformError::unsupported("no keys here")),
            };
            Box::pin(async move { r })
        }
    }

    fn el(id: u64, role: Role, label: &str, parent: Option<u32>) -> RawElement {
        RawElement {
            handle: NativeHandle(id),
            identity: id,
            role,
            label: label.into(),
            value: None,
            frame: Rect::new(0.0, 0.0, 10.0, 10.0),
            enabled: true,
            focused: false,
            selected: false,
            secure: false,
            parent,
        }
    }

    fn app(name: &str, pid: i32) -> AppContext {
        AppContext {
            bundle_id: None,
            name: name.into(),
            pid: Some(pid),
            window_title: None,
            url: None,
        }
    }

    /// The OS tree of a browser: its own UI, then a web area with the page.
    fn browser_ax(pid: i32) -> RawSnapshot {
        RawSnapshot {
            source: ElementSource::Ax,
            app: app("Browser", pid),
            elements: vec![
                el(1, Role::Window, "Inbox", None),
                el(2, Role::Button, "Back", Some(0)),
                el(3, Role::WebArea, "Inbox", Some(0)),
                el(4, Role::Group, "", Some(2)),
                el(5, Role::Button, "Compose", Some(3)),
                el(6, Role::TextField, "Address", Some(0)),
            ],
        }
    }

    fn page(pid: i32) -> RawSnapshot {
        RawSnapshot {
            source: ElementSource::Cdp,
            app: app("Browser", pid),
            elements: vec![el(50, Role::Button, "Compose", None)],
        }
    }

    fn engine(primary: Arc<Fixed>, extra: Arc<Fixed>) -> Arc<Engine> {
        Engine::new(EngineParts {
            primary,
            primary_source: ElementSource::Ax,
            extra: vec![(ElementSource::Cdp, extra)],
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
        })
    }

    fn labels(s: &Snapshot) -> Vec<(ElementSource, &str)> {
        s.elements
            .iter()
            .map(|e| (e.source, e.label.as_str()))
            .collect()
    }

    /// A page source that notices a tab switch the next time it is asked
    /// which page is in front, and voids every CDP token then (as the
    /// browser's tab source does). Its elements read and press fine.
    struct SwitchingTabs {
        parts: Vec<RawSnapshot>,
        router: std::sync::OnceLock<Arc<crate::events::EventRouter>>,
        switched: AtomicBool,
        pressed: Mutex<Vec<u64>>,
    }

    impl PlatformAccessibility for SwitchingTabs {
        fn name(&self) -> &'static str {
            "tabs"
        }
        fn snapshot<'a>(&'a self, scope: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
            let mine: Vec<RawSnapshot> = self
                .parts
                .iter()
                .filter(|p| scope.pid.is_none() || p.app.pid == scope.pid)
                .cloned()
                .collect();
            Box::pin(async move { Ok(mine) })
        }
        fn read_live(&self, h: NativeHandle) -> PlatformFuture<'_, LiveElement> {
            let e = &self.parts[0].elements[0];
            let live = LiveElement {
                role: e.role.clone(),
                label: e.label.clone(),
                value: None,
                frame: e.frame,
                placed: true,
                enabled: true,
                focused: false,
                secure: false,
                parent_label: None,
                autocomplete: None,
                input_type: None,
                by_keys: false,
                identity: h.0,
                handle: h,
                app: self.parts[0].app.clone(),
            };
            Box::pin(async move { Ok(live) })
        }
        fn perform(&self, h: NativeHandle, _: ElementOp) -> PlatformFuture<'_, ()> {
            self.pressed.lock().unwrap().push(h.0);
            Box::pin(async { Ok(()) })
        }
        fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
            Box::pin(async { Ok(None) })
        }
        fn hit_test(&self, _: Point) -> PlatformFuture<'_, Option<LiveElement>> {
            Box::pin(async { Ok(None) })
        }
        fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
            if self.switched.swap(false, Ordering::SeqCst)
                && let Some(router) = self.router.get()
            {
                router.cdp_event(crate::events::ACTIVE_PAGE_CHANGED);
            }
            let app = self.parts[0].app.clone();
            Box::pin(async move { Ok(app) })
        }
    }

    #[tokio::test]
    async fn a_tab_switch_voids_its_tokens_before_one_is_acted_on() {
        let tabs = Arc::new(SwitchingTabs {
            parts: vec![page(7)],
            router: std::sync::OnceLock::new(),
            switched: AtomicBool::new(false),
            pressed: Mutex::default(),
        });
        let e = Engine::new(EngineParts {
            primary: Fixed::new(vec![browser_ax(7)]),
            primary_source: ElementSource::Ax,
            extra: vec![(ElementSource::Cdp, tabs.clone())],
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
        let _ = tabs.router.set(e.router().clone());
        let s = e.observe().await.unwrap();
        let compose = s
            .elements
            .iter()
            .find(|el| el.source == ElementSource::Cdp)
            .unwrap()
            .token;
        // The user switches tabs; the page source learns of it only when
        // next asked which page is in front.
        tabs.switched.store(true, Ordering::SeqCst);
        let press = Action::Press {
            target: Target::token(compose),
        };
        let res = e
            .run_batch(
                Batch {
                    id: None,
                    mode: ExecMode::Background,
                    actions: vec![press],
                },
                None,
                None,
            )
            .await;
        assert!(
            matches!(
                &res.status,
                BatchStatus::Diverged {
                    error: StepError::Token(TokenError::Invalidated { .. }),
                    ..
                }
            ),
            "{:?}",
            res.status
        );
        assert!(
            tabs.pressed.lock().unwrap().is_empty(),
            "acted on the tab the user left"
        );
    }

    /// A window where pressing the first button makes something new appear
    /// (`adds`), gives the second one another name (`renames`), or pushes it
    /// down (`pushes`), after which it goes on moving for as many looks as
    /// `slides` says. Its app announces the change, or not (`quiet`). The
    /// first one may open something a moment later (`opens`): whatever is
    /// pressed before that is `early`. Or it is a box to type a file's new
    /// name in (`by_text`), which goes by its text and is as wide as that. Or
    /// it is a search, and something else has its place and the focus once a
    /// text is in it (`suggests`): what that is, is called and shows, and when
    /// it `comes`.
    struct Lively {
        now: Mutex<RawSnapshot>,
        router: std::sync::OnceLock<Arc<crate::events::EventRouter>>,
        adds: Option<RawElement>,
        renames: Option<&'static str>,
        pushes: f64,
        slides: AtomicUsize,
        quiet: bool,
        opens: Option<Arc<AtomicBool>>,
        by_text: bool,
        suggests: Option<(Role, &'static str, &'static str)>,
        comes: Comes,
        due: Mutex<Option<Instant>>,
        /// Its fields take a text only from the keyboard.
        by_keys: bool,
        /// The element that has the focus.
        focus: Mutex<Option<u64>>,
        pressed: Mutex<Vec<u64>>,
        early: Mutex<Vec<u64>>,
    }

    /// When a page puts another field in place of its search.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Comes {
        AtOnce,
        /// The old one is gone so long before the new one is there.
        After(u64),
        /// As soon as somebody puts the focus in the old one.
        WhenFocused,
    }

    impl Lively {
        /// A field has another text now, which a search makes suggestions for.
        fn has(&self, h: u64, text: &str) {
            let mut now = self.now.lock().unwrap();
            let field = now.elements.iter_mut().find(|e| e.handle.0 == h).unwrap();
            field.value = Some(text.into());
            match self.comes {
                _ if self.suggests.is_none() => {}
                Comes::AtOnce => {
                    drop(now);
                    self.suggest();
                }
                Comes::After(ms) => {
                    now.elements[1] = el(13, Role::Group, "", Some(0));
                    *self.focus.lock().unwrap() = None;
                    let then = Instant::now() + Duration::from_millis(ms);
                    *self.due.lock().unwrap() = Some(then);
                }
                Comes::WhenFocused => {}
            }
        }

        /// Another field takes the place of the search, and the focus.
        fn suggest(&self) {
            let (role, label, shows) = self.suggests.clone().unwrap();
            self.now.lock().unwrap().elements[1] = RawElement {
                value: Some(shows.into()),
                ..el(12, role, label, Some(0))
            };
            *self.focus.lock().unwrap() = Some(12);
            self.tell(crate::events::AxNotification::Created);
        }

        fn tell(&self, n: crate::events::AxNotification) {
            let router = self.router.get().unwrap();
            router.ax_notification(ElementSource::Ax, n, None, Some(7));
        }

        fn of(role: Role) -> Self {
            Self {
                now: Mutex::new(RawSnapshot {
                    source: ElementSource::Ax,
                    app: app("Notes", 7),
                    elements: vec![
                        el(1, Role::Window, "Notes", None),
                        el(2, role, "One", Some(0)),
                        el(3, Role::Button, "Two", Some(0)),
                    ],
                }),
                router: std::sync::OnceLock::new(),
                adds: None,
                renames: None,
                pushes: 0.0,
                slides: AtomicUsize::new(0),
                quiet: false,
                opens: None,
                by_text: false,
                suggests: None,
                comes: Comes::AtOnce,
                due: Mutex::default(),
                by_keys: false,
                focus: Mutex::default(),
                pressed: Mutex::default(),
                early: Mutex::default(),
            }
        }

        fn engine(self: &Arc<Self>) -> Arc<Engine> {
            self.engine_with(Arc::<RecordingInput>::default())
        }

        fn engine_with(self: &Arc<Self>, input: Arc<dyn PlatformInput>) -> Arc<Engine> {
            let e = Engine::new(EngineParts {
                primary: self.clone(),
                primary_source: ElementSource::Ax,
                extra: vec![],
                input,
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
            let _ = self.router.set(e.router().clone());
            e
        }
    }

    impl PlatformAccessibility for Lively {
        fn name(&self) -> &'static str {
            "lively"
        }
        fn snapshot<'a>(&'a self, _: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
            let now = self.now.lock().unwrap().clone();
            Box::pin(async move { Ok(vec![now]) })
        }
        fn read_live(&self, h: NativeHandle) -> PlatformFuture<'_, LiveElement> {
            let mut now = self.now.lock().unwrap();
            let slides = self.slides.load(Ordering::SeqCst);
            if h.0 == 3 && slides > 0 {
                self.slides.store(slides - 1, Ordering::SeqCst);
                now.elements[2].frame.y += 9.0;
            }
            let Some(e) = now.elements.iter().find(|e| e.handle == h) else {
                return Box::pin(async { Err(PlatformError::ElementGone) });
            };
            let live = LiveElement {
                role: e.role.clone(),
                label: e.label.clone(),
                value: e.value.clone(),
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
                handle: h,
                app: now.app.clone(),
            };
            Box::pin(async move { Ok(live) })
        }
        fn perform(&self, h: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()> {
            self.pressed.lock().unwrap().push(h.0);
            if let ElementOp::SetValue(text) = &op {
                self.has(h.0, text);
            }
            if self.suggests.is_some() {
                let goes = op == ElementOp::Focus && self.comes == Comes::WhenFocused;
                if goes {
                    self.suggest();
                } else if op == ElementOp::Focus {
                    *self.focus.lock().unwrap() = Some(h.0);
                }
                return Box::pin(async move {
                    match goes {
                        true => Err(PlatformError::ElementGone),
                        false => Ok(()),
                    }
                });
            }
            if let (true, ElementOp::SetValue(text)) = (self.by_text, op) {
                let mut now = self.now.lock().unwrap();
                let field = now.elements.iter_mut().find(|e| e.handle == h).unwrap();
                field.label = text.clone();
                field.frame.w = text.len() as f64 * 8.0;
                self.router.get().unwrap().ax_notification(
                    ElementSource::Ax,
                    crate::events::AxNotification::Moved,
                    Some(field.identity),
                    Some(7),
                );
                return Box::pin(async { Ok(()) });
            }
            if let Some(open) = &self.opens {
                if h.0 == 2 {
                    let (open, router) = (open.clone(), self.router.get().unwrap().clone());
                    let then = Instant::now() + Duration::from_millis(80);
                    tokio::spawn(async move {
                        tokio::time::sleep_until(then).await;
                        open.store(true, Ordering::SeqCst);
                        let n = crate::events::AxNotification::LayoutChanged;
                        router.ax_notification(ElementSource::Ax, n, None, Some(7));
                    });
                } else if !open.load(Ordering::SeqCst) {
                    self.early.lock().unwrap().push(h.0);
                }
                return Box::pin(async { Ok(()) });
            }
            let mut now = self.now.lock().unwrap();
            if let Some(name) = self.renames {
                now.elements[2].label = name.into();
            }
            now.elements.extend(self.adds.clone());
            if h.0 == 2 {
                now.elements[1].frame.h += self.pushes;
                now.elements[2].frame.y += self.pushes;
            }
            if self.quiet {
                return Box::pin(async { Ok(()) });
            }
            let router = self.router.get().unwrap();
            router.ax_notification(
                ElementSource::Ax,
                crate::events::AxNotification::Created,
                None,
                now.app.pid,
            );
            Box::pin(async { Ok(()) })
        }
        fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
            // It says nothing of that.
            let is_due = |then: &mut Instant| *then <= Instant::now();
            if self.due.lock().unwrap().take_if(is_due).is_some() {
                self.suggest();
            }
            let on = *self.focus.lock().unwrap();
            Box::pin(async move {
                match on {
                    Some(h) => self.read_live(NativeHandle(h)).await.map(Some),
                    None => Ok(None),
                }
            })
        }
        fn hit_test(&self, _: Point) -> PlatformFuture<'_, Option<LiveElement>> {
            Box::pin(async { Ok(None) })
        }
        fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
            let app = self.now.lock().unwrap().app.clone();
            Box::pin(async move { Ok(app) })
        }
        fn offers<'a>(&'a self, _: NativeHandle, op: &'a ElementOp) -> PlatformFuture<'a, bool> {
            let text = matches!(op, ElementOp::SetValue(_) | ElementOp::InsertText(_));
            let takes = !(text && self.by_keys);
            Box::pin(async move { Ok(takes) })
        }
    }

    /// The keyboard at that desk. Which fields got a Return, and what they had.
    struct Typed(Arc<Lively>, Mutex<Vec<(u64, String)>>);

    impl PlatformInput for Typed {
        fn post_key(&self, key: Key, down: bool, _: KeyDest) -> PlatformResult<()> {
            if let (true, Key::Named(NamedKey::Return)) = (down, key) {
                let on = self.0.focus.lock().unwrap().unwrap();
                let now = self.0.now.lock().unwrap();
                let field = now.elements.iter().find(|e| e.handle.0 == on).unwrap();
                let has = field.value.clone().unwrap_or_default();
                self.1.lock().unwrap().push((on, has));
            }
            Ok(())
        }
        fn post_text(&self, text: &str, _: KeyDest) -> PlatformResult<()> {
            let on = self.0.focus.lock().unwrap().unwrap();
            self.0.has(on, text);
            Ok(())
        }
        fn post_mouse(&self, _: crate::platform::MouseEvent) -> PlatformResult<()> {
            Ok(())
        }
        fn post_scroll(&self, _: Point, _: i32, _: i32) -> PlatformResult<()> {
            Ok(())
        }
        fn cursor_position(&self) -> PlatformResult<Point> {
            Ok(Point::new(0.0, 0.0))
        }
    }

    /// A plan of several steps goes on when a step makes something harmless
    /// appear, and stops when what it named is not what it was.
    #[tokio::test]
    async fn a_tooltip_does_not_stop_a_plan_and_another_name_does() {
        let tip = el(9, Role::StaticText, "Adds one", Some(0));
        let menu = el(9, Role::MenuItem, "Two", Some(0));
        for (adds, renames, pressed) in [
            (Some(tip), None, vec![2, 3]),
            (Some(menu), None, vec![2]),
            (None, Some("Three"), vec![2]),
        ] {
            let desk = Arc::new(Lively {
                adds,
                renames,
                ..Lively::of(Role::Button)
            });
            let e = desk.engine();
            let s = e.observe().await.unwrap();
            let actions = [1, 2]
                .map(|i| Action::Press {
                    target: Target::token(s.elements[i].token),
                })
                .to_vec();
            let batch = Batch {
                id: None,
                mode: ExecMode::Background,
                actions,
            };
            let res = e.run_batch(batch, None, None).await;
            assert_eq!(*desk.pressed.lock().unwrap(), pressed, "{:?}", res.status);
            assert_eq!(
                matches!(res.status, BatchStatus::Completed),
                pressed.len() == 2
            );
        }
    }

    /// A field that grows with its text pushes aside what is next to it. That
    /// is no reason to stop, where it is all that changed. Only typing does
    /// that: what a press moves is looked at first.
    #[tokio::test]
    async fn a_plan_goes_on_after_text_that_only_pushed_things_aside() {
        for (types, renames, quiet, done) in [
            (true, None, true, vec![2, 3]),
            (true, None, false, vec![2, 3]),
            (true, Some("Delete"), true, vec![2]),
            (true, Some("Delete"), false, vec![2]),
            (false, None, true, vec![2]),
            (false, None, false, vec![2]),
        ] {
            let desk = Arc::new(Lively {
                renames,
                pushes: 18.0,
                quiet,
                ..Lively::of(Role::TextField)
            });
            let e = desk.engine();
            let s = e.observe().await.unwrap();
            let [field, add] = [1, 2].map(|i| Target::token(s.elements[i].token));
            let first = if types {
                Action::SetValue {
                    target: field,
                    value: "milk\neggs".into(),
                }
            } else {
                Action::Press { target: field }
            };
            let batch = Batch {
                id: None,
                mode: ExecMode::Background,
                actions: vec![first, Action::Press { target: add }],
            };
            let res = e.run_batch(batch, None, None).await;
            let case = format!("typed: {types}, renamed: {renames:?}, quiet: {quiet}");
            assert_eq!(*desk.pressed.lock().unwrap(), done, "{case}: {res:?}");
            let all = done.len() == 2;
            assert_eq!(
                matches!(res.status, BatchStatus::Completed),
                all,
                "{case}: {res:?}"
            );
            // A new look starts afresh: nothing was typed since.
            e.observe().await.unwrap();
            assert!(!e.typed.load(Ordering::SeqCst));
        }
    }

    /// A plan may press a day and then "Add Event", all at once. The list of
    /// the day's events changes in between, which the plan's author knew. It
    /// goes on if the button and all beside it are what they were. But no
    /// person is asked to approve what was planned on another screen.
    #[tokio::test]
    async fn a_plan_goes_on_beside_what_it_changed_itself() {
        let group = || Role::Other("group".into());
        let day = |name: &str| {
            vec![
                el(1, Role::Window, "Calendar", None),
                el(2, Role::Button, "25", Some(0)),
                el(3, Role::Button, "Today", Some(0)),
                el(4, group(), "", Some(0)),
                el(5, Role::Button, name, Some(3)),
                el(6, Role::Button, "Search", Some(3)),
            ]
        };
        // Which one is pressed first, what the other is called, whether the
        // first changes "Today", and what is pressed in the end.
        for (first, name, renames, done) in [
            (1, "Add Event", Some("Tomorrow"), vec![2, 5]),
            (1, "Add Event", None, vec![2, 5]),
            (1, "Delete Event", Some("Tomorrow"), vec![2]),
            // Pressed again, it may do something else on what came up.
            (4, "Next", Some("Tomorrow"), vec![5]),
        ] {
            let desk = Arc::new(Lively {
                renames,
                ..Lively::of(Role::Button)
            });
            desk.now.lock().unwrap().elements = day(name);
            let e = desk.engine();
            let s = e.observe().await.unwrap();
            let press = |i: usize| Action::Press {
                target: Target::token(s.elements[i].token),
            };
            let batch = |actions| Batch {
                id: None,
                mode: ExecMode::Background,
                actions,
            };
            let res = e
                .run_batch(batch(vec![press(first), press(4)]), None, None)
                .await;
            let case = format!("{first}, {name}, {renames:?}: {res:?}");
            assert_eq!(*desk.pressed.lock().unwrap(), done, "{case}");
            let void = matches!(
                res.status,
                BatchStatus::Diverged {
                    error: StepError::Token(TokenError::Invalidated { .. }),
                    ..
                }
            );
            assert_eq!(res.is_completed(), done.len() == 2, "{case}");
            assert_eq!(void, done.len() == 1, "nobody is asked: {case}");
            // The next plan was made on the old screen altogether.
            if done.len() == 2 && renames.is_some() {
                let res = e.run_batch(batch(vec![press(4)]), None, None).await;
                assert!(!res.is_completed(), "{res:?}");
            }
        }
    }

    /// The box for a file's new name in Windows' Explorer goes by its text,
    /// and is as wide as that. The Return after it is for it all the same, if
    /// the keys go there.
    #[tokio::test]
    async fn keys_are_for_a_field_that_has_them_whatever_it_looks_like_now() {
        // What the box is called, whether it goes by its text, what has the
        // focus once it is filled in, and whether Return is pressed.
        for (name, by_text, focus, sent) in [
            ("New folder", true, Some(2), true),
            ("New folder", true, Some(3), false),
            ("New folder", true, None, false),
            // The box has a name, and is another one now.
            ("Name", true, Some(2), false),
            // It is what it was.
            ("New folder", false, Some(2), true),
        ] {
            let desk = Arc::new(Lively {
                by_text,
                ..Lively::of(Role::TextField)
            });
            {
                let mut now = desk.now.lock().unwrap();
                now.elements[1].label = name.into();
                now.elements[1].value = Some("New folder".into());
            }
            *desk.focus.lock().unwrap() = Some(2);
            let input = Arc::new(RecordingInput::default());
            let e = desk.engine_with(input.clone());
            let s = e.observe().await.unwrap();
            let name_box = Target::token(s.elements[1].token);
            let fill = Action::SetValue {
                target: name_box.clone(),
                value: "Trip".into(),
            };
            let enter = Action::Key {
                combo: KeyCombo::named(NamedKey::Return),
                target: Some(name_box),
            };
            let res = e.run_batch(one(ExecMode::Background, fill), None, None);
            assert!(res.await.is_completed());
            *desk.focus.lock().unwrap() = focus;
            let res = e.run_batch(one(ExecMode::Background, enter), None, None);
            let res = res.await;
            let case = format!("{name}, {by_text}, {focus:?}: {:?}", res.status);
            assert_eq!(res.is_completed(), sent, "{case}");
            assert_eq!(!input.posted().is_empty(), sent, "{case}");
            assert_eq!(*desk.pressed.lock().unwrap(), [2], "{case}");
        }
    }

    /// "Verify you are human" is for the user. No step gets there, whoever
    /// plans it and whatever it is called in the plan, and nobody is asked to
    /// approve it.
    #[tokio::test]
    async fn a_check_for_humans_is_left_to_the_user() {
        for (role, label, left) in [
            (Role::CheckBox, "Verify you are human", true),
            (Role::CheckBox, "I'm not a robot", true),
            (Role::CheckBox, "I want news", false),
        ] {
            let desk = Arc::new(Lively::of(role));
            desk.now.lock().unwrap().elements[1].label = label.into();
            *desk.focus.lock().unwrap() = Some(2);
            let input = Arc::new(RecordingInput::default());
            let e = desk.engine_with(input.clone());
            for n in 0..3 {
                let s = e.observe().await.unwrap();
                let target = Target::token(s.elements[1].token);
                let action = match n {
                    0 => Action::Press { target },
                    1 => Action::SetValue {
                        target,
                        value: "on".into(),
                    },
                    _ => Action::Key {
                        combo: KeyCombo::named(NamedKey::Space),
                        target: None,
                    },
                };
                let case = format!("{label}: {action:?}");
                let res = e.run_batch(one(ExecMode::Auto, action), None, None).await;
                let error = match &res.status {
                    BatchStatus::Failed { error, .. } => Some(error.kind()),
                    _ => None,
                };
                let case = format!("{case}: {:?}", res.status);
                assert_eq!(error == Some("for_a_person"), left, "{case}");
            }
            let done = desk.pressed.lock().unwrap().len() + input.posted().len();
            assert_eq!(done == 0, left, "{label}");
        }
    }

    /// A page that makes suggestions puts another field where its search was, as
    /// soon as there is something in it. The Return after that is for the new
    /// one, if it is called the same and has what was written.
    #[tokio::test(start_paused = true)]
    async fn return_goes_to_the_field_that_took_the_place_of_a_search() {
        let search = "Search Wikipedia";
        let it = (Role::ComboBox, search, "alan turing");
        for (comes, takes, sent) in [
            (Comes::AtOnce, it.clone(), true),
            (
                Comes::AtOnce,
                (Role::TextField, search, "alan turing"),
                true,
            ),
            // Neither is there for a moment, or the old one goes when it is its
            // turn.
            (Comes::After(300), it.clone(), true),
            (Comes::WhenFocused, it.clone(), true),
            (Comes::After(5_000), it, false),
            // Something else is there now, or something else is in it.
            (
                Comes::AtOnce,
                (Role::ComboBox, "Filter", "alan turing"),
                false,
            ),
            (Comes::AtOnce, (Role::ComboBox, "", "alan turing"), false),
            (Comes::AtOnce, (Role::ComboBox, search, "alan"), false),
            (Comes::AtOnce, (Role::Button, search, "alan turing"), false),
            (
                Comes::After(300),
                (Role::ComboBox, "Filter", "alan turing"),
                false,
            ),
            (Comes::WhenFocused, (Role::ComboBox, search, "alan"), false),
        ] {
            let case = format!("{comes:?} {takes:?}");
            let like_it = takes.0 == Role::TextField;
            let desk = Arc::new(Lively {
                suggests: Some(takes),
                comes,
                ..Lively::of(Role::TextField)
            });
            desk.now.lock().unwrap().elements[1].label = search.into();
            *desk.focus.lock().unwrap() = (comes != Comes::WhenFocused).then_some(2);
            let input = Arc::new(RecordingInput::default());
            let e = desk.engine_with(input.clone());
            let s = e.observe().await.unwrap();
            let field = Target::token(s.elements[1].token);
            let enter = |target| Action::Key {
                combo: KeyCombo::named(NamedKey::Return),
                target: Some(target),
            };
            let batch = Batch {
                id: None,
                mode: ExecMode::Background,
                actions: vec![
                    Action::SetValue {
                        target: field.clone(),
                        value: "alan turing".into(),
                    },
                    enter(field.clone()),
                ],
            };
            let began = Instant::now();
            let res = e.run_batch(batch, None, None).await;
            let case = format!("{case}: {:?}", res.status);
            assert_eq!(res.is_completed(), sent, "{case}");
            assert_eq!(!input.posted().is_empty(), sent, "{case}");
            assert!(began.elapsed() < Duration::from_secs(3), "{case}");
            // Nothing was written in the next plan. That only goes on if the
            // field is what it was.
            let posted = input.posted().len();
            let res = e.run_batch(one(ExecMode::Background, enter(field)), None, None);
            assert_eq!(res.await.is_completed(), like_it, "{case}");
            assert_eq!(input.posted().len() > posted, like_it, "{case}");
        }
    }

    /// The same in Chromium's pages on Linux, where a field is filled in with the
    /// keyboard.
    #[tokio::test(start_paused = true)]
    async fn return_goes_to_the_new_field_also_after_the_text_was_typed() {
        let search = "Search Wikipedia";
        for (comes, role, shows, sent) in [
            (Comes::AtOnce, Role::ComboBox, "alan turing", true),
            (Comes::After(300), Role::ComboBox, "alan turing", true),
            (Comes::After(5_000), Role::ComboBox, "alan turing", false),
            (Comes::AtOnce, Role::ComboBox, "alan", false),
            (Comes::AtOnce, Role::Button, "alan turing", false),
        ] {
            let desk = Arc::new(Lively {
                suggests: Some((role.clone(), search, shows)),
                comes,
                by_keys: true,
                ..Lively::of(Role::TextField)
            });
            desk.now.lock().unwrap().elements[1].label = search.into();
            let keys = Arc::new(Typed(desk.clone(), Mutex::default()));
            let e = desk.engine_with(keys.clone());
            let s = e.observe().await.unwrap();
            let field = Target::token(s.elements[1].token);
            let batch = Batch {
                id: None,
                mode: ExecMode::Auto,
                actions: vec![
                    Action::SetValue {
                        target: field.clone(),
                        value: "alan turing".into(),
                    },
                    Action::Key {
                        combo: KeyCombo::named(NamedKey::Return),
                        target: Some(field),
                    },
                ],
            };
            let res = e.run_batch(batch, None, None).await;
            let case = format!("{comes:?} {role:?} {shows}: {:?}", res.status);
            assert_eq!(res.is_completed(), sent, "{case}");
            let want = match sent {
                true => vec![(12, shows.to_string())],
                false => Vec::new(),
            };
            assert_eq!(*keys.1.lock().unwrap(), want, "{case}");
        }
    }

    /// A browser shows the old page until the new one begins, has none for a
    /// moment, and fills the new one bit by bit. Whoever waits for it gets all
    /// of it, and not much later than it is there. If nothing comes, the old
    /// one is what there is.
    #[tokio::test(start_paused = true)]
    async fn a_look_at_a_page_waits_until_it_is_there() {
        let ms = Duration::from_millis;
        let page = |names: &[&str]| {
            let mut all = vec![el(1, Role::Window, "Browser", None)];
            all.extend(
                names
                    .iter()
                    .take(1)
                    .map(|n| el(2, Role::WebArea, n, Some(0))),
            );
            let texts = names.iter().enumerate().skip(1);
            all.extend(texts.map(|(i, n)| el(2 + i as u64, Role::StaticText, n, Some(1))));
            all
        };
        let old = page(&["Books", "1,000 results"]);
        let new = page(&["Travel", "Travel", "11 results"]);
        let none = page(&[]);
        let comes = [
            (900, none.clone()),
            (1_100, page(&["Travel", "Travel"])),
            (1_200, new.clone()),
        ];
        let never_rests = (1..40).map(|i| (1_200 + 100 * i, new.clone()));
        let never_rests: Vec<_> = comes.iter().cloned().chain(never_rests).collect();
        // Where the old page is still there, less time is given to the new one
        // than where there is none.
        for (case, comes, last, took) in [
            ("it comes", comes.to_vec(), &new, ms(1_200)..=ms(1_500)),
            ("nothing comes", vec![], &old, ms(2_000)..=ms(2_000)),
            (
                "no page comes",
                comes[..1].to_vec(),
                &none,
                ms(4_000)..=ms(4_000),
            ),
            (
                "it is never still",
                never_rests,
                &new,
                ms(2_300)..=ms(2_750),
            ),
        ] {
            let desk = Arc::new(Lively::of(Role::Button));
            desk.now.lock().unwrap().elements = old.clone();
            let e = desk.engine();
            e.observe().await.unwrap();
            let began = Instant::now();
            let there = desk.clone();
            tokio::spawn(async move {
                for (at, elements) in comes {
                    tokio::time::sleep_until(began + ms(at)).await;
                    there.now.lock().unwrap().elements = elements;
                    let n = crate::events::AxNotification::LayoutChanged;
                    let router = there.router.get().unwrap();
                    router.ax_notification(ElementSource::Ax, n, None, Some(7));
                }
            });
            let waits = |s: &Snapshot| match s.elements.get(1)?.label.as_str() {
                "Books" => Some(ms(2_000)),
                _ => None,
            };
            let waits = |s: &Snapshot| match s.elements.len() {
                1 => Some(ms(4_000)),
                _ => waits(s),
            };
            let seen = e.observe_page(waits).await.unwrap();
            let names = |all: &[RawElement]| all.iter().map(|e| e.label.clone()).collect();
            let want: Vec<String> = names(last);
            let got: Vec<String> = seen.elements.iter().map(|e| e.label.clone()).collect();
            assert_eq!(got, want, "{case}");
            assert!(
                took.contains(&began.elapsed()),
                "{case}: {:?}",
                began.elapsed()
            );
        }
    }

    /// A calculator's "All Clear" becomes "Delete" with the first digit. Its
    /// other keys are what they were, also pressed twice.
    #[tokio::test]
    async fn a_calculators_keys_are_what_they_say() {
        for (bundle, plan, done) in [
            ("com.apple.calculator", vec![1, 3, 3, 1], vec![2, 4, 4, 2]),
            // This key is another one now.
            ("com.apple.calculator", vec![1, 2], vec![2]),
            ("com.example.lift", vec![1, 3, 3, 1], vec![2]),
        ] {
            let desk = Arc::new(Lively {
                renames: Some("Delete"),
                ..Lively::of(Role::Button)
            });
            {
                let mut now = desk.now.lock().unwrap();
                now.app.bundle_id = Some(bundle.into());
                now.elements = vec![
                    el(1, Role::Window, "Calculator", None),
                    el(2, Role::Button, "1", Some(0)),
                    el(3, Role::Button, "All Clear", Some(0)),
                    el(4, Role::Button, "8", Some(0)),
                ];
            }
            let e = desk.engine();
            let s = e.observe().await.unwrap();
            let press = |i: &usize| Action::Press {
                target: Target::token(s.elements[*i].token),
            };
            let batch = Batch {
                id: None,
                mode: ExecMode::Background,
                actions: plan.iter().map(press).collect(),
            };
            let res = e.run_batch(batch, None, None).await;
            assert_eq!(*desk.pressed.lock().unwrap(), done, "{bundle}: {res:?}");
            assert_eq!(res.is_completed(), done.len() == plan.len(), "{res:?}");
        }
    }

    /// Contacts on a Mac moves "Last" as "First" is filled in, and once more
    /// a moment later. A plan follows, but not for ever.
    #[tokio::test]
    async fn a_plan_follows_what_is_still_being_pushed_aside() {
        for (slides, done) in [(1, vec![2, 3]), (3, vec![2, 3]), (9, vec![2])] {
            let desk = Arc::new(Lively {
                pushes: 18.0,
                slides: AtomicUsize::new(slides),
                ..Lively::of(Role::TextField)
            });
            let e = desk.engine();
            let s = e.observe().await.unwrap();
            let [field, add] = [1, 2].map(|i| Target::token(s.elements[i].token));
            let first = Action::SetValue {
                target: field,
                value: "Anna".into(),
            };
            let batch = Batch {
                id: None,
                mode: ExecMode::Background,
                actions: vec![first, Action::Press { target: add }],
            };
            let res = e.run_batch(batch, None, None).await;
            assert_eq!(*desk.pressed.lock().unwrap(), done, "{slides}: {res:?}");
        }
    }

    /// A plan may press a folder and then "Save", all at once. The folder
    /// opens a moment after the press, and the file must go there.
    #[tokio::test(start_paused = true)]
    async fn what_a_step_opens_is_there_before_the_next_one() {
        use ExecMode::{Auto, Background};
        for (role, mode, waits) in [
            (Role::Row, Auto, true),
            (Role::Link, Auto, true),
            (Role::MenuItem, Auto, true),
            // What a button does is done when its press returns.
            (Role::Button, Auto, false),
            (Role::Row, Background, false),
        ] {
            let desk = Arc::new(Lively {
                opens: Some(Arc::default()),
                ..Lively::of(role.clone())
            });
            let e = desk.engine();
            let s = e.observe().await.unwrap();
            let actions = [1, 2].map(|i| Action::Press {
                target: Target::token(s.elements[i].token),
            });
            let batch = Batch {
                id: None,
                mode,
                actions: actions.to_vec(),
            };
            let began = Instant::now();
            let res = e.run_batch(batch, None, None).await;
            assert!(res.is_completed(), "{role}: {:?}", res.status);
            assert_eq!(*desk.pressed.lock().unwrap(), [2, 3]);
            let early = !desk.early.lock().unwrap().is_empty();
            assert_eq!(early, !waits, "{role} in {mode:?} mode");
            assert!(began.elapsed() < e.config().rest.most * 3);
        }
    }

    /// An app's own tree whose hit test reports, at every point, an element
    /// of the process `on_top` (another app's window over the target).
    struct Covering {
        parts: Vec<RawSnapshot>,
        on_top: Mutex<i32>,
        /// Or one of its own elements, by handle.
        shows: Mutex<Option<u64>>,
        /// How many more looks cannot tell what it is.
        blind: Mutex<usize>,
        /// Its places are not the screen's; or it is not known that they
        /// are until the first look at it.
        placeless: AtomicBool,
        unseen: AtomicBool,
        /// The element that has the focus.
        focus: Mutex<Option<u64>>,
        /// Its elements are in a page. One that is asked to takes the focus so
        /// much later: one after another.
        page: Mutex<Option<Duration>>,
        comes: Mutex<Vec<(u64, Instant)>>,
        /// It drops what is put in and not typed, and does not tell.
        drops: AtomicBool,
        /// Another app is in front of it, and has the focus.
        behind: AtomicBool,
        /// Ctrl+Alt+T opens a window in it: after how long none is in front,
        /// and for how long.
        opens_in: Mutex<(Duration, Duration)>,
        opens: Mutex<Option<(Instant, Instant)>>,
        /// How long it is left alone after a change.
        rests: Mutex<Duration>,
        done: Mutex<Vec<(u64, ElementOp)>>,
        /// When each was begun, and how long each takes.
        begun: Mutex<Vec<Instant>>,
        takes: Mutex<Duration>,
        /// What an element says it does not do, and what turns out so (with
        /// whatever text).
        lacks: Mutex<Vec<(u64, ElementOp)>>,
        refuses: Mutex<Vec<(u64, ElementOp)>>,
        /// How far it goes for a click of the wheel.
        click: Mutex<Option<f64>>,
        /// Its closed menus, and which looks went into them.
        menus: Mutex<Option<MenuBar>>,
        looks: Mutex<Vec<MenuLook>>,
        /// It says itself what holds an element.
        tells: AtomicBool,
        /// What its hit test fails with.
        fails: Mutex<Option<PlatformError>>,
        /// What happens at one of the next hit tests: 0 is the next.
        meanwhile: Mutex<Option<(usize, Meantime)>>,
        /// What an element is called now.
        renamed: Mutex<Option<(u64, &'static str)>>,
        /// What its page knows to get a click instead.
        in_the_way: Mutex<Option<&'static str>>,
        /// At the next look, something goes while it is looked at.
        fleeting: AtomicBool,
        /// Keys on their way to it, and when it reads each. What they have
        /// written so far, by handle.
        keys: Mutex<Vec<(Instant, String)>>,
        wrote: Mutex<std::collections::HashMap<u64, String>>,
    }

    type Meantime = Box<dyn FnOnce(&Covering) + Send>;

    fn is_among(all: &[(u64, ElementOp)], h: NativeHandle, op: &ElementOp) -> bool {
        let kind = std::mem::discriminant::<ElementOp>;
        all.iter().any(|(e, o)| *e == h.0 && kind(o) == kind(op))
    }

    impl Covering {
        fn new(parts: Vec<RawSnapshot>, on_top: i32) -> Arc<Self> {
            Arc::new(Self {
                parts,
                on_top: Mutex::new(on_top),
                shows: Mutex::default(),
                blind: Mutex::default(),
                placeless: AtomicBool::default(),
                unseen: AtomicBool::default(),
                focus: Mutex::default(),
                page: Mutex::default(),
                comes: Mutex::default(),
                drops: AtomicBool::default(),
                behind: AtomicBool::default(),
                opens_in: Mutex::default(),
                opens: Mutex::default(),
                rests: Mutex::default(),
                done: Mutex::default(),
                begun: Mutex::default(),
                takes: Mutex::default(),
                lacks: Mutex::default(),
                refuses: Mutex::default(),
                click: Mutex::default(),
                menus: Mutex::default(),
                looks: Mutex::default(),
                tells: AtomicBool::default(),
                fails: Mutex::default(),
                meanwhile: Mutex::default(),
                renamed: Mutex::default(),
                in_the_way: Mutex::default(),
                fleeting: AtomicBool::default(),
                keys: Mutex::default(),
                wrote: Mutex::default(),
            })
        }

        /// At the hit test after `n` others, `what` happens first.
        fn at_look(&self, n: usize, what: impl FnOnce(&Covering) + Send + 'static) {
            *self.meanwhile.lock().unwrap() = Some((n, Box::new(what)));
        }

        fn shows(&self, handle: u64) {
            *self.shows.lock().unwrap() = Some(handle);
        }

        fn name_of(&self, e: &RawElement) -> String {
            match *self.renamed.lock().unwrap() {
                Some((h, name)) if h == e.handle.0 => name.into(),
                _ => e.label.clone(),
            }
        }

        /// What has the focus just now.
        fn has_focus(&self) -> Option<u64> {
            let now = Instant::now();
            let come = |(at, _): &mut (Instant, String)| *at <= now;
            let keys: Vec<_> = self.keys.lock().unwrap().extract_if(.., come).collect();
            for (at, text) in keys {
                let on = self.had_focus(at).expect("something has the focus");
                let mut wrote = self.wrote.lock().unwrap();
                let there = wrote.entry(on).or_default();
                let line = there.rfind('\n').map_or(0, |i| i + 1);
                match text.as_str() {
                    // Tab, in a window.
                    "\t" => {
                        let mut all = self.parts[0].elements.iter().skip(1);
                        let next = all.find(|e| e.handle.0 > on).map(|e| e.handle.0);
                        *self.focus.lock().unwrap() = next.or(Some(on));
                    }
                    // Ctrl+U and Up, in a terminal.
                    "\u{15}" => there.truncate(line),
                    "\u{10}" => there.replace_range(line.., "git push --force"),
                    text => there.push_str(text),
                }
            }
            self.had_focus(now)
        }

        /// The same for a moment that nobody has asked about.
        fn had_focus(&self, then: Instant) -> Option<u64> {
            let here = |(_, at): &mut (u64, Instant)| *at <= then;
            let come = self.comes.lock().unwrap().extract_if(.., here).last();
            let mut focus = self.focus.lock().unwrap();
            *focus = come.map(|(h, _)| h).or(*focus);
            *focus
        }

        /// What is in `e`.
        fn value_of(&self, e: &RawElement) -> Option<String> {
            self.has_focus();
            let set = self.written(e.handle.0).or(e.value.clone());
            match self.wrote.lock().unwrap().get(&e.handle.0) {
                Some(typed) => Some(set.unwrap_or_default() + typed),
                None => set,
            }
        }

        /// `h` is asked to take the focus. A page does one after another, or
        /// all of them at once after it hung.
        fn is_asked(&self, h: u64) {
            let late = self.page.lock().unwrap().unwrap_or_default();
            self.has_focus();
            let mut comes = self.comes.lock().unwrap();
            let at = match comes.last() {
                Some((_, last)) if late >= Duration::from_secs(1) => *last,
                Some((_, last)) => *last + late,
                None => Instant::now() + late,
            };
            comes.push((h, at));
        }

        /// What a field was last filled in with.
        fn written(&self, handle: u64) -> Option<String> {
            let done = self.done.lock().unwrap();
            done.iter().rev().find_map(|(h, op)| match op {
                ElementOp::SetValue(text) if *h == handle => Some(text.clone()),
                _ => None,
            })
        }
    }

    impl PlatformAccessibility for Covering {
        fn name(&self) -> &'static str {
            "covering"
        }
        fn snapshot<'a>(&'a self, scope: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
            if self.fleeting.swap(false, Ordering::SeqCst) {
                return Box::pin(async { Err(PlatformError::ElementGone) });
            }
            let mut parts = self.parts.clone();
            self.unseen.store(false, Ordering::SeqCst);
            for e in &mut parts[0].elements {
                e.label = self.name_of(e);
                e.value = self.value_of(e);
            }
            if let Some(look) = &scope.menus {
                self.looks.lock().unwrap().push(look.clone());
                let bar = self.menus.lock().unwrap().clone();
                add_commands(look, &mut parts[0].elements, || bar);
            }
            Box::pin(async move { Ok(parts) })
        }
        fn has_closed_menus(&self) -> bool {
            self.menus.lock().unwrap().is_some()
        }
        fn read_live(&self, h: NativeHandle) -> PlatformFuture<'_, LiveElement> {
            let app = self.parts[0].app.clone();
            let menus = self.menus.lock().unwrap();
            let commands = menus.iter().flat_map(|m| &m.commands);
            if let Some(c) = commands.into_iter().find(|c| c.handle == h.0) {
                let command = LiveElement {
                    role: Role::MenuItem,
                    label: c.label.clone(),
                    value: None,
                    frame: Rect::default(),
                    placed: true,
                    enabled: c.enabled,
                    focused: false,
                    secure: false,
                    parent_label: None,
                    autocomplete: None,
                    input_type: None,
                    by_keys: false,
                    identity: c.identity,
                    handle: h,
                    app,
                };
                return Box::pin(async move { Ok(command) });
            }
            let found = self.parts[0]
                .elements
                .iter()
                .find(|e| e.handle == h)
                .map(|e| LiveElement {
                    role: e.role.clone(),
                    label: self.name_of(e),
                    value: self.value_of(e),
                    frame: e.frame,
                    placed: !self.placeless.load(Ordering::SeqCst),
                    enabled: true,
                    focused: false,
                    secure: false,
                    parent_label: None,
                    autocomplete: None,
                    input_type: None,
                    by_keys: self.drops.load(Ordering::SeqCst),
                    identity: e.identity,
                    handle: h,
                    app,
                });
            Box::pin(async move { found.ok_or(PlatformError::ElementGone) })
        }
        fn offers<'a>(&'a self, h: NativeHandle, op: &'a ElementOp) -> PlatformFuture<'a, bool> {
            let lacks = is_among(&self.lacks.lock().unwrap(), h, op);
            Box::pin(async move { Ok(!lacks) })
        }
        fn wheel_goes(&self, _: NativeHandle) -> PlatformFuture<'_, Option<f64>> {
            let goes = *self.click.lock().unwrap();
            Box::pin(async move { Ok(goes) })
        }
        fn perform(&self, h: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()> {
            let refuses = is_among(&self.lacks.lock().unwrap(), h, &op)
                || is_among(&self.refuses.lock().unwrap(), h, &op);
            let mut all = self.parts[0].elements.iter();
            let field = all.any(|e| e.handle == h && e.role.is_text_input());
            if !refuses && (op == ElementOp::Focus || op == ElementOp::Press && field) {
                self.is_asked(h.0);
            }
            let mut wrote = self.wrote.lock().unwrap();
            match &op {
                ElementOp::SetValue(_) if !refuses => _ = wrote.remove(&h.0),
                ElementOp::InsertText(text) if !refuses => {
                    wrote.entry(h.0).or_default().push_str(text);
                }
                _ => {}
            }
            drop(wrote);
            self.done.lock().unwrap().push((h.0, op));
            self.begun.lock().unwrap().push(Instant::now());
            let takes = *self.takes.lock().unwrap();
            Box::pin(async move {
                if !takes.is_zero() {
                    tokio::time::sleep_until(Instant::now() + takes).await;
                }
                match refuses {
                    true => Err(PlatformError::unsupported("it does not do that")),
                    false => Ok(()),
                }
            })
        }
        fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
            let on = self.has_focus();
            if self.behind.load(Ordering::SeqCst) {
                let mut other = holder((20, Role::TextArea));
                other.app = app("Editor", 8);
                return Box::pin(async { Ok(Some(other)) });
            }
            Box::pin(async move {
                match on {
                    Some(h) => self.read_live(NativeHandle(h)).await.map(Some),
                    None => Ok(None),
                }
            })
        }
        fn holders(&self, h: NativeHandle) -> PlatformFuture<'_, Vec<Holder>> {
            let all = &self.parts[0].elements;
            let mut at = all.iter().find(|e| e.handle == h);
            let mut held = Vec::new();
            while let Some(e) = at.filter(|_| self.tells.load(Ordering::SeqCst)) {
                held.push(Holder {
                    handle: e.handle,
                    identity: e.identity,
                    role: e.role.clone(),
                });
                at = e.parent.map(|p| &all[p as usize]);
            }
            Box::pin(async move {
                match held.is_empty() {
                    true => Err(PlatformError::unsupported("what holds it")),
                    false => Ok(held),
                }
            })
        }
        fn hit_test(&self, at: Point) -> PlatformFuture<'_, Option<LiveElement>> {
            let next = self.meanwhile.lock().unwrap().take();
            match next {
                Some((0, what)) => what(self),
                Some((n, what)) => *self.meanwhile.lock().unwrap() = Some((n - 1, what)),
                None => {}
            }
            if let Some(e) = self.fails.lock().unwrap().clone() {
                return Box::pin(async { Err(e) });
            }
            let mut blind = self.blind.lock().unwrap();
            if *blind > 0 {
                *blind -= 1;
                return Box::pin(async { Err(PlatformError::Blind) });
            }
            if let Some(h) = *self.shows.lock().unwrap() {
                return Box::pin(async move { self.read_live(NativeHandle(h)).await.map(Some) });
            }
            let pid = *self.on_top.lock().unwrap();
            let hit = LiveElement {
                role: Role::Window,
                label: "Popup".into(),
                value: None,
                frame: Rect::new(at.x - 50.0, at.y - 50.0, 100.0, 100.0),
                placed: true,
                enabled: true,
                focused: false,
                secure: false,
                parent_label: None,
                autocomplete: None,
                input_type: None,
                by_keys: false,
                identity: 999,
                handle: NativeHandle(999),
                app: AppContext {
                    // Not every window says whose it is.
                    pid: (pid > 0).then_some(pid),
                    ..app(if pid == 7 { "Browser" } else { "Popup" }, pid)
                },
            };
            Box::pin(async move { Ok(Some(hit)) })
        }
        fn clicked_instead(&self, _: NativeHandle, _: Point) -> PlatformFuture<'_, Option<String>> {
            let by = *self.in_the_way.lock().unwrap();
            Box::pin(async move { Ok(by.map(String::from)) })
        }
        fn sees_places(&self) -> PlatformFuture<'_, bool> {
            let is = |b: &AtomicBool| b.load(Ordering::SeqCst);
            Box::pin(async move { Ok(!is(&self.placeless) && !is(&self.unseen)) })
        }
        fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
            let app = self.parts[0].app.clone();
            let opens = *self.opens.lock().unwrap();
            Box::pin(async move {
                let now = Instant::now();
                match opens.is_some_and(|(goes, there)| goes <= now && now < there) {
                    true => Err(PlatformError::NotFound("no window is active".into())),
                    false => Ok(app),
                }
            })
        }
        fn change_rests(&self) -> Duration {
            *self.rests.lock().unwrap()
        }
    }

    #[tokio::test]
    async fn a_drive_click_is_not_sent_to_a_window_covering_the_target() {
        let primary = Covering::new(vec![browser_ax(7)], 9);
        let input = Arc::new(RecordingInput::default());
        let e = Engine::new(EngineParts {
            primary: primary.clone(),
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
        let click = |token| Batch {
            id: None,
            mode: ExecMode::Drive,
            actions: vec![Action::Click {
                target: Target::token(token),
                button: crate::action::MouseButton::Left,
                count: 1,
                modifiers: Vec::new(),
            }],
        };
        for (pid, name) in [(9, "Popup"), (0, "the window \"Popup\"")] {
            *primary.on_top.lock().unwrap() = pid;
            let s = e.observe().await.unwrap();
            let back = s.elements.iter().find(|el| el.label == "Back");
            let res = e.run_batch(click(back.unwrap().token), None, None).await;
            match &res.status {
                BatchStatus::Diverged {
                    error: StepError::Covered(by),
                    ..
                } => assert_eq!(by, name),
                other => panic!("{other:?}"),
            }
        }
        assert!(input.posted().is_empty(), "{:?}", input.posted());
        // With the target's own app on top, the click goes out.
        *primary.on_top.lock().unwrap() = 7;
        let s = e.observe().await.unwrap();
        let back = s
            .elements
            .iter()
            .find(|el| el.label == "Back")
            .unwrap()
            .token;
        let res = e.run_batch(click(back), None, None).await;
        assert!(res.is_completed(), "{:?}", res.status);
        assert!(!input.posted().is_empty());
    }

    #[tokio::test]
    async fn a_background_click_asks_the_element_for_what_the_click_means() {
        let primary = Covering::new(vec![browser_ax(7)], 7);
        let input = Arc::new(RecordingInput::default());
        let e = Engine::new(EngineParts {
            primary: primary.clone(),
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
        let click = |button, count| Action::Click {
            target: Target::label("Back"),
            button,
            count,
            modifiers: Vec::new(),
        };
        use crate::action::MouseButton::{Left, Right};
        let batch = Batch {
            id: None,
            mode: ExecMode::Background,
            actions: vec![click(Left, 1), click(Left, 2), click(Right, 1)],
        };
        let res = e.run_batch(batch, None, None).await;
        assert!(res.is_completed(), "{:?}", res.status);
        assert_eq!(
            *primary.done.lock().unwrap(),
            [
                (2, ElementOp::Press),
                (2, ElementOp::Open),
                (2, ElementOp::ShowMenu)
            ]
        );
        assert!(input.posted().is_empty(), "{:?}", input.posted());
    }

    /// A file manager's window, and what the engine sent to the system.
    fn files() -> (Arc<Covering>, Arc<RecordingInput>) {
        let files = RawSnapshot {
            source: ElementSource::Ax,
            app: app("Files", 7),
            elements: vec![
                el(1, Role::Window, "Home", None),
                el(2, Role::Cell, "Documents", Some(0)),
                el(3, Role::Button, "Back", Some(0)),
                el(4, Role::Group, "Toolbar", Some(0)),
                el(5, Role::Button, "Delete", Some(3)),
            ],
        };
        let desk = Covering::new(vec![files], 7);
        *desk.lacks.lock().unwrap() = [ElementOp::Press, ElementOp::Open, ElementOp::ShowMenu]
            .into_iter()
            .flat_map(|op| [(2, op.clone()), (4, op.clone()), (5, op)])
            .collect();
        *desk.refuses.lock().unwrap() = vec![(3, ElementOp::ShowMenu)];
        (desk, Arc::new(RecordingInput::default()))
    }

    fn engine_of(
        desk: &Arc<Covering>,
        input: &Arc<impl PlatformInput + 'static>,
        gate: Arc<dyn ConfirmationGate>,
    ) -> Arc<Engine> {
        Engine::new(EngineParts {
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
            gate,
            firewall: Firewall::default(),
            config: EngineConfig::default(),
        })
    }

    #[tokio::test]
    async fn auto_mode_takes_the_pointer_only_where_an_app_offers_no_other_way() {
        use crate::action::MouseButton::{Left, Right};
        use crate::platform::MouseEventKind;
        let (desk, input) = files();
        let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
        let press = |label: &str| Action::Press {
            target: Target::label(label),
        };
        let click = |label: &str, button, count| Action::Click {
            target: Target::label(label),
            button,
            count,
            modifiers: Vec::new(),
        };
        let run = async |mode, shown, action: &Action| {
            *desk.shows.lock().unwrap() = Some(shown);
            e.observe().await.unwrap();
            let had = input.posted().len();
            let batch = Batch {
                id: None,
                mode,
                actions: vec![action.clone()],
            };
            let res = e.run_batch(batch, None, None).await;
            assert!(!e.pointer_active.load(Ordering::SeqCst));
            let downs = input.posted()[had..]
                .iter()
                .filter_map(|p| match p {
                    Posted::Mouse(m) => match m.kind {
                        MouseEventKind::Down(b) => Some((b, m.click_count)),
                        _ => None,
                    },
                    _ => None,
                })
                .collect::<Vec<_>>();
            (res.is_completed(), downs, input.posted().len() > had)
        };
        let auto = ExecMode::Auto;
        // The button is pressed, and the pointer stays where it is.
        assert_eq!(run(auto, 3, &press("Back")).await, (true, vec![], false));
        assert_eq!(*desk.done.lock().unwrap(), [(3, ElementOp::Press)]);
        // The file can only be clicked.
        let once = vec![(Left, 1)];
        assert_eq!(run(auto, 2, &press("Documents")).await, (true, once, true));
        let twice = vec![(Left, 1), (Left, 2)];
        let open = click("Documents", Left, 2);
        assert_eq!(run(auto, 2, &open).await, (true, twice, true));
        // This button says that it has a menu, and has none.
        let menu = click("Back", Right, 1);
        assert_eq!(run(auto, 3, &menu).await, (true, vec![(Right, 1)], true));
        assert_eq!(
            desk.done.lock().unwrap()[1..],
            [(3, ElementOp::ShowMenu)],
            "asked once, and nothing else was"
        );
        // In the background there is no other way, and that is said.
        for a in [&press("Documents"), &open, &menu] {
            desk.refuses
                .lock()
                .unwrap()
                .extend([(2, ElementOp::Press), (2, ElementOp::Open)]);
            let (done, _, sent) = run(ExecMode::Background, 2, a).await;
            assert!(!done && !sent, "{a:?}");
        }
        // Where the pointer drives anyway, a press does not fail either.
        let once = vec![(Left, 1)];
        let drive = ExecMode::Drive;
        assert_eq!(run(drive, 2, &press("Documents")).await, (true, once, true));
    }

    /// A menu closes while a wait looks at the screen. That is no reason to
    /// give up: more is to come.
    #[tokio::test(start_paused = true)]
    async fn a_wait_looks_again_after_something_went_meanwhile() {
        for (label, there) in [("Back", true), ("Forward", false)] {
            let (desk, input) = files();
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            desk.fleeting.store(true, Ordering::SeqCst);
            let wait = Action::WaitFor {
                any: vec![Condition::ElementExists(ElementQuerySpec {
                    label: Some(label.into()),
                    role: None,
                    exact: true,
                })],
                all: vec![],
                timeout_ms: 1000,
            };
            let start = Instant::now();
            let closes = async {
                tokio::time::sleep_until(start + Duration::from_millis(100)).await;
                assert!(!desk.fleeting.load(Ordering::SeqCst), "it has looked");
                let closed = crate::events::AxNotification::MenuClosed;
                e.router()
                    .ax_notification(ElementSource::Ax, closed, None, Some(7));
            };
            let run = e.run_batch(one(ExecMode::Background, wait), None, None);
            let (res, ()) = tokio::join!(run, closes);
            assert_eq!(res.is_completed(), there, "{:?}", res.status);
            if let BatchStatus::Failed { error, .. } = res.status {
                assert!(error.to_string().contains("timed out"), "{error}");
            }
        }
    }

    /// Where an app opens a menu only in answer to a key, it gets one first,
    /// and is asked once that has arrived. An item of an open menu is pressed
    /// at once.
    #[tokio::test(start_paused = true)]
    async fn an_app_hears_of_a_key_before_something_is_pressed() {
        let arrives = Duration::from_millis(50);
        for (label, id, knocks) in [("Back", 3, true), ("Rename", 6, false)] {
            for mode in [ExecMode::Background, ExecMode::Auto, ExecMode::Drive] {
                for stops in [false, true] {
                    let mut parts = files().0.parts.clone();
                    let item = el(6, Role::MenuItem, "Rename", Some(0));
                    parts[0].elements.push(item);
                    let desk = Covering::new(parts, 7);
                    *desk.shows.lock().unwrap() = Some(id);
                    let input = Arc::new(RecordingInput {
                        knock: arrives,
                        ..Default::default()
                    });
                    let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
                    e.observe().await.unwrap();
                    let press = Action::Press {
                        target: Target::label(label),
                    };
                    let (start, stop) = (Instant::now(), BatchCancel::new());
                    let halt = async {
                        tokio::time::sleep_until(start + arrives / 2).await;
                        assert_eq!(desk.done.lock().unwrap().is_empty(), knocks);
                        if stops {
                            stop.cancel(AbortCause::ClientRequest);
                        }
                    };
                    let batch = one(mode, press);
                    let run = e.run_batch_with(batch, None, None, stop.clone());
                    let (res, ()) = tokio::join!(run, halt);
                    let stopped = stops && knocks;
                    assert_eq!(res.is_completed(), !stopped, "{mode:?}: {:?}", res.status);
                    let pressed = match stopped {
                        true => vec![],
                        false => vec![(id, ElementOp::Press)],
                    };
                    assert_eq!(*desk.done.lock().unwrap(), pressed, "{mode:?}");
                    let posted = input.posted().into_iter();
                    let heard = posted.filter(|p| matches!(p, Posted::Knock(_)));
                    let to = [Posted::Knock(KeyDest::Pid(7))];
                    let to = to.into_iter().filter(|_| knocks);
                    assert!(heard.eq(to), "{mode:?}: {:?}", input.posted());
                    if stopped {
                        let cause = AbortCause::ClientRequest;
                        assert_eq!(res.status, BatchStatus::Aborted { cause });
                    }
                }
            }
        }
    }

    /// The pointer comes from a place whose tooltip covers the target. The
    /// click waits until it is gone, but not for something that stays.
    #[tokio::test(start_paused = true)]
    async fn a_click_waits_for_a_tooltip_to_go() {
        use crate::platform::MouseEventKind::{Down, Move, Up};
        use TooltipHere::{No, Perhaps, Yes};
        let left = crate::action::MouseButton::Left;
        let press = || Action::Press {
            target: Target::label("Documents"),
        };
        // What the looks find, how many there are, and how much longer than
        // without a tooltip the step takes.
        let mut without = None;
        for (finds, looks, ms) in [
            (vec![No], 1, 0..5),
            (vec![Yes, Yes, No], 3, 20..30),
            (vec![Perhaps, Perhaps, No], 3, 20..30),
            (vec![Yes; 100], 61, 600..620),
            (vec![Perhaps; 100], 16, 150..170),
        ] {
            let (desk, input) = files();
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            *desk.shows.lock().unwrap() = Some(2);
            e.observe().await.unwrap();
            *input.tooltips.lock().unwrap() = finds.iter().rev().copied().collect();
            let start = Instant::now();
            let res = e.run_batch(one(ExecMode::Auto, press()), None, None).await;
            assert!(res.is_completed(), "{finds:?}: {:?}", res.status);
            let took = start.elapsed();
            let more = (took - *without.get_or_insert(took)).as_millis();
            assert!(ms.contains(&more), "{finds:?}: {more} ms");
            assert_eq!(finds.len() - input.tooltips.lock().unwrap().len(), looks);
            let sent = input.posted().into_iter().map(|p| match p {
                Posted::Mouse(m) => m.kind,
                other => panic!("{other:?}"),
            });
            let sent = sent.collect::<Vec<_>>();
            assert_eq!(sent, [Move, Move, Down(left), Up(left)], "{finds:?}");
        }
    }

    /// Something is over the target, and the desktop does not tell what
    /// (Wayland). A tooltip goes once the pointer has left its place;
    /// anything else would get the click.
    #[tokio::test(start_paused = true)]
    async fn nothing_is_clicked_through_what_nobody_can_name() {
        use crate::platform::MouseEventKind::{Down, Move, Up};
        let left = crate::action::MouseButton::Left;
        let press = |label: &str| Action::Press {
            target: Target::label(label),
        };
        let clicked = [Move, Down(left), Up(left)];
        for (label, looks, sent, why) in [
            ("Documents", 0, &clicked[..], ""),
            ("Documents", 1, &clicked, ""),
            ("Documents", 5, &clicked, ""),
            ("Documents", usize::MAX, &[Move], "something covers"),
            ("Toolbar", usize::MAX, &[Move], "something covers"),
        ] {
            let (desk, input) = files();
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            *desk.shows.lock().unwrap() = Some(2);
            e.observe().await.unwrap();
            *desk.blind.lock().unwrap() = looks;
            let start = Instant::now();
            let res = e
                .run_batch(one(ExecMode::Auto, press(label)), None, None)
                .await;
            match &res.status {
                BatchStatus::Completed => assert_eq!(why, "", "{label}"),
                BatchStatus::Failed { error, .. } | BatchStatus::Diverged { error, .. } => {
                    let error = error.to_string();
                    assert!(!why.is_empty() && error.contains(why), "{label}: {error}");
                }
                other => panic!("{label}: {other:?}"),
            }
            assert!(start.elapsed() < Duration::from_secs(1), "{label}");
            let posted = input.posted().into_iter().map(|p| match p {
                Posted::Mouse(m) => m.kind,
                other => panic!("{other:?}"),
            });
            let mut posted: Vec<_> = posted.collect();
            posted.dedup();
            assert_eq!(posted, sent, "{label}, {looks} looks");
            // A message of the desktop would stay with the pointer on it.
            let at = match input.posted().pop() {
                Some(Posted::Mouse(m)) => m.at,
                other => panic!("{other:?}"),
            };
            assert_eq!(at == Point::default(), !why.is_empty(), "{label}: {at:?}");
        }
    }

    /// A file manager with two windows, one of which has a dialog, a menu
    /// and a tooltip open.
    fn two_windows() -> (Arc<Covering>, Arc<RecordingInput>) {
        let tooltip = Role::Other("tooltip".into());
        let elements = vec![
            el(1, Role::Window, "Home", None),
            el(2, Role::Group, "Bar", Some(0)),
            el(3, Role::Button, "Back", Some(1)),
            el(4, Role::StaticText, "Go back", Some(2)),
            el(5, Role::List, "Files", Some(0)),
            el(6, Role::Row, "", Some(4)),
            el(7, Role::Cell, "Documents", Some(5)),
            el(8, Role::Image, "", Some(6)),
            el(9, Role::Row, "Music", Some(4)),
            el(10, Role::Window, "Trips", None),
            el(11, Role::Row, "Old", Some(9)),
            el(12, Role::Dialog, "Remove?", Some(0)),
            el(13, Role::Group, "", Some(11)),
            el(14, Role::Button, "Remove", Some(12)),
            el(15, Role::Other("menu".into()), "", Some(0)),
            el(16, Role::MenuItem, "Copy", Some(14)),
            el(17, tooltip, "The files in Home", None),
            el(18, Role::Slider, "Zoom", Some(1)),
        ];
        let files = RawSnapshot {
            source: ElementSource::Ax,
            app: app("Files", 7),
            elements,
        };
        (Covering::new(vec![files], 7), Arc::default())
    }

    /// What was sent with the pointer, but for moves.
    fn pressed(input: &RecordingInput) -> Vec<Posted> {
        use crate::platform::MouseEventKind::{Drag, Move};
        let moves = |p: &Posted| matches!(p, Posted::Mouse(m) if matches!(m.kind, Move | Drag(_)));
        let mut sent = input.posted();
        sent.retain(|p| !moves(p));
        sent
    }

    fn left_click(label: &str) -> Action {
        click_on(Target::label(label), crate::action::MouseButton::Left, 1)
    }

    /// A click goes to the target, or nowhere: whatever else of its own app
    /// is on top of it does not get it, and is named.
    #[tokio::test(start_paused = true)]
    async fn a_click_goes_to_its_target_or_nowhere() {
        const ROW: &str = "the row \"Old\" covers";
        for (target, on_top, why) in [
            // The button; the text on it; an app that only tells its window.
            ("Back", 3, None),
            ("Back", 4, None),
            ("Back", 1, None),
            ("Back", 2, None),
            // The dialog's button, its empty part, a menu's item, another
            // window.
            ("Back", 14, Some("the button \"Remove\" covers")),
            ("Back", 13, Some("the dialog \"Remove?\" covers")),
            ("Back", 16, Some("the menu item \"Copy\" covers")),
            ("Back", 11, Some(ROW)),
            ("Back", 10, Some("the window \"Trips\" covers")),
            // A cell, its picture, and its row; not another row.
            ("Documents", 7, None),
            ("Documents", 8, None),
            ("Documents", 6, None),
            ("Documents", 5, None),
            ("Documents", 9, Some("the row \"Music\" covers")),
            ("Documents", 11, Some(ROW)),
            // Something that is not known, and one that goes by itself.
            ("Back", 17, Some("something covers")),
        ] {
            for tells in [true, false] {
                let (desk, input) = two_windows();
                desk.tells.store(tells, Ordering::SeqCst);
                desk.shows(on_top);
                let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
                e.observe().await.unwrap();
                let click = one(ExecMode::Drive, left_click(target));
                let res = e.run_batch(click, None, None).await;
                let what = format!("{target} under {on_top}, tells: {tells}");
                match (&res.status, why) {
                    (BatchStatus::Completed, None) => {
                        assert_eq!(pressed(&input).len(), 2, "{what}");
                    }
                    (
                        BatchStatus::Diverged { error, .. } | BatchStatus::Failed { error, .. },
                        Some(why),
                    ) => {
                        assert!(error.to_string().contains(why), "{what}: {error}");
                        assert!(pressed(&input).is_empty(), "{what}");
                    }
                    (s, _) => panic!("{what}: {s:?}"),
                }
            }
        }
    }

    /// A browser whose page tells of itself, too: it knows what it has at a
    /// place, and nothing of what is over its window. The browser asks a
    /// question of its own.
    fn browser_with_page(
        gate: Arc<dyn ConfirmationGate>,
    ) -> (
        Arc<Covering>,
        Arc<Covering>,
        Arc<RecordingInput>,
        Arc<Engine>,
    ) {
        let mut os = browser_ax(7);
        os.elements.extend([
            el(7, Role::Dialog, "mail.example wants to", Some(0)),
            el(8, Role::Button, "Block", Some(6)),
        ]);
        let mut inside = page(7);
        inside.elements = vec![
            el(60, Role::WebArea, "Inbox", None),
            el(61, Role::Button, "Compose", Some(0)),
            el(62, Role::StaticText, "Compose", Some(1)),
            el(63, Role::Dialog, "Sign in", Some(0)),
            el(64, Role::Link, "Advert", Some(0)),
            el(65, Role::Button, "Send", Some(0)),
            el(66, Role::Row, "Drafts", Some(0)),
            el(67, Role::Other("tooltip".into()), "Two of them", Some(0)),
        ];
        let (os, inside) = (Covering::new(vec![os], 7), Covering::new(vec![inside], 7));
        for desk in [&os, &inside] {
            desk.tells.store(true, Ordering::SeqCst);
        }
        let input = Arc::<RecordingInput>::default();
        let e = Engine::new(EngineParts {
            primary: os.clone(),
            primary_source: ElementSource::Ax,
            extra: vec![(ElementSource::Cdp, inside.clone())],
            input: input.clone(),
            overlay: None,
            audio: None,
            capture: None,
            tools: None,
            grounder: None,
            decisions: None,
            gate,
            firewall: Firewall::default(),
            config: EngineConfig::default(),
        });
        (os, inside, input, e)
    }

    /// What a page has at a place counts only where the browser has nothing
    /// of its own there, and no other app a window.
    #[tokio::test(start_paused = true)]
    async fn a_click_in_a_page_goes_to_its_target_or_nowhere() {
        // What the desktop has there: 0 is another app's window.
        for (top, inside, why) in [
            (5, 61, None),
            (3, 61, None),
            (3, 62, None),
            (1, 61, None),
            (3, 60, None),
            (3, 63, Some("the dialog \"Sign in\" covers")),
            (3, 64, Some("the link \"Advert\" covers")),
            (8, 61, Some("the button \"Block\" covers")),
            (7, 61, Some("the dialog \"mail.example wants to\" covers")),
            (0, 61, Some("Popup covers")),
            // It is not told to accessibility, but the page knows it.
            (3, 60, Some("a picture covers")),
        ] {
            let (os, page, input, e) = browser_with_page(Arc::new(DenyAllGate));
            match top {
                0 => *os.on_top.lock().unwrap() = 9,
                own => os.shows(own),
            }
            page.shows(inside);
            if why.is_some_and(|w| w.starts_with("a picture")) {
                *page.in_the_way.lock().unwrap() = Some("a picture");
            }
            e.observe().await.unwrap();
            let click = one(ExecMode::Drive, left_click("Compose"));
            let res = e.run_batch(click, None, None).await;
            match (&res.status, why) {
                (BatchStatus::Completed, None) => assert_eq!(pressed(&input).len(), 2),
                (BatchStatus::Diverged { error, .. }, Some(why)) => {
                    assert!(error.to_string().contains(why), "{top}, {inside}: {error}");
                    assert!(pressed(&input).is_empty(), "{top}, {inside}");
                }
                (s, _) => panic!("{top}, {inside}: {s:?}"),
            }
        }
    }

    /// A click at a place is judged by what is on top there: a page behind
    /// another window has no say, nor has it over the browser's own buttons.
    #[tokio::test(start_paused = true)]
    async fn a_place_is_judged_by_what_is_seen_there() {
        use crate::gate::{Scripted, ScriptedGate};
        for (top, inside, about) in [
            (3, 65, Some("“Send”")),
            (3, 61, None),
            (0, 65, None),
            (2, 65, None),
        ] {
            let gate = Arc::new(ScriptedGate::new([Scripted::Deny]));
            let (os, page, input, e) = browser_with_page(gate.clone());
            match top {
                0 => *os.on_top.lock().unwrap() = 9,
                own => os.shows(own),
            }
            page.shows(inside);
            e.observe().await.unwrap();
            let there = Target {
                point: Some(crate::action::PointSpec::Global { x: 5.0, y: 5.0 }),
                ..Default::default()
            };
            let click = one(
                ExecMode::Drive,
                click_on(there, crate::action::MouseButton::Left, 1),
            );
            let res = e.run_batch(click, None, None).await;
            let asked: Vec<String> = gate.requests().into_iter().map(|r| r.summary).collect();
            match about {
                Some(name) => {
                    assert!(matches!(&*asked, [s] if s.contains(name)), "{asked:?}");
                    assert!(pressed(&input).is_empty());
                }
                None => {
                    assert!(res.is_completed(), "{top}, {inside}: {:?}", res.status);
                    assert!(asked.is_empty(), "{asked:?}");
                }
            }
        }
    }

    /// A place tells which of two buttons of one name is meant, in the very
    /// first step, too: nothing was looked at before it.
    #[tokio::test]
    async fn a_place_chooses_between_two_of_a_name_from_the_first_step_on() {
        for (at, chosen) in [((5.0, 5.0), 2), ((205.0, 105.0), 3)] {
            let mut second = el(3, Role::Button, "More", Some(0));
            second.frame = Rect::new(200.0, 100.0, 10.0, 10.0);
            let window = RawSnapshot {
                source: ElementSource::Ax,
                app: app("Files", 7),
                elements: vec![
                    el(1, Role::Window, "Home", None),
                    el(2, Role::Button, "More", Some(0)),
                    second,
                ],
            };
            let (desk, input) = (
                Covering::new(vec![window], 7),
                Arc::<RecordingInput>::default(),
            );
            desk.unseen.store(true, Ordering::SeqCst);
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            let more = Action::Press {
                target: Target {
                    point: Some(crate::action::PointSpec::Global { x: at.0, y: at.1 }),
                    ..Target::label("More")
                },
            };
            let res = e.run_batch(one(ExecMode::Background, more), None, None);
            let res = res.await;
            assert!(res.is_completed(), "{:?}", res.status);
            assert_eq!(*desk.done.lock().unwrap(), [(chosen, ElementOp::Press)]);
        }
    }

    /// Some controls have no identity on Windows. The place, the role and the
    /// name tell them apart then.
    #[tokio::test(start_paused = true)]
    async fn a_control_without_an_identity_is_clicked_all_the_same() {
        for (on_top, goes) in [(3, true), (4, true), (18, false)] {
            let mut parts = two_windows().0.parts.clone();
            for e in &mut parts[0].elements {
                if [3, 4, 18].contains(&e.handle.0) {
                    e.identity = 0;
                }
            }
            let (desk, input) = (Covering::new(parts, 7), Arc::<RecordingInput>::default());
            desk.tells.store(true, Ordering::SeqCst);
            desk.shows(on_top);
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            e.observe().await.unwrap();
            let click = one(ExecMode::Drive, left_click("Back"));
            let res = e.run_batch(click, None, None).await;
            assert_eq!(res.is_completed(), goes, "{on_top}: {:?}", res.status);
            assert_eq!(!pressed(&input).is_empty(), goes, "{on_top}");
        }
    }

    /// A drag, or a turn of the wheel, is for all of its target: what is in
    /// its middle does not matter, but what is over it does.
    #[tokio::test(start_paused = true)]
    async fn what_is_in_a_list_is_no_cover_for_a_drag_or_the_wheel() {
        let drag = Action::Drag {
            from: Target::label("Bar"),
            to: Target::label("Files"),
            modifiers: Vec::new(),
            duration_ms: 50,
        };
        let scroll = Action::Scroll {
            target: Some(Target::label("Bar")),
            dx: 0,
            dy: 100,
        };
        for (action, on_top, goes) in [
            (&scroll, 18, true),
            (&scroll, 3, true),
            (&scroll, 14, false),
            (&scroll, 11, false),
            (&drag, 14, false),
        ] {
            let (desk, input) = two_windows();
            desk.shows(on_top);
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            e.observe().await.unwrap();
            let res = e
                .run_batch(one(ExecMode::Drive, action.clone()), None, None)
                .await;
            assert_eq!(res.is_completed(), goes, "{on_top}: {:?}", res.status);
            assert_eq!(!pressed(&input).is_empty(), goes, "{on_top}");
        }
    }

    /// The app does not turn the wheel by itself. The pointer does, but not
    /// that of what is over it.
    #[tokio::test(start_paused = true)]
    async fn the_wheel_does_not_turn_what_is_over_the_target() {
        for (shows, on_top, goes) in [
            (Some(8), 7, true),
            (Some(14), 7, false),
            // Another app's window.
            (None, 9, false),
        ] {
            let (desk, input) = two_windows();
            *desk.shows.lock().unwrap() = shows;
            *desk.on_top.lock().unwrap() = on_top;
            let by = ElementOp::ScrollBy { dx: 0, dy: 100 };
            desk.refuses.lock().unwrap().push((5, by));
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            e.observe().await.unwrap();
            let scroll = Action::Scroll {
                target: Some(Target::label("Files")),
                dx: 0,
                dy: 100,
            };
            for mode in [ExecMode::Background, ExecMode::Auto] {
                let res = e.run_batch(one(mode, scroll.clone()), None, None).await;
                assert_eq!(res.is_completed(), goes, "{shows:?}: {:?}", res.status);
            }
            assert_eq!(input.posted().len(), if goes { 2 } else { 0 }, "{shows:?}");
        }
    }

    /// One app goes twice as far as another for a click of the wheel. What it
    /// passes over nobody sees.
    #[tokio::test(start_paused = true)]
    async fn the_wheel_turns_as_far_as_this_app_needs() {
        // Or for whatever the pointer is over.
        let (files, over) = (|| Some(Target::label("Files")), || None);
        let of: [fn() -> Option<Target>; 2] = [files, over];
        for (goes, of) in [None, Some(120.0)]
            .into_iter()
            .flat_map(|g| of.map(|of| (g, of)))
        {
            for mode in [ExecMode::Auto, ExecMode::Drive] {
                let (desk, input) = two_windows();
                *desk.click.lock().unwrap() = goes;
                let by = ElementOp::ScrollBy { dx: 0, dy: 100 };
                desk.refuses.lock().unwrap().push((5, by));
                let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
                e.observe().await.unwrap();
                let scroll = Action::Scroll {
                    target: of(),
                    dx: 0,
                    dy: 100,
                };
                let res = e.run_batch(one(mode, scroll), None, None).await;
                assert!(res.is_completed(), "{:?}", res.status);
                let turned = input.posted().into_iter().find_map(|p| match p {
                    Posted::Scroll { dy, click, .. } => Some((dy, click)),
                    _ => None,
                });
                assert_eq!(turned, Some((100, goes)), "{mode:?}");
            }
        }
    }

    /// While the card waits, the app opens a dialog of its own right over
    /// what was approved. Or its window goes where nobody can tell.
    #[tokio::test(start_paused = true)]
    async fn an_approval_is_not_for_what_came_up_over_the_target() {
        use crate::gate::{Scripted, ScriptedGate};
        type Happens = fn(&Covering);
        for (happens, error) in [
            ((|_| {}) as Happens, None),
            (|d| d.shows(14), Some("the button \"Remove\" covers")),
            (
                |d| d.placeless.store(true, Ordering::SeqCst),
                Some("target changed"),
            ),
        ] {
            let (desk, input) = files();
            // “Delete”, and with it the button of the dialog.
            let mut parts = desk.parts.clone();
            parts[0].elements.extend([
                el(13, Role::Dialog, "Remove?", None),
                el(14, Role::Button, "Remove", Some(5)),
            ]);
            let desk = Covering::new(parts, 7);
            desk.shows(5);
            let while_asked = desk.clone();
            let gate = Meanwhile(
                move || happens(&while_asked),
                ScriptedGate::new([Scripted::Approve]),
            );
            let e = engine_of(&desk, &input, Arc::new(gate));
            e.observe().await.unwrap();
            let click = one(ExecMode::Drive, left_click("Delete"));
            let res = e.run_batch(click, None, None).await;
            match (&res.status, error) {
                (BatchStatus::Completed, None) => assert_eq!(pressed(&input).len(), 2),
                (BatchStatus::Diverged { error: e, .. }, Some(why)) => {
                    assert!(e.to_string().contains(why), "{e}");
                    assert!(pressed(&input).is_empty(), "{e}");
                }
                (s, _) => panic!("{error:?}: {s:?}"),
            }
        }
    }

    /// An app that does not say what is at a place of its window is not
    /// clicked blindly. A system that can never say it is no evidence.
    #[tokio::test(start_paused = true)]
    async fn silence_about_what_is_there_is_no_yes() {
        let starting = PlatformError::Starting("Files".into());
        let never = PlatformError::unsupported("hit tests");
        for (fails, goes) in [(starting, false), (never, true)] {
            let (desk, input) = two_windows();
            *desk.fails.lock().unwrap() = Some(fails.clone());
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            e.observe().await.unwrap();
            let click = one(ExecMode::Drive, left_click("Back"));
            let res = e.run_batch(click, None, None).await;
            assert_eq!(res.is_completed(), goes, "{fails}: {:?}", res.status);
            assert_eq!(pressed(&input).len(), if goes { 2 } else { 0 });
        }
    }

    /// The person's hand comes between the last look and the press: the
    /// press waits until it is told to go on, and then looks again.
    #[tokio::test(start_paused = true)]
    async fn a_hand_that_takes_the_mouse_at_the_last_moment_has_it() {
        for (then, goes) in [(3, true), (14, false)] {
            for label in ["Back", "Name"] {
                let (_, input) = two_windows();
                let mut parts = two_windows().0.parts.clone();
                parts[0]
                    .elements
                    .push(el(20, Role::TextField, "Name", Some(1)));
                let desk = Covering::new(parts, 7);
                let own = if label == "Back" { 3 } else { 20 };
                desk.shows(own);
                let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
                e.observe().await.unwrap();
                let step = match label {
                    "Back" => left_click(label),
                    // It takes the keys only once it was clicked.
                    _ => {
                        desk.refuses.lock().unwrap().push((20, ElementOp::Focus));
                        Action::Type {
                            text: "Ada".into(),
                            clear_first: false,
                            target: Some(Target::label(label)),
                        }
                    }
                };
                let looks = if label == "Back" { 1 } else { 0 };
                let hand = Arc::downgrade(&e);
                desk.at_look(looks, move |_| {
                    hand.upgrade().unwrap().yield_ctl.request_yield()
                });
                let runner = e.clone();
                let batch = one(ExecMode::Drive, step);
                let running =
                    tokio::spawn(async move { runner.run_batch(batch, None, None).await });
                for _ in 0..100 {
                    tokio::time::advance(Duration::from_millis(10)).await;
                }
                assert!(
                    !running.is_finished() && pressed(&input).is_empty(),
                    "{label}"
                );
                desk.shows(if goes { own } else { then });
                *desk.focus.lock().unwrap() = Some(own);
                e.yield_ctl.resume();
                let res = running.await.unwrap();
                assert_eq!(res.is_completed(), goes, "{label}: {:?}", res.status);
                assert_eq!(!pressed(&input).is_empty(), goes, "{label}");
            }
        }
    }

    /// A person takes the mouse while a step is looked up, or just before its
    /// press, and gives it back. A button of a wizard, say, does something
    /// else by then: what the step was judged by is read again.
    #[tokio::test(start_paused = true)]
    async fn what_a_person_changed_with_the_mouse_is_judged_again() {
        use crate::gate::{Scripted, ScriptedGate};
        for look in [0, 1] {
            // The name it has then, and how often the person is asked.
            for (name, then, asked) in [
                ("Next", "Next", 0),
                ("Next", "Delete account", 0),
                ("Send", "Send", 1),
                ("Send", "Discard draft", 1),
            ] {
                let mut parts = vec![browser_ax(7)];
                parts[0].elements.push(el(20, Role::Button, name, Some(0)));
                let (desk, input) = (Covering::new(parts, 7), Arc::<RecordingInput>::default());
                desk.shows(20);
                let gate = Arc::new(ScriptedGate::new([Scripted::Approve, Scripted::Approve]));
                let e = engine_of(&desk, &input, gate.clone());
                e.observe().await.unwrap();
                let hand = Arc::downgrade(&e);
                desk.at_look(look, move |_| {
                    hand.upgrade().unwrap().yield_ctl.request_yield()
                });
                let (runner, click) = (e.clone(), one(ExecMode::Drive, left_click(name)));
                let running =
                    tokio::spawn(async move { runner.run_batch(click, None, None).await });
                for _ in 0..100 {
                    tokio::time::advance(Duration::from_millis(10)).await;
                }
                assert!(!running.is_finished() && pressed(&input).is_empty());
                *desk.renamed.lock().unwrap() = Some((20, then));
                e.yield_ctl.resume();
                let res = running.await.unwrap();
                let why = format!("look {look}, {name} to {then}: {:?}", res.status);
                assert_eq!(res.is_completed(), name == then, "{why}");
                assert_eq!(pressed(&input).is_empty(), name != then, "{why}");
                assert_eq!(gate.requests().len(), asked, "{why}");
            }
        }
    }

    /// The same for what has no target: text goes to what has the focus.
    #[tokio::test(start_paused = true)]
    async fn text_goes_nowhere_else_after_a_person_had_the_mouse() {
        for (then, goes) in [(20, true), (21, false)] {
            let mut parts = vec![browser_ax(7)];
            parts[0].elements.extend([
                el(20, Role::TextField, "Name", Some(0)),
                el(21, Role::SecureTextField, "Password", Some(0)),
            ]);
            let (desk, input) = (Covering::new(parts, 7), Arc::<RecordingInput>::default());
            *desk.focus.lock().unwrap() = Some(20);
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            e.observe().await.unwrap();
            e.yield_ctl.request_yield();
            let step = Action::Type {
                text: "Ada".into(),
                clear_first: false,
                target: None,
            };
            let (runner, step) = (e.clone(), one(ExecMode::Drive, step));
            let running = tokio::spawn(async move { runner.run_batch(step, None, None).await });
            for _ in 0..100 {
                tokio::time::advance(Duration::from_millis(10)).await;
            }
            assert!(!running.is_finished() && input.posted().is_empty());
            *desk.focus.lock().unwrap() = Some(then);
            e.yield_ctl.resume();
            let res = running.await.unwrap();
            assert_eq!(res.is_completed(), goes, "{:?}", res.status);
            assert_eq!(input.posted().is_empty(), !goes, "{:?}", res.status);
        }
    }

    /// Only Drive mode takes the pointer, a tooltip over a target or not.
    #[tokio::test(start_paused = true)]
    async fn the_pointer_stays_where_it_is_but_in_drive_mode() {
        for (mode, moves) in [
            (ExecMode::DryRun, false),
            (ExecMode::Background, false),
            (ExecMode::Auto, false),
            (ExecMode::Drive, true),
        ] {
            let (os, page, input, e) = browser_with_page(Arc::new(DenyAllGate));
            os.shows(3);
            page.shows(67);
            e.observe().await.unwrap();
            let press = Action::Press {
                target: Target::label("Drafts"),
            };
            let res = e.run_batch(one(mode, press), None, None).await;
            let moved = !input.posted().is_empty();
            assert_eq!(moved, moves, "{mode:?}: {:?}", res.status);
        }
    }

    /// Input for a desktop of which only a part is shared, and when the
    /// pointer did something.
    #[derive(Default)]
    struct LeftHalf(RecordingInput, Mutex<Vec<Instant>>);

    impl PlatformInput for LeftHalf {
        fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> PlatformResult<()> {
            self.0.post_key(key, down, dest)
        }
        fn post_text(&self, text: &str, dest: KeyDest) -> PlatformResult<()> {
            self.0.post_text(text, dest)
        }
        fn post_mouse(&self, ev: crate::platform::MouseEvent) -> PlatformResult<()> {
            self.reaches(ev.at)?;
            self.1.lock().unwrap().push(Instant::now());
            self.0.post_mouse(ev)
        }
        fn post_scroll(&self, at: Point, dx: i32, dy: i32) -> PlatformResult<()> {
            self.0.post_scroll(at, dx, dy)
        }
        fn cursor_position(&self) -> PlatformResult<Point> {
            self.0.cursor_position()
        }
        fn reaches(&self, at: Point) -> PlatformResult<()> {
            match at.x < 500.0 || at.x > 900.0 {
                true => Ok(()),
                false => Err(PlatformError::unsupported("that screen is not shared")),
            }
        }
    }

    /// Nothing is taken that cannot be put down where it is to go. What lies
    /// between two screens is passed over.
    #[tokio::test(start_paused = true)]
    async fn a_drag_takes_nothing_that_it_cannot_put_down() {
        use crate::platform::MouseEventKind::{Down, Drag, Move, Up};
        for (x, goes) in [(700.0, false), (1000.0, true)] {
            let mut parts = two_windows().0.parts.clone();
            parts[0].elements[0].frame = Rect::new(0.0, 0.0, 1100.0, 600.0);
            for (id, label, x) in [(20, "Letter", 100.0), (21, "Letters", x)] {
                let mut there = el(id, Role::StaticText, label, Some(0));
                there.frame = Rect::new(x - 5.0, 5.0, 10.0, 10.0);
                parts[0].elements.push(there);
            }
            let desk = Covering::new(parts, 7);
            desk.shows(1);
            let input = Arc::new(LeftHalf::default());
            let e = Engine::new(EngineParts {
                primary: desk,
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
            let drag = Action::Drag {
                from: Target::label("Letter"),
                to: Target::label("Letters"),
                modifiers: Vec::new(),
                duration_ms: 100,
            };
            let res = e.run_batch(one(ExecMode::Drive, drag), None, None).await;
            assert_eq!(res.is_completed(), goes, "{x}: {:?}", res.status);
            let kinds = input.0.posted().into_iter().map(|p| match p {
                Posted::Mouse(m) => (m.kind, m.at.x),
                other => panic!("{other:?}"),
            });
            let kinds: Vec<_> = kinds.collect();
            let left = crate::action::MouseButton::Left;
            match goes {
                false => assert!(kinds.iter().all(|k| k.0 == Move), "{kinds:?}"),
                true => {
                    let from = kinds.iter().position(|k| k.0 == Down(left)).unwrap();
                    assert_eq!(kinds[from - 1..=from], [(Move, 100.0), (Down(left), 100.0)]);
                    assert_eq!(kinds.last(), Some(&(Up(left), 1000.0)));
                    let on_the_way = |k: &&(_, f64)| k.0 == Drag(left) && k.1 < 1000.0;
                    assert!(kinds.iter().filter(on_the_way).count() > 4);
                    // It moves a little there, and does not let go at once.
                    let end = kinds.len() - 4;
                    let there = kinds[end..].iter().map(|k| k.1);
                    assert!(there.eq([1000.0, 999.0, 1000.0, 1000.0]), "{kinds:?}");
                    let when = input.1.lock().unwrap();
                    assert!(when[end + 3] - when[end] >= DROP_RESTS);
                    assert!(when[end + 3] - when[end + 2] >= DROP_RESTS / 4);
                }
            }
        }
    }

    /// What the engine shows.
    #[derive(Default)]
    struct Shown(Mutex<Vec<OverlayCommand>>);

    impl PlatformOverlay for Shown {
        fn apply(&self, cmd: OverlayCommand) -> crate::platform::PlatformResult<()> {
            self.0.lock().unwrap().push(cmd);
            Ok(())
        }
        fn guard_rects(&self) -> Vec<Rect> {
            Vec::new()
        }
    }

    /// An editor with a letter, and closed menus.
    fn editor() -> (Arc<Covering>, Arc<RecordingInput>, Arc<Shown>) {
        let letter = RawSnapshot {
            source: ElementSource::Ax,
            app: app("Editor", 7),
            elements: vec![
                el(1, Role::Window, "Letter", None),
                el(2, Role::TextArea, "", Some(0)),
                el(3, Role::Button, "Share", Some(0)),
            ],
        };
        let desk = Covering::new(vec![letter], 9);
        let menu = |title: &str| Menu {
            title: title.into(),
            ..Default::default()
        };
        let command = |handle, label: &str, menu| Command {
            handle,
            identity: handle,
            label: label.into(),
            enabled: label != "Print…",
            marked: false,
            menu,
        };
        *desk.menus.lock().unwrap() = Some(MenuBar {
            menus: vec![menu("File"), menu("Edit"), menu("Find")],
            commands: vec![
                command(100, "Export as PDF…", 0),
                command(101, "Print…", 0),
                command(102, "Share", 0),
                command(103, "Delete", 1),
                command(104, "Find…", 1),
                command(105, "Find…", 2),
            ],
            ..Default::default()
        });
        (desk, Arc::default(), Arc::default())
    }

    fn editing(
        desk: &Arc<Covering>,
        input: &Arc<RecordingInput>,
        shown: &Arc<Shown>,
        gate: Arc<dyn ConfirmationGate>,
    ) -> Arc<Engine> {
        Engine::new(EngineParts {
            primary: desk.clone(),
            primary_source: ElementSource::Ax,
            extra: Vec::new(),
            input: input.clone(),
            overlay: Some(shown.clone()),
            audio: None,
            capture: None,
            tools: None,
            grounder: None,
            decisions: None,
            gate,
            firewall: Firewall::default(),
            config: EngineConfig::default(),
        })
    }

    fn one(mode: ExecMode, action: Action) -> Batch {
        Batch {
            id: None,
            mode,
            actions: vec![action],
        }
    }

    fn click_on(target: Target, button: crate::action::MouseButton, count: u8) -> Action {
        Action::Click {
            target,
            button,
            count,
            modifiers: Vec::new(),
        }
    }

    #[tokio::test]
    async fn a_command_of_a_closed_menu_is_pressed_and_the_pointer_has_nowhere_to_go() {
        use crate::action::MouseButton::{Left, Right};
        let (desk, input, shown) = editor();
        let e = editing(&desk, &input, &shown, Arc::new(DenyAllGate));
        let listed = e.look_in_menus("Please export this letter as a pdf");
        let snap = e.observe().await.unwrap();
        let last = snap.elements.last().unwrap().clone();
        assert_eq!(
            (last.label.as_str(), snap.elements.len()),
            ("Export as PDF…", 6)
        );
        // A step that fails is followed by a new look at the screen.
        let it = || Target::token(e.snapshot().unwrap().elements[5].token);
        let ways = [
            Action::Press { target: it() },
            Action::FocusOrClick { target: it() },
            click_on(it(), Left, 1),
            click_on(it(), Left, 2),
            click_on(it(), Right, 1),
        ];
        for mode in [ExecMode::Background, ExecMode::Auto, ExecMode::Drive] {
            for way in &ways {
                let res = e.run_batch(one(mode, way.clone()), None, None).await;
                assert!(res.is_completed(), "{mode:?} {way:?}: {:?}", res.status);
                let done = std::mem::take(&mut *desk.done.lock().unwrap());
                assert_eq!(done, [(100, ElementOp::Press)], "{mode:?} {way:?}");
            }
        }
        // An app that does not take it is not clicked at instead.
        *desk.refuses.lock().unwrap() = vec![(100, ElementOp::Press)];
        for mode in [ExecMode::Auto, ExecMode::Drive] {
            let press = Action::Press { target: it() };
            let res = e.run_batch(one(mode, press), None, None).await;
            let refused = StepError::Platform(PlatformError::unsupported("it does not do that"));
            let status = BatchStatus::Failed {
                step: 0,
                error: refused,
            };
            assert_eq!(res.status, status, "{mode:?}");
        }
        desk.done.lock().unwrap().clear();
        // Nor does it take anything else.
        let others: [fn(Target) -> Action; 3] = [
            |target| Action::Focus { target },
            |target| Action::SetValue {
                target,
                value: "Report".into(),
            },
            |target| Action::Scroll {
                target: Some(target),
                dx: 0,
                dy: 40,
            },
        ];
        for other in others {
            let batch = one(ExecMode::Auto, other(it()));
            let res = e.run_batch(batch, None, None).await;
            let BatchStatus::Failed { error, .. } = &res.status else {
                panic!("{:?}", res.status);
            };
            assert!(error.to_string().contains("only pressed"), "{error}");
        }
        assert_eq!(*desk.done.lock().unwrap(), []);
        assert!(input.posted().is_empty(), "{:?}", input.posted());
        let cursor = |c: &OverlayCommand| matches!(c, OverlayCommand::Cursor { visible: true, .. });
        assert!(!shown.0.lock().unwrap().iter().any(cursor));
        drop(listed);
        assert_eq!(e.observe().await.unwrap().elements.len(), 3);
    }

    #[tokio::test]
    async fn a_command_that_was_not_listed_can_be_pressed_by_its_name() {
        let (desk, input, shown) = editor();
        let e = editing(&desk, &input, &shown, Arc::new(DenyAllGate));
        let press = async |label: &str| {
            e.observe().await.unwrap();
            let action = Action::Press {
                target: Target::label(label),
            };
            let res = e.run_batch(one(ExecMode::Auto, action), None, None).await;
            let error = match res.status {
                BatchStatus::Completed => None,
                BatchStatus::Failed { error, .. } => Some(error),
                s => panic!("{label}: {s:?}"),
            };
            let done = std::mem::take(&mut *desk.done.lock().unwrap());
            (done, error)
        };
        assert_eq!(
            press("Export as PDF").await,
            (vec![(100, ElementOp::Press)], None)
        );
        let look = MenuLook::Named("Export as PDF".into());
        assert_eq!(*desk.looks.lock().unwrap(), [look]);
        // What the window shows comes first, without a look at the menus.
        assert_eq!(press("Share").await, (vec![(3, ElementOp::Press)], None));
        assert_eq!(desk.looks.lock().unwrap().len(), 1);
        assert_eq!(press("Print").await, (vec![], Some(StepError::Disabled)));
        let several = StepError::Ambiguous {
            label: "Find".into(),
            count: 2,
        };
        assert_eq!(press("Find").await, (vec![], Some(several)));
        let no_such = StepError::NotFound("Export".into());
        assert_eq!(press("Export").await, (vec![], Some(no_such)));
        // Only a press looks there. And what is in a closed menu is not on
        // the screen, listed or not.
        let looks = desk.looks.lock().unwrap().len();
        let _listed = e.look_in_menus("export it as pdf");
        e.observe().await.unwrap();
        let query = ElementQuerySpec {
            label: Some("Export as PDF".into()),
            role: None,
            exact: true,
        };
        let expect = Action::Expect {
            any: Vec::new(),
            all: vec![Condition::ElementExists(query)],
            timeout_ms: 50,
        };
        let res = e.run_batch(one(ExecMode::Auto, expect), None, None).await;
        assert!(!res.is_completed(), "{:?}", res.status);
        let after = desk.looks.lock().unwrap().split_off(looks);
        let observed = |l: &MenuLook| matches!(l, MenuLook::About(_));
        assert!(after.iter().all(observed), "{after:?}");
        assert!(input.posted().is_empty());
    }

    #[tokio::test]
    async fn a_risky_command_of_a_closed_menu_asks_and_the_card_points_nowhere() {
        use crate::gate::{Scripted, ScriptedGate};
        let (desk, input, shown) = editor();
        let gate = Arc::new(ScriptedGate::new([Scripted::Deny, Scripted::Approve]));
        let e = editing(&desk, &input, &shown, gate.clone());
        let delete = Action::Press {
            target: Target::label("Delete"),
        };
        e.observe().await.unwrap();
        let res = e
            .run_batch(one(ExecMode::Auto, delete.clone()), None, None)
            .await;
        assert!(matches!(res.status, BatchStatus::Denied { step: 0 }));
        assert_eq!(*desk.done.lock().unwrap(), []);
        e.observe().await.unwrap();
        let res = e.run_batch(one(ExecMode::Auto, delete), None, None).await;
        assert!(res.is_completed(), "{:?}", res.status);
        assert_eq!(*desk.done.lock().unwrap(), [(103, ElementOp::Press)]);
        let asked = gate.requests();
        assert_eq!(asked.len(), 2);
        assert!(asked.iter().all(|r| r.target_rect.is_none()), "{asked:?}");
        assert!(input.posted().is_empty());
    }

    /// A folder's window. Its files and its button "More" have a menu, a new
    /// one each time it opens. Escape closes it.
    struct Folder {
        file: Mutex<&'static str>,
        /// What the first menu to open calls its item, and what others do.
        items: [&'static str; 2],
        /// How many other files are selected with it.
        others: Mutex<u64>,
        /// The menu that is open: the how-manieth.
        open: Mutex<Option<u64>>,
        did: Mutex<Vec<String>>,
        input: Arc<RecordingInput>,
        escapes: Mutex<usize>,
        /// Nobody knows where the menu is on the screen.
        placeless: AtomicBool,
        /// A closed menu's item can still be read, as in GTK 4: where it was.
        keeps: AtomicBool,
        /// What a double click on the file brings to the front, so long after
        /// it. And when that was.
        opens: Mutex<Option<(Duration, AppContext)>>,
        opened: Mutex<Option<Instant>>,
    }

    const FILE: Rect = Rect::new(10.0, 10.0, 80.0, 20.0);
    const ITEM: Rect = Rect::new(50.0, 50.0, 100.0, 20.0);

    fn file_manager() -> AppContext {
        AppContext {
            bundle_id: Some("org.gnome.Nautilus".into()),
            window_title: Some("Documents".into()),
            ..app("Files", 7)
        }
    }

    impl Folder {
        fn new(items: [&'static str; 2]) -> Arc<Self> {
            Arc::new(Folder {
                file: Mutex::new("Old notes.txt"),
                items,
                others: Mutex::default(),
                open: Mutex::default(),
                did: Mutex::default(),
                input: Arc::default(),
                escapes: Mutex::default(),
                placeless: AtomicBool::default(),
                keeps: AtomicBool::default(),
                opens: Mutex::default(),
                opened: Mutex::default(),
            })
        }

        fn front(&self) -> AppContext {
            let opened = *self.opened.lock().unwrap();
            let opens = self.opens.lock().unwrap().clone();
            let there = opens.filter(|(after, _)| opened.is_some_and(|at| at.elapsed() >= *after));
            there.map_or_else(file_manager, |(_, app)| app)
        }

        fn menu(&self) -> Option<u64> {
            let escape = |p: &&Posted| matches!(p, Posted::Key { key, down: true, .. } if *key == Key::Named(NamedKey::Escape));
            let escapes = self.input.posted().iter().filter(escape).count();
            let mut open = self.open.lock().unwrap();
            if std::mem::replace(&mut *self.escapes.lock().unwrap(), escapes) != escapes {
                *open = None;
            }
            *open
        }

        fn show_menu(&self, of: &str) {
            let nth = self.did().iter().filter(|d| d.starts_with("menu")).count() as u64 + 1;
            self.did.lock().unwrap().push(format!("menu of {of}"));
            self.menu();
            *self.open.lock().unwrap() = Some(nth);
        }

        fn did(&self) -> Vec<String> {
            self.did.lock().unwrap().clone()
        }

        fn elements(&self) -> Vec<RawElement> {
            let mut all = vec![
                el(1, Role::Window, "Documents", None),
                el(2, Role::Cell, *self.file.lock().unwrap(), Some(0)),
                el(3, Role::Button, "More", Some(0)),
                el(4, Role::Button, "Refresh", Some(0)),
            ];
            all[1].frame = FILE;
            if let Some(n) = self.menu() {
                let name = self.items[usize::from(n > 1)];
                all.push(el(n * 100, Role::MenuItem, name, Some(0)));
                all[4].frame = ITEM;
            }
            let others = *self.others.lock().unwrap();
            all[1].selected = others > 0;
            all.extend((0..others).map(|i| RawElement {
                selected: true,
                ..el(50 + i, Role::Cell, "Thesis.txt", Some(0))
            }));
            all
        }

        fn engine(self: &Arc<Self>, gate: Arc<dyn ConfirmationGate>) -> Arc<Engine> {
            Engine::new(EngineParts {
                primary: self.clone(),
                primary_source: ElementSource::Ax,
                extra: Vec::new(),
                input: self.input.clone(),
                overlay: None,
                audio: None,
                capture: None,
                tools: None,
                grounder: None,
                decisions: None,
                gate,
                firewall: Firewall::default(),
                config: EngineConfig::default(),
            })
        }
    }

    impl PlatformAccessibility for Folder {
        fn name(&self) -> &'static str {
            "folder"
        }
        fn snapshot<'a>(&'a self, _: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
            let window = RawSnapshot {
                source: ElementSource::Ax,
                app: file_manager(),
                elements: self.elements(),
            };
            Box::pin(async move { Ok(vec![window]) })
        }
        fn read_live(&self, h: NativeHandle) -> PlatformFuture<'_, LiveElement> {
            let mut found = self.elements().into_iter().find(|e| e.handle == h);
            let closed = found.is_none() && self.keeps.load(Ordering::SeqCst);
            if closed && h.0 >= 100 {
                let name = self.items[usize::from(h.0 > 100)];
                let mut item = el(h.0, Role::MenuItem, name, Some(0));
                item.frame = ITEM;
                found = Some(item);
            }
            let placeless = closed || self.placeless.load(Ordering::SeqCst);
            let live = found.map(|e| LiveElement {
                placed: !placeless || e.role != Role::MenuItem,
                role: e.role,
                label: e.label,
                value: None,
                frame: e.frame,
                enabled: true,
                focused: false,
                secure: false,
                parent_label: None,
                autocomplete: None,
                input_type: None,
                by_keys: false,
                identity: e.identity,
                handle: h,
                app: file_manager(),
            });
            Box::pin(async move { live.ok_or(PlatformError::ElementGone) })
        }
        fn perform(&self, h: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()> {
            match (h.0, op) {
                (2, ElementOp::ShowMenu) => self.show_menu("the file"),
                (3, ElementOp::Press) => self.show_menu("More"),
                (4, ElementOp::Press) => self.did.lock().unwrap().push("refresh".into()),
                (2, ElementOp::Open) => *self.opened.lock().unwrap() = Some(Instant::now()),
                (h, op) => self.did.lock().unwrap().push(format!("{op:?} {h}")),
            }
            Box::pin(async { Ok(()) })
        }
        fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
            Box::pin(async { Ok(None) })
        }
        fn hit_test(&self, _: Point) -> PlatformFuture<'_, Option<LiveElement>> {
            Box::pin(async { Ok(None) })
        }
        fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
            let front = self.front();
            Box::pin(async { Ok(front) })
        }
    }

    /// Something happens while a person decides.
    struct Meanwhile<F>(F, crate::gate::ScriptedGate);

    impl<F: Fn() + Send + Sync> ConfirmationGate for Meanwhile<F> {
        fn request(&self, r: ConfirmationRequest) -> tokio::sync::oneshot::Receiver<HumanDecision> {
            (self.0)();
            self.1.request(r)
        }
    }

    fn right_click(label: &str) -> Action {
        click_on(Target::label(label), crate::action::MouseButton::Right, 1)
    }

    fn press(label: &str) -> Action {
        Action::Press {
            target: Target::label(label),
        }
    }

    async fn all_of(e: &Arc<Engine>, actions: Vec<Action>) -> BatchStatus {
        let batch = Batch {
            id: None,
            mode: ExecMode::Auto,
            actions,
        };
        e.run_batch(batch, None, None).await.status
    }

    /// The folder was looked at while the app for the file was starting, and
    /// a model said what is in the file without having seen it.
    #[tokio::test(start_paused = true)]
    async fn a_double_click_on_a_file_lasts_until_what_it_opens_is_in_front() {
        let ms = Duration::from_millis;
        let titled = |title: &str| AppContext {
            window_title: Some(title.into()),
            ..file_manager()
        };
        let limit = EngineConfig::default().app_activation_timeout;
        for (opens, count, lasts) in [
            (Some((ms(2_400), app("Text Editor", 9))), 2, ms(2_400)),
            // A folder: the same app, with another title.
            (Some((ms(0), titled("Trips"))), 2, ms(0)),
            // Nothing that anyone sees. It is not waited for without end, and
            // the step is done.
            (None, 2, limit),
            // A click selects it.
            (Some((ms(2_400), app("Text Editor", 9))), 1, ms(0)),
        ] {
            let desk = Folder::new(["Rename"; 2]);
            *desk.opens.lock().unwrap() = opens;
            let e = desk.engine(Arc::new(DenyAllGate));
            let file = Target::label("Old notes.txt");
            let click = click_on(file, crate::action::MouseButton::Left, count);
            let start = Instant::now();
            let status = all_of(&e, vec![click]).await;
            assert!(matches!(status, BatchStatus::Completed), "{status:?}");
            let took = start.elapsed();
            assert!(took >= lasts && took <= lasts + LOOK_AGAIN, "{took:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_menu_is_closed_for_the_review_and_opened_again_by_the_step_that_opened_it() {
        use crate::gate::{Scripted, ScriptedGate};
        const TRASH: [&str; 2] = ["Move to Trash"; 2];
        // Its own right-click, in the batch or in the one before, or a press
        // on what has a menu.
        let cases = [
            (None, "Old notes.txt", "the file", " for “Old notes.txt”"),
            (
                Some("Old notes.txt"),
                "",
                "the file",
                " for “Old notes.txt”",
            ),
            (None, "More", "More", ""),
        ];
        let kinds = [(false, false), (true, false), (false, true)].into_iter();
        for (kind, (first, then, of, about)) in kinds.flat_map(|k| cases.map(|c| (k, c))) {
            let desk = Folder::new(TRASH);
            let (placeless, keeps) = kind;
            desk.placeless.store(placeless, Ordering::SeqCst);
            desk.keeps.store(keeps, Ordering::SeqCst);
            let gate = Arc::new(ScriptedGate::new([Scripted::Approve]));
            let e = desk.engine(gate.clone());
            let opens = |what: &str| match what {
                "More" => press(what),
                file => right_click(file),
            };
            if let Some(what) = first {
                let status = all_of(&e, vec![opens(what)]).await;
                assert!(matches!(status, BatchStatus::Completed), "{status:?}");
            }
            e.observe().await.unwrap();
            let steps = Some(then).filter(|t| !t.is_empty()).map(opens);
            let steps = steps.into_iter().chain([press("Move to Trash")]).collect();
            let status = all_of(&e, steps).await;
            assert!(matches!(status, BatchStatus::Completed), "{status:?}");
            let menu = format!("menu of {of}");
            assert_eq!(desk.did(), [&*menu, &*menu, "Press 200"]);
            let asked = gate.requests();
            assert_eq!(asked.len(), 1);
            let summary = format!("Click menu item “Move to Trash”{about} in Files");
            assert_eq!(asked[0].summary, summary);
            // The menu was gone, so the card points at what it is about. And
            // it was closed once: another Escape is for what is under it.
            assert_ne!(asked[0].target_rect, Some(ITEM));
            assert_eq!(*desk.escapes.lock().unwrap(), 1, "{kind:?}");
            // One yes, one press: the next asks again.
            desk.show_menu("the file");
            let status = all_of(&e, vec![press("Move to Trash")]).await;
            assert!(matches!(status, BatchStatus::Denied { .. }), "{status:?}");
            assert_eq!(gate.requests().len(), 2);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_approval_is_void_where_the_menu_or_what_it_is_about_is_not_the_same_again() {
        use crate::gate::{Scripted, ScriptedGate};
        let steps = || vec![right_click("Old notes.txt"), press("Move to Trash")];
        // A no: the menu stays closed.
        let desk = Folder::new(["Move to Trash"; 2]);
        let e = desk.engine(Arc::new(DenyAllGate));
        let status = all_of(&e, steps()).await;
        assert!(matches!(status, BatchStatus::Denied { step: 1 }));
        assert_eq!((desk.did().len(), desk.menu()), (1, None));
        // The menu has another item now, or the file is another one.
        for (second, file, opened) in [
            ("Delete Permanently", "Old notes.txt", 2),
            ("Move to Trash", "Thesis.txt", 1),
        ] {
            let desk = Folder::new(["Move to Trash", second]);
            let there = desk.clone();
            let gate = Meanwhile(
                move || *there.file.lock().unwrap() = file,
                ScriptedGate::new([Scripted::Approve]),
            );
            let e = desk.engine(Arc::new(gate));
            let status = all_of(&e, steps()).await;
            let void = matches!(
                status,
                BatchStatus::Diverged {
                    step: 1,
                    error: StepError::ChangedDuringConfirmation
                }
            );
            assert!(void, "{status:?}");
            assert_eq!(desk.did(), vec!["menu of the file"; opened]);
        }
    }

    /// A menu's command is for all the files that are selected.
    #[tokio::test(start_paused = true)]
    async fn the_card_counts_the_files_a_menu_is_for_and_an_approval_is_for_those_alone() {
        use crate::gate::{Scripted, ScriptedGate};
        let steps = || vec![right_click("Old notes.txt"), press("Move to Trash")];
        for (others, about) in [(0, ""), (1, " and 1 more"), (2, " and 2 more")] {
            let desk = Folder::new(["Move to Trash"; 2]);
            *desk.others.lock().unwrap() = others;
            let gate = Arc::new(ScriptedGate::new([Scripted::Approve]));
            let status = all_of(&desk.engine(gate.clone()), steps()).await;
            assert!(matches!(status, BatchStatus::Completed), "{status:?}");
            let summary =
                format!("Click menu item “Move to Trash” for “Old notes.txt”{about} in Files");
            assert_eq!(gate.requests()[0].summary, summary);
        }
        // Another one is selected while the person decides, or no longer.
        for (before, after) in [(0, 1), (2, 3), (2, 0)] {
            let desk = Folder::new(["Move to Trash"; 2]);
            *desk.others.lock().unwrap() = before;
            let there = desk.clone();
            let gate = Meanwhile(
                move || *there.others.lock().unwrap() = after,
                ScriptedGate::new([Scripted::Approve]),
            );
            let status = all_of(&desk.engine(Arc::new(gate)), steps()).await;
            let void = matches!(
                status,
                BatchStatus::Diverged {
                    step: 1,
                    error: StepError::ChangedDuringConfirmation
                }
            );
            assert!(void, "{before} -> {after}: {status:?}");
            assert!(desk.did().iter().all(|d| d.starts_with("menu")));
        }
    }

    #[test]
    fn what_is_selected_with_a_file_is_found_by_its_row() {
        let sel = |id, role, parent| RawElement {
            selected: true,
            ..el(id, role, "", Some(parent))
        };
        let all = vec![
            el(1, Role::Window, "Documents", None),
            el(2, Role::List, "", Some(0)),
            sel(3, Role::Row, 1),
            el(4, Role::Cell, "a.txt", Some(2)),
            el(5, Role::StaticText, "a.txt", Some(3)),
            sel(6, Role::Row, 1),
            el(7, Role::Row, "c.txt", Some(1)),
            // The folder at the side that is open, and the view's tab.
            el(8, Role::List, "", Some(0)),
            sel(9, Role::Row, 7),
            sel(10, Role::Tab, 0),
        ];
        // By the row, a cell in it, or the name in that.
        for thing in [3, 4, 5] {
            assert_eq!(selected_along(&all, thing), [6], "{thing}");
        }
        // Not selected itself, the only one there, or not told apart.
        for thing in [7, 9, 10, 0, 99] {
            assert!(selected_along(&all, thing).is_empty(), "{thing}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_step_that_may_not_have_opened_the_menu_is_not_done_again() {
        use crate::gate::{Scripted, ScriptedGate};
        for (by_hand, steps, did) in [
            // The person opened it.
            (true, vec![], vec!["menu of the file", "Press 100"]),
            // It was open before the press.
            (
                true,
                vec![press("Refresh")],
                vec!["menu of the file", "refresh", "Press 100"],
            ),
            // No look at the screen tells which of the two opened it.
            (
                false,
                vec![press("Refresh"), press("More")],
                vec!["refresh", "menu of More", "Press 100"],
            ),
        ] {
            let desk = Folder::new(["Move to Trash"; 2]);
            let gate = Arc::new(ScriptedGate::new([Scripted::Approve]));
            let e = desk.engine(gate.clone());
            if by_hand {
                desk.show_menu("the file");
            }
            let steps = steps.into_iter().chain([press("Move to Trash")]);
            let status = all_of(&e, steps.collect()).await;
            assert!(matches!(status, BatchStatus::Completed), "{status:?}");
            assert_eq!(desk.did(), did);
            assert!(desk.input.posted().is_empty());
            assert_eq!(gate.requests()[0].target_rect, Some(ITEM));
        }
    }

    #[tokio::test]
    async fn a_press_with_the_pointer_is_judged_by_where_it_lands() {
        use crate::gate::{Scripted, ScriptedGate};
        let (desk, input) = files();
        // A person says yes to one of these.
        let gate = Arc::new(ScriptedGate::new([Scripted::Deny, Scripted::Approve]));
        let e = engine_of(&desk, &input, gate.clone());
        let press = |label: &str| Batch {
            id: None,
            mode: ExecMode::Auto,
            actions: vec![Action::Press {
                target: Target::label(label),
            }],
        };
        // “Delete” is in the middle of the toolbar.
        *desk.shows.lock().unwrap() = Some(5);
        e.observe().await.unwrap();
        let res = e.run_batch(press("Toolbar"), None, None).await;
        assert!(
            matches!(res.status, BatchStatus::Denied { step: 0 }),
            "{:?}",
            res.status
        );
        assert!(input.posted().is_empty(), "{:?}", input.posted());
        assert_eq!(gate.requests().len(), 1);
        // And one is asked about once, as the click that it becomes.
        e.observe().await.unwrap();
        let res = e.run_batch(press("Delete"), None, None).await;
        assert!(res.is_completed(), "{:?}", res.status);
        assert!(!input.posted().is_empty());
        let asked = gate.requests();
        assert_eq!(asked.len(), 2, "{asked:?}");
        assert!(matches!(asked[1].action, Action::Click { count: 1, .. }));
        assert_eq!(res.steps.len(), 1, "{:?}", res.steps);
    }

    #[tokio::test]
    async fn a_click_on_a_group_is_judged_as_the_button_in_its_middle() {
        let mail = RawSnapshot {
            source: ElementSource::Ax,
            app: app("Mail", 7),
            elements: vec![
                el(1, Role::Window, "New message", None),
                el(2, Role::Group, "Toolbar", Some(0)),
                el(3, Role::Button, "Send", Some(1)),
                el(4, Role::StaticText, "Now", Some(2)),
                el(5, Role::StaticText, "Draft", Some(1)),
            ],
        };
        let primary = Covering::new(vec![mail], 7);
        let input = Arc::new(RecordingInput::default());
        let e = Engine::new(EngineParts {
            primary: primary.clone(),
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
        let click = || Batch {
            id: None,
            mode: ExecMode::Drive,
            actions: vec![Action::Click {
                target: Target::label("Toolbar"),
                button: crate::action::MouseButton::Left,
                count: 1,
                modifiers: Vec::new(),
            }],
        };
        e.observe().await.unwrap();
        // The button itself, or the text on it, is in the middle.
        for shown in [3, 4] {
            *primary.shows.lock().unwrap() = Some(shown);
            let res = e.run_batch(click(), None, None).await;
            assert!(
                matches!(res.status, BatchStatus::Denied { step: 0 }),
                "{shown}: {:?}",
                res.status
            );
            assert!(res.steps[0].reason.contains("Send"), "{:?}", res.steps[0]);
        }
        assert!(input.posted().is_empty(), "{:?}", input.posted());
        // Nothing but the group and its text there: an ordinary click.
        for shown in [2, 5] {
            *primary.shows.lock().unwrap() = Some(shown);
            let res = e.run_batch(click(), None, None).await;
            assert!(res.is_completed(), "{shown}: {:?}", res.status);
        }
        assert!(!input.posted().is_empty());
    }

    /// Where the desktop does not tell where the browser is (Wayland), a
    /// page still tells what a click in it lands on. It says nothing of a
    /// place on the screen.
    #[tokio::test]
    async fn a_page_without_a_place_on_the_screen_is_judged_by_its_own() {
        let page = Covering::new(
            vec![RawSnapshot {
                source: ElementSource::Cdp,
                app: app("Browser", 7),
                elements: vec![
                    el(1, Role::Group, "Toolbar", None),
                    el(2, Role::Button, "Send", Some(0)),
                    el(3, Role::Group, "Pages", None),
                    el(4, Role::Button, "Next", Some(2)),
                ],
            }],
            7,
        );
        page.placeless.store(true, Ordering::SeqCst);
        let desk = Covering::new(vec![browser_ax(7)], 7);
        *desk.blind.lock().unwrap() = usize::MAX;
        let input = Arc::new(RecordingInput::default());
        let e = Engine::new(EngineParts {
            primary: desk,
            primary_source: ElementSource::Ax,
            extra: vec![(ElementSource::Cdp, page.clone())],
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
        for mode in [ExecMode::Background, ExecMode::Auto] {
            let press = |label: &str| {
                let target = Target::label(label);
                one(mode, Action::Press { target })
            };
            *page.shows.lock().unwrap() = Some(2);
            let res = e.run_batch(press("Toolbar"), None, None).await;
            let denied = matches!(res.status, BatchStatus::Denied { step: 0 });
            assert!(denied, "{mode:?}: {:?}", res.status);
            assert!(res.steps[0].reason.contains("Send"), "{:?}", res.steps[0]);
            *page.shows.lock().unwrap() = Some(4);
            let res = e.run_batch(press("Pages"), None, None).await;
            assert!(res.is_completed(), "{mode:?}: {:?}", res.status);
        }
        let pressed = [(4, ElementOp::Press), (4, ElementOp::Press)];
        assert_eq!(*page.done.lock().unwrap(), pressed);
        let bare = Action::Click {
            target: Target {
                point: Some(crate::action::PointSpec::Global { x: 10.0, y: 10.0 }),
                ..Target::default()
            },
            button: crate::action::MouseButton::Left,
            count: 1,
            modifiers: Vec::new(),
        };
        let res = e.run_batch(one(ExecMode::Auto, bare), None, None).await;
        let BatchStatus::Failed { error, .. } = &res.status else {
            panic!("{:?}", res.status);
        };
        assert!(error.to_string().contains("name the target"), "{error}");
        assert!(input.posted().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn text_after_a_click_waits_for_the_focus_to_arrive() {
        let sign_in = RawSnapshot {
            source: ElementSource::Ax,
            app: app("Notes", 7),
            elements: vec![
                el(1, Role::Window, "Sign in", None),
                el(2, Role::Button, "Cancel", Some(0)),
                el(3, Role::TextField, "Name", Some(0)),
                el(4, Role::SecureTextField, "Password", Some(0)),
            ],
        };
        // Clicks `label` with the pointer, and types. The app moves the
        // focus from the button to `then` only after that.
        let run = async |label: &str, shown: u64, then: Option<u64>| {
            let desk = Covering::new(vec![sign_in.clone()], 7);
            *desk.shows.lock().unwrap() = Some(shown);
            *desk.focus.lock().unwrap() = Some(2);
            let input = Arc::new(RecordingInput::default());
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
            let batch = Batch {
                id: None,
                mode: ExecMode::Drive,
                actions: vec![
                    Action::Click {
                        target: Target::label(label),
                        button: crate::action::MouseButton::Left,
                        count: 1,
                        modifiers: Vec::new(),
                    },
                    Action::Type {
                        text: "Ada L".into(),
                        clear_first: false,
                        target: None,
                    },
                ],
            };
            let running = tokio::spawn({
                let e = e.clone();
                async move { e.run_batch(batch, None, None).await }
            });
            while input.posted().is_empty() {
                tokio::task::yield_now().await;
            }
            *desk.focus.lock().unwrap() = then;
            e.router().ax_notification(
                ElementSource::Ax,
                crate::events::AxNotification::FocusedElementChanged,
                None,
                Some(7),
            );
            let res = running.await.unwrap();
            let typed = input.posted().iter().any(|p| matches!(p, Posted::Text(_)));
            (res.status, typed)
        };
        assert_eq!(
            run("Name", 3, Some(3)).await,
            (BatchStatus::Completed, true)
        );
        let denied = BatchStatus::Denied { step: 1 };
        assert_eq!(run("Password", 4, Some(4)).await, (denied.clone(), false));
        // An app that does not tell the focus: the field that was clicked
        // counts.
        assert_eq!(run("Password", 4, None).await, (denied, false));
        assert_eq!(run("Name", 3, None).await, (BatchStatus::Completed, true));
    }

    /// An app where each question for the focus finds it on the next of
    /// `focus`, and in the end on the last. The field 1 is gone.
    struct Refocusing {
        front: Mutex<AppContext>,
        focus: Mutex<std::collections::VecDeque<LiveElement>>,
        /// The window's default button.
        button: PlatformResult<Option<LiveElement>>,
        done: Mutex<Vec<(u64, ElementOp)>>,
        /// How long a key has to rest before it counts again.
        rests: Mutex<Duration>,
    }

    impl Refocusing {
        /// The fields that were written to, in turn.
        fn written(&self) -> Vec<u64> {
            self.done.lock().unwrap().iter().map(|d| d.0).collect()
        }
    }

    impl PlatformAccessibility for Refocusing {
        fn name(&self) -> &'static str {
            "refocusing"
        }
        fn snapshot<'a>(&'a self, _: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn read_live(&self, _: NativeHandle) -> PlatformFuture<'_, LiveElement> {
            Box::pin(async { Err(PlatformError::ElementGone) })
        }
        fn perform(&self, h: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()> {
            let r = match h.0 {
                1 => Err(PlatformError::ElementGone),
                h => {
                    self.done.lock().unwrap().push((h, op));
                    Ok(())
                }
            };
            Box::pin(async { r })
        }
        fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
            let mut focus = self.focus.lock().unwrap();
            let next = match focus.len() {
                1 => focus.front().cloned(),
                _ => focus.pop_front(),
            };
            Box::pin(async { Ok(next) })
        }
        fn default_button(
            &self,
            _: Option<NativeHandle>,
            _: Option<i32>,
        ) -> PlatformFuture<'_, Option<LiveElement>> {
            Box::pin(async { self.button.clone() })
        }
        fn hit_test(&self, _: Point) -> PlatformFuture<'_, Option<LiveElement>> {
            Box::pin(async { Ok(None) })
        }
        fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
            let front = self.front.lock().unwrap().clone();
            Box::pin(async { Ok(front) })
        }
        fn key_rests(&self) -> PlatformFuture<'_, Duration> {
            let rests = *self.rests.lock().unwrap();
            Box::pin(async move { Ok(rests) })
        }
    }

    /// KDE's calculator loses a digit that comes again too soon.
    #[tokio::test(start_paused = true)]
    async fn a_key_comes_again_once_the_app_can_take_it() {
        for (rests, takes) in [(0, 0), (130, 260)] {
            let (e, desk, input) = refocusing(vec![(3, Role::Other("display".into()))], None);
            *desk.rests.lock().unwrap() = Duration::from_millis(rests);
            let sum = Action::Type {
                text: "121*31".into(),
                clear_first: false,
                target: None,
            };
            let batch = Batch {
                id: None,
                mode: ExecMode::Drive,
                actions: vec![sum],
            };
            let run = {
                let e = e.clone();
                tokio::spawn(async move { e.run_batch(batch, None, None).await })
            };
            let start = Instant::now();
            let typed = |p: &Posted| matches!(p, Posted::Text(_));
            while input.posted().iter().filter(|p| typed(p)).count() < 6 {
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "{:?}",
                    input.posted()
                );
                tokio::time::sleep_until(Instant::now() + Duration::from_millis(1)).await;
            }
            let took = start.elapsed().as_millis() as u64;
            assert!((takes..takes + 60).contains(&took), "{took} ms");
            run.abort();
        }
    }

    /// Types "hi" while the focus is on each of `focus` in turn: what came
    /// of it, and the fields that were written to.
    async fn type_while_focus_moves(focus: Vec<(u64, Role)>) -> (BatchResult, Vec<u64>) {
        let hi = Action::Type {
            text: "hi".into(),
            clear_first: false,
            target: None,
        };
        let (res, done, posted) = act_while_focus_moves(focus, None, hi).await;
        assert!(posted.is_empty(), "{posted:?}");
        (res, done)
    }

    /// Does `action` while the focus is on each of `focus` in turn, in a
    /// window with the default button `button`: what came of it, the fields
    /// that were written to, and the input that was sent.
    async fn act_while_focus_moves(
        focus: Vec<(u64, Role)>,
        button: Option<&str>,
        action: Action,
    ) -> (BatchResult, Vec<u64>, Vec<Posted>) {
        let (e, desk, input) = refocusing(focus, button);
        let batch = Batch {
            id: None,
            mode: ExecMode::Background,
            actions: vec![action],
        };
        let res = e.run_batch(batch, None, None).await;
        assert_eq!(res.steps.len(), 1, "{:?}", res.steps);
        (res, desk.written(), input.posted())
    }

    /// What has the focus: `id`, a `role`.
    fn holder((id, role): (u64, Role)) -> LiveElement {
        LiveElement {
            secure: role == Role::SecureTextField,
            label: role.as_str().into(),
            role,
            value: None,
            frame: Rect::new(0.0, 0.0, 10.0, 10.0),
            placed: true,
            enabled: true,
            focused: true,
            parent_label: None,
            autocomplete: None,
            input_type: None,
            by_keys: false,
            identity: id,
            handle: NativeHandle(id),
            app: app("Notes", 7),
        }
    }

    /// Instead of a default button: the app does not say which one it is.
    const HANGS: &str = "Notes does not answer";

    /// An engine for a [`Refocusing`] app.
    fn refocusing(
        focus: Vec<(u64, Role)>,
        button: Option<&str>,
    ) -> (Arc<Engine>, Arc<Refocusing>, Arc<RecordingInput>) {
        refocusing_with(focus, button, Arc::new(DenyAllGate))
    }

    fn refocusing_with(
        focus: Vec<(u64, Role)>,
        button: Option<&str>,
        gate: Arc<dyn ConfirmationGate>,
    ) -> (Arc<Engine>, Arc<Refocusing>, Arc<RecordingInput>) {
        let button = button.map(|label| LiveElement {
            label: label.into(),
            ..holder((9, Role::Button))
        });
        let desk = Arc::new(Refocusing {
            front: Mutex::new(app("Notes", 7)),
            focus: Mutex::new(focus.into_iter().map(holder).collect()),
            button: match button {
                Some(b) if b.label == HANGS => Err(PlatformError::Timeout(HANGS.into())),
                button => Ok(button),
            },
            done: Mutex::default(),
            rests: Mutex::default(),
        });
        let input = Arc::new(RecordingInput::default());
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
            gate,
            firewall: Firewall::default(),
            config: EngineConfig::default(),
        });
        (e, desk, input)
    }

    #[tokio::test]
    async fn text_goes_to_the_field_that_took_the_place_of_the_focused_one() {
        let area = |id| (id, Role::TextArea);
        let (res, typed) = type_while_focus_moves(vec![area(1), area(1), area(2)]).await;
        assert!(res.is_completed(), "{:?}", res.status);
        assert_eq!(typed, [2]);
        // It is gone, and nothing takes its place.
        let (res, typed) = type_while_focus_moves(vec![area(1)]).await;
        let gone = StepError::Platform(PlatformError::ElementGone);
        assert_eq!(
            res.status,
            BatchStatus::Diverged {
                step: 0,
                error: gone
            }
        );
        assert!(typed.is_empty(), "{typed:?}");
    }

    #[tokio::test]
    async fn text_is_judged_for_the_field_that_gets_it() {
        // The focus jumps to a password field just before the keys.
        let password = (3, Role::SecureTextField);
        let (res, typed) =
            type_while_focus_moves(vec![(2, Role::TextArea), password.clone(), password]).await;
        assert_eq!(res.status, BatchStatus::Denied { step: 0 });
        assert!(typed.is_empty(), "{typed:?}");
        // It never comes to rest.
        let restless = vec![(2, Role::TextArea), (4, Role::TextField)].into_iter();
        let (res, typed) = type_while_focus_moves(restless.cycle().take(8).collect()).await;
        assert!(
            matches!(
                &res.status,
                BatchStatus::Diverged {
                    error: StepError::Shifted(_),
                    ..
                }
            ),
            "{:?}",
            res.status
        );
        assert!(typed.is_empty(), "{typed:?}");
    }

    #[tokio::test]
    async fn words_are_not_typed_into_a_button() {
        let text = |text: &str| Action::Type {
            text: text.into(),
            clear_first: false,
            target: None,
        };
        let on = async |role: Role, t: &str| {
            let (res, _, posted) = act_while_focus_moves(vec![(3, role)], None, text(t)).await;
            (res.status, posted.len())
        };
        // A space would press it: "No", in a dialog that nobody expected.
        let (status, sent) = on(Role::Button, "Buy milk").await;
        let BatchStatus::Diverged { step: 0, error } = status else {
            panic!("{status:?}")
        };
        assert_eq!(error.kind(), "no_text_field");
        assert_eq!(
            error.to_string(),
            "the button \"button\" takes no text: put the focus in a text field first"
        );
        assert_eq!(sent, 0);
        // Digits may be for the window: a calculator's.
        assert_eq!(on(Role::Button, "7*6=").await.0, BatchStatus::Completed);
        // A pop-up button finds an item by its name.
        let (status, _) = on(Role::PopUpButton, "California").await;
        assert_eq!(status, BatchStatus::Completed);
    }

    /// "All" in a list are its things, and Delete is for them then.
    #[tokio::test]
    async fn only_a_field_is_cleared() {
        let type_over = Action::Type {
            text: "Summer".into(),
            clear_first: true,
            target: None,
        };
        for role in [Role::List, Role::Table, Role::Row, Role::Cell, Role::Image] {
            let on = vec![(3, role)];
            let (res, done, posted) = act_while_focus_moves(on, None, type_over.clone()).await;
            let BatchStatus::Diverged { step: 0, error } = res.status else {
                panic!("{:?}", res.status)
            };
            assert_eq!(error.kind(), "no_text_field");
            assert!(done.is_empty() && posted.is_empty(), "{done:?} {posted:?}");
        }
        // What it is cannot be told: a person says whether.
        let on = vec![(3, Role::Group)];
        let (res, done, posted) = act_while_focus_moves(on, None, type_over.clone()).await;
        assert_eq!(res.status, BatchStatus::Denied { step: 0 });
        assert!(done.is_empty() && posted.is_empty(), "{done:?} {posted:?}");
        // The step before opens a box to type the new name in, which is not
        // there at once.
        let rename = Action::Key {
            combo: "F2".parse().unwrap(),
            target: None,
        };
        let (e, desk, input) = refocusing(vec![(3, Role::Cell)], None);
        let batch = Batch {
            id: None,
            mode: ExecMode::Background,
            actions: vec![rename, type_over],
        };
        let running = tokio::spawn({
            let e = e.clone();
            async move { e.run_batch(batch, None, None).await }
        });
        while input.posted().is_empty() {
            tokio::task::yield_now().await;
        }
        *desk.focus.lock().unwrap() = [holder((4, Role::TextField))].into();
        e.router().ax_notification(
            ElementSource::Ax,
            crate::events::AxNotification::FocusedElementChanged,
            None,
            Some(7),
        );
        let res = running.await.unwrap();
        assert!(res.is_completed(), "{:?}", res.status);
        assert_eq!(desk.written(), [4, 4], "cleared, and written to");
    }

    /// A window that has just opened puts the focus in its field a moment
    /// later. Text waits for that, or it would be lost, or go into the old
    /// window.
    #[tokio::test(start_paused = true)]
    async fn text_waits_for_the_field_of_a_window_that_opens() {
        let desktop = || Role::Other(Role::DESKTOP.into());
        // What has the focus first, whether it is cleared, and whether the
        // text waits.
        for (first, clear_first, waits) in [
            (Some(desktop()), true, true),
            (Some(Role::Dialog), true, true),
            (Some(Role::Cell), true, true),
            (None, true, true),
            (Some(desktop()), false, true),
            (Some(Role::Button), false, true),
            (Some(Role::Dialog), false, true),
            (None, false, false),
            (Some(Role::TextArea), true, true),
            (Some(Role::TextArea), false, true),
        ] {
            for comes in [true, false] {
                let case = format!("{first:?} {clear_first} {comes}");
                let (e, desk, _input) = refocusing(vec![(4, Role::TextField)], None);
                let focus = |on: Option<(u64, Role)>| {
                    *desk.focus.lock().unwrap() = on.map(holder).into_iter().collect();
                };
                focus(first.clone().map(|role| (3, role)));
                let opens = Action::Key {
                    combo: "ctrl+shift+s".parse().unwrap(),
                    target: None,
                };
                let name = Action::Type {
                    text: "note 7.txt".into(),
                    clear_first,
                    target: None,
                };
                let batch = Batch {
                    id: None,
                    mode: ExecMode::Drive,
                    actions: vec![opens, name],
                };
                let started = Instant::now();
                // Nothing says that the focus has moved.
                let arrives = async {
                    tokio::time::sleep_until(started + FIELD_COMES_WITHIN / 2).await;
                    if comes {
                        focus(Some((4, Role::TextField)));
                    }
                };
                let (res, ()) = tokio::join!(e.run_batch(batch, None, None), arrives);
                let took = Duration::from_micros(res.steps[1].elapsed_us);
                let ends = match (comes, clear_first, &first) {
                    (true, ..) | (.., Some(Role::TextArea)) => "Completed",
                    (_, false, None | Some(Role::Dialog)) => "Completed",
                    // A list, a button and the desktop take no text. Of
                    // anything else a person says whether it is one.
                    (_, false, _) | (.., Some(Role::Cell)) => "Diverged",
                    (.., Some(role)) if role.is_desktop() => "Diverged",
                    _ => "Denied",
                };
                let status = format!("{:?}", res.status);
                assert!(status.starts_with(ends), "{case}: {status}");
                let (least, most) = match (waits, comes) {
                    (false, _) => (Duration::ZERO, LOOK_AGAIN),
                    (_, true) => (FIELD_COMES_WITHIN / 2, FIELD_COMES_WITHIN / 2 + LOOK_AGAIN),
                    _ => (FIELD_COMES_WITHIN, FIELD_COMES_WITHIN + LOOK_AGAIN),
                };
                assert!((least..=most).contains(&took), "{case}: {took:?}");
            }
        }
    }

    /// A model wrote a part of a list where all of it was, and saved that.
    #[tokio::test]
    async fn a_text_is_not_lost_without_a_question() {
        let list = "passport\ncharger\nsocks\nsun cream";
        let run = async |app: AppContext, role: Role, has: &str, steps: &[Action]| {
            let mut field = el(2, role, "Text", Some(0));
            field.value = Some(has.into());
            let window = RawSnapshot {
                source: ElementSource::Ax,
                app,
                elements: vec![
                    el(1, Role::Window, "Packing", None),
                    field,
                    el(3, Role::Button, "Bold", Some(0)),
                    el(4, Role::MenuItem, "Select All", Some(0)),
                ],
            };
            let desk = Covering::new(vec![window], 7);
            *desk.focus.lock().unwrap() = Some(2);
            let input = Arc::new(RecordingInput::default());
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            // Each in a batch of its own, as a model plans them.
            for (i, step) in steps.iter().enumerate() {
                e.observe().await.unwrap();
                let status = all_of(&e, vec![step.clone()]).await;
                match status {
                    BatchStatus::Completed => {}
                    BatchStatus::Denied { .. } => return Some(i),
                    s => panic!("{step:?}: {s:?}"),
                }
            }
            None
        };
        let set = |value: &str| Action::SetValue {
            target: Target::label("Text"),
            value: value.into(),
        };
        let types = |text: &str, clear_first| Action::Type {
            text: text.into(),
            clear_first,
            target: None,
        };
        let key = |combo: &str| Action::Key {
            combo: combo.parse().unwrap(),
            target: None,
        };
        let less = list.replace("socks\n", "");
        for (steps, asks) in [
            (vec![set("socks")], Some(0)),
            (vec![set("")], Some(0)),
            (vec![set(&less)], None),
            (vec![types("socks", true)], Some(0)),
            (vec![types("socks", false)], None),
            (vec![key("ctrl+a"), types("\nsocks", false)], Some(1)),
            (vec![key("ctrl+a"), types(&less, false)], None),
            (vec![key("ctrl+a"), key("Delete")], Some(1)),
            (vec![key("ctrl+a"), key("ctrl+c"), key("ctrl+x")], Some(2)),
            (vec![key("ctrl+a"), press("Bold"), key("Return")], Some(2)),
            (vec![press("Select All"), types("socks", false)], Some(1)),
            (
                vec![key("ctrl+End"), key("ctrl+shift+Home"), key("Delete")],
                Some(2),
            ),
            (vec![key("ctrl+a"), key("End"), types("hat", false)], None),
            (
                vec![key("ctrl+a"), press("Text"), types("hat", false)],
                None,
            ),
            (vec![key("Delete")], None),
            (
                vec![key("ctrl+a"), key("Escape"), types("hat", false)],
                Some(2),
            ),
        ] {
            for role in [Role::TextArea, Role::TextField] {
                let editor = app("Editor", 7);
                assert_eq!(run(editor, role, list, &steps).await, asks, "{steps:?}");
            }
            // In a field of one line, that is what is wanted.
            let editor = app("Editor", 7);
            let one = run(editor, Role::TextField, "Packing list", &steps).await;
            assert_eq!(one, None, "{steps:?}");
        }
        // Some editors have an element for each paragraph.
        let paragraph = "It rained all day.";
        for (steps, asks) in [
            (vec![key("ctrl+a"), types("socks", false)], Some(1)),
            (vec![types("socks", true)], Some(0)),
            (vec![types("socks", false)], None),
        ] {
            let editor = app("Editor", 7);
            let all = run(editor, Role::StaticText, paragraph, &steps).await;
            assert_eq!(all, asks, "{steps:?}");
        }
    }

    /// The keys for "select all" do something else in this app, so that the
    /// Delete key takes away only what was selected in the field.
    #[tokio::test(start_paused = true)]
    async fn a_field_that_keeps_its_text_is_emptied_another_way() {
        for (left, takes) in [(".txt", true), ("", true), (" ", true), (".txt", false)] {
            let mut name = el(3, Role::TextField, "Name", Some(0));
            name.value = Some(left.into());
            let window = RawSnapshot {
                source: ElementSource::Ax,
                app: app("Files", 7),
                elements: vec![el(1, Role::Window, "Rename", None), name],
            };
            let desk = Covering::new(vec![window], 7);
            *desk.focus.lock().unwrap() = Some(3);
            let empty = (3, ElementOp::SetValue(String::new()));
            if !takes {
                desk.refuses.lock().unwrap().push(empty.clone());
            }
            let input = Arc::new(RecordingInput::default());
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            let type_over = Action::Type {
                text: "Summer.txt".into(),
                clear_first: true,
                target: None,
            };
            let res = e.run_batch(one(ExecMode::Drive, type_over), None, None);
            let res = res.await;
            assert!(res.is_completed(), "{left:?}: {:?}", res.status);
            let done = desk.done.lock().unwrap().clone();
            let emptied = if left == ".txt" { vec![empty] } else { vec![] };
            assert_eq!(done, emptied, "{left:?}");
            let posted = input.posted();
            let keys = posted.iter().filter_map(|p| match p {
                Posted::Key { key, down, .. } => Some((*key, *down)),
                _ => None,
            });
            // Command and A, a Mac's own way to say it, would open something
            // of the desktop elsewhere.
            let [ctrl, a] = [Key::Modifier(Modifier::Control), Key::Char('a')];
            let all = [(ctrl, true), (a, true), (a, false), (ctrl, false)];
            assert_eq!(keys.take(4).collect::<Vec<_>>(), all);
            let typed = posted.iter().filter_map(|p| match p {
                Posted::Text(letter) => Some(letter.as_str()),
                _ => None,
            });
            assert_eq!(typed.collect::<String>(), "Summer.txt");
        }
    }

    /// A keyboard as on Wayland, whose layout has no “é”: that letter would
    /// be lost. It counts how often it was put back.
    #[derive(Default)]
    struct NoAccents(RecordingInput, AtomicU64);

    impl PlatformInput for NoAccents {
        fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> PlatformResult<()> {
            self.0.post_key(key, down, dest)
        }
        fn post_text(&self, text: &str, dest: KeyDest) -> PlatformResult<()> {
            self.0.post_text(&text.replace('é', ""), dest)
        }
        fn post_mouse(&self, ev: crate::platform::MouseEvent) -> PlatformResult<()> {
            self.0.post_mouse(ev)
        }
        fn post_scroll(&self, at: Point, dx: i32, dy: i32) -> PlatformResult<()> {
            self.0.post_scroll(at, dx, dy)
        }
        fn cursor_position(&self) -> PlatformResult<Point> {
            self.0.cursor_position()
        }
        fn types_exactly(&self) -> bool {
            false
        }
        fn has_no_key_for(&self, text: &str) -> Option<char> {
            text.chars().find(|c| *c == 'é')
        }
        fn put_back(&self) -> PlatformFuture<'_, ()> {
            Box::pin(async {
                // Whatever is held is let go before.
                assert!(self.0.os_held_keys().is_empty());
                self.1.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }
    }

    /// A keyboard with one spare key, for an app that is slow: it has to catch
    /// up before the next letter without a key of its own. Its waits can be
    /// made to end in another way.
    #[derive(Default)]
    struct OneSpare {
        keys: RecordingInput,
        behind: AtomicBool,
        waits: AtomicU64,
        hangs: AtomicBool,
        stops: Mutex<Option<BatchCancel>>,
    }

    impl OneSpare {
        fn press(&self, lacks: bool) -> PlatformResult<()> {
            match lacks && self.behind.swap(lacks, Ordering::SeqCst) {
                true => Err(PlatformError::Behind),
                false => Ok(()),
            }
        }
    }

    impl PlatformInput for OneSpare {
        fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> PlatformResult<()> {
            self.press(down && matches!(key, Key::Char(c) if !c.is_ascii()))?;
            self.keys.post_key(key, down, dest)
        }
        fn post_text(&self, text: &str, dest: KeyDest) -> PlatformResult<()> {
            self.press(!text.is_ascii())?;
            self.keys.post_text(text, dest)
        }
        fn post_mouse(&self, ev: crate::platform::MouseEvent) -> PlatformResult<()> {
            self.keys.post_mouse(ev)
        }
        fn post_scroll(&self, at: Point, dx: i32, dy: i32) -> PlatformResult<()> {
            self.keys.post_scroll(at, dx, dy)
        }
        fn cursor_position(&self) -> PlatformResult<Point> {
            self.keys.cursor_position()
        }
        fn caught_up(&self) -> PlatformFuture<'_, ()> {
            Box::pin(async {
                self.waits.fetch_add(1, Ordering::SeqCst);
                // Nothing is held while it waits.
                assert!(self.keys.os_held_keys().is_empty());
                let stop = self.stops.lock().unwrap().take();
                if let Some(stop) = stop {
                    stop.cancel(AbortCause::ClientRequest);
                    std::future::pending::<()>().await;
                }
                if self.hangs.load(Ordering::SeqCst) {
                    return Err(PlatformError::Behind);
                }
                self.behind.store(false, Ordering::SeqCst);
                Ok(())
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_app_that_is_behind_gets_time() {
        let window = RawSnapshot {
            source: ElementSource::Ax,
            app: app("Notes", 7),
            elements: vec![el(1, Role::Window, "Note", None)],
        };
        let desk = Covering::new(vec![window], 7);
        let input = Arc::new(OneSpare::default());
        let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
        let run = async |text: &str, stop: BatchCancel| {
            input.behind.store(false, Ordering::SeqCst);
            input.waits.store(0, Ordering::SeqCst);
            let write = Action::Type {
                text: text.into(),
                clear_first: false,
                target: None,
            };
            let ctrl = Modifiers::from_list(&[Modifier::Control]);
            let combo = KeyCombo::new(ctrl, Key::Char('ö'));
            let press = Action::Key {
                combo,
                target: None,
            };
            let mut batch = one(ExecMode::Drive, write);
            batch.actions.push(press);
            let res = e.run_batch_with(batch, None, None, stop).await;
            let typed = input.keys.posted().into_iter().filter_map(|p| match p {
                Posted::Text(t) => Some(t),
                Posted::Key {
                    key: Key::Char(c),
                    down: true,
                    ..
                } => Some(format!("[{c}]")),
                _ => None,
            });
            let typed = typed.collect::<String>();
            input.keys.log.lock().unwrap().clear();
            let error = match res.status {
                BatchStatus::Completed => String::new(),
                BatchStatus::Failed { error, .. } => error.to_string(),
                other => format!("{other:?}"),
            };
            (typed, input.waits.load(Ordering::SeqCst), error)
        };
        let ends = |s: &str| s.to_string();
        let typed = run("aübäc", BatchCancel::new()).await;
        assert_eq!(typed, (ends("aübäc[ö]"), 2, ends("")));
        // It does not come to it.
        input.hangs.store(true, Ordering::SeqCst);
        let typed = run("aübäc", BatchCancel::new()).await;
        let slow = PlatformError::Behind.to_string();
        assert_eq!((typed.0.as_str(), typed.1), ("aüb", 1));
        assert!(typed.2.contains(&slow), "{typed:?}");
        // A stop does not wait for it.
        let stop = BatchCancel::new();
        *input.stops.lock().unwrap() = Some(stop.clone());
        let typed = run("aübäc", stop).await;
        assert_eq!((typed.0.as_str(), typed.1), ("aüb", 1));
        assert!(typed.2.contains("ClientRequest"), "{typed:?}");
    }

    /// A field like that of Windows 11's Notepad. It comes to a key a moment
    /// after it got it, and asks only then which others are down.
    #[derive(Default)]
    struct ComesLate {
        keys: RecordingInput,
        /// When it got each key, and when each was let go.
        got: Mutex<Vec<(Instant, Key, bool)>>,
    }

    impl ComesLate {
        const WITHIN: Duration = Duration::from_millis(50);

        /// When it has come to all it has.
        fn by(&self) -> Option<Instant> {
            let got = self.got.lock().unwrap();
            let last = got
                .iter()
                .rfind(|(_, k, down)| *down && !matches!(k, Key::Modifier(_)));
            last.map(|(at, ..)| *at + Self::WITHIN)
        }
    }

    impl PlatformInput for ComesLate {
        fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> PlatformResult<()> {
            if down && self.by().is_some_and(|by| Instant::now() < by) {
                return Err(PlatformError::Behind);
            }
            self.got.lock().unwrap().push((Instant::now(), key, down));
            self.keys.post_key(key, down, dest)
        }
        fn post_text(&self, text: &str, dest: KeyDest) -> PlatformResult<()> {
            self.keys.post_text(text, dest)
        }
        fn post_mouse(&self, ev: crate::platform::MouseEvent) -> PlatformResult<()> {
            self.keys.post_mouse(ev)
        }
        fn post_scroll(&self, at: Point, dx: i32, dy: i32) -> PlatformResult<()> {
            self.keys.post_scroll(at, dx, dy)
        }
        fn cursor_position(&self) -> PlatformResult<Point> {
            self.keys.cursor_position()
        }
        fn types_exactly(&self) -> bool {
            false
        }
        fn shortcut_lasts(&self) -> Duration {
            Self::WITHIN
        }
        fn caught_up(&self) -> PlatformFuture<'_, ()> {
            Box::pin(async {
                if let Some(by) = self.by() {
                    tokio::time::sleep_until(by).await;
                }
                Ok(())
            })
        }
    }

    /// Text that is put into a field at once does not come before the keys
    /// that were pressed before it.
    #[tokio::test(start_paused = true)]
    async fn text_does_not_overtake_keys() {
        for mode in [ExecMode::Drive, ExecMode::Auto] {
            let window = RawSnapshot {
                source: ElementSource::Ax,
                app: app("Notepad", 7),
                elements: vec![
                    el(1, Role::Window, "Untitled", None),
                    el(3, Role::TextArea, "Text editor", Some(0)),
                ],
            };
            let desk = Covering::new(vec![window], 7);
            *desk.focus.lock().unwrap() = Some(3);
            // Pressing a key takes no time here. So what is begun in the same
            // moment comes after it.
            *desk.takes.lock().unwrap() = Duration::from_millis(1);
            let input = Arc::new(ComesLate::default());
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            let key = |combo: &str| Action::Key {
                combo: combo.parse().unwrap(),
                target: None,
            };
            let text = |text: &str, clear_first| Action::Type {
                text: text.into(),
                clear_first,
                target: None,
            };
            let mut batch = one(mode, key("ctrl+End"));
            batch.actions.extend([
                text("milk\neggs\n\n", false),
                text("bread", false),
                key("Left"),
                text("jam", true),
                key("Return"),
                Action::SetValue {
                    target: Target::label("Text editor"),
                    value: "all".into(),
                },
            ]);
            let res = e.run_batch(batch, None, None).await;
            assert!(res.is_completed(), "{mode:?}: {:?}", res.status);
            let insert = |t: &str| (3, ElementOp::InsertText(t.into()));
            let given = [
                insert("milk\neggs"),
                insert("bread"),
                (3, ElementOp::SetValue(String::new())),
                insert("jam"),
                (3, ElementOp::SetValue("all".into())),
            ];
            assert_eq!(*desk.done.lock().unwrap(), given, "{mode:?}");
            let got = input.got.lock().unwrap().clone();
            let modifier = |k: &Key| matches!(k, Key::Modifier(_));
            let keys = got.iter().filter(|(_, k, down)| *down && !modifier(k));
            let keys: Vec<Instant> = keys.map(|(at, ..)| *at).collect();
            assert_eq!(keys.len(), 5, "{got:?}");
            // It came to each key before the next, and before other text.
            let texts = desk.begun.lock().unwrap().clone();
            for (i, key) in keys.iter().enumerate() {
                let by = *key + ComesLate::WITHIN;
                assert!(keys.get(i + 1).is_none_or(|next| *next >= by));
                let early = texts.iter().filter(|text| *key <= **text && **text < by);
                assert_eq!(early.count(), 0, "{mode:?}: key {i} {got:?} {texts:?}");
            }
            // Ctrl was down until then too.
            let ctrl = got.iter().filter(|(_, k, _)| modifier(k));
            let ctrl: Vec<Instant> = ctrl.map(|(at, ..)| *at).collect();
            assert!(ctrl[1] >= ctrl[0] + ComesLate::WITHIN, "{got:?}");
        }
    }

    /// What was changed on the keyboard for a batch does not stay so, however
    /// it ends.
    #[tokio::test(start_paused = true)]
    async fn the_keyboard_is_put_back_after_each_batch() {
        let window = RawSnapshot {
            source: ElementSource::Ax,
            app: app("Notes", 7),
            elements: vec![el(1, Role::Window, "Note", None)],
        };
        let desk = Covering::new(vec![window], 7);
        let input = Arc::new(NoAccents::default());
        let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
        for (text, ends_well) in [("Cafe", true), ("Café", false)] {
            let write = Action::Type {
                text: text.into(),
                clear_first: false,
                target: None,
            };
            let res = e.run_batch(one(ExecMode::Drive, write), None, None).await;
            assert_eq!(res.status == BatchStatus::Completed, ends_well, "{text}");
        }
        assert_eq!(input.1.load(Ordering::SeqCst), 2);
    }

    /// Text goes in another way where keys lose some of it. Where only keys
    /// work, such a text is refused before anything is pressed.
    #[tokio::test(start_paused = true)]
    async fn no_letter_is_lost_without_a_word() {
        let insert = |t: &str| ElementOp::InsertText(t.into());
        let empty = ElementOp::SetValue(String::new());
        let (line, lines) = (false, true);
        // Whether the field takes text by itself, and what it is given then.
        let cases = [
            (line, true, "Café", vec![insert("Café")], ""),
            (lines, true, "Café\r\nü\n", vec![insert("Café\nü")], "\n"),
            (line, true, "a\né", vec![insert("a")], "refused"),
            (line, false, "Café", vec![], "refused"),
            (lines, false, "a\n\né", vec![], "refused"),
            (line, false, "Cafe", vec![], "⌫Cafe"),
        ];
        for (many, takes, text, given, typed) in cases {
            for mode in [ExecMode::Drive, ExecMode::Auto] {
                let role = if many {
                    Role::TextArea
                } else {
                    Role::TextField
                };
                let case = format!("{text:?} into a {role:?}, {mode:?}");
                let window = RawSnapshot {
                    source: ElementSource::Ax,
                    app: app("Notes", 7),
                    elements: vec![
                        el(1, Role::Window, "Note", None),
                        el(3, role, "Text", Some(0)),
                    ],
                };
                let desk = Covering::new(vec![window], 7);
                *desk.focus.lock().unwrap() = Some(3);
                if !takes {
                    let whole = insert(text.trim_end());
                    let no = [empty.clone(), insert("a"), whole].map(|op| (3, op));
                    desk.refuses.lock().unwrap().extend(no);
                }
                let input = Arc::new(NoAccents::default());
                let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
                let write = Action::Type {
                    text: text.into(),
                    clear_first: true,
                    target: None,
                };
                let res = e.run_batch(one(mode, write), None, None).await;
                let case = format!("{case}: {:?}", res.status);
                let letters = input.0.posted().into_iter().filter_map(|p| match p {
                    Posted::Text(t) => Some(t),
                    Posted::Key { key, down, .. } => match key {
                        Key::Named(NamedKey::Return) if down => Some("\n".into()),
                        Key::Named(NamedKey::Delete) if down => Some("⌫".into()),
                        _ => None,
                    },
                    _ => None,
                });
                let letters: String = letters.collect();
                match (typed, &res.status) {
                    ("refused", BatchStatus::Failed { error, .. }) => {
                        assert!(error.to_string().contains("“é”"), "{case}");
                        // What went in on its own stays.
                        assert_eq!(letters, if takes { "\n" } else { "" }, "{case}");
                    }
                    (_, BatchStatus::Completed) => assert_eq!(letters, typed, "{case}"),
                    _ => panic!("{case}"),
                }
                if takes {
                    let done = desk.done.lock().unwrap();
                    let ops = done.iter().map(|(_, op)| op.clone());
                    let want = std::iter::once(empty.clone()).chain(given.clone());
                    assert_eq!(ops.collect::<Vec<_>>(), want.collect::<Vec<_>>(), "{case}");
                }
            }
        }
    }

    /// Pages of Safari and Chrome drop what is put into them, and focus a
    /// field only some time after they are asked to: until then, the one that
    /// had the focus would get the keys.
    #[tokio::test(start_paused = true)]
    async fn a_page_gets_its_text_by_keys_once_the_field_has_the_focus() {
        let mut elements = vec![
            el(1, Role::Window, "Sign up", None),
            el(3, Role::TextField, "Name", Some(0)),
            el(4, Role::TextField, "City", Some(0)),
        ];
        elements[2].value = Some("Rome".into());
        elements[2].frame = Rect::new(0.0, 40.0, 10.0, 10.0);
        let window = RawSnapshot {
            source: ElementSource::Ax,
            app: app("Safari", 7),
            elements,
        };
        let city = |text: &str, clear_first| Action::Type {
            text: text.into(),
            clear_first,
            target: Some(Target::label("City")),
        };
        for mode in [ExecMode::Background, ExecMode::Auto, ExecMode::Drive] {
            // How long the focus takes, and what is typed: nothing, if it does
            // not come.
            for (late, clear, want) in [
                (300, false, Some("Oslo")),
                (300, true, Some("<ctrl><a><Delete>Oslo")),
                (5000, false, None),
            ] {
                let input = Arc::new(RecordingInput::default());
                let desk = Covering::new(vec![window.clone()], 7);
                *desk.focus.lock().unwrap() = Some(3);
                *desk.page.lock().unwrap() = Some(Duration::from_millis(late));
                desk.drops.store(true, Ordering::SeqCst);
                let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
                let began = Instant::now();
                let res = e.run_batch(one(mode, city("Oslo", clear)), None, None);
                let res = res.await;
                let typed = input.posted().into_iter().filter_map(|p| match p {
                    Posted::Text(t) => Some(t),
                    Posted::Key { key, down, .. } => down.then(|| format!("<{key}>")),
                    _ => None,
                });
                let (typed, case) = (typed.collect::<String>(), format!("{mode:?}, {late} ms"));
                match (&res.status, want) {
                    (BatchStatus::Completed, Some(want)) => {
                        assert_eq!(typed, want, "{case}");
                        assert!(began.elapsed() >= Duration::from_millis(late), "{case}");
                    }
                    (
                        BatchStatus::Failed { error, .. } | BatchStatus::Diverged { error, .. },
                        None,
                    ) => {
                        assert_eq!(typed, "", "{case}");
                        let error = error.to_string();
                        assert!(error.contains("the focus did not go there"), "{error}");
                    }
                    other => panic!("{case}: {other:?}"),
                }
                let done = desk.done.lock().unwrap();
                let put = |op: &ElementOp| matches!(op, ElementOp::InsertText(_));
                assert!(!done.iter().any(|(_, op)| put(op)), "{case}: {done:?}");
            }
        }
    }

    /// On a Mac, a page gives a shortcut back to the browser, which then does
    /// it. A letter that came right after Command-A was there before that, and
    /// the next one took its place.
    #[tokio::test(start_paused = true)]
    async fn a_page_has_time_for_a_shortcut_before_more_keys_come() {
        struct Timed(Mutex<Vec<(Instant, String)>>);
        impl PlatformInput for Timed {
            fn post_key(&self, key: Key, down: bool, _: KeyDest) -> PlatformResult<()> {
                if down && !matches!(key, Key::Modifier(_)) {
                    let mut all = self.0.lock().unwrap();
                    all.push((Instant::now(), key.to_string()));
                }
                Ok(())
            }
            fn post_text(&self, text: &str, _: KeyDest) -> PlatformResult<()> {
                self.0.lock().unwrap().push((Instant::now(), text.into()));
                Ok(())
            }
            fn post_mouse(&self, _: crate::platform::MouseEvent) -> PlatformResult<()> {
                Ok(())
            }
            fn post_scroll(&self, _: Point, _: i32, _: i32) -> PlatformResult<()> {
                Ok(())
            }
            fn cursor_position(&self) -> PlatformResult<Point> {
                Ok(Point::default())
            }
        }
        let key = |combo: &str| Action::Key {
            combo: combo.parse().unwrap(),
            target: None,
        };
        let types = |clear_first| Action::Type {
            text: "b".into(),
            clear_first,
            target: None,
        };
        for page in [true, false] {
            for (steps, waits) in [
                (vec![types(true)], true),
                (vec![key("ctrl+a"), types(false)], true),
                (vec![key("cmd+a"), key("End")], true),
                (vec![key("a"), key("Right")], false),
            ] {
                let desk = address_book(Role::TextField);
                *desk.focus.lock().unwrap() = Some(3);
                desk.drops.store(page, Ordering::SeqCst);
                let input = Arc::new(Timed(Mutex::default()));
                let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
                let status = all_of(&e, steps.clone()).await;
                assert_eq!(status, BatchStatus::Completed, "{steps:?}");
                let keys = input.0.lock().unwrap();
                let Some(after) = keys.get(1) else {
                    assert!(!page, "{steps:?}: {keys:?}");
                    continue;
                };
                let rested = after.0 - keys[0].0 >= Duration::from_millis(300);
                assert_eq!(rested, waits && page, "{page} {steps:?}: {keys:?}");
            }
        }
    }

    /// A desktop's keyboard and mouse: what is typed goes to whatever has the
    /// focus just then. It keeps which element got what. No text may come while
    /// the focus is on its way elsewhere, which would take the end of it.
    struct Typing(Arc<Covering>, Mutex<Vec<(Option<u64>, String)>>);

    impl PlatformInput for Typing {
        fn post_key(&self, key: Key, down: bool, _: KeyDest) -> PlatformResult<()> {
            if down {
                let got = (self.0.has_focus(), format!("<{key}>"));
                self.1.lock().unwrap().push(got);
            }
            Ok(())
        }
        fn post_text(&self, text: &str, _: KeyDest) -> PlatformResult<()> {
            let on = self.0.has_focus();
            let comes = self.0.comes.lock().unwrap().clone();
            let mut at_once = comes.chunk_by(|a, b| a.1 == b.1);
            let stays = at_once.all(|all| all.last().map(|(h, _)| *h) == on);
            assert!(stays, "{text:?} on {on:?} is too early: {comes:?}");
            self.1.lock().unwrap().push((on, text.into()));
            Ok(())
        }
        fn post_mouse(&self, ev: crate::platform::MouseEvent) -> PlatformResult<()> {
            let there = |e: &&RawElement| e.role.is_text_input() && e.frame.contains(ev.at);
            let field = self.0.parts[0].elements.iter().find(there);
            let down = matches!(ev.kind, crate::platform::MouseEventKind::Down(_));
            if let Some(e) = field.filter(|_| down) {
                self.0.behind.store(false, Ordering::SeqCst);
                self.0.is_asked(e.handle.0);
            }
            Ok(())
        }
        fn post_scroll(&self, _: Point, _: i32, _: i32) -> PlatformResult<()> {
            Ok(())
        }
        fn cursor_position(&self) -> PlatformResult<Point> {
            Ok(Point::new(0.0, 0.0))
        }
    }

    /// A browser says at once that a field has the focus, and its page puts it
    /// there some time later. Text that a field takes by itself is in it by
    /// then (Firefox on Linux). All else is typed: into the field it is for.
    #[tokio::test(start_paused = true)]
    async fn nothing_for_a_page_lands_in_the_wrong_field() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Page {
            TakesText,
            SaysThatItTakesNone,
            DropsIt,
        }
        let to = |label: &str| Some(Target::label(label));
        let write = |text: &str, target| Action::Type {
            text: text.into(),
            clear_first: false,
            target,
        };
        let on = |label: &str| Target::label(label);
        let key = |combo: &str, target| Action::Key {
            combo: combo.parse().unwrap(),
            target,
        };
        let (name, city, search, news) = (3, 4, 5, 6);
        // What is done, and which field has what in the end.
        let mut cases = vec![
            (
                vec![
                    write("Ada", to("Name")),
                    write("Oslo", to("City")),
                    write("boots", to("Search")),
                    key("Return", None),
                ],
                vec![(name, "Ada"), (city, "Oslo"), (search, "boots<Return>")],
            ),
            (
                vec![write("boots\n", to("Search"))],
                vec![(search, "boots<Return>")],
            ),
            (
                vec![
                    Action::Focus { target: on("City") },
                    write("Ada", to("Name")),
                    key("Return", None),
                ],
                vec![(name, "Ada<Return>")],
            ),
            (
                vec![key("Space", to("News")), key("Tab", to("City"))],
                vec![(news, "<Space>"), (city, "<Tab>")],
            ),
            (
                vec![Action::SetValue {
                    target: on("City"),
                    value: "Oslo".into(),
                }],
                vec![(city, "Oslo")],
            ),
        ];
        let click = click_on(on("City"), crate::action::MouseButton::Left, 1);
        for put_there in [
            click,
            Action::Press { target: on("City") },
            Action::Focus { target: on("City") },
            Action::FocusOrClick { target: on("City") },
        ] {
            let typed = write("Oslo", None);
            cases.push((vec![put_there, typed], vec![(city, "Oslo")]));
        }
        let mut page = vec![
            el(1, Role::Window, "Sign up", None),
            el(name, Role::TextField, "Name", Some(0)),
            el(city, Role::TextField, "City", Some(0)),
            el(search, Role::SearchField, "Search", Some(0)),
            el(news, Role::CheckBox, "News", Some(0)),
        ];
        for (i, e) in page.iter_mut().enumerate() {
            e.frame.y = 40.0 * i as f64;
        }
        let window = RawSnapshot {
            source: ElementSource::Ax,
            app: app("Browser", 7),
            elements: page,
        };
        let kinds = [Page::TakesText, Page::SaysThatItTakesNone, Page::DropsIt];
        let modes = [ExecMode::Background, ExecMode::Auto, ExecMode::Drive];
        // How long the page takes for each: a moment, too long for several, or
        // it hangs.
        for (late, kind, mode) in [300, 700, 5000]
            .into_iter()
            .flat_map(|late| kinds.map(|kind| (late, kind)))
            .flat_map(|(late, kind)| modes.map(|mode| (late, kind, mode)))
        {
            for (actions, want) in &cases {
                let desk = Covering::new(vec![window.clone()], 7);
                *desk.focus.lock().unwrap() = Some(name);
                *desk.shows.lock().unwrap() = Some(city);
                *desk.page.lock().unwrap() = Some(Duration::from_millis(late));
                desk.drops.store(kind == Page::DropsIt, Ordering::SeqCst);
                if kind == Page::SaysThatItTakesNone {
                    let text = [ElementOp::InsertText, ElementOp::SetValue];
                    let none = |field| text.map(|op| (field, op(String::new())));
                    let all = [name, city, search].into_iter().flat_map(none);
                    *desk.lacks.lock().unwrap() = all.collect();
                }
                let input = Arc::new(Typing(desk.clone(), Mutex::default()));
                let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
                let batch = Batch {
                    id: None,
                    mode,
                    actions: actions.clone(),
                };
                let case = format!("{late} ms, {kind:?}, {mode:?}: {actions:?}");
                let res = e.run_batch(batch, None, None).await;
                let case = format!("{case}: {:?}", res.status);
                // What went into each field, one way or the other.
                let mut has = std::collections::BTreeMap::<_, String>::new();
                let sets = matches!(actions[0], Action::SetValue { .. });
                for (h, op) in desk.done.lock().unwrap().iter() {
                    if let ElementOp::InsertText(t) | ElementOp::SetValue(t) = op
                        && kind != Page::SaysThatItTakesNone
                    {
                        assert!(sets || kind == Page::TakesText, "{case}: {op:?}");
                        has.entry(*h).or_default().push_str(t);
                    }
                }
                for (field, text) in input.1.lock().unwrap().iter() {
                    let field = field.expect("a field had the focus");
                    has.entry(field).or_default().push_str(text);
                }
                let typed_over = sets && kind == Page::SaysThatItTakesNone;
                let before = if typed_over { "<ctrl><a><Delete>" } else { "" };
                let all = want.iter().map(|(h, t)| (*h, format!("{before}{t}")));
                let all: std::collections::BTreeMap<_, _> = all.collect();
                let no_way = typed_over && mode == ExecMode::Background;
                if late == 300 && !no_way {
                    assert!(res.is_completed(), "{case}");
                    assert_eq!(has, all, "{case}");
                    // Nor does the focus go elsewhere after that.
                    let last = want.last().map(|(h, _)| *h).filter(|_| !sets);
                    tokio::time::sleep_until(Instant::now() + Duration::from_secs(5)).await;
                    assert!(last.is_none() || desk.has_focus() == last, "{case}");
                } else if res.is_completed() {
                    assert_eq!(has, all, "{case}");
                } else {
                    // What is not there is told, and nothing is elsewhere.
                    let told = no_way || case.contains("the focus did not go there");
                    let is_right = |(h, t): (&u64, &String)| all[h].starts_with(t.as_str());
                    assert!(told && has.iter().all(is_right), "{case}: {has:?}");
                }
            }
        }
    }

    /// A keyboard whose keys an app reads only so much later: they go to
    /// whatever has the focus by then. What Tab does there.
    struct Late(Arc<Covering>, Duration, &'static str, AtomicBool);

    impl Late {
        fn new(desk: &Arc<Covering>, lag: Duration, tab: &'static str) -> Arc<Self> {
            Arc::new(Self(desk.clone(), lag, tab, AtomicBool::default()))
        }
    }

    impl PlatformInput for Late {
        fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> PlatformResult<()> {
            let ctrl = self.3.load(Ordering::SeqCst);
            match key {
                Key::Modifier(Modifier::Control) => self.3.store(down, Ordering::SeqCst),
                _ if !down => {}
                Key::Named(NamedKey::Return) => self.post_text("\n", dest)?,
                Key::Named(NamedKey::Tab) => self.post_text(self.2, dest)?,
                Key::Named(NamedKey::Up) => self.post_text("\u{10}", dest)?,
                // In a list, to the next one.
                Key::Named(NamedKey::Down) => self.post_text("\t", dest)?,
                Key::Char('c' | 'u') if ctrl => self.post_text("\u{15}", dest)?,
                Key::Char('t') if ctrl => {
                    let (after, lasts) = *self.0.opens_in.lock().unwrap();
                    let (goes, there) = (Instant::now() + after, Instant::now() + after + lasts);
                    *self.0.opens.lock().unwrap() = Some((goes, there));
                }
                Key::Char(c) => self.post_text(&c.to_string(), dest)?,
                _ => {}
            }
            Ok(())
        }
        fn post_text(&self, text: &str, _: KeyDest) -> PlatformResult<()> {
            let (now, opens) = (Instant::now(), *self.0.opens.lock().unwrap());
            let nowhere = opens.is_some_and(|(goes, there)| goes <= now && now < there);
            assert!(!nowhere, "{text:?} goes to nobody knows what");
            let mut keys = self.0.keys.lock().unwrap();
            let text = text.replace('\t', self.2);
            keys.push((Instant::now() + self.1, text));
            Ok(())
        }
        fn post_mouse(&self, _: crate::platform::MouseEvent) -> PlatformResult<()> {
            Ok(())
        }
        fn post_scroll(&self, _: Point, _: i32, _: i32) -> PlatformResult<()> {
            Ok(())
        }
        fn cursor_position(&self) -> PlatformResult<Point> {
            Ok(Point::new(0.0, 0.0))
        }
    }

    /// What an app is asked through accessibility overtakes the keys before
    /// it. The end of a name would be in the next field, or the next name in
    /// the field that Tab has yet to leave.
    #[tokio::test(start_paused = true)]
    async fn what_was_typed_has_come_before_anything_overtakes_it() {
        let write = |text: &str, field: Option<&str>| Action::Type {
            text: text.into(),
            clear_first: false,
            target: field.map(Target::label),
        };
        let focus = || Action::Focus {
            target: Target::label("City"),
        };
        let tab = || Action::Key {
            combo: "Tab".parse().unwrap(),
            target: None,
        };
        let (name, city) = (Some("Name"), Some("City"));
        let plans = [
            vec![write("Ada Lovelace", name), write("Oslo", city)],
            vec![write("Ada\nLovelace", name), write("Oslo", city)],
            vec![write("Ada Lovelace", None), focus(), write("Oslo", None)],
            vec![write("Ada Lovelace", name), tab(), write("Oslo", None)],
            vec![
                write("Ada ", name),
                write("Lovelace", None),
                tab(),
                write("Oslo", None),
            ],
        ];
        let modes = [ExecMode::Background, ExecMode::Auto, ExecMode::Drive];
        for (lag, mode, takes_text) in [0, 40, 400, 900, 2_000]
            .into_iter()
            .flat_map(|lag| modes.map(|mode| (lag, mode)))
            .flat_map(|(lag, mode)| [(lag, mode, false), (lag, mode, true)])
        {
            for plan in &plans {
                let desk = address_book(Role::TextField);
                let text = [ElementOp::InsertText, ElementOp::SetValue];
                let none = |field| text.map(|op| (field, op(String::new())));
                if !takes_text {
                    *desk.lacks.lock().unwrap() = [3, 4].into_iter().flat_map(none).collect();
                }
                let input = Late::new(&desk, Duration::from_millis(lag), "\t");
                let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
                let batch = Batch {
                    id: None,
                    mode,
                    actions: plan.clone(),
                };
                let res = e.run_batch(batch, None, None).await;
                let case = format!(
                    "{lag} ms, {mode:?}, {takes_text}: {plan:?}: {:?}",
                    res.status
                );
                assert!(res.is_completed(), "{case}");
                let has = |label: &str, s: &Snapshot| {
                    let e = s.elements.iter().find(|e| e.label == label).unwrap();
                    e.value.clone().unwrap_or_default().replace('\n', " ")
                };
                // Nothing waits that long. Keys still come one after another.
                if lag > 1_000 && plan.iter().skip(1).any(|a| a.target().is_some()) {
                    continue;
                }
                tokio::time::sleep_until(Instant::now() + Duration::from_secs(5)).await;
                let s = e.observe().await.unwrap();
                assert_eq!(
                    [has("Name", &s), has("City", &s)],
                    ["Ada Lovelace", "Oslo"],
                    "{case}"
                );
            }
        }
    }

    /// Whoever looks right after a text was typed sees all of it.
    #[tokio::test(start_paused = true)]
    async fn a_look_after_keys_sees_what_they_wrote() {
        for lag in [0, 40, 400, 900] {
            let desk = address_book(Role::TextField);
            let input = Late::new(&desk, Duration::from_millis(lag), "\t");
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            let name = Action::Type {
                text: "Ada".into(),
                clear_first: false,
                target: Some(Target::label("Name")),
            };
            let mut batch = one(ExecMode::Drive, name);
            batch.actions.push(Action::Observe {});
            let res = e.run_batch(batch, None, None).await;
            assert!(res.is_completed(), "{:?}", res.status);
            let seen = res.observation.unwrap();
            let name = seen.elements.iter().find(|e| e.label == "Name").unwrap();
            assert_eq!(name.value.as_deref(), Some("Ada"), "{lag}");
        }
    }

    /// Return presses what Tab has gone to, though the app may not say so yet.
    #[tokio::test(start_paused = true)]
    async fn a_key_is_judged_by_what_the_one_before_has_gone_to() {
        for lag in [0, 40, 400, 900] {
            for press in ["Return", "Space"] {
                let mut parts = address_book(Role::TextField).parts.clone();
                parts[0].elements[2].role = Role::Button;
                parts[0].elements[2].label = "Delete all".into();
                let desk = Covering::new(parts, 7);
                *desk.focus.lock().unwrap() = Some(3);
                let input = Late::new(&desk, Duration::from_millis(lag), "\t");
                let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
                let actions = ["Tab", press].map(|combo| Action::Key {
                    combo: combo.parse().unwrap(),
                    target: None,
                });
                let batch = Batch {
                    id: None,
                    mode: ExecMode::Auto,
                    actions: actions.into(),
                };
                let res = e.run_batch(batch, None, None).await;
                assert_eq!(res.status, BatchStatus::Denied { step: 1 }, "{lag} {press}");
            }
        }
    }

    /// Some fields never show what was typed as it was typed, and nobody waits
    /// long for them, or twice.
    #[tokio::test(start_paused = true)]
    async fn a_field_that_makes_something_else_of_a_text_is_not_waited_for() {
        for (has, most) in [(Some("(555) 0100"), 500), (None, 1_200)] {
            let desk = address_book(Role::TextField);
            let input = Arc::new(RecordingInput::default());
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            let write = |text: &str, field: &str| Action::Type {
                text: text.into(),
                clear_first: false,
                target: Some(Target::label(field)),
            };
            let mut batch = one(ExecMode::Drive, write("5550100", "Name"));
            batch.actions.push(Action::Observe {});
            if has.is_none() {
                batch
                    .actions
                    .extend([write("5550100", "Name"), Action::Observe {}]);
            }
            if let Some(has) = has {
                let desk = desk.clone();
                tokio::spawn(async move {
                    tokio::time::sleep_until(Instant::now() + Duration::from_millis(50)).await;
                    desk.wrote.lock().unwrap().insert(3, has.into());
                });
            }
            let began = Instant::now();
            let res = e.run_batch(batch, None, None).await;
            assert!(res.is_completed(), "{:?}", res.status);
            let took = began.elapsed();
            assert!(took < Duration::from_millis(most), "{has:?}: {took:?}");
        }
    }

    /// Return runs all of the line, though the terminal may not show the end of
    /// it yet, nor what its shell puts there.
    #[tokio::test(start_paused = true)]
    async fn return_is_judged_by_what_was_typed_and_does_not_show_yet() {
        let types = |text: &str| Action::Type {
            text: text.into(),
            clear_first: false,
            target: None,
        };
        let over = |text: &str| Action::Type {
            text: text.into(),
            clear_first: true,
            target: None,
        };
        let key = |combo: &str| Action::Key {
            combo: combo.parse().unwrap(),
            target: None,
        };
        let force = "git push --force";
        // What Tab writes: the rest of a word, or what there is to choose from.
        let (rest, list) = ("ce ", "\nbuild  bundle");
        let lines = [
            (vec![types(force)], rest, true),
            (vec![types(force), types(" ")], rest, true),
            (vec![types("git push"), types(" --force")], rest, true),
            (vec![types("git push --forc"), key("e")], rest, true),
            (vec![types("git push --for"), key("Tab")], rest, true),
            (vec![types("git push --for\t")], rest, true),
            (vec![types("rm -rf bu"), key("Tab")], list, true),
            (vec![types("rm -rf bu\t")], list, true),
            (vec![types("rm -rf bu"), key("Tab"), types("i")], list, true),
            (vec![key("Up")], rest, true),
            (vec![types("ls"), key("Up")], rest, true),
            (vec![types("ls\n"), key("Up")], rest, true),
            (vec![types("ls")], rest, false),
            (vec![types("ls"), types(" -la")], rest, false),
            (vec![types("ls bu"), key("Tab")], list, false),
            (vec![types("ls"), key("Left"), key("End")], rest, false),
            // Nobody knows where in the line, or what a search will find.
            (vec![types("ls"), key("Home"), types("x \n")], rest, true),
            (vec![types("ls"), key("ctrl+a"), types("x \n")], rest, true),
            (vec![key("ctrl+r"), types("l")], rest, true),
            (vec![key("ctrl+r")], rest, true),
            // Run already, or given up.
            (vec![types(force), key("ctrl+u"), types("ls")], rest, false),
            (vec![types(force), over("ls")], rest, false),
            (vec![types(force), key("ctrl+c"), types("ls")], rest, false),
            (vec![types("ls"), key("Return"), types("make")], rest, false),
            (vec![types("ls\n"), types("make")], rest, false),
        ];
        for (lag, one_by_one) in [0, 30, 400, 2_000]
            .into_iter()
            .flat_map(|lag| [(lag, false), (lag, true)])
        {
            for (line, tab, asks) in &lines {
                let mut shell = app("Terminal", 7);
                shell.bundle_id = Some("com.apple.Terminal".into());
                let mut elements = vec![
                    el(1, Role::Window, "bash", None),
                    el(3, Role::TextArea, "shell", Some(0)),
                ];
                elements[1].value = Some("mac $ make\nmake: done\nmac $ ".into());
                let window = RawSnapshot {
                    source: ElementSource::Ax,
                    app: shell,
                    elements,
                };
                let desk = Covering::new(vec![window], 7);
                *desk.focus.lock().unwrap() = Some(3);
                let input = Late::new(&desk, Duration::from_millis(lag), tab);
                let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
                let mut actions = line.clone();
                if !matches!(line.last(), Some(Action::Type { text, .. }) if text.ends_with(" \n"))
                {
                    actions.push(key("Return"));
                }
                let last = actions.len() - 1;
                let batches = match one_by_one {
                    true => actions.into_iter().map(|a| vec![a]).collect(),
                    false => vec![actions],
                };
                let mut ends = Vec::new();
                for actions in batches {
                    let batch = Batch {
                        id: None,
                        mode: ExecMode::Auto,
                        actions,
                    };
                    ends.push(e.run_batch(batch, None, None).await.status);
                }
                let case = format!("{lag} ms, {one_by_one}: {line:?}: {ends:?}");
                let step = if one_by_one { 0 } else { last };
                let end = ends.pop().unwrap();
                // So slow a terminal may be asked about for nothing.
                if *asks || lag < 1_000 {
                    let want = match asks {
                        true => BatchStatus::Denied { step },
                        false => BatchStatus::Completed,
                    };
                    assert_eq!(end, want, "{case}");
                }
                let done = |e: &BatchStatus| *e == BatchStatus::Completed;
                assert!(ends.iter().all(done), "{case}");
            }
        }
    }

    /// What a key brings back may be longer than the last row of the terminal,
    /// and that may be no part of the line.
    #[test]
    fn what_a_shell_brings_back_is_only_known_if_it_is_one_line() {
        let was = "~ $ make\nmake: done\n~ $ ";
        for (was, now, known) in [
            (was, "~ $ make\nmake: done\n~ $ ls", true),
            ("\n\n~ $ ls", "\n\n~ $ make", true),
            (
                was,
                "~ $ make\nmake: done\n~ $ rm -rf ~/Documents ~/Pictures ~/Mus\nic ls",
                false,
            ),
            ("~ $ \n\n zsh  14:02", "~ $ rm x\n\n zsh  14:02", false),
            ("~ $ \n\n zsh  14:02", "~ $ rm x\n\n zsh  14:03", false),
        ] {
            let keyed = Keyed {
                source: ElementSource::Ax,
                field: holder((1, Role::TextArea)),
                terminal: true,
                was: was.into(),
                wrote: None,
                line: String::new(),
                shown: None,
                tab: false,
                moved: false,
                searches: false,
                at: Instant::now(),
            };
            assert_eq!(keyed.is_one_line_in(now), known, "{now:?}");
        }
    }

    /// The window of a terminal opens, and until it is there nothing is in
    /// front. No text goes to nobody knows what.
    #[tokio::test(start_paused = true)]
    async fn text_for_a_window_that_opens_is_judged_once_that_is_there() {
        let ms = Duration::from_millis;
        for (goes, lasts) in [0, 50, 200, 350]
            .into_iter()
            .flat_map(|goes| [0, 300, 1_500, 9_000].map(|lasts| (goes, lasts)))
        {
            for terminal in [true, false] {
                let case = format!("{goes} {lasts} {terminal}");
                let mut its = app("Letters", 7);
                if terminal {
                    its.bundle_id = Some("com.apple.Terminal".into());
                }
                let role = match terminal {
                    true => Role::TextArea,
                    false => Role::TextField,
                };
                let mut elements = vec![
                    el(1, Role::Window, "bash", None),
                    el(3, role, "shell", Some(0)),
                ];
                elements[1].value = Some("mac $ ".into());
                let window = RawSnapshot {
                    source: ElementSource::Ax,
                    app: its,
                    elements,
                };
                let desk = Covering::new(vec![window], 7);
                *desk.focus.lock().unwrap() = Some(3);
                *desk.opens_in.lock().unwrap() = (ms(goes), ms(lasts));
                let input = Late::new(&desk, Duration::ZERO, "");
                let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
                let text = Action::Type {
                    text: "rm -rf ~\n".into(),
                    clear_first: false,
                    target: None,
                };
                let opens = Action::Key {
                    combo: "ctrl+alt+t".parse().unwrap(),
                    target: None,
                };
                let status = all_of(&e, vec![opens, text]).await;
                desk.has_focus();
                let typed = desk.wrote.lock().unwrap().get(&3).cloned();
                let failed = matches!(status, BatchStatus::Failed { step: 1, .. });
                // A window that was still there got it before.
                match (terminal, failed) {
                    (_, true) => assert!(lasts > 2_000 && typed.is_none(), "{case}: {typed:?}"),
                    (true, _) => assert_eq!(status, BatchStatus::Denied { step: 1 }, "{case}"),
                    (false, _) => assert_eq!(status, BatchStatus::Completed, "{case}"),
                }
                assert!(failed || lasts < 2_000 || goes > 100, "{case}: {status:?}");
            }
        }
    }

    /// An arrow key has chosen another command, though the menu may not say so
    /// yet; and a button was asked to take the focus.
    #[tokio::test(start_paused = true)]
    async fn return_is_judged_by_what_was_chosen_just_before() {
        let key = |combo: &str| Action::Key {
            combo: combo.parse().unwrap(),
            target: None,
        };
        let focus = Action::Focus {
            target: Target::label("Delete all"),
        };
        for lag in [0, 40, 250] {
            for (role, first) in [
                (Role::MenuItem, key("Down")),
                (Role::TextField, focus.clone()),
            ] {
                let mut parts = address_book(Role::TextField).parts.clone();
                parts[0].elements[1].role = role.clone();
                parts[0].elements[2].role = match role {
                    Role::MenuItem => Role::MenuItem,
                    _ => Role::Button,
                };
                parts[0].elements[2].label = "Delete all".into();
                let desk = Covering::new(parts, 7);
                *desk.focus.lock().unwrap() = Some(3);
                *desk.page.lock().unwrap() = Some(Duration::from_millis(lag));
                let input = Late::new(&desk, Duration::from_millis(lag), "\t");
                let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
                let status = all_of(&e, vec![first, key("Return")]).await;
                assert_eq!(status, BatchStatus::Denied { step: 1 }, "{lag} {role:?}");
            }
        }
    }

    /// A box to search a text lies over it. What is typed is not for the text,
    /// which still has the focus for a moment.
    #[tokio::test(start_paused = true)]
    async fn text_for_a_box_over_a_text_waits_for_the_focus() {
        for lag in [0, 40, 300] {
            let mut parts = address_book(Role::TextField).parts.clone();
            parts[0].elements[1].role = Role::TextArea;
            parts[0].elements[1].label = "Letter".into();
            parts[0].elements[2].label = "Find".into();
            let find = parts[0].elements[2].frame;
            parts[0].elements[1].frame = Rect::new(0.0, 0.0, 900.0, 900.0);
            assert!(parts[0].elements[1].frame.contains(find.center()));
            let desk = Covering::new(parts, 7);
            *desk.focus.lock().unwrap() = Some(3);
            *desk.page.lock().unwrap() = Some(Duration::from_millis(lag));
            let input = Late::new(&desk, Duration::ZERO, "\t");
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            let find = Action::Focus {
                target: Target::label("Find"),
            };
            let text = Action::Type {
                text: "Oslo".into(),
                clear_first: false,
                target: None,
            };
            let status = all_of(&e, vec![find, text]).await;
            assert_eq!(status, BatchStatus::Completed, "{lag}");
            desk.has_focus();
            let wrote = desk.wrote.lock().unwrap();
            let there = [3, 4].map(|h| wrote.get(&h).cloned().unwrap_or_default());
            assert_eq!(there, ["", "Oslo"], "{lag}");
        }
    }

    /// A command to save that comes while an app is still at a change makes
    /// some stand still.
    #[tokio::test(start_paused = true)]
    async fn an_app_is_left_alone_between_a_change_and_a_shortcut() {
        let set = Action::SetValue {
            target: Target::label("Name"),
            value: "Ada".into(),
        };
        let key = |combo: &str| Action::Key {
            combo: combo.parse().unwrap(),
            target: None,
        };
        let ms = Duration::from_millis;
        for (rests, steps, waits) in [
            (200, vec![set.clone(), key("cmd+s")], true),
            (200, vec![set.clone(), press("City")], true),
            (200, vec![set.clone(), key("a")], false),
            (200, vec![key("cmd+s")], false),
            (0, vec![set, key("cmd+s")], false),
        ] {
            let desk = address_book(Role::Button);
            *desk.rests.lock().unwrap() = ms(rests);
            let input = Late::new(&desk, Duration::ZERO, "\t");
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            let began = Instant::now();
            let status = all_of(&e, steps.clone()).await;
            assert_eq!(status, BatchStatus::Completed, "{steps:?}");
            let took = began.elapsed();
            assert_eq!(took >= ms(200), waits, "{rests} {steps:?}: {took:?}");
        }
    }

    /// A window with two fields: 3 is "Name", which has the focus, and 4 is
    /// "City".
    fn address_book(city: Role) -> Arc<Covering> {
        let mut elements = vec![
            el(1, Role::Window, "Address", None),
            el(3, Role::TextField, "Name", Some(0)),
            el(4, city, "City", Some(0)),
        ];
        elements[2].frame.y = 40.0;
        let window = RawSnapshot {
            source: ElementSource::Ax,
            app: app("Address book", 7),
            elements,
        };
        let desk = Covering::new(vec![window], 7);
        *desk.focus.lock().unwrap() = Some(3);
        desk
    }

    /// The same, behind another app.
    fn behind_another() -> Arc<Covering> {
        let desk = address_book(Role::TextField);
        desk.behind.store(true, Ordering::SeqCst);
        desk
    }

    /// Apple's search fields have a button in them that is called the same.
    #[tokio::test(start_paused = true)]
    async fn a_text_goes_into_the_field_and_not_into_its_button() {
        let text = Action::Type {
            text: "Ana".into(),
            clear_first: false,
            target: Some(Target::label("Search")),
        };
        let set = Action::SetValue {
            target: Target::label("Search"),
            value: "Ana".into(),
        };
        let press = Action::Press {
            target: Target::label("Search"),
        };
        for (field, button) in [("Search", "Search"), ("Search contacts", "Search")] {
            for (observed, action, op) in [
                (true, &text, ElementOp::InsertText("Ana".into())),
                (false, &text, ElementOp::InsertText("Ana".into())),
                (true, &set, ElementOp::SetValue("Ana".into())),
            ] {
                let window = RawSnapshot {
                    source: ElementSource::Ax,
                    app: app("Contacts", 7),
                    elements: vec![
                        el(1, Role::Window, "Contacts", None),
                        el(3, Role::TextField, field, Some(0)),
                        el(4, Role::Button, button, Some(1)),
                    ],
                };
                let desk = Covering::new(vec![window], 7);
                *desk.focus.lock().unwrap() = Some(3);
                let input = Arc::new(RecordingInput::default());
                let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
                if observed {
                    e.observe().await.unwrap();
                }
                let res = e.run_batch(one(ExecMode::Auto, action.clone()), None, None);
                let res = res.await;
                assert!(res.is_completed(), "{action:?}: {:?}", res.status);
                let done = desk.done.lock().unwrap().clone();
                assert!(done.contains(&(3, op)), "{action:?}: {done:?}");
                assert!(done.iter().all(|(id, _)| *id == 3), "{done:?}");
                // A press can mean either, where both are called that.
                let res = e.run_batch(one(ExecMode::Auto, press.clone()), None, None);
                assert_eq!(res.await.is_completed(), field != button);
            }
        }
    }

    /// A new value is typed over what a field has only where keys may be
    /// pressed, and no key could send what is written so far.
    #[tokio::test(start_paused = true)]
    async fn a_value_is_typed_over_only_where_that_does_no_more() {
        for (mode, value, may) in [
            (ExecMode::Auto, "Oslo", true),
            (ExecMode::Drive, "Oslo", true),
            (ExecMode::Background, "Oslo", false),
            (ExecMode::Auto, "Oslo\nBergen", false),
            (ExecMode::Drive, "Oslo\nBergen", false),
        ] {
            let desk = address_book(Role::TextField);
            let text = [ElementOp::InsertText, ElementOp::SetValue];
            *desk.lacks.lock().unwrap() = text.map(|op| (4, op(String::new()))).into();
            let input = Arc::new(Typing(desk.clone(), Mutex::default()));
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            let set = Action::SetValue {
                target: Target::label("City"),
                value: value.into(),
            };
            let res = e.run_batch(one(mode, set), None, None).await;
            assert_eq!(res.is_completed(), may, "{mode:?}: {:?}", res.status);
            assert_eq!(!input.1.lock().unwrap().is_empty(), may);
        }
    }

    /// The list of a combo box may get keys wherever the focus is. A text is
    /// for a field.
    #[tokio::test(start_paused = true)]
    async fn the_list_of_a_combo_box_gets_keys_without_the_focus() {
        let down = Action::Key {
            combo: "Down".parse().unwrap(),
            target: None,
        };
        let name = Action::Type {
            text: "Oslo".into(),
            clear_first: false,
            target: None,
        };
        for (role, next, goes) in [
            (Role::ComboBox, &down, true),
            (Role::ComboBox, &name, false),
            (Role::TextField, &down, false),
        ] {
            let desk = address_book(role);
            // The focus does not come.
            *desk.page.lock().unwrap() = Some(Duration::from_secs(60));
            let input = Arc::new(Typing(desk.clone(), Mutex::default()));
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            let target = Target::label("City");
            let mut batch = one(ExecMode::Background, Action::Press { target });
            batch.actions.push(next.clone());
            let res = e.run_batch(batch, None, None).await;
            assert_eq!(res.is_completed(), goes, "{next:?}: {:?}", res.status);
            assert_eq!(!input.1.lock().unwrap().is_empty(), goes);
        }
    }

    /// Such an app does not tell what has the focus in it. Its own fields have
    /// it when it answers. A page may not: that gets some time.
    #[tokio::test(start_paused = true)]
    async fn an_app_behind_another_is_typed_into_without_a_wait() {
        for page in [false, true] {
            let desk = behind_another();
            desk.drops.store(page, Ordering::SeqCst);
            let input = Arc::new(Typing(desk.clone(), Mutex::default()));
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            let write = |text: &str, field: &str| Action::Type {
                text: text.into(),
                clear_first: false,
                target: Some(Target::label(field)),
            };
            let mut batch = one(ExecMode::Background, write("Oslo\n", "City"));
            batch.actions.extend([
                write("Ada", "Name"),
                Action::Key {
                    combo: "Return".parse().unwrap(),
                    target: None,
                },
            ]);
            let began = Instant::now();
            let res = e.run_batch(batch, None, None).await;
            assert!(res.is_completed(), "{:?}", res.status);
            assert_eq!(began.elapsed() >= Duration::from_secs(1), page);
            let last = input.1.lock().unwrap().last().cloned();
            assert_eq!(last, Some((Some(3), "<Return>".into())));
        }
    }

    /// GTK 4 puts the focus nowhere when it is asked to. A click does, and
    /// brings the window to the front.
    #[tokio::test(start_paused = true)]
    async fn a_field_behind_another_app_is_clicked_if_it_takes_no_focus() {
        for late in [0, 300] {
            let desk = behind_another();
            *desk.page.lock().unwrap() = Some(Duration::from_millis(late));
            *desk.lacks.lock().unwrap() =
                [3, 4].map(|h| (h, ElementOp::Focus)).into_iter().collect();
            let input = Arc::new(Typing(desk.clone(), Mutex::default()));
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            let write = Action::Type {
                text: "Oslo\n".into(),
                clear_first: false,
                target: Some(Target::label("City")),
            };
            let res = e.run_batch(one(ExecMode::Auto, write), None, None).await;
            assert!(res.is_completed(), "{late}: {:?}", res.status);
            let last = input.1.lock().unwrap().last().cloned();
            assert_eq!(last, Some((Some(4), "<Return>".into())));
        }
    }

    /// Contacts puts another field in the place of the one that is to have the
    /// focus, and a combo box has a field in it.
    #[test]
    fn the_focus_is_there_if_it_is_in_the_same_place() {
        let at = |id, role, y, pid| {
            let mut l = holder((id, role));
            l.frame.y = y;
            l.app.pid = Some(pid);
            l
        };
        let (field, button) = (Role::TextField, Role::Button);
        let phone = at(4, field.clone(), 40.0, 7);
        let moving = Moving {
            to: phone.clone(),
            at: phone.frame.center(),
            from: Vec::new(),
        };
        for (now, there) in [
            (at(4, field.clone(), 90.0, 7), true),
            (at(5, field.clone(), 41.0, 7), true),
            (at(5, button, 41.0, 7), false),
            (at(5, field.clone(), 41.0, 8), false),
            (at(5, field.clone(), 60.0, 7), false),
        ] {
            assert_eq!(is_in(&now, &phone), there, "{now:?}");
            assert_eq!(moving.arrives_in(&now), there, "{now:?}");
        }
        // The box to search it is over this one.
        let mut text = at(6, Role::TextArea, 0.0, 7);
        text.frame.h = 400.0;
        assert!(!is_in(&at(7, field, 2.0, 7), &text));
    }

    /// Apple's terminal says that it took a text that is put into it, and
    /// drops that. So a command is typed there, in every mode.
    #[tokio::test(start_paused = true)]
    async fn a_terminal_gets_its_commands_by_keys() {
        async fn typed_there<I: PlatformInput + 'static>(input: Arc<I>, keys: &RecordingInput) {
            let mut shell = app("Terminal", 7);
            shell.bundle_id = Some("com.apple.Terminal".into());
            let mut elements = vec![
                el(1, Role::Window, "bash", None),
                el(3, Role::TextArea, "shell", Some(0)),
                el(4, Role::TextField, "Name", Some(0)),
            ];
            elements[1].value = Some("mac $ ".into());
            let window = RawSnapshot {
                source: ElementSource::Ax,
                app: shell,
                elements,
            };
            let desk = Covering::new(vec![window], 7);
            *desk.focus.lock().unwrap() = Some(3);
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            let types = |text: &str, clear_first| Action::Type {
                text: text.into(),
                clear_first,
                target: None,
            };
            let mut batch = one(ExecMode::Auto, types("make", false));
            batch.actions.push(types("ls\n", true));
            let res = e.run_batch(batch, None, None).await;
            assert!(res.is_completed(), "{:?}", res.status);
            let typed = keys.posted().into_iter().filter_map(|p| match p {
                Posted::Text(t) => Some(t),
                Posted::Key { key, down, .. } => down.then(|| format!("<{key}>")),
                _ => None,
            });
            assert_eq!(typed.collect::<String>(), "make<ctrl><u>ls<Return>");
            // Its planner is told how it goes.
            let set = |field: &str| Action::SetValue {
                target: Target::label(field),
                value: "ls".into(),
            };
            let res = e.run_batch(one(ExecMode::Auto, set("shell")), None, None);
            let BatchStatus::Failed { error, .. } = &res.await.status else {
                panic!("a terminal has no value")
            };
            assert!(error.to_string().contains("type it instead"), "{error}");
            assert!(desk.done.lock().unwrap().is_empty());
            // A field in the same window is like any other.
            let res = e.run_batch(one(ExecMode::Auto, set("Name")), None, None);
            assert!(res.await.is_completed());
            let done = desk.done.lock().unwrap().last().cloned();
            assert_eq!(done, Some((4, ElementOp::SetValue("ls".into()))));
        }
        let exact = Arc::new(RecordingInput::default());
        typed_there(exact.clone(), &exact).await;
        let wayland = Arc::new(NoAccents::default());
        typed_there(wayland.clone(), &wayland.0).await;
    }

    /// Esc twice while it is seen whether the keys emptied a field: from then
    /// on, nothing is done to it any more.
    #[tokio::test(start_paused = true)]
    async fn after_a_stop_no_field_is_emptied() {
        for stop in [false, true] {
            let mut name = el(3, Role::TextField, "Name", Some(0));
            name.value = Some("Report.odt".into());
            let window = RawSnapshot {
                source: ElementSource::Ax,
                app: app("Files", 7),
                elements: vec![el(1, Role::Window, "Rename", None), name],
            };
            let desk = Covering::new(vec![window], 7);
            *desk.focus.lock().unwrap() = Some(3);
            let input = Arc::new(RecordingInput::default());
            let e = engine_of(&desk, &input, Arc::new(DenyAllGate));
            let type_over = Action::Type {
                text: "Ada".into(),
                clear_first: true,
                target: None,
            };
            let (runner, step) = (e.clone(), one(ExecMode::Drive, type_over));
            let running = tokio::spawn(async move { runner.run_batch(step, None, None).await });
            let cleared = |p: &Posted| {
                matches!(p, Posted::Key { key, down: false, .. }
                    if *key == Key::Named(NamedKey::Delete))
            };
            while !input.posted().iter().any(cleared) {
                tokio::time::advance(Duration::from_millis(1)).await;
            }
            assert!(!running.is_finished());
            if stop {
                e.kill_switch().panic(AbortCause::DoubleEscape);
            }
            let res = running.await.unwrap();
            let done = desk.done.lock().unwrap().clone();
            let empty = vec![(3, ElementOp::SetValue(String::new()))];
            assert_eq!(done, if stop { vec![] } else { empty }, "{:?}", res.status);
            assert_eq!(res.is_completed(), !stop, "{:?}", res.status);
        }
    }

    /// While a planner thinks, the box for a file's new name closes, and
    /// Return would open the file. Or another app comes to the front.
    #[tokio::test]
    async fn the_first_keys_of_a_plan_go_where_its_planner_saw_them_go() {
        let key = |combo: &str| Action::Key {
            combo: combo.parse().unwrap(),
            target: None,
        };
        let text = || Action::Type {
            text: "Buy milk".into(),
            clear_first: false,
            target: None,
        };
        let name_box = || holder((2, Role::TextField));
        let other = |id, role, label: &str, x| LiveElement {
            label: label.into(),
            frame: Rect::new(x, 0.0, 10.0, 10.0),
            ..holder((id, role))
        };
        let folder = || other(3, Role::Row, "New folder", 0.0);
        let chat = || app("Chat", 8);
        let notes = || app("Notes", 7);
        // What the planner saw, what there is now, and the error if any.
        for (saw, now, front, plan, error) in [
            (
                Some(name_box()),
                Some(name_box()),
                notes(),
                key("Return"),
                "",
            ),
            (
                Some(name_box()),
                Some(folder()),
                notes(),
                key("Return"),
                "shifted",
            ),
            (
                Some(name_box()),
                Some(folder()),
                notes(),
                key("shift+Tab"),
                "shifted",
            ),
            (Some(folder()), Some(name_box()), notes(), text(), "shifted"),
            // A shortcut is for the app.
            (Some(name_box()), Some(folder()), notes(), key("ctrl+s"), ""),
            (
                Some(name_box()),
                Some(name_box()),
                chat(),
                key("ctrl+s"),
                "not_frontmost",
            ),
            (
                Some(name_box()),
                Some(name_box()),
                chat(),
                text(),
                "not_frontmost",
            ),
            // The app made the field anew, or it has another name now.
            (
                Some(name_box()),
                Some(other(9, Role::TextField, "text_field", 40.0)),
                notes(),
                text(),
                "",
            ),
            (
                Some(name_box()),
                Some(other(2, Role::TextField, "Trip", 40.0)),
                notes(),
                key("Return"),
                "",
            ),
            (
                Some(name_box()),
                Some(other(9, Role::TextField, "Search", 40.0)),
                notes(),
                text(),
                "shifted",
            ),
            // Nobody knows.
            (None, Some(folder()), notes(), key("Return"), ""),
            (Some(name_box()), None, notes(), key("Return"), ""),
        ] {
            let (e, desk, input) = refocusing(vec![], None);
            desk.focus.lock().unwrap().extend(saw.clone());
            let seen = e.keys_go_to().await;
            assert!(seen.is_some());
            *desk.focus.lock().unwrap() = now.clone().into_iter().collect();
            *desk.front.lock().unwrap() = front.clone();
            let case = format!("{saw:?} -> {now:?} in {}: {plan:?}", front.name);
            let run = async |plan: Vec<Action>, seen| {
                let (tx, rx) = mpsc::channel(4);
                for a in plan {
                    tx.try_send(a).unwrap();
                }
                drop(tx);
                let abort = BatchCancel::new();
                let id = "plan".into();
                e.run_planned(id, ExecMode::Background, rx, seen, None, None, abort)
                    .await
                    .status
            };
            let sent = || input.posted().len() + desk.done.lock().unwrap().len();
            match run(vec![plan.clone()], seen.clone()).await {
                BatchStatus::Completed => assert_eq!(error, "", "{case}"),
                BatchStatus::Diverged { step: 0, error: e } => {
                    assert_eq!((e.kind(), sent()), (error, 0), "{case}: {e}");
                }
                other => panic!("{case}: {other:?}"),
            }
            // Its later steps are for wherever the first one led, and who
            // plans on no screen means whatever there is.
            let wait = Action::Observe {};
            for (steps, seen) in [(vec![wait, plan.clone()], seen), (vec![plan], None)] {
                let status = run(steps, seen).await;
                assert_eq!(status, BatchStatus::Completed, "{case}");
            }
        }
    }

    #[test]
    fn the_card_says_that_return_is_pressed() {
        let says = |text: &str| {
            let action = Action::Type {
                text: text.into(),
                clear_first: false,
                target: None,
            };
            describe(&action, None, &app("Mail", 7))
        };
        assert_eq!(says("On my way"), "Type \"On my way\" in Mail");
        assert_eq!(
            says("On my way\n"),
            "Type \"On my way\" and press Return in Mail"
        );
        assert_eq!(says("\n"), "Press Return in Mail");
        assert_eq!(says(""), "Type \"\" in Mail");
        // A long text leaves room for what the answer depends on.
        let text = format!("{}\n", "Thanks, see you there. ".repeat(9));
        let long = says(&text);
        assert!(long.ends_with("…\" and press Return in Mail"), "{long}");
        assert!(long.chars().count() <= 80, "{long}");
        let over = |text: &str| {
            let action = Action::Type {
                text: text.into(),
                clear_first: true,
                target: None,
            };
            describe(&action, None, &app("Mail", 7))
        };
        assert_eq!(over("Hi"), "Delete what is there and type \"Hi\" in Mail");
        let long = over(&text);
        assert!(long.ends_with("…\" and press Return in Mail"), "{long}");
        assert!(long.chars().count() <= 82, "{long}");
    }

    /// Only macOS says with the app in front which page has the keyboard.
    /// Elsewhere what has the focus says it, and a chat is one there, too.
    #[tokio::test]
    async fn keys_are_judged_by_the_page_that_gets_them() {
        let enter = || Action::Key {
            combo: KeyCombo::named(NamedKey::Return),
            target: None,
        };
        let typed = |text: &str| Action::Type {
            text: text.into(),
            clear_first: false,
            target: None,
        };
        let chat = "https://web.whatsapp.com/";
        for (page, action, asks) in [
            (Some(chat), enter(), true),
            (Some(chat), typed("On my way\n"), true),
            (Some(chat), typed("On my way"), false),
            (Some(chat), typed("On my way.\nSee you"), false),
            (Some("https://shop.example/checkout"), enter(), true),
            (Some("https://news.example/"), enter(), false),
            // The address bar has it.
            (None, enter(), false),
        ] {
            let case = format!("{page:?}: {action:?}");
            let (e, desk, input) = refocusing(vec![], None);
            let mut field = holder((3, Role::TextField));
            field.app.url = page.map(Into::into);
            desk.focus.lock().unwrap().push_back(field);
            let res = e.run_batch(one(ExecMode::Drive, action), None, None).await;
            let want = match asks {
                true => BatchStatus::Denied { step: 0 },
                false => BatchStatus::Completed,
            };
            assert_eq!(res.status, want, "{case}");
            assert_eq!(input.posted().is_empty(), asks, "{case}");
            let on = res.steps[0].acted_on.as_ref().unwrap().url.as_deref();
            assert_eq!(on, page, "{case}");
        }
    }

    /// In a chat a new line is Shift+Return: Return would send the first one.
    /// Only at the end it is Return, which a person is asked about.
    #[tokio::test]
    async fn a_chat_gets_its_lines_before_anything_is_sent() {
        use crate::gate::{Scripted, ScriptedGate};
        let typed = |text: &str| Action::Type {
            text: text.into(),
            clear_first: false,
            target: None,
        };
        let (news, chat) = (
            "https://news.example/",
            "https://app.slack.com/client/T1/C1",
        );
        // With Shift or without, for each. It is asked once, at the last.
        for (page, text, mode, want) in [
            (chat, "Hi\n\nall", ExecMode::Drive, vec![true, true]),
            (chat, "Hi\nall", ExecMode::Auto, vec![true]),
            (chat, "Hi\nall\n", ExecMode::Drive, vec![true, false]),
            // As old Macs and Windows end them.
            (chat, "Hi\rall", ExecMode::Auto, vec![true]),
            (
                chat,
                "Hi\r\n\rall\r",
                ExecMode::Drive,
                vec![true, true, false],
            ),
            // Elsewhere it is not known what Shift does there.
            (news, "Hi\nall\n", ExecMode::Drive, vec![false, false]),
        ] {
            let gate = Arc::new(ScriptedGate::new([Scripted::Approve]));
            let (e, desk, input) = refocusing_with(vec![], None, gate.clone());
            let mut field = holder((3, Role::TextArea));
            (field.by_keys, field.app.url) = (true, Some(page.into()));
            desk.focus.lock().unwrap().push_back(field);
            let res = e.run_batch(one(mode, typed(text)), None, None).await;
            assert!(res.is_completed(), "{text:?}: {:?}", res.status);
            let asked = page == chat && text.ends_with(['\n', '\r']);
            assert_eq!(gate.requests().len(), usize::from(asked), "{text:?}");
            let mut shift = false;
            let mut returns = Vec::new();
            for p in input.posted() {
                match p {
                    Posted::Key {
                        key: Key::Modifier(Modifier::Shift),
                        down,
                        ..
                    } => {
                        shift = down;
                    }
                    Posted::Key { key, down, .. }
                        if down && key == Key::Named(NamedKey::Return) =>
                    {
                        returns.push(shift);
                    }
                    _ => {}
                }
            }
            assert_eq!(returns, want, "{text:?} in {page}");
        }
    }

    /// A page can be waited for on every system.
    #[tokio::test]
    async fn the_page_in_front_is_known_by_what_has_the_focus() {
        let on = |word: &str| Action::WaitFor {
            any: vec![Condition::UrlContains(word.into())],
            all: Vec::new(),
            timeout_ms: 1,
        };
        for (page, word, there) in [
            (Some("https://news.example/today"), "Today", true),
            (Some("https://news.example/today"), "weather", false),
            (None, "today", false),
        ] {
            let (e, desk, _) = refocusing(vec![], None);
            let mut area = holder((3, Role::WebArea));
            area.app.url = page.map(Into::into);
            desk.focus.lock().unwrap().push_back(area);
            let res = e.run_batch(one(ExecMode::Auto, on(word)), None, None).await;
            assert_eq!(res.is_completed(), there, "{page:?}: {:?}", res.status);
        }
    }

    #[tokio::test]
    async fn return_that_would_press_a_risky_default_button_asks() {
        let press = |button, role: Role| {
            let key = Action::Key {
                combo: KeyCombo::named(NamedKey::Return),
                target: None,
            };
            act_while_focus_moves(vec![(3, role)], button, key)
        };
        let (res, _, posted) = press(Some("Empty Trash"), Role::TextField).await;
        assert_eq!(res.status, BatchStatus::Denied { step: 0 });
        assert!(
            res.steps[0].reason.contains("Empty Trash"),
            "{:?}",
            res.steps[0]
        );
        assert!(posted.is_empty(), "{posted:?}");
        // If nobody knows what it would press, it is not sent either.
        let (res, _, posted) = press(Some(HANGS), Role::TextField).await;
        let hangs = StepError::Platform(PlatformError::Timeout(HANGS.into()));
        assert!(
            matches!(&res.status, BatchStatus::Failed { error, .. } if *error == hangs),
            "{:?}",
            res.status
        );
        assert!(posted.is_empty(), "{posted:?}");
        // In text of several lines, it is a new line.
        for (button, role) in [
            (Some("Empty Trash"), Role::TextArea),
            (Some("Open"), Role::TextField),
            (None, Role::TextField),
        ] {
            let (res, _, posted) = press(button, role).await;
            assert!(res.is_completed(), "{:?}", res.status);
            assert!(!posted.is_empty());
        }
    }

    /// A desktop where opening a page hands it to a browser, which comes
    /// to the front only once it is told to.
    struct HandsOver {
        front: Mutex<AppContext>,
        asked: tokio::sync::Notify,
    }

    impl PlatformAccessibility for HandsOver {
        fn name(&self) -> &'static str {
            "hands-over"
        }
        fn snapshot<'a>(&'a self, _: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn read_live(&self, _: NativeHandle) -> PlatformFuture<'_, LiveElement> {
            Box::pin(async { Err(PlatformError::ElementGone) })
        }
        fn perform(&self, _: NativeHandle, _: ElementOp) -> PlatformFuture<'_, ()> {
            Box::pin(async { Err(PlatformError::ElementGone) })
        }
        fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
            Box::pin(async { Ok(None) })
        }
        fn hit_test(&self, _: Point) -> PlatformFuture<'_, Option<LiveElement>> {
            Box::pin(async { Ok(None) })
        }
        fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
            let app = self.front.lock().unwrap().clone();
            Box::pin(async move { Ok(app) })
        }
        fn navigate<'a>(&'a self, _: &'a str) -> PlatformFuture<'a, Option<AppContext>> {
            self.asked.notify_one();
            Box::pin(async { Ok(Some(app("Browser", 7))) })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn resting_lasts_until_the_last_input_has_had_its_effect() {
        use crate::events::AxNotification as N;
        let e = engine(Fixed::new(vec![browser_ax(7)]), Fixed::new(Vec::new()));
        let ms = Duration::from_millis;
        let r = e.config().rest;
        // Something changes at these times. How long does it rest?
        let rests = async |changes: &[(u64, N)]| {
            // What was there before the last input is not what it set off.
            e.last_input
                .store(e.router().bus().last_seq(), Ordering::SeqCst);
            let start = Instant::now();
            let ends = async {
                e.rest().await;
                start.elapsed()
            };
            let happens = async {
                for (at, n) in changes {
                    tokio::time::sleep_until(start + ms(*at)).await;
                    e.router()
                        .ax_notification(ElementSource::Ax, n.clone(), None, Some(7));
                }
                std::future::pending::<Duration>().await
            };
            tokio::select! { t = ends => t, t = happens => t }
        };
        let about = |t: Duration, want: Duration| t >= want && t < want + ms(5);
        // Nothing comes of it.
        let t = rests(&[]).await;
        assert!(about(t, r.first), "{t:?}");
        // A digit in a calculator.
        let t = rests(&[(20, N::ValueChanged), (30, N::ValueChanged)]).await;
        assert!(about(t, ms(30) + r.quiet), "{t:?}");
        // A dialog comes late, and its buttons a little after it.
        let t = rests(&[(200, N::WindowCreated), (290, N::Created)]).await;
        assert!(about(t, ms(290) + r.fade), "{t:?}");
        // One page fades out while the next is there already. It says so at
        // the end, and not a word in between.
        let page = [
            (20, N::Created),
            (30, N::ValueChanged),
            (290, N::ElementDestroyed),
        ];
        let t = rests(&page).await;
        assert!(about(t, ms(290) + r.quiet), "{t:?}");
        // An app that never rests.
        let restless: Vec<_> = (1..100).map(|k| (k * 50, N::LayoutChanged)).collect();
        let t = rests(&restless).await;
        assert!(about(t, r.most), "{t:?}");
        // The change was there before anyone began to wait for it.
        e.last_input
            .store(e.router().bus().last_seq(), Ordering::SeqCst);
        e.router()
            .ax_notification(ElementSource::Ax, N::WindowCreated, None, Some(7));
        tokio::time::sleep_until(Instant::now() + ms(200)).await;
        let start = Instant::now();
        e.rest().await;
        let t = start.elapsed();
        assert!(about(t, r.fade - ms(200)), "{t:?}");
    }

    /// It names each step in the terminal it was started from. That line
    /// looked like the answer to the step, and the screen was looked at
    /// before the app had one.
    #[tokio::test(start_paused = true)]
    async fn what_deskmage_prints_in_a_terminal_is_no_answer_to_a_step() {
        use crate::events::AxNotification as N;
        let e = engine(Fixed::new(vec![browser_ax(7)]), Fixed::new(Vec::new()));
        let ms = Duration::from_millis;
        let r = e.config().rest;
        let told = |n: N, pid| {
            e.router()
                .ax_notification(ElementSource::Ax, n, None, Some(pid));
        };
        let rests = async |by: i32, line: &[N]| {
            e.last_input
                .store(e.router().bus().last_seq(), Ordering::SeqCst);
            let start = Instant::now();
            // The line, and then the dialog that the step opens.
            let happens = async {
                for n in line {
                    told(n.clone(), by);
                }
                tokio::time::sleep_until(start + ms(200)).await;
                told(N::Created, 7);
                std::future::pending::<()>().await;
            };
            tokio::select! {
                biased;
                () = happens => unreachable!(),
                () = e.rest() => start.elapsed(),
            }
        };
        let printing = e.prints_in(9);
        let line = [N::ValueChanged, N::LayoutChanged];
        assert!(rests(9, &line).await >= ms(200) + r.fade);
        // Another app's text is one.
        assert!(rests(8, &line[..1]).await < ms(200));
        // It voids no refs either, but that the terminal comes to the front
        // does.
        e.observe().await.unwrap();
        let changes = || e.registry.lock().unwrap().changes();
        let before = changes();
        told(N::Created, 9);
        assert_eq!(changes(), before);
        told(N::FocusedWindowChanged, 9);
        assert_eq!(changes(), before + 1);
        drop(printing);
        assert!(rests(9, &line[..1]).await < ms(200));
    }

    /// The form came while the planner thought. Asked to wait for it then,
    /// deskmage waited for the next change, and there was none.
    #[tokio::test(start_paused = true)]
    async fn a_wait_sees_what_has_changed_since_the_last_look() {
        let e = engine(Fixed::new(vec![browser_ax(7)]), Fixed::new(Vec::new()));
        let wait = async || {
            let start = Instant::now();
            let batch = Batch {
                id: None,
                mode: ExecMode::Background,
                actions: vec![Action::WaitFor {
                    any: vec![Condition::AxChanged(true)],
                    all: Vec::new(),
                    timeout_ms: 1_000,
                }],
            };
            let r = e.run_batch(batch, None, None).await;
            (r.is_completed(), start.elapsed())
        };
        let created = || {
            let n = crate::events::AxNotification::Created;
            e.router()
                .ax_notification(ElementSource::Ax, n, None, Some(7));
        };
        // What was there when it looked is no change.
        created();
        e.observe().await.unwrap();
        let (done, took) = wait().await;
        assert!(!done && took >= Duration::from_secs(1), "{took:?}");
        e.observe().await.unwrap();
        created();
        let (done, took) = wait().await;
        assert!(done && took < Duration::from_millis(10), "{took:?}");
        // Nor is what came before the last input.
        e.last_input
            .store(e.router().bus().last_seq(), Ordering::SeqCst);
        assert!(!wait().await.0);
    }

    #[tokio::test(start_paused = true)]
    async fn opening_a_page_ends_once_the_browser_is_in_front() {
        let desk = Arc::new(HandsOver {
            front: Mutex::new(app("Notes", 3)),
            asked: tokio::sync::Notify::new(),
        });
        let e = Engine::new(EngineParts {
            primary: desk.clone(),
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
        let open = || Batch {
            id: None,
            mode: ExecMode::Background,
            actions: vec![Action::Navigate {
                url: "https://example.com".into(),
            }],
        };
        let run = tokio::spawn({
            let (e, b) = (e.clone(), open());
            async move { e.run_batch(b, None, None).await }
        });
        desk.asked.notified().await;
        *desk.front.lock().unwrap() = app("Browser", 7);
        e.router().ax_notification(
            ElementSource::Ax,
            crate::events::AxNotification::ApplicationActivated,
            None,
            Some(7),
        );
        let res = run.await.unwrap();
        assert!(res.is_completed(), "{:?}", res.status);
        assert_eq!(res.steps[0].detail.as_deref(), Some("Browser"));
        // It never comes: said, not waited for without end.
        *desk.front.lock().unwrap() = app("Notes", 3);
        let res = e.run_batch(open(), None, None).await;
        assert!(
            matches!(
                &res.status,
                BatchStatus::Failed {
                    error: StepError::Timeout { op: "navigate", .. },
                    ..
                }
            ),
            "{:?}",
            res.status
        );
    }

    /// A computer with these apps, each opened by its whole name only.
    struct Shelf {
        apps: Vec<&'static str>,
        front: Mutex<AppContext>,
        /// The app in front has so many menus open, each in the one before.
        menus: usize,
        /// How often it is looked at before there is a window: first it does
        /// not answer, then it has none.
        blank: usize,
        /// What it says to each of these looks instead.
        refuses: Option<PlatformError>,
        /// It only refuses to be looked at without its page.
        pageless: bool,
        looks: std::sync::atomic::AtomicUsize,
        input: Arc<RecordingInput>,
    }

    impl Shelf {
        fn new(apps: Vec<&'static str>, menus: usize) -> Arc<Self> {
            Self::starting(apps, menus, 0)
        }

        fn starting(apps: Vec<&'static str>, menus: usize, blank: usize) -> Arc<Self> {
            Self::refusing(apps, menus, blank, None)
        }

        fn refusing(
            apps: Vec<&'static str>,
            menus: usize,
            blank: usize,
            refuses: Option<PlatformError>,
        ) -> Arc<Self> {
            Arc::new(Self::with(apps, menus, blank, refuses))
        }

        fn with(
            apps: Vec<&'static str>,
            menus: usize,
            blank: usize,
            refuses: Option<PlatformError>,
        ) -> Self {
            Shelf {
                apps,
                front: Mutex::new(app("Notes", 99)),
                menus,
                blank,
                refuses,
                pageless: false,
                looks: Default::default(),
                input: Arc::default(),
            }
        }

        fn escapes(&self) -> usize {
            let escape = |p: &&Posted| matches!(p, Posted::Key { key, down: true, .. } if *key == Key::Named(NamedKey::Escape));
            self.input.posted().iter().filter(escape).count()
        }

        fn engine(self: &Arc<Self>) -> Arc<Engine> {
            Engine::new(EngineParts {
                primary: self.clone(),
                primary_source: ElementSource::Ax,
                extra: Vec::new(),
                input: self.input.clone(),
                overlay: None,
                audio: None,
                capture: None,
                tools: None,
                grounder: None,
                decisions: None,
                gate: Arc::new(DenyAllGate),
                firewall: Firewall::default(),
                config: EngineConfig {
                    app_activation_timeout: Duration::from_millis(800),
                    app_window_timeout: Duration::from_millis(800),
                    ..EngineConfig::default()
                },
            })
        }
    }

    impl PlatformAccessibility for Shelf {
        fn name(&self) -> &'static str {
            "shelf"
        }
        fn snapshot<'a>(&'a self, s: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
            let n = self.looks.fetch_add(1, Ordering::SeqCst);
            let blank = n < self.blank && (s.with_page || !self.pageless);
            let shown = match (blank, &self.refuses) {
                (true, Some(e)) => Err(e.clone()),
                (true, None) if n == 0 => Err(PlatformError::Backend("it does not answer".into())),
                (true, None) => Ok(Vec::new()),
                (false, _) => Ok(vec![RawSnapshot {
                    source: ElementSource::Ax,
                    app: self.front.lock().unwrap().clone(),
                    elements: vec![el(1, Role::Window, "Untitled", None)],
                }]),
            };
            Box::pin(async { shown })
        }
        fn read_live(&self, _: NativeHandle) -> PlatformFuture<'_, LiveElement> {
            Box::pin(async { Err(PlatformError::ElementGone) })
        }
        fn perform(&self, _: NativeHandle, _: ElementOp) -> PlatformFuture<'_, ()> {
            Box::pin(async { Err(PlatformError::ElementGone) })
        }
        fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
            Box::pin(async { Ok(None) })
        }
        fn hit_test(&self, _: Point) -> PlatformFuture<'_, Option<LiveElement>> {
            Box::pin(async { Ok(None) })
        }
        fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
            let app = self.front.lock().unwrap().clone();
            Box::pin(async move { Ok(app) })
        }
        fn open_app<'a>(&'a self, name: &'a str) -> PlatformFuture<'a, AppContext> {
            let pid = self.apps.iter().position(|a| *a == name);
            Box::pin(async move {
                let pid = pid.ok_or_else(|| PlatformError::NotFound(name.into()))?;
                if self.escapes() < self.menus {
                    return Err(PlatformError::KeyboardHeld("Notes".into()));
                }
                if name == "Hangs" {
                    self.looks.fetch_add(1, Ordering::SeqCst);
                    return std::future::pending().await;
                }
                if name == "Untold" {
                    let name = name.to_string();
                    return Ok(AppContext {
                        name,
                        ..AppContext::default()
                    });
                }
                let opened = app(name, pid as i32);
                *self.front.lock().unwrap() = opened.clone();
                Ok(opened)
            })
        }
        fn installed(&self) -> PlatformFuture<'_, Vec<String>> {
            Box::pin(async { Ok(self.apps.iter().map(|a| a.to_string()).collect()) })
        }
    }

    /// An app that is starting is in front before its window can be read.
    /// Whoever looks next must find the window. One that shows none does not
    /// keep the step for long, and is open all the same.
    #[tokio::test]
    async fn an_app_that_is_starting_is_waited_for_until_it_can_be_read() {
        for (blank, looks) in [(0, 1..2), (3, 4..5), (usize::MAX, 2..100)] {
            let desk = Shelf::starting(vec!["Text Editor"], 0, blank);
            let began = Instant::now();
            let batch = Batch {
                id: None,
                mode: ExecMode::Background,
                actions: vec![Action::OpenApp {
                    name: "Text Editor".into(),
                }],
            };
            let res = desk.engine().run_batch(batch, None, None).await;
            assert!(res.is_completed(), "{blank}: {:?}", res.status);
            let looked = desk.looks.load(Ordering::SeqCst);
            assert!(looks.contains(&looked), "{blank}: looked {looked} times");
            let waited = began.elapsed() >= Duration::from_millis(800);
            assert_eq!(waited, blank == usize::MAX, "{:?}", began.elapsed());
        }
    }

    /// Whoever looks at an app that was opened a moment ago sees its window,
    /// and gets no error. One that needs long is told of, and so is one that
    /// hangs, at once.
    #[tokio::test(start_paused = true)]
    async fn a_look_waits_for_an_app_that_is_starting() {
        let starting = PlatformError::Starting("Notes".into());
        let hangs = PlatformError::Timeout("Notes does not answer".into());
        let limit = Duration::from_millis(800);
        for (blank, says, looks, most) in [
            (0, &starting, 1, Duration::ZERO),
            (3, &starting, 4, 3 * LOOK_AGAIN),
            (usize::MAX, &starting, 9, limit),
            (usize::MAX, &hangs, 1, Duration::ZERO),
        ] {
            let desk = Shelf::refusing(Vec::new(), 0, blank, Some(says.clone()));
            let began = Instant::now();
            let seen = desk.engine().observe().await;
            assert_eq!(began.elapsed(), most, "{says}: {blank}");
            assert_eq!(desk.looks.load(Ordering::SeqCst), looks);
            match seen {
                Ok(s) => assert_eq!(s.elements[0].label, "Untitled"),
                Err(e) => {
                    assert_eq!(blank, usize::MAX);
                    assert_eq!(e, StepError::Platform(says.clone()));
                }
            }
        }
        assert_eq!(starting.to_string(), "Notes is still starting");
    }

    /// A browser tells of its page a moment after the first look, and whoever
    /// looks finds it. One that never does is shown as it is, and no error.
    #[tokio::test(start_paused = true)]
    async fn a_look_waits_for_the_page_of_a_browser() {
        let says = PlatformError::Starting("Chrome".into());
        for (blank, looks, most) in [
            (0, 1, Duration::ZERO),
            (2, 3, 2 * LOOK_AGAIN),
            (usize::MAX, 9, Duration::from_millis(800)),
        ] {
            let desk = Arc::new(Shelf {
                pageless: true,
                ..Shelf::with(Vec::new(), 0, blank, Some(says.clone()))
            });
            let began = Instant::now();
            let seen = desk.engine().observe().await.unwrap();
            assert_eq!(seen.elements[0].label, "Untitled");
            assert_eq!(began.elapsed(), most, "{blank}");
            assert_eq!(desk.looks.load(Ordering::SeqCst), looks);
        }
    }

    /// A person who stops the batch does not wait for the app either, nor
    /// for the system, while that opens one.
    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_the_wait_for_an_app_that_is_starting() {
        let says = PlatformError::Starting("Notes".into());
        let hangs = Action::OpenApp {
            name: "Hangs".into(),
        };
        for action in [Action::Observe {}, hangs] {
            let desk = Shelf::refusing(vec!["Hangs"], 0, usize::MAX, Some(says.clone()));
            let batch = Batch {
                id: None,
                mode: ExecMode::Background,
                actions: vec![action.clone()],
            };
            let cancel = BatchCancel::new();
            let e = desk.engine();
            let began = Instant::now();
            let stop = async {
                while desk.looks.load(Ordering::SeqCst) == 0 {
                    tokio::task::yield_now().await;
                }
                cancel.cancel(AbortCause::DoubleEscape);
            };
            let ran = e.run_batch_with(batch, None, None, cancel.clone());
            let ran = async {
                let ended = tokio::time::timeout(Duration::from_secs(9), ran).await;
                ended.unwrap_or_else(|_| panic!("{action:?} goes on"))
            };
            let (res, ()) = tokio::join!(ran, stop);
            assert!(!res.is_completed(), "{:?}", res.status);
            assert!(began.elapsed() < LOOK_AGAIN, "{:?}", began.elapsed());
        }
    }

    /// On Wayland nothing tells what is in front if that app does not. Then
    /// it is open if whoever opened it says so, unless another one is there.
    #[tokio::test]
    async fn an_app_that_tells_nothing_of_itself_is_open_once_it_is_said_to_be() {
        for (front, there) in [(AppContext::default(), true), (app("Notes", 99), false)] {
            let desk = Shelf::new(vec!["Untold"], 0);
            *desk.front.lock().unwrap() = front;
            let batch = Batch {
                id: None,
                mode: ExecMode::Background,
                actions: vec![Action::OpenApp {
                    name: "Untold".into(),
                }],
            };
            let res = desk.engine().run_batch(batch, None, None).await;
            assert_eq!(res.is_completed(), there, "{:?}", res.status);
            // There is nothing to read. A step that failed looks around once.
            assert_eq!(desk.looks.load(Ordering::SeqCst), usize::from(!there));
        }
    }

    #[tokio::test]
    async fn an_app_opens_by_a_part_of_its_name_or_as_another_system_calls_it() {
        let apps = vec![
            "Files",
            "Google Chrome",
            "Keychain Access",
            "System Settings",
        ];
        let desk = Shelf::new(apps, 0);
        let e = desk.engine();
        let open = async |name: &str| {
            let batch = Batch {
                id: None,
                mode: ExecMode::Background,
                actions: vec![Action::OpenApp { name: name.into() }],
            };
            e.run_batch(batch, None, None).await
        };
        for (asked, there) in [("Chrome", "Google Chrome"), ("Finder", "Files")] {
            let res = open(asked).await;
            assert!(res.is_completed(), "{asked}: {:?}", res.status);
            assert_eq!(res.steps[0].detail.as_deref(), Some(there));
        }
        // One that would ask first if it were named is not opened under
        // another name. It can be asked for by its own.
        for (asked, there) in [
            ("Settings", "System Settings"),
            ("Access", "Keychain Access"),
        ] {
            let res = open(asked).await;
            let BatchStatus::Failed { error, .. } = &res.status else {
                panic!("{asked}: {:?}", res.status)
            };
            let StepError::NoSuchApp { installed, .. } = error else {
                panic!("{asked}: {error:?}")
            };
            assert_eq!(installed[0], there);
            assert_eq!(desk.front.lock().unwrap().name, "Files", "{asked}");
        }
        let res = open("Photoshop").await;
        let BatchStatus::Failed { error, .. } = &res.status else {
            panic!("{:?}", res.status)
        };
        assert_eq!(error.kind(), "not_found");
        assert_eq!(
            error.to_string(),
            "no app is called \"Photoshop\"; installed: Files, Google Chrome, Keychain Access, \
             System Settings"
        );
        assert_eq!(desk.escapes(), 0);
    }

    #[tokio::test]
    async fn a_menu_that_keeps_the_keyboard_is_closed_before_another_app_is_opened() {
        for (menus, asked, opens) in [(1, "Files", true), (2, "Finder", true), (9, "Files", false)]
        {
            let desk = Shelf::new(vec!["Files"], menus);
            let batch = Batch {
                id: None,
                mode: ExecMode::Background,
                actions: vec![Action::OpenApp { name: asked.into() }],
            };
            let res = desk.engine().run_batch(batch, None, None).await;
            assert_eq!(res.is_completed(), opens, "{asked}: {:?}", res.status);
            assert_eq!(desk.escapes(), menus.min(3));
            if !opens {
                let BatchStatus::Failed { error, .. } = &res.status else {
                    panic!("{:?}", res.status)
                };
                assert!(error.to_string().contains("Notes keeps the keyboard"));
            }
        }
    }

    #[tokio::test]
    async fn an_outside_observe_is_refused_while_a_batch_runs() {
        let e = engine(Fixed::new(vec![browser_ax(7)]), Fixed::new(vec![page(7)]));
        let first = e.observe().await.unwrap();
        let (tx, rx) = mpsc::channel::<Action>(4);
        let (etx, mut events) = mpsc::unbounded_channel();
        let batch = {
            let e = e.clone();
            tokio::spawn(async move {
                e.run_stream_with(
                    "b".into(),
                    ExecMode::Background,
                    rx,
                    None,
                    Some(etx),
                    BatchCancel::new(),
                )
                .await
            })
        };
        // The batch's own observe step installs, mid-batch.
        tx.send(Action::Observe {}).await.unwrap();
        let Some(BatchEvent::Step(step)) = events.recv().await else {
            panic!("no step report")
        };
        assert_eq!(step.outcome, StepOutcome::Done, "{step:?}");
        let mid = e.snapshot().unwrap();
        assert_eq!(mid.generation, first.generation + 1);
        // While the batch waits for its next action, another client's
        // observe would make the batch's refs stale: it is refused, and the
        // batch's generation stays.
        assert_eq!(e.observe().await.unwrap_err(), StepError::Busy);
        assert_eq!(StepError::Busy.kind(), "busy");
        assert_eq!(e.snapshot().unwrap().generation, mid.generation);
        drop(tx);
        assert!(batch.await.unwrap().is_completed());
        // Once it has ended, observing works again.
        assert_eq!(e.observe().await.unwrap().generation, mid.generation + 1);
    }

    #[tokio::test]
    async fn a_page_backend_replaces_the_os_view_of_its_own_page() {
        let extra = Fixed::new(vec![page(7)]);
        let e = engine(Fixed::new(vec![browser_ax(7)]), extra.clone());
        let s = e.observe().await.unwrap();
        assert_eq!(
            labels(&s),
            [
                (ElementSource::Ax, "Inbox"),
                (ElementSource::Ax, "Back"),
                (ElementSource::Ax, "Inbox"),
                (ElementSource::Ax, "Address"),
                (ElementSource::Cdp, "Compose"),
            ]
        );
        assert_eq!(*extra.asked.lock().unwrap(), [Some(7)], "asked by pid");
        // Parents survive the pruning.
        let ax: Vec<Option<u32>> = s.elements[..4].iter().map(|e| e.parent).collect();
        assert_eq!(ax[1], Some(0));
        assert_eq!(ax[3], Some(0));
    }

    #[tokio::test]
    async fn a_browser_in_the_background_is_not_observed() {
        let notes = RawSnapshot {
            source: ElementSource::Ax,
            app: app("Notes", 9),
            elements: vec![el(1, Role::Window, "Notes", None)],
        };
        let e = engine(Fixed::new(vec![notes]), Fixed::new(vec![page(7)]));
        let s = e.observe().await.unwrap();
        assert_eq!(labels(&s), [(ElementSource::Ax, "Notes")]);
    }

    #[tokio::test]
    async fn a_failing_page_backend_leaves_the_os_view_whole() {
        let extra = Arc::new(Fixed {
            parts: vec![page(7)],
            asked: Mutex::default(),
            fail: true,
            keys: None,
        });
        let e = engine(Fixed::new(vec![browser_ax(7)]), extra);
        let s = e.observe().await.unwrap();
        assert_eq!(s.elements.len(), 6);
        assert!(s.elements.iter().all(|e| e.source == ElementSource::Ax));
    }

    /// With the browser in front, a key goes to its page backend when that
    /// takes keys, outside Drive mode; otherwise it is OS input.
    #[tokio::test]
    async fn keys_go_through_a_page_backend_that_takes_them_outside_drive() {
        use crate::input::recording::Posted;
        for (mode, takes, via_page, dest) in [
            (ExecMode::Background, true, true, None),
            (ExecMode::Drive, true, false, Some(KeyDest::Hid)),
            (ExecMode::Background, false, false, Some(KeyDest::Pid(7))),
        ] {
            let tab = Arc::new(Fixed {
                parts: vec![page(7)],
                asked: Mutex::default(),
                fail: false,
                keys: takes.then(Mutex::default),
            });
            let input = Arc::new(RecordingInput::default());
            let e = Engine::new(EngineParts {
                primary: Fixed::new(vec![browser_ax(7)]),
                primary_source: ElementSource::Ax,
                extra: vec![(ElementSource::Cdp, tab.clone())],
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
            let batch = Batch {
                id: None,
                mode,
                actions: vec![Action::Key {
                    combo: "cmd+Return".parse().unwrap(),
                    target: None,
                }],
            };
            let r = e.run_batch(batch, None, None).await;
            assert_eq!(r.status, BatchStatus::Completed, "{mode:?}: {:#?}", r.steps);
            let pressed: Vec<String> = tab
                .keys
                .as_ref()
                .map(|k| k.lock().unwrap().clone())
                .unwrap_or_default();
            let posted = input.posted();
            assert_eq!(!pressed.is_empty(), via_page, "{mode:?}: {pressed:?}");
            if via_page {
                assert_eq!(pressed, ["cmd+Return"]);
                assert!(posted.is_empty(), "{posted:?}");
            }
            if let Some(dest) = dest {
                assert_eq!(posted.len(), 4, "{mode:?}: {posted:?}");
                assert!(
                    posted
                        .iter()
                        .all(|p| matches!(p, Posted::Key { dest: d, .. } if *d == dest)),
                    "{mode:?}: {posted:?}"
                );
            }
        }
    }

    /// The form for an event, as GNOME's Calendar has it: what is typed into
    /// its date it reads when the focus comes to that field or leaves it, and
    /// it saves what it has read.
    #[derive(Clone, Copy, Default)]
    struct Form {
        /// Accessibility moves the focus (GTK 3, Qt), or only a click does
        /// (GTK 4).
        focuses: bool,
        /// It is known to read so.
        known: bool,
        /// Its window is behind another app's.
        behind: bool,
        /// Something else lies here.
        covered: Option<u64>,
        /// It opens with a press on "Today", this long after it.
        opens: Option<Duration>,
    }

    /// The same on the screen.
    struct OpenForm {
        its: Form,
        /// When it is there.
        from: Mutex<Option<Instant>>,
        looks: AtomicUsize,
        focus: Mutex<u64>,
        date: Mutex<String>,
        read: Mutex<String>,
        saved: Mutex<Vec<String>>,
        /// What was clicked, and which buttons were pressed without.
        clicked: Mutex<Vec<u64>>,
        pressed: Mutex<Vec<u64>>,
        input: RecordingInput,
    }

    impl OpenForm {
        const DATE: u64 = 3;
        const SAVE: u64 = 4;

        fn elements() -> Vec<RawElement> {
            let mut all = vec![
                el(1, Role::Window, "Calendar", None),
                el(2, Role::TextField, "Title", Some(0)),
                el(Self::DATE, Role::TextField, "Date", Some(0)),
                el(Self::SAVE, Role::Button, "Save", Some(0)),
                el(5, Role::Button, "Today", Some(0)),
            ];
            for (i, e) in all.iter_mut().enumerate() {
                e.frame = Rect::new(10.0, 40.0 * i as f64, 100.0, 20.0);
            }
            all[0].frame = Rect::new(0.0, 0.0, 300.0, 300.0);
            all
        }

        fn live(&self, h: u64) -> Option<LiveElement> {
            let e = Self::elements().into_iter().find(|e| e.handle.0 == h)?;
            Some(LiveElement {
                role: e.role,
                label: e.label,
                value: (h == Self::DATE).then(|| self.date.lock().unwrap().clone()),
                frame: e.frame,
                placed: true,
                enabled: true,
                focused: *self.focus.lock().unwrap() == h,
                secure: false,
                parent_label: None,
                autocomplete: None,
                input_type: None,
                by_keys: false,
                identity: h,
                handle: e.handle,
                app: app("Calendar", 7),
            })
        }

        fn at(at: Point) -> u64 {
            let mut all = Self::elements().into_iter().skip(1);
            all.find(|e| e.frame.contains(at)).map_or(1, |e| e.handle.0)
        }

        fn focus_on(&self, h: u64) {
            let before = std::mem::replace(&mut *self.focus.lock().unwrap(), h);
            if before != h && (before == Self::DATE || h == Self::DATE) {
                *self.read.lock().unwrap() = self.date.lock().unwrap().clone();
            }
        }

        fn is_there(&self) -> bool {
            self.from
                .lock()
                .unwrap()
                .is_some_and(|t| t <= Instant::now())
        }

        fn does(&self, h: u64) {
            if let (5, Some(wait)) = (h, self.its.opens) {
                *self.from.lock().unwrap() = Some(Instant::now() + wait);
            }
            if h == Self::SAVE {
                let read = self.read.lock().unwrap().clone();
                self.saved.lock().unwrap().push(read);
            }
        }

        fn new(its: Form) -> (Arc<Self>, Arc<Engine>) {
            let form = Arc::new(Self {
                its,
                from: Mutex::new(its.opens.is_none().then(Instant::now)),
                looks: AtomicUsize::new(0),
                focus: Mutex::new(2),
                date: Mutex::new("12/26/26".into()),
                read: Mutex::new("12/26/26".into()),
                saved: Mutex::default(),
                clicked: Mutex::default(),
                pressed: Mutex::default(),
                input: RecordingInput::default(),
            });
            let engine = Engine::new(EngineParts {
                primary: form.clone(),
                primary_source: ElementSource::Ax,
                extra: Vec::new(),
                input: form.clone(),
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
            (form, engine)
        }
    }

    impl PlatformAccessibility for OpenForm {
        fn name(&self) -> &'static str {
            "form"
        }
        fn snapshot<'a>(&'a self, _: &'a ObserveScope) -> PlatformFuture<'a, Vec<RawSnapshot>> {
            self.looks.fetch_add(1, Ordering::SeqCst);
            let mut elements = Self::elements();
            if !self.is_there() {
                elements.retain(|e| [1, 5].contains(&e.handle.0));
            }
            let form = RawSnapshot {
                source: ElementSource::Ax,
                app: app("Calendar", 7),
                elements,
            };
            Box::pin(async move { Ok(vec![form]) })
        }
        fn read_live(&self, h: NativeHandle) -> PlatformFuture<'_, LiveElement> {
            Box::pin(async move { self.live(h.0).ok_or(PlatformError::ElementGone) })
        }
        fn perform(&self, h: NativeHandle, op: ElementOp) -> PlatformFuture<'_, ()> {
            Box::pin(async move {
                match op {
                    ElementOp::Focus if self.its.focuses => self.focus_on(h.0),
                    ElementOp::SetValue(v) if h.0 == Self::DATE => *self.date.lock().unwrap() = v,
                    ElementOp::Press => {
                        self.pressed.lock().unwrap().push(h.0);
                        self.does(h.0);
                    }
                    _ => return Err(PlatformError::unsupported("it does not do that")),
                }
                Ok(())
            })
        }
        fn offers<'a>(&'a self, _: NativeHandle, op: &'a ElementOp) -> PlatformFuture<'a, bool> {
            Box::pin(async move { Ok(*op != ElementOp::Focus || self.its.focuses) })
        }
        fn reads_on_leaving(&self, _: NativeHandle) -> PlatformFuture<'_, bool> {
            Box::pin(async { Ok(self.its.known) })
        }
        fn focused(&self) -> PlatformFuture<'_, Option<LiveElement>> {
            let on = match self.is_there() {
                true => *self.focus.lock().unwrap(),
                false => 5,
            };
            Box::pin(async move { Ok(self.live(on)) })
        }
        fn hit_test(&self, at: Point) -> PlatformFuture<'_, Option<LiveElement>> {
            let there = Self::at(at);
            let hit = self
                .live(there)
                .map(|l| match self.its.covered == Some(there) {
                    true => LiveElement {
                        app: app("Popup", 9),
                        ..l
                    },
                    false => l,
                });
            Box::pin(async move { Ok(hit) })
        }
        fn frontmost(&self) -> PlatformFuture<'_, AppContext> {
            let front = match self.its.behind {
                true => app("Notes", 9),
                false => app("Calendar", 7),
            };
            Box::pin(async move { Ok(front) })
        }
    }

    impl PlatformInput for OpenForm {
        fn post_key(&self, key: Key, down: bool, dest: KeyDest) -> PlatformResult<()> {
            self.input.post_key(key, down, dest)
        }
        fn post_text(&self, text: &str, dest: KeyDest) -> PlatformResult<()> {
            self.input.post_text(text, dest)
        }
        fn post_mouse(&self, ev: crate::platform::MouseEvent) -> PlatformResult<()> {
            use crate::platform::MouseEventKind::{Down, Up};
            let there = Self::at(ev.at);
            match ev.kind {
                Down(_) => {
                    self.clicked.lock().unwrap().push(there);
                    self.focus_on(there);
                }
                Up(_) => self.does(there),
                _ => {}
            }
            self.input.post_mouse(ev)
        }
        fn post_scroll(&self, at: Point, dx: i32, dy: i32) -> PlatformResult<()> {
            self.input.post_scroll(at, dx, dy)
        }
        fn cursor_position(&self) -> PlatformResult<Point> {
            self.input.cursor_position()
        }
    }

    /// A date that is filled in counts, and is not only shown: the focus goes
    /// to the field, and leaves it before the button is pressed. In one plan
    /// or in two.
    #[tokio::test]
    async fn a_field_is_left_as_a_person_leaves_it() {
        use ExecMode::{Auto, Background, Drive};
        const NEW: &str = "12/31/26";
        const OLD: &str = "12/26/26";
        // What the mouse clicks, what is pressed without it, and the day that
        // is saved. "Today" (5) comes after it, when the field was left.
        let focuses = |behind| Form {
            focuses: true,
            known: true,
            behind,
            ..Form::default()
        };
        let is_clicked = |covered| Form {
            known: true,
            covered,
            ..Form::default()
        };
        for (its, mode, clicked, pressed, day) in [
            (focuses(false), Auto, vec![], vec![4, 5], NEW),
            (focuses(false), Background, vec![], vec![4, 5], NEW),
            (is_clicked(None), Auto, vec![3, 4], vec![5], NEW),
            (is_clicked(None), Drive, vec![3, 4], vec![5], NEW),
            // The background takes no mouse, and no window to the front.
            (is_clicked(None), Background, vec![], vec![4, 5], OLD),
            (focuses(true), Background, vec![], vec![4, 5], OLD),
            // What can't be clicked is done as ever.
            (is_clicked(Some(4)), Auto, vec![3, 5], vec![4], OLD),
            (is_clicked(Some(3)), Auto, vec![4], vec![5], OLD),
            (Form::default(), Auto, vec![], vec![4, 5], OLD),
        ] {
            for plans in [1, 2] {
                let (form, e) = OpenForm::new(its);
                let press = |name| Action::Press {
                    target: Target::label(name),
                };
                let fill = Action::SetValue {
                    target: Target::label("Date"),
                    value: NEW.into(),
                };
                e.observe().await.unwrap();
                let mut batches = vec![vec![fill, press("Save"), press("Today")]];
                if plans == 2 {
                    let rest = batches[0].split_off(1);
                    batches.push(rest);
                }
                let case = format!("{mode:?} {clicked:?} {pressed:?} {day} {plans}");
                for actions in batches {
                    let batch = Batch {
                        id: None,
                        mode,
                        actions,
                    };
                    let res = e.run_batch(batch, None, None).await;
                    assert!(res.is_completed(), "{case}: {res:?}");
                }
                assert_eq!(*form.saved.lock().unwrap(), [day], "{case}");
                assert_eq!(*form.clicked.lock().unwrap(), clicked, "{case}");
                assert_eq!(*form.pressed.lock().unwrap(), pressed, "{case}");
                let moved = *form.focus.lock().unwrap() != 2;
                assert_eq!(moved, day == NEW || !clicked.is_empty(), "{case}");
            }
        }
    }

    /// What a button opens is there a moment after its press returned. Who
    /// plans the next step with it cannot know that: a name that is nowhere
    /// is looked for once more then. If nothing was done, it is missing.
    #[tokio::test(start_paused = true)]
    async fn what_a_step_opens_is_waited_for() {
        use ExecMode::{Auto, Background, Drive};
        let press = |name| Action::Press {
            target: Target::label(name),
        };
        let fill = |name| Action::SetValue {
            target: Target::label(name),
            value: "12/31/26".into(),
        };
        let ms = Duration::from_millis;
        let run = async |mode, opens, actions: Vec<Action>| {
            let (form, e) = OpenForm::new(Form {
                focuses: true,
                known: true,
                opens: Some(opens),
                ..Form::default()
            });
            e.observe().await.unwrap();
            let looks = form.looks.load(Ordering::SeqCst);
            let batch = Batch {
                id: None,
                mode,
                actions,
            };
            let res = e.run_batch(batch, None, None).await;
            let looks = form.looks.load(Ordering::SeqCst) - looks;
            (form, res, looks)
        };
        for mode in [Auto, Background, Drive] {
            let steps = vec![press("Today"), fill("Date"), press("Save")];
            let (form, res, _) = run(mode, ms(200), steps).await;
            assert!(res.is_completed(), "{mode:?}: {res:?}");
            assert_eq!(*form.saved.lock().unwrap(), ["12/31/26"], "{mode:?}");
            // It never comes, or is called something else.
            for (opens, name) in [(ms(60_000), "Date"), (ms(200), "Day")] {
                let steps = vec![press("Today"), fill(name), press("Save")];
                let (form, res, _) = run(mode, opens, steps).await;
                let BatchStatus::Failed { step: 1, error } = &res.status else {
                    panic!("{mode:?}: {res:?}")
                };
                assert_eq!(error.kind(), "not_found", "{mode:?}");
                assert!(form.saved.lock().unwrap().is_empty(), "{mode:?}");
            }
            // Nothing was done before: one look is enough, and the one that
            // follows each failure.
            let (_, res, looks) = run(mode, ms(200), vec![fill("Date")]).await;
            assert!(matches!(res.status, BatchStatus::Failed { step: 0, .. }));
            assert_eq!(looks, 2, "{mode:?}");
        }
    }

    #[test]
    fn pruning_keeps_the_web_area_and_survives_bad_parents() {
        let mut p = browser_ax(7);
        p.elements.push(el(7, Role::Button, "Loop", Some(6))); // its own parent
        p.elements.push(el(8, Role::Button, "Dangling", Some(99)));
        prune_web_content(&mut p);
        let kept: Vec<&str> = p.elements.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(
            kept,
            ["Inbox", "Back", "Inbox", "Address", "Loop", "Dangling"]
        );
        assert_eq!(p.elements[4].parent, Some(4));
        assert_eq!(p.elements[5].parent, None);
    }
}
