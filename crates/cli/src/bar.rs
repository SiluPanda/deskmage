//! What is typed in the command bar: what carries it out, and what the
//! user sees of it.
//!
//! An instant command runs as it is. Anything else is a task
//! ([`deskmage_brain::task`]): a playbook that matches it, else the
//! planner. So is "open trip ideas", if there is no such app. The pill
//! follows it. The engine names each step as it runs;
//! this says when the model is thinking, and how it ended: the answer, a
//! question only the user can answer, or what went wrong. What is typed
//! after a question answers it.
//!
//! Where a request needs a model and there is none, the bar offers to get
//! one. It is downloaded only after a yes, and beside whatever else is
//! asked meanwhile. The request is not carried out by itself once the
//! model is here, as the user may be busy with something else by then: the
//! bar asks first.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use deskmage_brain::advisor::Advisor;
use deskmage_brain::instant::{Grammar, KeyStyle, Route, Tier0};
use deskmage_brain::planner::{Planner, compact};
use deskmage_brain::task::{
    Progress, Task, TaskConfig, TaskOutcome, TaskReport, TaskStop, is_verdict, with_answer,
};
use deskmage_core::action::{Action, Batch, ExecMode};
use deskmage_core::decide::DecisionGate;
use deskmage_core::platform::PillMode;
use deskmage_core::playbook::PlaybookStore;
use deskmage_core::runner::{BatchStatus, Engine, StepError};
use deskmage_core::sovereignty::AbortCause;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::models::PlanningModel;
use crate::told::{ending, lacked_a_planner, no_app, own_words, thinking};

/// What the pill says while everything is stopped, until the user resumes.
pub const STOPPED: &str = "Stopped. Click here to go on.";

/// How much of a request a line about it quotes.
const QUOTED: usize = 60;

/// Where the user sees how it goes.
pub trait View: Send + Sync {
    fn pill(&self, mode: PillMode, text: &str);
    /// Whether what is typed next answers a question.
    fn answering(&self, yes: bool);
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type Find = dyn Fn() -> Result<Arc<dyn Planner>, String> + Send + Sync;

/// Downloads a model that plans, where there is none.
pub trait Getter: Send + Sync {
    /// How much is still to come, in words ("3.40 GB"). `None`: nothing.
    fn left(&self) -> Option<String>;
    /// Where it comes from, in words ("Hugging Face and GitHub").
    fn source(&self) -> String;
    /// Download it, until it is here or `stop` is cancelled. `told` hears
    /// how far it is ("12% of 3.40 GB"). Blocking.
    fn get(
        &self,
        told: &mut (dyn FnMut(String) + Send),
        stop: &CancellationToken,
    ) -> Result<(), String>;
}

/// How far a download is.
#[derive(Clone, Debug)]
enum Download {
    /// In words, once anything has come.
    Under(Option<String>),
    Here,
    Failed(String),
}

/// A download, which stops when this is dropped.
struct Getting {
    now: watch::Receiver<Download>,
    _stop: DropGuard,
}

/// What carries out the requests no instant command or playbook does.
pub struct Planning {
    find: Box<Find>,
    found: Mutex<Option<Arc<dyn Planner>>>,
    advisor: Option<Arc<dyn Planner>>,
    getter: Option<Arc<dyn Getter>>,
    getting: Mutex<Option<Getting>>,
}

impl Planning {
    /// `find` is called (it may block) whenever a planner is needed, until
    /// it finds one: a model installed while the app runs is used without
    /// starting the app again. Its error is shown to the user.
    pub fn new(
        find: impl Fn() -> Result<Arc<dyn Planner>, String> + Send + Sync + 'static,
    ) -> Self {
        Planning {
            find: Box::new(find),
            found: Mutex::new(None),
            advisor: None,
            getter: None,
            getting: Mutex::new(None),
        }
    }

    /// The planning model installed on this computer, run by
    /// `llama_server` (or the one found here). Where there is none, the
    /// user is offered one.
    pub fn installed(llama_server: Option<PathBuf>) -> Self {
        let getter = PlanningModel::new(llama_server.clone());
        Self::new(move || crate::task::installed_planner(llama_server.as_ref(), None))
            .with_getter(getter.map(|g| Arc::new(g) as Arc<dyn Getter>))
    }

    /// What gets a planner where there is none, if the user agrees.
    pub fn with_getter(mut self, getter: Option<Arc<dyn Getter>>) -> Self {
        self.getter = getter;
        self
    }

    pub fn with(planner: Arc<dyn Planner>) -> Self {
        Self::new(move || Ok(planner.clone()))
    }

    /// No planner, and `why`.
    pub fn without(why: impl Into<String>) -> Self {
        let why = why.into();
        Self::new(move || Err(why.clone()))
    }

    /// Asked for advice when the planner is stuck.
    pub fn with_advisor(mut self, advisor: Option<Arc<dyn Planner>>) -> Self {
        self.advisor = advisor;
        self
    }

    /// The planner, or why there is none. Blocking.
    fn planner(&self) -> Result<Arc<dyn Planner>, String> {
        let mut found = lock(&self.found);
        if let Some(p) = &*found {
            return Ok(p.clone());
        }
        let p = (self.find)()?;
        *found = Some(p.clone());
        Ok(p)
    }

