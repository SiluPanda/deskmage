//! `deskmage task`: a request in words, down the cascade (a playbook,
//! else the planner, its "done" checked, an advisor when it is stuck).

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use deskmage_brain::planner::log::{LoggedPlanner, PlanLog};
use deskmage_brain::planner::{Planner, anthropic, compact, compat, gemini, ollama, openai};
use deskmage_brain::task::{Progress, TaskOutcome, TaskReport, TaskStop};
use deskmage_core::playbook::Args;
use deskmage_core::secret::{Provider, Secret};

use crate::demo::Style;
use crate::models;
use crate::playbook::SECRET_ENV;
use crate::told::Teller;

/// What can plan: a model deskmage runs on this computer, or an API.
pub const PLANNERS: [&str; 6] = ["local", "anthropic", "openai", "gemini", "ollama", "compat"];

/// What `--planner` says to have no planner, even with a model installed.
pub const NO_PLANNER: &str = "none";

/// An OpenAI-compatible server's key, for the planner and the advisor.
pub const COMPAT_KEY_ENV: [&str; 2] = ["DESKMAGE_PLANNER_API_KEY", "DESKMAGE_ADVISOR_API_KEY"];

/// What the command line chose for the planner or the advisor.
#[derive(Clone, Default)]
pub struct PlannerChoice {
    pub api: String,
    pub model: Option<String>,
    pub url: Option<String>,
    /// How it is asked (`None`: [`Prompt::Compact`] for Deskmage's own
    /// model, else [`Prompt::Full`]).
    pub prompt: Option<Prompt>,
    /// The llama-server that runs a `local` model (`None`: the one found on
    /// this machine).
    pub llama_server: Option<PathBuf>,
    /// Where what it is asked and answers is written down.
    pub log: Option<Arc<PlanLog>>,
}

/// How a planner is asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Prompt {
    /// The whole action reference, the conversation and a screenshot.
    Full,
    /// The short prompt for a small local model
    /// ([`deskmage_brain::planner::compact`]).
    Compact,
}

impl PlannerChoice {
    fn compact(&self) -> bool {
        match self.prompt {
            Some(p) => p == Prompt::Compact,
            None => self
                .model
                .as_ref()
                .is_some_and(|m| m.to_ascii_lowercase().contains("deskmage")),
        }
    }
}

/// The context a small model gets from Ollama, whose default can be too
/// short for a full screen.
const COMPACT_CONTEXT: u32 = 16_384;

/// The planner when the command line named none: the planning model
/// installed on this computer. Else what the user can do to have one.
pub fn installed_planner(
    llama_server: Option<&PathBuf>,
    log: Option<Arc<PlanLog>>,
) -> Result<Arc<dyn Planner>, String> {
    let store = models::store()?;
    let Some(m) = models::installed_planner(&store) else {
        return Err(models::no_planner());
    };
    match models::open_local(&store, Some(m.id), llama_server) {
        Ok(p) => Ok(Arc::new(p.with_log(log))),
        Err(e) => Err(format!("{} is installed, but {e}", m.id)),
    }
}

fn open_local(c: &PlannerChoice, flag: &str) -> Result<Arc<dyn Planner>, String> {
    if flag != "planner" {
        return Err(format!(
            "--{flag} local: the {flag} is a stronger model, asked for help (one of {})",
            PLANNERS[1..].join(", ")
        ));
    }
    if c.url.is_some() {
        return Err(
            "--planner local runs its own server; for one that is already running, use \
             --planner compat --planner-url <url>"
                .into(),
        );
    }
    if c.prompt == Some(Prompt::Full) {
        return Err("--planner local is asked with the compact prompt only".into());
    }
    let p = models::open_local(
        &models::store()?,
        c.model.as_deref(),
        c.llama_server.as_ref(),
    )?;
    Ok(Arc::new(p.with_log(c.log.clone())))
}

