//! `--decider`: the decision gate's model, and `opendive decide`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use opendive_brain::decider::{
    DecisionsConfig, LogprobConfig, LogprobDecider, OpenAiDecisions, SystemOneConfig,
    SystemOneDecider, SystemOneFlavor,
};
use opendive_core::decide::calibrate::{Calibration, KindFit, MIN_SAMPLES, Sample};
use opendive_core::decide::{Choice, Decider, Decision, DecisionGate, Question, QuestionKind};
use opendive_core::secret::{KEYCHAIN_SERVICE, Provider, Secret, SecretStore, find_key};

/// `p`'s key, from `env` then `store`; without one, where to put it.
pub fn cloud_key(
    p: Provider,
    env: impl Fn(&str) -> Option<String>,
    store: Option<&dyn SecretStore>,
) -> Result<Secret, String> {
    match find_key(p, env, store) {
        Ok(Some((k, _))) => Ok(k),
        Ok(None) => Err(format!(
            "no {} API key: set {}, or store it in the keychain with \
             `security add-generic-password -s {KEYCHAIN_SERVICE} -a {} -w` \
             (it asks for the key, which keeps it out of your shell history)",
            p.id(),
            p.env_vars().join(" or "),
            p.id(),
        )),
        Err(e) => Err(e.to_string()),
    }
}

/// The APIs a decider speaks.
pub const APIS: [&str; 4] = ["logprob", "systemone", "typesafe", "openai"];

/// What the command line chose.
#[derive(Clone, Debug, Default)]
pub struct DeciderChoice {
    pub api: String,
    pub url: Option<String>,
    pub model: Option<String>,
    pub vision: bool,
    pub allow_remote: bool,
    pub calibration: Option<PathBuf>,
}

/// The decision gate `c` describes. `key` finds a cloud service's key.
pub fn open_decider(
    c: &DeciderChoice,
    key: impl Fn(Provider) -> Result<Secret, String>,
) -> Result<DecisionGate, String> {
    let need_url = |api: &str| {
        c.url.clone().ok_or_else(|| {
            format!("--decider {api} needs --decider-url (the server's root, such as http://127.0.0.1:8080/v1)")
        })
    };
    let cloud = |name: &str| {
        if c.allow_remote {
            Ok(())
        } else {
            Err(format!(
                "{name} is a cloud service: pass --decider-remote to send it each checked step's \
                 context{}",
                if c.vision {
                    " and the masked screen around its target"
                } else {
                    ""
                }
            ))
        }
    };
    let decider: Arc<dyn Decider> = match c.api.to_ascii_lowercase().as_str() {
        "logprob" => {
            let model = c.model.clone().ok_or(
                "--decider logprob needs --decider-model (the model's name on the server)",
            )?;
            let mut cfg = LogprobConfig::new(need_url("logprob")?, model);
            cfg.vision = c.vision;
            cfg.allow_remote = c.allow_remote;
            Arc::new(LogprobDecider::new(cfg).map_err(|e| e.to_string())?)
        }
        "systemone" => {
            let model = c.model.clone().unwrap_or_else(|| "local".into());
            let mut cfg =
                SystemOneConfig::new(need_url("systemone")?, model, SystemOneFlavor::LlamaCpp);
            cfg.vision = c.vision;
            cfg.allow_remote = c.allow_remote;
            Arc::new(SystemOneDecider::new(cfg).map_err(|e| e.to_string())?)
        }
        "typesafe" => {
            cloud("TypeSafe")?;
            let model = c.model.clone().unwrap_or_else(|| "jev-1.16.0".into());
            let url = c
                .url
                .clone()
                .unwrap_or_else(|| "https://api.typesafe.ai/v1".into());
            let mut cfg = SystemOneConfig::new(url, model, SystemOneFlavor::TypeSafe);
            cfg.vision = c.vision;
            cfg.allow_remote = true;
            cfg.key = Some(key(Provider::TypeSafe)?);
            Arc::new(SystemOneDecider::new(cfg).map_err(|e| e.to_string())?)
        }
        "openai" => {
            cloud("OpenAI's Decisions API")?;
            let mut cfg =
                DecisionsConfig::new(c.model.clone().unwrap_or_else(|| "gpt-6-luna".into()));
            if let Some(u) = &c.url {
                cfg.url.clone_from(u);
            }
            cfg.vision = c.vision;
            cfg.allow_remote = true;
            cfg.key = Some(key(Provider::OpenAi)?);
            Arc::new(OpenAiDecisions::new(cfg).map_err(|e| e.to_string())?)
        }
        other => {
            return Err(format!(
                "no decider API {other:?} (one of {})",
                APIS.join(", ")
            ));
        }
    };
    let calibration = match &c.calibration {
        Some(p) => read_calibration(p, decider.model())?,
        None => Calibration::default(),
    };
    Ok(DecisionGate::new(decider, calibration))
}

