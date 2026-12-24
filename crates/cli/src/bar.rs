//! What is typed in the command bar: what carries it out, and what the
//! user sees of it.
//!
//! An instant command runs as it is. Anything else is a task
//! ([`deskmage_brain::task`]): a playbook that matches it, else the
//! planner. The pill follows it. The engine names each step as it runs;
//! this says when the model is thinking, and how it ended: the answer, a
//! question only the user can answer, or what went wrong. What is typed
//! after a question answers it.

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
use deskmage_core::runner::Engine;
use tokio::sync::mpsc;

/// What the pill says while everything is stopped, until the user resumes.
pub const STOPPED: &str = "Stopped. Choose Resume in the menu bar to continue.";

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

/// What carries out the requests no instant command or playbook does.
pub struct Planning {
    find: Box<Find>,
    found: Mutex<Option<Arc<dyn Planner>>>,
    advisor: Option<Arc<dyn Planner>>,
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
        }
    }

    /// The planning model installed on this computer, run by
    /// `llama_server` (or the one found here).
    pub fn installed(llama_server: Option<PathBuf>) -> Self {
        Self::new(move || crate::task::installed_planner(llama_server.as_ref()))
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
    /// As typed.
    pub text: String,
    /// What to do: the text, with the question it answers if it does.
    pub request: String,
    pub route: Route,
}

/// A request that ended with a question.
struct Asked {
    request: String,
    question: String,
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
}

impl Bar {
    /// Instant commands only, until it is given more.
    pub fn new(engine: Arc<Engine>, view: Arc<dyn View>) -> Self {
        let keys = if cfg!(target_os = "macos") {
            KeyStyle::Mac
        } else {
            KeyStyle::Pc
        };
        Bar {
            engine,
            view,
            tier0: Mutex::new(Tier0::new(Grammar::new(keys))),
            playbooks: None,
            planning: Arc::new(Planning::without(
                "it is not an instant command, and nothing else is set up to do it",
            )),
            gate: None,
            asked: Mutex::new(None),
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
    /// the answer, unless it is a control word ("stop").
    pub fn read(&self, text: String) -> Typed {
        let route = lock(&self.tier0).route(&text);
        let asked = match route {
            Route::Stop | Route::Pause | Route::Resume => None,
            Route::Run { .. } | Route::Planner => self.take_question(),
        };
        match asked {
            Some(a) => Typed {
                request: with_answer(&a.request, &a.question, &text),
                text,
                route: Route::Planner,
            },
            None => Typed {
                request: text.clone(),
                text,
                route,
            },
        }
    }

    /// Carry out what was typed, until it ends or `stop` stops it.
    pub async fn run(&self, typed: Typed, stop: TaskStop) {
        // Asked by the command before this one, but after this was typed:
        // this is no answer to it.
        self.take_question();
        if stop.cause().is_some() {
            return self.stopped();
        }
        match &typed.route {
            Route::Run { rule, actions } => self.instant(&typed.text, rule, actions, &stop).await,
            Route::Planner => self.task(&typed, &stop).await,
            // The shell acts on control words itself.
            Route::Stop | Route::Pause | Route::Resume => {}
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

    async fn instant(&self, text: &str, rule: &str, actions: &[Action], stop: &TaskStop) {
        let batch = Batch {
            id: Some(format!("bar-{rule}")),
            mode: ExecMode::Background,
            actions: actions.to_vec(),
        };
        let result = self
            .engine
            .run_batch_with(batch, None, None, stop.batch_cancel())
            .await;
        if result.is_completed() {
            lock(&self.tier0).remember(actions);
            return;
        }
        if stop.cause().is_some() || self.engine.kill_switch().is_latched() {
            return self.stopped();
        }
        let why = serde_json::to_value(&result)
            .ok()
            .and_then(|v| {
                v["error"]["message"]
                    .as_str()
                    .or(v["reason"].as_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "it did not complete".into());
        self.view.pill(PillMode::Idle, &about(text, &why));
    }

    async fn task(&self, typed: &Typed, stop: &TaskStop) {
        self.view.pill(PillMode::Thinking, "Thinking…");
        let planning = self.planning.clone();
        let planner = tokio::task::spawn_blocking(move || planning.planner())
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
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
            Progress::Planning { .. } if planner.is_some_and(|p| !p.ready()) => {
                "Loading the model…"
            }
            Progress::Planning { .. } => "Thinking…",
            Progress::Note { text } if compact::aside(text) || is_verdict(text) => return,
            Progress::Note { text } => text,
            Progress::Checking => "Checking that it is done…",
            Progress::Advising { .. } => "Asking for advice…",
            Progress::Playbook { .. } | Progress::Saved { .. } => return,
        };
        self.view.pill(PillMode::Thinking, line);
    }

    fn ended(&self, typed: &Typed, report: &TaskReport, no_planner: Option<&str>) {
        let about = |what: &str| about(&typed.text, what);
        let line = match &report.outcome {
            TaskOutcome::Done { summary } => match &report.playbook {
                Some(p) if report.turns.is_empty() => {
                    about(&format!("done by playbook {}", p.name))
                }
                _ if summary.trim().is_empty() => about("done"),
                _ => summary.trim().to_string(),
            },
            TaskOutcome::Unconfirmed { summary, .. } => about(&format!(
                "please check. The model says “{}”, but the screen does not show it.",
                summary.trim()
            )),
            TaskOutcome::NeedsUser { question } => return self.ask(typed, question),
            TaskOutcome::Denied { .. } => about("stopped where you declined a step"),
            TaskOutcome::Stopped { .. } => return self.stopped(),
            TaskOutcome::Refused { .. } => about("the model declined to do it"),
            TaskOutcome::GaveUp { reason }
            | TaskOutcome::Stuck { reason }
            | TaskOutcome::Failed { error: reason } => match no_planner {
                // Nothing was tried: say what is missing.
                Some(why) if report.playbook.is_none() => about(why),
                _ => about(reason),
            },
        };
        self.view.pill(PillMode::Idle, &line);
    }

    fn ask(&self, typed: &Typed, question: &str) {
        *lock(&self.asked) = Some(Asked {
            request: typed.request.clone(),
            question: question.to_string(),
        });
        self.view.answering(true);
        self.view.pill(
            PillMode::Listening,
            &format!("{} (⌃⌥Space to answer)", question.trim()),
        );
    }
}

/// A line about a request.
fn about(text: &str, what: &str) -> String {
    let mut quoted: String = text.chars().take(QUOTED).collect();
    if text.chars().count() > QUOTED {
        quoted.push('…');
    }
    format!("“{quoted}”: {what}")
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
        let typed = bar.read(text.into());
        bar.run(typed, TaskStop::new()).await;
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
        assert!(matches!(bar.read("stop".into()).route, Route::Stop));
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
                "“Open my trip ideas”: done by playbook trip".into()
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
            let typed = bar.read("write a poem".into());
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

    #[tokio::test(start_paused = true)]
    async fn what_went_wrong_is_said_in_one_line() {
        let desk = Desk::new().await;
        // A step the user (here: nobody) does not agree to.
        let delete = "{\"op\": \"press\", \"target\": {\"label\": \"Delete\"}}\n";
        let long = "please ".repeat(30);
        for (reply, text, end) in [
            (Ok(delete), "delete it", "stopped where you declined a step"),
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