    /// Start the download, unless it runs already.
    fn get(&self) {
        let mut getting = lock(&self.getting);
        let Some(getter) = self.getter.clone().filter(|_| getting.is_none()) else {
            return;
        };
        let (tx, now) = watch::channel(Download::Under(None));
        let stop = CancellationToken::new();
        *getting = Some(Getting {
            now,
            _stop: stop.clone().drop_guard(),
        });
        tokio::task::spawn_blocking(move || {
            let mut told = |line| {
                tx.send_replace(Download::Under(Some(line)));
            };
            let end = match getter.get(&mut told, &stop) {
                Ok(()) => Download::Here,
                Err(why) => Download::Failed(why),
            };
            tx.send_replace(end);
        });
    }

    /// The download that runs, if one does, or that ended and nobody was
    /// told.
    fn getting(&self) -> Option<watch::Receiver<Download>> {
        lock(&self.getting).as_ref().map(|g| g.now.clone())
    }

    /// Stop the download, if one runs, and forget it.
    fn stop_getting(&self) {
        lock(&self.getting).take();
    }
}

impl std::fmt::Debug for Planning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let found = lock(&self.found).as_ref().map(|p| p.model().to_string());
        f.debug_struct("Planning")
            .field("found", &found)
            .field("advisor", &self.advisor.as_ref().map(|p| p.model()))
            .finish_non_exhaustive()
    }
}

/// What was typed, and what it is.
#[derive(Clone, Debug)]
pub struct Typed {
    /// As typed. After a "yes", what it says yes to.
    pub text: String,
    /// What to do: the text, with the question it answers if it does.
    pub request: String,
    pub route: Route,
    /// It says yes to the download the request needs first.
    get: bool,
}

/// A request that ended with a question.
struct Asked {
    request: String,
    question: String,
    by: Asker,
}

/// Who asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asker {
    /// The planner, something about the request.
    Planner,
    /// The bar, whether to download the model that the request needs.
    Offer,
    /// The bar, whether to do it now that the model is here.
    Arrival,
}

/// Whether `text` is a yes or a no. `None`: neither.
pub(crate) fn agrees(text: &str) -> Option<bool> {
    let mut words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    // "Yes, yes."
    words.dedup();
    let is = |words: &[String]| match words.join(" ").as_str() {
        "y" | "yes" | "yeah" | "yep" | "ok" | "okay" | "sure" | "please" | "please do"
        | "do it" | "do it now" | "get it" | "go" | "go ahead" | "go on" | "download"
        | "download it" => Some(true),
        "n" | "no" | "nope" | "no thanks" | "no thank you" | "not now" | "later" | "never mind"
        | "nevermind" => Some(false),
        _ => None,
    };
    // "Yes, go ahead."
    is(&words).or_else(|| {
        let (first, rest) = words.split_first()?;
        let answer = is(std::slice::from_ref(first))?;
        (is(rest)? == answer).then_some(answer)
    })
}

/// What runs the command bar's commands. One runs at a time: the shell
/// sees to that.
pub struct Bar {
    engine: Arc<Engine>,
    view: Arc<dyn View>,
    tier0: Mutex<Tier0>,
    playbooks: Option<PlaybookStore>,
    planning: Arc<Planning>,
    gate: Option<DecisionGate>,
    asked: Mutex<Option<Asked>>,
    /// The last request that has to wait for the model being downloaded.
    waiting: Mutex<Option<String>>,
}

impl Bar {
    /// Instant commands only, until it is given more.
    pub fn new(engine: Arc<Engine>, view: Arc<dyn View>) -> Self {
        Bar {
            engine,
            view,
            tier0: Mutex::new(Tier0::new(Grammar::new(KeyStyle::HERE))),
            playbooks: None,
            planning: Arc::new(Planning::without(
                "it is not an instant command, and nothing else is set up to do it",
            )),
            gate: None,
            asked: Mutex::new(None),
            waiting: Mutex::new(None),
        }
    }

    /// Requests that match a playbook in `store` replay it, with no model.
    pub fn with_playbooks(mut self, store: Option<PlaybookStore>) -> Self {
        self.playbooks = store;
        self
    }

    /// The rest is planned.
    pub fn with_planning(mut self, planning: Arc<Planning>) -> Self {
        self.planning = planning;
        self
    }

    /// A planner's "done" is checked against the screen.
    pub fn with_gate(mut self, gate: Option<DecisionGate>) -> Self {
        self.gate = gate;
        self
    }

    /// The bar is open. What is typed may need the model: it loads while
    /// the user types.
    pub fn opened(&self) {
        let planning = self.planning.clone();
        tokio::task::spawn_blocking(move || {
            if let Ok(p) = planning.planner() {
                p.warm();
            }
        });
    }

    /// Whether a question waits for its answer.
    pub fn is_asking(&self) -> bool {
        lock(&self.asked).is_some()
    }

    /// The question is not answered after all (the bar was closed with
    /// nothing typed, or "stop" was).
    pub fn dismissed(&self) {
        if self.take_question().is_some() {
            self.view.pill(PillMode::Idle, "");
        }
    }

    fn take_question(&self) -> Option<Asked> {
        let asked = lock(&self.asked).take();
        if asked.is_some() {
            self.view.answering(false);
        }
        asked
    }