/// A calibration file, which must be for `model`.
pub fn read_calibration(path: &Path, model: &str) -> Result<Calibration, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let cal: Calibration =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    if !cal.temperatures.is_empty() && cal.model.trim().is_empty() {
        return Err(format!(
            "{} names no model: a temperature fits one model only",
            path.display()
        ));
    }
    if !cal.model.is_empty() && cal.model != model {
        return Err(format!(
            "{} was fitted for {}, not {model}: a temperature fits one model only",
            path.display(),
            cal.model
        ));
    }
    Ok(cal)
}

/// Read recorded samples: one JSON object per line.
pub fn read_samples(text: &str) -> Result<Vec<Sample>, String> {
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(i, l)| {
            let s: Sample = serde_json::from_str(l).map_err(|e| format!("line {}: {e}", i + 1))?;
            s.validate().map_err(|e| format!("line {}: {e}", i + 1))?;
            Ok(s)
        })
        .collect()
}

/// `opendive decide calibrate`: fit, and a table of how it went.
pub fn calibrate(
    samples_text: &str,
    model: &str,
    min_samples: Option<usize>,
) -> Result<(Calibration, String), String> {
    let samples = read_samples(samples_text)?;
    if samples.is_empty() {
        return Err("no samples".into());
    }
    let (cal, fits) = Calibration::fit(model, &samples, min_samples.unwrap_or(MIN_SAMPLES))?;
    Ok((cal, fit_table(&fits)))
}

fn fit_table(fits: &[KindFit]) -> String {
    let mut out = String::from(
        "kind       n      t       accuracy  ECE before → after   Brier before → after  log loss before → after\n",
    );
    for f in fits {
        out.push_str(&format!(
            "{:<10} {:<6} {:<7} {:<9.3} {:.4} → {:<10.4} {:.4} → {:<11.4} {:.4} → {:.4}\n",
            f.kind.name(),
            f.before.n,
            f.temperature.map_or("-".into(), |t| format!("{t:.3}")),
            f.before.accuracy,
            f.before.ece,
            f.after.ece,
            f.before.brier,
            f.after.brier,
            f.before.nll,
            f.after.nll,
        ));
    }
    if fits.iter().any(|f| f.temperature.is_none()) {
        out.push_str("(- : too few samples to fit; that kind stays uncalibrated)\n");
    }
    out
}

/// Parse `id=description` answers.
pub fn parse_choices(raw: &[String]) -> Result<Vec<Choice>, String> {
    raw.iter()
        .map(|c| match c.split_once('=') {
            Some((id, d)) => Ok(Choice::new(id.trim(), d.trim())),
            None if !c.trim().is_empty() => Ok(Choice::new(c.trim(), "")),
            None => Err("an empty answer".into()),
        })
        .collect()
}

