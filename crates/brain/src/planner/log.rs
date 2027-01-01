//! What a planner was shown and what it wrote back, word for word, for
//! finding out why a task went wrong.
//!
//! It holds what was on the screen (with what the planner is never shown,
//! such as passwords, left out), so it is written only where someone asked
//! for it.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::{
    Grammar, Part, PlanFuture, PlanReply, PlanRequest, Planner, PlannerError, StopReason, TaskView,
    Turn, Usage, http, spawn_reply,
};

/// Where it is written.
pub struct PlanLog(Mutex<Box<dyn Write + Send>>);

impl PlanLog {
    pub fn new(out: impl Write + Send + 'static) -> Self {
        PlanLog(Mutex::new(Box::new(out)))
    }

    /// `text`, under `title`. A log that cannot be written stops no task.
    pub fn entry(&self, title: &str, text: &str) {
        self.write(&format!("\n=== {title}\n{}\n", text.trim_end()));
    }

    /// More of the last entry.
    pub fn write(&self, text: &str) {
        let mut out = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
    }
}

/// `inner`, with what it is asked and what it answers written down.
pub struct LoggedPlanner {
    inner: Arc<dyn Planner>,
    log: Arc<PlanLog>,
}

impl LoggedPlanner {
    pub fn new(inner: Arc<dyn Planner>, log: Arc<PlanLog>) -> Self {
        LoggedPlanner { inner, log }
    }
}

/// The new part of the conversation: what the last turn says.
fn asked(req: &PlanRequest) -> String {
    let Some(Turn::User(parts)) = req.turns.last() else {
        return String::new();
    };
    let parts: Vec<&str> = parts
        .iter()
        .map(|p| match p {
            Part::Text(t) => t.trim_end(),
            Part::Image(_) => "(a picture of the screen)",
        })
        .collect();
    parts.join("\n\n")
}

/// The answer so far. Written down when it ends, however it ends: whoever
/// reads it may stop it halfway.
struct Answer {
    log: Arc<PlanLog>,
    started: Instant,
    text: String,
    error: Option<PlannerError>,
}

impl Answer {
    fn failed(&mut self, e: &PlannerError) {
        self.error = Some(e.clone());
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        let took = self.started.elapsed().as_secs_f64();
        self.log
            .entry(&format!("answered after {took:.1} s"), &self.text);
        if let Some(e) = &self.error {
            self.log.write(&format!("({e})\n"));
        }
    }
}

impl Planner for LoggedPlanner {
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn model(&self) -> &str {
        self.inner.model()
    }

    fn sees(&self) -> bool {
        self.inner.sees()
    }

    fn turns(&self) -> u32 {
        self.inner.turns()
    }

    fn reads(&self, task: &TaskView) -> bool {
        self.inner.reads(task)
    }

    fn lists(&self, task: &TaskView) -> bool {
        self.inner.lists(task)
    }

    fn fills_in(&self) -> bool {
        self.inner.fills_in()
    }

    fn ready(&self) -> bool {
        self.inner.ready()
    }

    fn warm(&self) {
        self.inner.warm();
    }