    /// What `text` is, at the moment it is typed. After a question it is
    /// the answer, unless it is a control word ("stop"). `None`: it says
    /// no, and there is nothing to do.
    pub fn read(&self, text: String) -> Option<Typed> {
        let route = lock(&self.tier0).route(&text);
        let asked = match route {
            Route::Stop | Route::Pause | Route::Resume => None,
            Route::Run { .. } | Route::Planner => self.take_question(),
        };
        Some(match asked.map(|a| (a.by, agrees(&text), a)) {
            Some((Asker::Planner, _, a)) => Typed {
                request: with_answer(&a.request, &a.question, &text),
                text,
                route: Route::Planner,
                get: false,
            },
            Some((by, Some(true), a)) => Typed {
                text: a.request.clone(),
                request: a.request,
                route: Route::Planner,
                get: by == Asker::Offer,
            },
            Some((_, Some(false), _)) => {
                self.view.pill(PillMode::Idle, "");
                return None;
            }
            // What is typed instead of a yes or a no is a request of its
            // own.
            Some((_, None, _)) | None => Typed {
                request: text.clone(),
                text,
                route,
                get: false,
            },
        })
    }

    /// Carry out what was typed, until it ends or `stop` stops it.
    pub async fn run(&self, typed: Typed, stop: TaskStop) {
        // Asked by the command before this one, but after this was typed:
        // this is no answer to it.
        self.take_question();
        if stop.cause().is_some() {
            return self.stopped();
        }
        // Whether it leaves the user something to read.
        let mut said = false;
        match &typed.route {
            Route::Run { rule, actions } => {
                said = self.instant(&typed, rule, actions, &stop).await;
            }
            Route::Planner if typed.get => {
                *lock(&self.waiting) = Some(typed.request.clone());
                self.planning.get();
            }
            Route::Planner => self.task(&typed, &stop).await,
            // The shell acts on control words itself.
            Route::Stop | Route::Pause | Route::Resume => {}
        }
        if let Some(now) = self.planning.getting() {
            self.follow_download(now, said, &stop).await;
        }
    }

    /// The user stopped it: there is nothing to say, unless everything is
    /// stopped until they resume.
    fn stopped(&self) {
        if self.engine.kill_switch().is_latched() {
            self.view.pill(PillMode::Stopped, STOPPED);
        } else {
            self.view.pill(PillMode::Idle, "");
        }
    }

    /// Tell how far the download is: until the model is here, or until
    /// `stop`. A newer command is one: the download goes on beside it, and
    /// that command follows it from there. `said`: the pill has something
    /// for the user to read, until there is news.
    async fn follow_download(
        &self,
        mut now: watch::Receiver<Download>,
        said: bool,
        stop: &TaskStop,
    ) {
        let kill = self.engine.kill_switch();
        let mut quiet = said;
        loop {
            let token = kill.token();
            if kill.is_latched() || stop.cause().is_some_and(|c| c != AbortCause::ClientRequest) {
                self.stop_download();
            }
            if kill.is_latched() || stop.cause().is_some() {
                return self.stopped();
            }
            let is = now.borrow_and_update().clone();
            match is {
                Download::Under(_) if std::mem::take(&mut quiet) => {}
                Download::Under(None) => self.view.pill(PillMode::Thinking, "Getting the model…"),
                Download::Under(Some(far)) => self.view.pill(
                    PillMode::Thinking,
                    &format!("Getting the model: {far} (Esc Esc stops it)"),
                ),
                Download::Here => return self.arrived(),
                Download::Failed(why) => {
                    self.stop_download();
                    let line = format!("The model is not here yet: {why}");
                    return self.view.pill(PillMode::Idle, &line);
                }
            }
            tokio::select! {
                biased;
                () = stop.wait() => {}
                // Everything is stopped, or only what ran in the engine.
                () = token.cancelled() => {}
                news = now.changed() => if news.is_err() {
                    self.stop_download();
                    return self.view.pill(PillMode::Idle, "The download stopped.");
                }
            }
        }
    }

    /// Stop the download of a model, if one runs. What there is of it is
    /// kept for the next time.
    pub fn stop_download(&self) {
        self.planning.stop_getting();
        lock(&self.waiting).take();
    }

    /// The model is here.
    fn arrived(&self) {
        self.planning.stop_getting();
        let waiting = lock(&self.waiting).take();
        match waiting {
            Some(request) => {
                let question = format!("The model is here. Do {} now?", quoted(&request));
                self.ask(request, &question, Asker::Arrival);
            }
            None => self.view.pill(
                PillMode::Idle,
                "The model is here. Press ⌃⌥Space and type what you want.",
            ),
        }
    }

    /// Run an instant command. Whether the pill says what went wrong.
    async fn instant(
        &self,
        typed: &Typed,
        rule: &str,
        actions: &[Action],
        stop: &TaskStop,
    ) -> bool {
        let batch = Batch {
            id: Some(format!("bar-{rule}")),
            mode: ExecMode::Auto,
            actions: actions.to_vec(),
        };
        let result = self
            .engine
            .run_batch_with(batch, None, None, stop.batch_cancel())
            .await;
        if result.is_completed() {
            lock(&self.tier0).remember(actions);
            return false;
        }
        if stop.cause().is_some() || self.engine.kill_switch().is_latched() {
            self.stopped();
            return false;
        }
        let why = match &result.status {
            BatchStatus::Failed {
                error: StepError::NoSuchApp { name, .. },
                ..
            } => {
                // It may be a note or a folder: a model can look for it. But
                // none is offered, as it may be a slip of the keys.
                if self.has_planner().await {
                    self.task(typed, stop).await;
                    return false;
                }
                no_app(name)
            }
            BatchStatus::Failed { error, .. } | BatchStatus::Diverged { error, .. } => {
                error.to_string()
            }
            BatchStatus::Rejected { reason } => reason.clone(),
            _ => "it did not complete".into(),
        };
        self.view.pill(PillMode::Idle, &about(&typed.text, &why));
        true
    }