/// The model `c` describes, for the role `flag` (`planner`, `advisor`).
/// `key` finds a cloud provider's key; `compat_key` is an
/// OpenAI-compatible server's.
pub fn open_planner(
    c: &PlannerChoice,
    flag: &str,
    key: impl Fn(Provider) -> Result<Secret, String>,
    compat_key: Option<Secret>,
) -> Result<Arc<dyn Planner>, String> {
    let model = |api: &str| {
        c.model
            .clone()
            .ok_or_else(|| format!("--{flag} {api} needs --{flag}-model"))
    };
    let mut p: Arc<dyn Planner> = match c.api.to_ascii_lowercase().as_str() {
        // It words its own prompt.
        "local" => return open_local(c, flag),
        "anthropic" => {
            let mut cfg = anthropic::AnthropicConfig::default();
            if let Some(m) = &c.model {
                cfg.model.clone_from(m);
            }
            cfg.base_url.clone_from(&c.url);
            // A key from the environment or the keychain; without one, the
            // SDK's own sign-in (`ant auth login`).
            cfg.key = key(Provider::Anthropic).ok();
            Arc::new(anthropic::AnthropicPlanner::new(cfg).map_err(|e| e.to_string())?)
        }
        "openai" => {
            let mut cfg =
                openai::OpenAiPlannerConfig::new(model("openai")?, key(Provider::OpenAi)?);
            if let Some(u) = &c.url {
                cfg.url.clone_from(u);
            }
            Arc::new(openai::OpenAiPlanner::new(cfg).map_err(|e| e.to_string())?)
        }
        "gemini" => {
            let mut cfg =
                gemini::GeminiPlannerConfig::new(model("gemini")?, key(Provider::Gemini)?);
            if let Some(u) = &c.url {
                cfg.url.clone_from(u);
            }
            Arc::new(gemini::GeminiPlanner::new(cfg).map_err(|e| e.to_string())?)
        }
        "ollama" => {
            let mut cfg = ollama::OllamaConfig::new(model("ollama")?);
            if let Some(u) = &c.url {
                cfg.url.clone_from(u);
            }
            if c.compact() {
                cfg.think = Some(false);
                cfg.temperature = Some(0.0);
                cfg.num_ctx = Some(COMPACT_CONTEXT);
            }
            Arc::new(ollama::OllamaPlanner::new(cfg).map_err(|e| e.to_string())?)
        }
        "compat" => {
            let url = c.url.clone().ok_or_else(|| {
                format!("--{flag} compat needs --{flag}-url (the API root, such as http://127.0.0.1:8000/v1)")
            })?;
            let mut cfg = compat::CompatConfig::new(url, model("compat")?, compat_key);
            if c.compact() {
                cfg.think = Some(false);
                cfg.temperature = Some(0.0);
            }
            Arc::new(compat::CompatPlanner::new(cfg).map_err(|e| e.to_string())?)
        }
        other => {
            return Err(format!(
                "no {flag} API {other:?} (one of {})",
                PLANNERS.join(", ")
            ));
        }
    };
    if let Some(log) = &c.log {
        p = Arc::new(LoggedPlanner::new(p, log.clone()));
    }
    Ok(if c.compact() {
        Arc::new(compact::CompactPlanner::new(p))
    } else {
        p
    })
}

/// The log at `path`, added to if it is there. Only its owner may read it.
pub fn open_log(path: &Path) -> Result<Arc<PlanLog>, String> {
    let mut how = std::fs::OpenOptions::new();
    how.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
    let file = how
        .open(path)
        .map_err(|e| format!("--log {}: {e}", path.display()))?;
    Ok(Arc::new(PlanLog::new(file)))
}

/// Writes a task's steps to a log, between what was asked and answered.
pub struct Logged(Arc<PlanLog>);