/// `opendive decide ask`: one question, and the answer as JSON.
pub fn ask(
    gate: &DecisionGate,
    kind: QuestionKind,
    context: String,
    instructions: String,
    choices: Vec<Choice>,
) -> Result<String, String> {
    let q = Question {
        kind,
        context,
        instructions,
        choices,
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let d: Decision = rt.block_on(gate.ask(&q, None)).map_err(|e| e.to_string())?;
    let (best, p) = d.best();
    let probs: serde_json::Map<String, serde_json::Value> = q
        .choices
        .iter()
        .zip(&d.probs)
        .map(|(c, p)| (c.id.clone(), serde_json::json!(p)))
        .collect();
    let out = serde_json::json!({
        "choice": q.choices[best].id,
        "p": p,
        "probabilities": probs,
        "coverage": d.coverage,
        "calibrated": d.calibrated,
        "model": d.model,
        "elapsed_ms": d.elapsed.as_secs_f64() * 1000.0,
    });
    Ok(format!("{out:#}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(api: &str) -> DeciderChoice {
        DeciderChoice {
            api: api.into(),
            ..Default::default()
        }
    }

    fn no_key(_: Provider) -> Result<Secret, String> {
        Err("no key".into())
    }

    #[test]
    fn each_api_says_what_it_needs() {
        let e = open_decider(&choice("logprob"), no_key).unwrap_err();
        assert!(e.contains("--decider-model"), "{e}");
        let mut c = choice("logprob");
        c.model = Some("qwen".into());
        let e = open_decider(&c, no_key).unwrap_err();
        assert!(e.contains("--decider-url"), "{e}");
        c.url = Some("http://127.0.0.1:9/v1".into());
        assert_eq!(open_decider(&c, no_key).unwrap().model(), "qwen");
        // A cloud service needs the user's say-so, and then a key.
        let e = open_decider(&choice("typesafe"), no_key).unwrap_err();
        assert!(e.contains("--decider-remote"), "{e}");
        let mut c = choice("openai");
        c.allow_remote = true;
        assert_eq!(open_decider(&c, no_key).unwrap_err(), "no key");
        let gate = open_decider(&c, |p| {
            assert_eq!(p, Provider::OpenAi);
            Ok(Secret::new("sk-x").unwrap())
        })
        .unwrap();
        assert_eq!(gate.model(), "gpt-6-luna");
        let mut c = choice("typesafe");
        c.allow_remote = true;
        let gate = open_decider(&c, |_| Ok(Secret::new("ts").unwrap())).unwrap();
        assert_eq!(gate.model(), "jev-1.16.0");
        let e = open_decider(&choice("magic"), no_key).unwrap_err();
        assert!(e.contains("logprob, systemone, typesafe, openai"), "{e}");
    }

    #[test]
    fn a_calibration_must_be_for_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("cal.json");
        std::fs::write(&p, r#"{"model":"qwen","temperatures":{"risk":1.5}}"#).unwrap();
        let cal = read_calibration(&p, "qwen").unwrap();
        assert_eq!(cal.temperature(QuestionKind::Risk), Some(1.5));
        let e = read_calibration(&p, "deem-4b").unwrap_err();
        assert!(e.contains("fitted for qwen, not deem-4b"), "{e}");
        // Temperatures for no model, or a misspelled key, are refused.
        let unnamed = dir.path().join("unnamed.json");
        std::fs::write(&unnamed, r#"{"temperatures":{"risk":20.0}}"#).unwrap();
        let e = read_calibration(&unnamed, "qwen").unwrap_err();
        assert!(e.contains("names no model"), "{e}");
        std::fs::write(
            &unnamed,
            r#"{"modle":"deem-4b","temperatures":{"risk":20.0}}"#,
        )
        .unwrap();
        let e = read_calibration(&unnamed, "qwen").unwrap_err();
        assert!(e.contains("unknown field"), "{e}");
        let mut c = choice("systemone");
        c.url = Some("http://127.0.0.1:9/v1".into());
        c.model = Some("qwen".into());
        c.calibration = Some(p);
        let gate = open_decider(&c, no_key).unwrap();
        assert_eq!(
            gate.calibration().temperature(QuestionKind::Risk),
            Some(1.5)
        );
    }

    #[test]
    fn calibrate_reads_samples_and_reports_the_fit() {
        let mut lines = String::new();
        // Overconfident: says 0.99, right 3 times in 4.
        for i in 0..40 {
            let truth = usize::from(i % 4 == 3);
            lines.push_str(&format!(
                "{{\"kind\":\"done\",\"probs\":[0.99,0.01],\"truth\":{truth}}}\n"
            ));
        }
        let (cal, table) = calibrate(&lines, "m", None).unwrap();
        let t = cal.temperature(QuestionKind::Done).unwrap();
        // softmax(ln p / t) at 0.75: (0.99/0.01)^(1/t) = 3.
        let want = (99f64).ln() / 3f64.ln();
        assert!((t - want).abs() < 1e-3, "{t} vs {want}");
        assert!(
            table.starts_with("kind ") && table.contains("done "),
            "{table}"
        );
        let e = calibrate(
            "{\"kind\":\"done\",\"probs\":[0.5],\"truth\":0}\n",
            "m",
            None,
        )
        .unwrap_err();
        assert!(e.starts_with("line 1:"), "{e}");
        assert!(calibrate("\n", "m", None).is_err());
    }

    #[test]
    fn answers_are_named_with_their_meaning() {
        let c = parse_choices(&["yes=It was saved".into(), "no".into()]).unwrap();
        assert_eq!(c[0], Choice::new("yes", "It was saved"));
        assert_eq!(c[1], Choice::new("no", ""));
        assert!(parse_choices(&[" ".into()]).is_err());
    }
}