    fn plan<'a>(&'a self, req: &'a PlanRequest) -> PlanFuture<'a> {
        Box::pin(async move {
            let model = self.inner.model().to_string();
            let again = match req.grammar {
                Some(Grammar::Steps(_)) => " once more, for something else",
                _ => "",
            };
            self.log
                .entry(&format!("{model} is asked{again}"), &asked(req));
            let started = Instant::now();
            let mut answer = Answer {
                log: self.log.clone(),
                started,
                text: String::new(),
                error: None,
            };
            let PlanReply {
                mut text,
                outcome,
                guard,
            } = match self.inner.plan(req).await {
                Ok(r) => r,
                Err(e) => {
                    answer.failed(&e);
                    return Err(e);
                }
            };
            Ok(spawn_reply(
                started,
                http::Redact::default(),
                move |mut sink| async move {
                    while let Some(chunk) = text.recv().await {
                        answer.text.push_str(&chunk);
                        if !sink.push(&chunk).await {
                            let stop = StopReason::Abandoned;
                            return Ok(sink.outcome(stop, Usage::default(), model, None));
                        }
                    }
                    let said = outcome.await.unwrap_or_else(|_| {
                        Err(PlannerError::Stream("the reply task ended".into()))
                    });
                    drop(guard);
                    if let Err(e) = &said {
                        answer.failed(e);
                    }
                    said
                },
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What was written, for a test to read.
    #[derive(Clone, Default)]
    struct Kept(Arc<Mutex<Vec<u8>>>);

    impl Write for Kept {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Kept {
        /// The log, without the times.
        fn text(&self) -> String {
            let all = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
            let line = |l: &str| match l.split_once(" after ") {
                Some((what, _)) if l.starts_with("=== ") => what.to_string(),
                _ => l.to_string(),
            };
            all.lines().map(line).collect::<Vec<_>>().join("\n")
        }
    }

    /// Says these pieces, or nothing but that it cannot.
    struct Says(&'static [&'static str]);

    impl Planner for Says {
        fn name(&self) -> &'static str {
            "says"
        }

        fn model(&self) -> &str {
            "tiny"
        }

        fn plan<'a>(&'a self, _: &'a PlanRequest) -> PlanFuture<'a> {
            Box::pin(async move {
                if self.0.is_empty() {
                    return Err(PlannerError::Connect("nobody is there".into()));
                }
                let (pieces, started) = (self.0, Instant::now());
                let run = move |mut sink: super::super::TextSink| async move {
                    for p in pieces {
                        sink.push(p).await;
                    }
                    let model = "tiny".to_string();
                    Ok(sink.outcome(StopReason::Done, Usage::default(), model, None))
                };
                Ok(spawn_reply(started, http::Redact::default(), run))
            })
        }
    }

    fn request() -> PlanRequest {
        PlanRequest {
            system: "You are a planner.".into(),
            turns: vec![Turn::user("the first"), Turn::user("Task: open it\n")],
            max_tokens: 100,
            task: None,
            grammar: None,
        }
    }

    #[tokio::test]
    async fn what_is_asked_and_answered_is_written_down_and_passed_on() {
        let kept = Kept::default();
        let log = Arc::new(PlanLog::new(kept.clone()));
        let p = LoggedPlanner::new(Arc::new(Says(&["press 1", " \"Open\"\n"])), log);
        let req = request();
        let said = p.plan(&req).await.unwrap().finish().await.unwrap();
        assert_eq!(said.reply.text, "press 1 \"Open\"\n");
        assert_eq!(said.stop, StopReason::Done);
        assert_eq!(
            kept.text(),
            "\n=== tiny is asked\nTask: open it\n\n=== answered\npress 1 \"Open\""
        );
    }

    #[tokio::test]
    async fn an_answer_that_is_cut_off_or_never_comes_is_written_down_too() {
        let kept = Kept::default();
        let log = Arc::new(PlanLog::new(kept.clone()));
        let p = LoggedPlanner::new(Arc::new(Says(&["press 1\n", "press 2\n"])), log.clone());
        let req = request();
        let mut reply = p.plan(&req).await.unwrap();
        assert_eq!(reply.text.recv().await.unwrap(), "press 1\n");
        // Whoever asked has enough.
        let PlanReply { text, guard, .. } = reply;
        drop((text, guard));
        for _ in 0..1000 {
            if kept.text().contains("answered") {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            kept.text().contains("=== answered\npress 1"),
            "{}",
            kept.text()
        );

        let p = LoggedPlanner::new(Arc::new(Says(&[])), log);
        assert!(p.plan(&req).await.is_err());
        let said = kept.text();
        assert!(
            said.ends_with("(could not reach the planner: nobody is there)"),
            "{said}"
        );
    }
}