impl Write for Logged {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.write(&String::from_utf8_lossy(b));
        Ok(b.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Begin `request` in `log`; its steps follow.
pub fn log_steps(log: Arc<PlanLog>, request: &str) -> Teller<Logged> {
    let about = format!(
        "deskmage {} on {} ({})",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    log.entry(&about, &format!("Request: {request}"));
    Teller::new(Logged(log), Style::plain())
}

/// Secret parameters' values, from `DESKMAGE_SECRET_<NAME>` variables.
pub fn secrets_from(vars: impl IntoIterator<Item = (String, String)>) -> Args {
    vars.into_iter()
        .filter_map(|(k, v)| {
            let name = k.strip_prefix(SECRET_ENV)?.to_ascii_lowercase();
            (!name.is_empty() && !v.is_empty()).then_some((name, v))
        })
        .collect()
}

/// A progress line for the terminal.
pub fn progress_line(p: &Progress) -> String {
    match p {
        Progress::Playbook { name } => format!("replaying playbook {name}"),
        Progress::Planning { turn } => format!("planner, turn {turn}"),
        Progress::Note { text } => format!("“{text}”"),
        Progress::Checking => "checking that it is done".into(),
        Progress::Advising { why } => format!("asking the advisor: {why}"),
        Progress::Saved { name, version } => format!("kept as playbook {name} (v{version})"),
    }
}

/// Whether there is someone at a terminal to ask.
pub fn can_ask() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal() && in_foreground()
}

/// Whether what is typed in the terminal is for this process. The system
/// halts one in the background (`deskmage task … &`) that reads it.
#[cfg(unix)]
fn in_foreground() -> bool {
    rustix::termios::tcgetpgrp(std::io::stdin()).is_ok_and(|g| g == rustix::process::getpgrp())
}

#[cfg(not(unix))]
fn in_foreground() -> bool {
    true
}

/// Put `question` to the user in the terminal: what they type, if anything
/// before `stop`.
pub async fn ask(question: &str, stop: &TaskStop) -> Option<String> {
    eprint!("deskmage: {question}\n> ");
    let (tx, typed) = tokio::sync::oneshot::channel();
    // A thread of its own: one of the runtime's would keep the process
    // from ending until something is typed.
    std::thread::spawn(move || {
        let mut line = String::new();
        let read = std::io::stdin().read_line(&mut line);
        let _ = tx.send(read.map(|_| line).unwrap_or_default());
    });
    let line = tokio::select! {
        line = typed => line.unwrap_or_default(),
        () = stop.wait() => String::new(),
    };
    let line = line.trim();
    (!line.is_empty()).then(|| line.to_string())
}

/// The exit code for a task: 0 done, 2 the user is needed, 1 otherwise.
pub fn exit_code(report: &TaskReport) -> u8 {
    match report.outcome {
        TaskOutcome::Done { .. } => 0,
        TaskOutcome::NeedsUser { .. }
        | TaskOutcome::Unconfirmed { .. }
        | TaskOutcome::Unseen { .. } => 2,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_come_from_their_own_variables_only() {
        let vars = [
            ("DESKMAGE_SECRET_VAULT_PASSWORD", "pw"),
            ("DESKMAGE_SECRET_EMPTY", ""),
            ("DESKMAGE_SECRET_", "nameless"),
            ("ANTHROPIC_API_KEY", "sk-ant-not-a-param"),
            ("HOME", "/Users/x"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let s = secrets_from(vars);
        assert_eq!(s.len(), 1, "{s:?}");
        assert_eq!(s["vault_password"], "pw");
    }

    #[test]
    fn a_planner_choice_is_checked_before_anything_is_sent() {
        let none = |_: Provider| Err::<Secret, String>("no key".into());
        let c = |api: &str, model: Option<&str>, url: Option<&str>| PlannerChoice {
            api: api.into(),
            model: model.map(Into::into),
            url: url.map(Into::into),
            ..PlannerChoice::default()
        };
        let e = open_planner(&c("compat", Some("m"), None), "advisor", none, None)
            .err()
            .unwrap();
        assert!(e.contains("--advisor compat needs --advisor-url"), "{e}");
        let e = open_planner(&c("ollama", None, None), "planner", none, None)
            .err()
            .unwrap();
        assert!(e.contains("--planner ollama needs --planner-model"), "{e}");
        let e = open_planner(&c("openai", Some("m"), None), "planner", none, None)
            .err()
            .unwrap();
        assert_eq!(e, "no key");
        let e = open_planner(&c("parrot", None, None), "planner", none, None)
            .err()
            .unwrap();
        assert!(
            e.contains("one of local, anthropic, openai, gemini, ollama, compat"),
            "{e}"
        );
        // Plain http only to this machine.
        assert!(
            open_planner(
                &c("compat", Some("m"), Some("http://example.com/v1")),
                "planner",
                none,
                None
            )
            .is_err()
        );
        let p = open_planner(
            &c("compat", Some("local-model"), Some("http://127.0.0.1:9/v1")),
            "planner",
            none,
            None,
        )
        .unwrap();
        assert_eq!(p.model(), "local-model");
    }

    #[test]
    fn a_local_planner_is_for_planning_and_runs_its_own_server() {
        let none = |_: Provider| Err::<Secret, String>("no key".into());
        let local = PlannerChoice {
            api: "local".into(),
            ..PlannerChoice::default()
        };
        let refused = |c: PlannerChoice, flag: &str| {
            open_planner(&c, flag, none, None).err().expect("refused")
        };
        let e = refused(local.clone(), "advisor");
        assert!(e.contains("one of anthropic, openai"), "{e}");
        let e = refused(
            PlannerChoice {
                url: Some("http://127.0.0.1:9/v1".into()),
                ..local.clone()
            },
            "planner",
        );
        assert!(e.contains("--planner compat --planner-url"), "{e}");
        let e = refused(
            PlannerChoice {
                prompt: Some(Prompt::Full),
                ..local.clone()
            },
            "planner",
        );
        assert!(e.contains("compact prompt only"), "{e}");
        let e = refused(
            PlannerChoice {
                model: Some("deixis-0.8b".into()),
                ..local
            },
            "planner",
        );
        assert!(e.contains("it cannot plan"), "{e}");
    }

    #[test]
    fn deskmages_own_model_gets_the_short_prompt_unless_told_otherwise() {
        let none = |_: Provider| Err::<Secret, String>("no key".into());
        let open = |api: &str, model: &str, prompt| {
            let c = PlannerChoice {
                api: api.into(),
                model: Some(model.into()),
                url: Some("http://127.0.0.1:9/v1".into()),
                prompt,
                llama_server: None,
                log: None,
            };
            open_planner(&c, "planner", none, None).unwrap()
        };
        // The short prompt has no picture in it.
        assert!(!open("ollama", "hf.co/SomeOne/Deskmage-2B-GGUF:Q4_K_M", None).sees());
        assert!(!open("compat", "deskmage-2b", None).sees());
        assert!(open("ollama", "some-other-model", None).sees());
        assert!(!open("ollama", "some-other-model", Some(Prompt::Compact)).sees());
        assert!(open("compat", "deskmage-2b", Some(Prompt::Full)).sees());
    }
}