    async fn has_planner(&self) -> bool {
        let planning = self.planning.clone();
        let found = tokio::task::spawn_blocking(move || planning.planner().is_ok());
        found.await.unwrap_or(false)
    }

    async fn task(&self, typed: &Typed, stop: &TaskStop) {
        self.view.pill(PillMode::Thinking, thinking(false));
        let planning = self.planning.clone();
        let planner = tokio::task::spawn_blocking(move || planning.planner())
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
        if planner.is_ok() {
            // It came while something else was done: that is no news now.
            self.stop_download();
        }
        let config = TaskConfig::default();
        let secrets = crate::task::secrets_from(std::env::vars());
        let advisor = self
            .planning
            .advisor
            .clone()
            .map(|p| Advisor::new(p, &config.escalation));
        let (tx, mut progress) = mpsc::unbounded_channel();
        let task = Task {
            planner: planner.as_deref().ok(),
            gate: self.gate.as_ref(),
            advisor: advisor.as_ref(),
            store: self.playbooks.as_ref(),
            progress: Some(tx),
            stop: stop.clone(),
            ..Task::new(&self.engine, &config, &secrets)
        };
        let report = {
            let run = task.run(&typed.request);
            tokio::pin!(run);
            loop {
                tokio::select! {
                    // What is said comes before what is done next.
                    biased;
                    Some(p) = progress.recv() => self.follow(&p, planner.as_deref().ok()),
                    r = &mut run => break r,
                }
            }
        };
        self.ended(typed, &report, planner.err().as_deref());
    }

    /// What the task is doing, besides the steps (the engine names those).
    fn follow(&self, p: &Progress, planner: Option<&dyn Planner>) {
        let line = match p {
            Progress::Planning { .. } => thinking(planner.is_some_and(|p| !p.ready())),
            Progress::Note { text } if compact::aside(text) || is_verdict(text) => return,
            Progress::Note { text } => text,
            Progress::Checking => "Checking that it is done…",
            Progress::Advising { .. } => "Asking for advice…",
            Progress::Playbook { .. } | Progress::Saved { .. } => return,
        };
        self.view.pill(PillMode::Thinking, line);
    }

    fn ended(&self, typed: &Typed, report: &TaskReport, no_planner: Option<&str>) {
        if no_planner.is_some() && lacked_a_planner(report) {
            if self.planning.getting().is_some() {
                *lock(&self.waiting) = Some(typed.request.clone());
                return;
            }
            let offer = self.planning.getter.as_ref();
            if let Some((size, source)) = offer.and_then(|g| Some((g.left()?, g.source()))) {
                let question = format!(
                    "That needs a model on this computer: {size}, downloaded once from {source}. \
                     Get it?"
                );
                return self.ask(typed.request.clone(), &question, Asker::Offer);
            }
        }
        let line = match &report.outcome {
            TaskOutcome::NeedsUser { question } => {
                return self.ask(typed.request.clone(), question, Asker::Planner);
            }
            TaskOutcome::Stopped { .. } => return self.stopped(),
            _ => match own_words(report) {
                Some(said) => said.to_string(),
                None => about(&typed.text, &ending(report, no_planner)),
            },
        };
        self.view.pill(PillMode::Idle, &line);
    }

    fn ask(&self, request: String, question: &str, by: Asker) {
        let how = match by {
            Asker::Planner => "⌃⌥Space to answer",
            Asker::Offer | Asker::Arrival => "⌃⌥Space, then “yes”",
        };
        *lock(&self.asked) = Some(Asked {
            request,
            question: question.to_string(),
            by,
        });
        self.view.answering(true);
        self.view
            .pill(PillMode::Listening, &format!("{} ({how})", question.trim()));
    }
}

/// A line about a request.
fn about(text: &str, what: &str) -> String {
    format!("{}: {what}", quoted(text))
}

