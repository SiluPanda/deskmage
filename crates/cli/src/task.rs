//! `deskmage task`: a request in words, down the cascade (a playbook,
//! else the planner, its "done" checked, an advisor when it is stuck).

use std::sync::Arc;

use deskmage_brain::planner::{Planner, anthropic, compat, gemini, ollama, openai};
use deskmage_brain::task::{Progress, TaskOutcome, TaskReport};
use deskmage_core::playbook::Args;
use deskmage_core::secret::{Provider, Secret};

use crate::playbook::SECRET_ENV;

/// The planner APIs.
pub const PLANNERS: [&str; 5] = ["anthropic", "openai", "gemini", "ollama", "compat"];

/// An OpenAI-compatible server's key, for the planner and the advisor.
pub const COMPAT_KEY_ENV: [&str; 2] = ["DESKMAGE_PLANNER_API_KEY", "DESKMAGE_ADVISOR_API_KEY"];

/// What the command line chose for the planner or the advisor.
#[derive(Clone, Debug, Default)]
pub struct PlannerChoice {
    pub api: String,
    pub model: Option<String>,
    pub url: Option<String>,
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
    let p: Arc<dyn Planner> = match c.api.to_ascii_lowercase().as_str() {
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
            Arc::new(ollama::OllamaPlanner::new(cfg).map_err(|e| e.to_string())?)
        }
        "compat" => {
            let url = c.url.clone().ok_or_else(|| {
                format!("--{flag} compat needs --{flag}-url (the API root, such as http://127.0.0.1:8000/v1)")
            })?;
            let cfg = compat::CompatConfig::new(url, model("compat")?, compat_key);
            Arc::new(compat::CompatPlanner::new(cfg).map_err(|e| e.to_string())?)
        }
        other => {
            return Err(format!(
                "no {flag} API {other:?} (one of {})",
                PLANNERS.join(", ")
            ));
        }
    };
    Ok(p)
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

/// The exit code for a task: 0 done, 2 the user is needed, 1 otherwise.
pub fn exit_code(report: &TaskReport) -> u8 {
    match report.outcome {
        TaskOutcome::Done { .. } => 0,
        TaskOutcome::NeedsUser { .. } | TaskOutcome::Unconfirmed { .. } => 2,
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
            e.contains("one of anthropic, openai, gemini, ollama, compat"),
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
}