fn quoted(text: &str) -> String {
    let mut quoted: String = text.chars().take(QUOTED).collect();
    if text.chars().count() > QUOTED {
        quoted.push('…');
    }
    format!("“{quoted}”")
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use deskmage_bench::rig::Rig;
    use deskmage_bench::sim::{SimConfig, SimDesktop, SimLog};
    use deskmage_brain::planner::mock::ScriptedPlanner;
    use deskmage_brain::planner::{PlanFuture, PlanRequest, PlannerError};
    use deskmage_core::platform::{OverlayCommand, PlatformOverlay};
    use deskmage_core::sovereignty::AbortCause;

    use super::*;

    /// The simulated desktop's overlay takes the bar's pills with the
    /// engine's, in the order the user would see them.
    struct Seen {
        sim: Arc<SimDesktop>,
        answering: AtomicBool,
    }

    impl View for Seen {
        fn pill(&self, mode: PillMode, text: &str) {
            self.sim
                .apply(OverlayCommand::Pill {
                    mode,
                    text: text.into(),
                })
                .unwrap();
        }

        fn answering(&self, yes: bool) {
            self.answering.store(yes, Ordering::SeqCst);
        }
    }

    struct Desk {
        rig: Rig,
        seen: Arc<Seen>,
    }

    impl Desk {
        async fn new() -> Self {
            let mut rig = Rig::basic(SimConfig::default());
            rig.start_frames();
            rig.wait_frames(2).await;
            let seen = Arc::new(Seen {
                sim: rig.sim.clone(),
                answering: AtomicBool::new(false),
            });
            Desk { rig, seen }
        }

        fn bar(&self, planning: Planning) -> Bar {
            Bar::new(self.rig.engine.clone(), self.seen.clone()).with_planning(Arc::new(planning))
        }

        /// Every pill so far.
        fn pills(&self) -> Vec<(PillMode, String)> {
            self.rig
                .sim
                .overlay_log()
                .into_iter()
                .filter_map(|(_, c)| match c {
                    OverlayCommand::Pill { mode, text } => Some((mode, text)),
                    _ => None,
                })
                .collect()
        }

        fn last(&self) -> (PillMode, String) {
            self.pills().pop().expect("a pill")
        }

        fn open_note(&self) -> Option<String> {
            self.rig.sim.selected_title()
        }

        fn answering(&self) -> bool {
            self.seen.answering.load(Ordering::SeqCst)
        }
    }

    async fn type_in(bar: &Bar, text: &str) {
        if let Some(typed) = bar.read(text.into()) {
            bar.run(typed, TaskStop::new()).await;
        }
    }

    const OPEN_TRIP: &str = "Opening it.\n{\"op\": \"press\", \"target\": {\"label\": \"Trip ideas\", \"role\": \"row\"}}\n";

    fn scripted(replies: &[&str]) -> Arc<ScriptedPlanner> {
        Arc::new(ScriptedPlanner::replies(
            "scripted",
            replies.iter().copied(),
        ))
    }

    fn requests(p: &ScriptedPlanner) -> Vec<String> {
        p.requests()
            .into_iter()
            .map(|r| r.task.expect("a task").request)
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_in_words_is_carried_out_and_the_pill_follows_it() {
        let desk = Desk::new().await;
        let p = scripted(&[OPEN_TRIP, "Done: Your trip ideas are open.\n"]);
        let bar = desk.bar(Planning::with(p));
        type_in(&bar, "open my trip ideas").await;
        assert_eq!(desk.open_note().as_deref(), Some("Trip ideas"));
        use PillMode::{Act, Idle, Thinking};
        let mut seen = desk.pills();
        // What the planner says comes at the same moment as its step, before
        // the engine's word or after it.
        let note = seen.iter().position(|(_, t)| t == "Opening it.");
        assert_eq!(seen.remove(note.expect("the note is shown")).0, Thinking);
        // Whether it is told once or twice that the model thinks is no
        // matter.
        seen.dedup();
        assert_eq!(
            seen,
            [
                (Thinking, "Thinking…"),
                (Act, "Working…"),
                (Act, "Pressing “Trip ideas”"),
                (Idle, ""),
                (Thinking, "Thinking…"),
                (Idle, "Your trip ideas are open."),
            ]
            .map(|(m, t)| (m, t.to_string()))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn what_is_typed_after_a_question_answers_it() {
        let desk = Desk::new().await;
        let p = scripted(&[
            "Question: Groceries or Trip ideas?\n",
            OPEN_TRIP,
            "Done: It is open.\n",
            "Question: Which list?\n",
            "Done: Nothing to do.\n",
        ]);
        let bar = desk.bar(Planning::with(p.clone()));
        type_in(&bar, "open the note").await;
        assert_eq!(
            desk.last(),
            (
                PillMode::Listening,
                "Groceries or Trip ideas? (⌃⌥Space to answer)".into()
            )
        );
        assert!(bar.is_asking() && desk.answering());
        type_in(&bar, "the one about the trip").await;
        assert_eq!(desk.last(), (PillMode::Idle, "It is open.".into()));
        assert_eq!(desk.open_note().as_deref(), Some("Trip ideas"));
        assert!(!bar.is_asking() && !desk.answering());
        assert_eq!(
            requests(&p)[1],
            "open the note (You asked: \"Groceries or Trip ideas?\" My answer: the one about \
             the trip)"
        );

        // Closed with nothing typed: the question is dropped, and what is
        // typed next is a request of its own.
        type_in(&bar, "add milk").await;
        assert!(bar.is_asking());
        bar.dismissed();
        assert!(!bar.is_asking() && !desk.answering());
        assert_eq!(desk.last(), (PillMode::Idle, String::new()));
        type_in(&bar, "what is there to do").await;
        assert_eq!(
            requests(&p).last().map(String::as_str),
            Some("what is there to do")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_that_reads_like_an_instant_command_is_still_an_answer() {
        let desk = Desk::new().await;
        let p = scripted(&["Question: Up or down?\n", "Done: Fine.\n"]);
        let bar = desk.bar(Planning::with(p.clone()));
        type_in(&bar, "move it").await;
        // A control word is never an answer.
        assert!(matches!(
            bar.read("stop".into()),
            Some(Typed {
                route: Route::Stop,
                ..
            })
        ));
        assert!(bar.is_asking());
        type_in(&bar, "scroll down").await;
        assert!(
            !desk
                .rig
                .sim
                .log()
                .iter()
                .any(|l| matches!(l, SimLog::Scroll { .. }))
        );
        assert!(requests(&p)[1].ends_with("My answer: scroll down)"));
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_model_it_says_how_to_get_one_and_finds_it_once_it_is_there() {
        let desk = Desk::new().await;
        let there = Arc::new(AtomicBool::new(false));
        let (p, now) = (scripted(&[OPEN_TRIP, "Done: It is open.\n"]), there.clone());
        let bar = desk.bar(Planning::new(move || {
            if now.load(Ordering::SeqCst) {
                Ok(p.clone())
            } else {
                Err("get a model first".into())
            }
        }));
        type_in(&bar, "open my trip ideas").await;
        assert_eq!(
            desk.last(),
            (
                PillMode::Idle,
                "“open my trip ideas”: get a model first".into()
            )
        );
        // Instant commands need none.
        type_in(&bar, "scroll down").await;
        assert!(matches!(
            desk.rig.sim.log().last(),
            Some(SimLog::Scroll { .. })
        ));
        there.store(true, Ordering::SeqCst);
        type_in(&bar, "open my trip ideas").await;
        assert_eq!(desk.last(), (PillMode::Idle, "It is open.".into()));
    }

    /// A model to download, which comes as the test says.
    struct Parcel {
        news: Mutex<std::sync::mpsc::Receiver<Result<u64, String>>>,
        here: Arc<AtomicBool>,
        asked_for: AtomicBool,
        stopped: AtomicBool,
    }

    impl Parcel {
        fn new() -> (Arc<Self>, std::sync::mpsc::Sender<Result<u64, String>>) {
            let (tx, news) = std::sync::mpsc::channel();
            let parcel = Parcel {
                news: Mutex::new(news),
                here: Arc::default(),
                asked_for: AtomicBool::new(false),
                stopped: AtomicBool::new(false),
            };
            (Arc::new(parcel), tx)
        }

        /// What plans once it is here.
        fn planning(self: &Arc<Self>, planner: Arc<ScriptedPlanner>) -> Planning {
            let here = self.here.clone();
            Planning::new(move || match here.load(Ordering::SeqCst) {
                true => Ok(planner.clone()),
                false => Err("there is no model".into()),
            })
            .with_getter(Some(self.clone()))
        }

        fn was(&self, flag: impl Fn(&Self) -> &AtomicBool) -> bool {
            flag(self).load(Ordering::SeqCst)
        }
    }

    impl Getter for Parcel {
        fn left(&self) -> Option<String> {
            (!self.was(|p| &p.here)).then(|| "3.40 GB".into())
        }

        fn source(&self) -> String {
            "Hugging Face and GitHub".into()
        }

        fn get(
            &self,
            told: &mut (dyn FnMut(String) + Send),
            stop: &CancellationToken,
        ) -> Result<(), String> {
            self.asked_for.store(true, Ordering::SeqCst);
            let news = lock(&self.news);
            while !stop.is_cancelled() {
                match news.recv_timeout(std::time::Duration::from_millis(5)) {
                    Ok(Ok(100)) => {
                        self.here.store(true, Ordering::SeqCst);
                        return Ok(());
                    }
                    Ok(Ok(pct)) => told(format!("{pct}% of 3.40 GB")),
                    Ok(Err(why)) => return Err(why),
                    Err(_) => {}
                }
            }
            self.stopped.store(true, Ordering::SeqCst);
            Err("it was stopped".into())
        }
    }

    impl Desk {
        /// Once the pill says `text`.
        async fn says(&self, text: &str) {
            let long = std::time::Duration::from_secs(10);
            let began = std::time::Instant::now();
            while self.last().1 != text {
                assert!(began.elapsed() < long, "{text:?}, not {:?}", self.last());
                tokio::task::yield_now().await;
            }
        }
    }

    const OFFER: &str = "That needs a model on this computer: 3.40 GB, downloaded once from \
                         Hugging Face and GitHub. Get it? (⌃⌥Space, then “yes”)";

    /// Type `text`, and let it run beside the test.
    fn begin(bar: &Arc<Bar>, text: &str, stop: &TaskStop) -> tokio::task::JoinHandle<()> {
        let typed = bar.read(text.into()).expect("something to do");
        let (bar, stop) = (bar.clone(), stop.clone());
        tokio::spawn(async move { bar.run(typed, stop).await })
    }

    #[tokio::test]
    async fn a_model_is_downloaded_after_a_yes_and_used_after_another() {
        let desk = Desk::new().await;
        let (parcel, comes) = Parcel::new();
        let p = scripted(&[OPEN_TRIP, "Done: It is open.\n"]);
        let bar = Arc::new(desk.bar(parcel.planning(p.clone())));
        type_in(&bar, "open my trip ideas").await;
        assert_eq!(desk.last(), (PillMode::Listening, OFFER.into()));
        assert!(bar.is_asking() && desk.answering());
        assert!(!parcel.was(|p| &p.asked_for), "not without a yes");

        let stop = TaskStop::new();
        let run = begin(&bar, "Yes, please.", &stop);
        desk.says("Getting the model…").await;
        comes.send(Ok(12)).unwrap();
        desk.says("Getting the model: 12% of 3.40 GB (Esc Esc stops it)")
            .await;
        assert_eq!(desk.last().0, PillMode::Thinking);

        // Something else is asked meanwhile: it is done, and the download
        // goes on.
        stop.stop(AbortCause::ClientRequest);
        run.await.unwrap();
        let run = begin(&bar, "scroll down", &TaskStop::new());
        desk.says("Getting the model: 12% of 3.40 GB (Esc Esc stops it)")
            .await;
        assert!(matches!(
            desk.rig.sim.log().last(),
            Some(SimLog::Scroll { .. })
        ));
        comes.send(Ok(100)).unwrap();
        run.await.unwrap();
        // The user may be at something else by now: nothing starts by
        // itself.
        assert_eq!(
            desk.last(),
            (
                PillMode::Listening,
                "The model is here. Do “open my trip ideas” now? (⌃⌥Space, then “yes”)".into()
            )
        );
        assert!(p.requests().is_empty());
        type_in(&bar, "ok").await;
        assert_eq!(desk.last(), (PillMode::Idle, "It is open.".into()));
        assert_eq!(desk.open_note().as_deref(), Some("Trip ideas"));
        assert_eq!(requests(&p)[0], "open my trip ideas");
        assert!(!parcel.was(|p| &p.stopped));
    }

    #[tokio::test]
    async fn nothing_is_downloaded_after_a_no_or_when_something_else_is_typed() {
        let desk = Desk::new().await;
        let (parcel, _comes) = Parcel::new();
        let bar = desk.bar(parcel.planning(scripted(&[])));
        type_in(&bar, "open my trip ideas").await;
        assert!(bar.read("No.".into()).is_none(), "nothing to do");
        assert_eq!(desk.last(), (PillMode::Idle, String::new()));
        assert!(!bar.is_asking() && !desk.answering());

        // Offered again with the next request; an instant command is not
        // taken for an answer.
        type_in(&bar, "open my trip ideas").await;
        assert_eq!(desk.last().1, OFFER);
        type_in(&bar, "scroll down").await;
        assert!(matches!(
            desk.rig.sim.log().last(),
            Some(SimLog::Scroll { .. })
        ));
        assert!(!bar.is_asking());
        // A yes to nothing is a request like any other.
        type_in(&bar, "yes").await;
        assert_eq!(desk.last().1, OFFER);
        assert!(!parcel.was(|p| &p.asked_for));
    }

    #[test]
    fn a_yes_and_a_no_are_known_however_they_are_said() {
        for (answer, said) in [
            (
                Some(true),
                "yes|Yes.|yes please|Yes, yes|OK|sure, go ahead|please do",
            ),
            (Some(false), "no|No, no.|no thanks|No, not now|never mind"),
            (
                None,
                "|yes and no|no, yes|please open Notes|go to github.com|yes I said",
            ),
        ] {
            for text in said.split('|') {
                assert_eq!(super::agrees(text), answer, "{text:?}");
            }
        }
    }

    #[tokio::test]
    async fn a_stop_ends_the_download_and_so_does_the_end_of_the_app() {
        let getting = "Getting the model: 7% of 3.40 GB (Esc Esc stops it)";
        for by in ["esc esc", "stop", "quit", "gone"] {
            let desk = Desk::new().await;
            let (parcel, comes) = Parcel::new();
            let bar = Arc::new(desk.bar(parcel.planning(scripted(&[]))));
            type_in(&bar, "open my trip ideas").await;
            let stop = TaskStop::new();
            let run = begin(&bar, "yes", &stop);
            comes.send(Ok(7)).unwrap();
            desk.says(getting).await;
            let kill = desk.rig.engine.kill_switch();
            // An agent's work that is stopped is not the user's download.
            kill.cancel_current(AbortCause::ClientRequest);
            comes.send(Ok(8)).unwrap();
            desk.says(&getting.replace('7', "8")).await;
            let mut last = (PillMode::Idle, String::new());
            match by {
                "esc esc" => {
                    kill.panic(AbortCause::DoubleEscape);
                    last = (PillMode::Stopped, STOPPED.into());
                }
                // As the shell does it.
                "stop" => {
                    stop.stop(AbortCause::ClientRequest);
                    bar.stop_download();
                }
                "quit" => stop.stop(AbortCause::Shutdown),
                _ => {
                    // The command that followed it is over.
                    stop.stop(AbortCause::ClientRequest);
                }
            }
            run.await.unwrap();
            assert_eq!(desk.last(), last, "{by}");
            drop(bar);
            let long = std::time::Duration::from_secs(10);
            let began = std::time::Instant::now();
            while !parcel.was(|p| &p.stopped) {
                assert!(began.elapsed() < long, "{by}: it goes on");
                tokio::task::yield_now().await;
            }
        }
    }

    #[tokio::test]
    async fn a_download_that_fails_says_why_and_is_offered_again() {
        let desk = Desk::new().await;
        let (parcel, comes) = Parcel::new();
        let bar = Arc::new(desk.bar(parcel.planning(scripted(&[]))));
        type_in(&bar, "open my trip ideas").await;
        comes.send(Err("the connection broke".into())).unwrap();
        type_in(&bar, "yes").await;
        assert_eq!(
            desk.last(),
            (
                PillMode::Idle,
                "The model is not here yet: the connection broke".into()
            )
        );
        type_in(&bar, "open my trip ideas").await;
        assert_eq!(desk.last().1, OFFER);
    }

    #[tokio::test(start_paused = true)]
    async fn a_playbook_that_matches_replays_with_no_model() {
        use deskmage_core::action::Target;
        use deskmage_core::playbook::Recorder;

        let desk = Desk::new().await;
        let engine = &desk.rig.engine;
        let dir = tempfile::tempdir().unwrap();
        let store = PlaybookStore::new(dir.path());
        let press = |row: &str| Batch {
            id: None,
            mode: ExecMode::Background,
            actions: vec![Action::Press {
                target: Target::label_role(row, "row"),
            }],
        };
        let mut rec = Recorder::new("open my trip ideas");
        let before = engine.observe().await.unwrap();
        let res = engine.run_batch(press("Trip ideas"), None, None).await;
        assert!(res.is_completed(), "{:?}", res.status);
        let after = engine.observe().await.unwrap();
        rec.batch(&press("Trip ideas"), &res, Some(before), Some(after));
        store.save(&rec.finish("trip").unwrap()).unwrap();
        // Another note is open; the bar asks for the trip ideas.
        let res = engine.run_batch(press("Groceries"), None, None).await;
        assert!(res.is_completed(), "{:?}", res.status);
        assert_eq!(desk.open_note().as_deref(), Some("Groceries"));

        let bar = desk
            .bar(Planning::without("there is no model"))
            .with_playbooks(Some(PlaybookStore::new(dir.path())));
        type_in(&bar, "Open my trip ideas").await;
        assert_eq!(desk.open_note().as_deref(), Some("Trip ideas"));
        assert_eq!(
            desk.last(),
            (
                PillMode::Idle,
                "“Open my trip ideas”: done by the saved task “trip”".into()
            )
        );
        assert_eq!(store.load("trip").unwrap().stats.completed, 1);
        // Nothing matches this one.
        type_in(&bar, "share the note with Ada").await;
        assert_eq!(
            desk.last(),
            (
                PillMode::Idle,
                "“share the note with Ada”: there is no model".into()
            )
        );
    }

    /// A planner that never answers, and says when it was asked.
    struct Silent(tokio::sync::Notify, AtomicBool);

    impl Planner for Silent {
        fn name(&self) -> &'static str {
            "silent"
        }
        fn model(&self) -> &str {
            "silent"
        }
        fn ready(&self) -> bool {
            self.1.load(Ordering::SeqCst)
        }
        fn warm(&self) {
            self.1.store(true, Ordering::SeqCst);
            self.0.notify_one();
        }
        fn plan<'a>(&'a self, _: &'a PlanRequest) -> PlanFuture<'a> {
            self.0.notify_one();
            Box::pin(std::future::pending::<Result<_, PlannerError>>())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_ends_the_wait_for_the_model_and_clears_the_pill() {
        let desk = Desk::new().await;
        let p = Arc::new(Silent(Default::default(), AtomicBool::new(false)));
        let bar = Arc::new(desk.bar(Planning::with(p.clone())));
        let begin = |stop: &TaskStop| {
            let (bar, stop) = (bar.clone(), stop.clone());
            let typed = bar.read("write a poem".into()).unwrap();
            tokio::spawn(async move { bar.run(typed, stop).await })
        };
        let asked = || p.0.notified();
        let stop = TaskStop::new();
        let run = begin(&stop);
        asked().await;
        assert_eq!(
            desk.last(),
            (PillMode::Thinking, "Loading the model…".into())
        );
        stop.stop(AbortCause::ClientRequest);
        run.await.unwrap();
        assert_eq!(desk.last(), (PillMode::Idle, String::new()));

        // Loaded while the user types; then there is nothing to load.
        bar.opened();
        asked().await;
        let run = begin(&TaskStop::new());
        asked().await;
        assert_eq!(desk.last(), (PillMode::Thinking, "Thinking…".into()));

        // Everything is stopped: the pill says how to go on, also to
        // whoever asks for something else first.
        desk.rig
            .engine
            .kill_switch()
            .panic(AbortCause::DoubleEscape);
        run.await.unwrap();
        assert_eq!(desk.last(), (PillMode::Stopped, STOPPED.into()));
        for text in ["scroll down", "write a poem"] {
            desk.seen.pill(PillMode::Idle, "");
            type_in(&bar, text).await;
            assert_eq!(desk.last(), (PillMode::Stopped, STOPPED.into()), "{text}");
        }
    }

    /// "Open trip ideas" reads like "open Safari", and it is a note.
    #[tokio::test(start_paused = true)]
    async fn what_is_no_app_is_looked_for_by_the_model_if_there_is_one() {
        let desk = Desk::new().await;
        let p = scripted(&[OPEN_TRIP, "Done: Your trip ideas are open.\n"]);
        type_in(&desk.bar(Planning::with(p.clone())), "open trip ideas").await;
        assert_eq!(desk.open_note().as_deref(), Some("Trip ideas"));
        assert_eq!(requests(&p), ["open trip ideas", "open trip ideas"]);
        let end = "Your trip ideas are open.".into();
        assert_eq!(desk.last(), (PillMode::Idle, end));
        // An app takes none.
        type_in(&desk.bar(Planning::with(p.clone())), "open terminal").await;
        assert_eq!(requests(&p).len(), 2);

        // Nor is one offered for what may be a slip of the keys.
        let (parcel, _news) = Parcel::new();
        type_in(&desk.bar(parcel.planning(p)), "open notse").await;
        let line = "“open notse”: no app here is called “notse”".into();
        assert_eq!(desk.last(), (PillMode::Idle, line));
        assert!(!desk.answering());
    }

    #[tokio::test(start_paused = true)]
    async fn what_went_wrong_is_said_in_one_line() {
        let desk = Desk::new().await;
        // A step the user (here: nobody) does not agree to.
        let delete = "{\"op\": \"press\", \"target\": {\"label\": \"Delete\"}}\n";
        let long = "please ".repeat(30);
        for (reply, text, end) in [
            (
                Ok(delete),
                "delete it",
                "stopped at a step you did not approve",
            ),
            (
                Err(PlannerError::Protocol("half a reply".into())),
                &long,
                "half a reply",
            ),
        ] {
            let reply = reply.map(str::to_string);
            let p = ScriptedPlanner::new("scripted", move |_| reply.clone());
            type_in(&desk.bar(Planning::with(Arc::new(p))), text).await;
            let (mode, line) = desk.last();
            assert_eq!(mode, PillMode::Idle);
            assert!(line.ends_with(end), "{line}");
            assert!(line.chars().count() < 180, "{line}");
        }
    }
}
