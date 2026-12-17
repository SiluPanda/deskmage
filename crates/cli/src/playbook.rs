//! `opendive playbook`, and recording with `opendive run --record`.

use std::path::PathBuf;
use std::sync::Arc;

use opendive_core::action::Batch;
use opendive_core::playbook::{
    Args, Playbook, PlaybookStore, Recorder, Replay, ReplayOutcome, replay,
};
use opendive_core::runner::{BatchCancel, BatchResult, Engine};

/// Secrets come from the environment, never the command line (where
/// other processes can read them): `OPENDIVE_SECRET_<NAME>`.
pub const SECRET_ENV: &str = "OPENDIVE_SECRET_";

/// The playbook folder: `$OPENDIVE_PLAYBOOKS`, else the default.
pub fn store() -> Result<PlaybookStore, String> {
    PlaybookStore::default_dir()
        .map(PlaybookStore::new)
        .ok_or_else(|| "no home folder to keep playbooks in: set $OPENDIVE_PLAYBOOKS".into())
}

/// The environment variable a secret parameter is read from.
pub fn secret_var(name: &str) -> String {
    format!("{SECRET_ENV}{}", name.to_ascii_uppercase())
}

/// The arguments for `book`: `name=value` pairs for its parameters, and
/// its secrets from the environment.
pub fn arguments(
    book: &Playbook,
    pairs: &[String],
    env: impl Fn(&str) -> Option<String>,
) -> Result<Args, String> {
    let mut args = Args::new();
    for pair in pairs {
        let (k, v) = pair
            .split_once('=')
            .ok_or_else(|| format!("--param {pair:?}: write NAME=VALUE"))?;
        let Some(p) = book.params.iter().find(|p| p.name == k) else {
            let names: Vec<&str> = book.params.iter().map(|p| p.name.as_str()).collect();
            return Err(format!(
                "{} has no parameter {k:?} (it has: {})",
                book.name,
                if names.is_empty() {
                    "none".into()
                } else {
                    names.join(", ")
                }
            ));
        };
        if p.secret {
            return Err(format!(
                "{{{k}}} is a secret: pass it in ${}, not on the command line, where other \
                 programs can read it",
                secret_var(k)
            ));
        }
        args.insert(k.to_string(), v.to_string());
    }
    for p in book.params.iter().filter(|p| p.secret) {
        if let Some(v) = env(&secret_var(&p.name)).filter(|v| !v.is_empty()) {
            args.insert(p.name.clone(), v);
        }
    }
    let missing: Vec<String> = book
        .params
        .iter()
        .filter(|p| !args.contains_key(&p.name))
        .map(|p| {
            if p.secret {
                format!("{} (a secret: set ${})", p.name, secret_var(&p.name))
            } else {
                match &p.example {
                    Some(e) => format!("{} (--param {}=…, recorded as {e:?})", p.name, p.name),
                    None => format!("{} (--param {}=…)", p.name, p.name),
                }
            }
        })
        .collect();
    if !missing.is_empty() {
        return Err(format!("{} needs: {}", book.name, missing.join("; ")));
    }
    Ok(args)
}

/// Replay `book`, and count how it went.
pub async fn run(
    engine: &Engine,
    store: &PlaybookStore,
    book: &Playbook,
    args: &Args,
    cancel: BatchCancel,
) -> Result<Replay, String> {
    let rep = replay(engine, book, args, None, cancel)
        .await
        .map_err(|e| format!("{}: {e}", book.name))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let ms = rep.elapsed.as_secs_f64() * 1000.0;
    let counted = store.update_stats(&book.name, |s| {
        s.runs += 1;
        s.last_run_unix = Some(now);
        match &rep.outcome {
            ReplayOutcome::Completed => {
                s.completed += 1;
                s.last_replay_ms = Some(ms);
            }
            ReplayOutcome::Drifted(_) => s.drifted += 1,
            _ => {}
        }
    });
    if let Err(e) = counted {
        eprintln!("opendive: could not count the run: {e}");
    }
    Ok(rep)
}

/// Run `batch` and, if it completes, keep it as the playbook `name` for
/// `goal`. The screen is looked at before and after, so the playbook
/// knows what the batch makes appear.
pub async fn run_and_record(
    engine: &Engine,
    batch: Batch,
    goal: &str,
    name: &str,
    store: &PlaybookStore,
    cancel: BatchCancel,
) -> (BatchResult, Result<PathBuf, String>) {
    let started = tokio::time::Instant::now();
    let before = engine.observe().await.ok();
    let result = engine
        .run_batch_with(batch.clone(), None, None, cancel)
        .await;
    if !result.is_completed() {
        return (
            result,
            Err("the batch did not complete: nothing was recorded".into()),
        );
    }
    let after = engine.observe().await.ok();
    let mut rec = Recorder::new(goal);
    rec.batch(&batch, &result, before, after);
    rec.took(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
    let saved = rec
        .finish(name)
        .map_err(|e| e.to_string())
        .and_then(|p| store.save(&p).map_err(|e| e.to_string()));
    (result, saved)
}

/// The playbooks, one per line.
pub fn list_text(store: &PlaybookStore) -> String {
    let (books, bad) = store.list();
    let mut out = String::new();
    if books.is_empty() && bad.is_empty() {
        out.push_str(&format!(
            "no playbooks in {} (record one with `opendive run --record NAME --goal TEXT`)\n",
            store.dir().display()
        ));
    }
    for p in &books {
        let s = &p.stats;
        out.push_str(&format!(
            "{}  v{}  {} steps  {}/{} runs completed{}\n",
            p.name,
            p.version,
            p.steps.len(),
            s.completed,
            s.runs,
            match (s.recorded_ms, s.last_replay_ms) {
                (Some(rec), Some(rep)) => format!("  {rec} ms recorded, {rep:.0} ms replayed"),
                _ => String::new(),
            }
        ));
        for t in &p.triggers {
            out.push_str(&format!("    “{t}”\n"));
        }
        for q in &p.params {
            out.push_str(&format!(
                "    {{{}}}{}{}\n",
                q.name,
                if q.about.is_empty() {
                    String::new()
                } else {
                    format!(": {}", q.about)
                },
                if q.secret { " (secret)" } else { "" }
            ));
        }
    }
    for e in bad {
        out.push_str(&format!("unreadable: {e}\n"));
    }
    out
}

/// The playbook `name`, as stored.
pub fn load(store: &PlaybookStore, name: &str) -> Result<Arc<Playbook>, String> {
    store.load(name).map(Arc::new).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendive_core::action::{Action, ExecMode};
    use opendive_core::playbook::{FORMAT, Param, PlayStep, Stats};

    fn book() -> Playbook {
        Playbook {
            format: FORMAT,
            name: "login".into(),
            goal: "log in as {user}".into(),
            triggers: vec!["log in as {user}".into()],
            params: vec![
                Param {
                    name: "user".into(),
                    about: "User".into(),
                    secret: false,
                    example: Some("sam".into()),
                },
                Param {
                    name: "password".into(),
                    about: "Password".into(),
                    secret: true,
                    example: None,
                },
            ],
            starts_in: None,
            mode: ExecMode::Background,
            steps: vec![
                PlayStep::new(Action::Type {
                    text: "{user}".into(),
                    clear_first: false,
                    target: None,
                }),
                PlayStep::new(Action::Type {
                    text: "{password}".into(),
                    clear_first: false,
                    target: None,
                }),
            ],
            version: 1,
            stats: Stats::default(),
        }
    }

    #[test]
    fn secrets_come_from_the_environment_only() {
        let b = book();
        let env = |k: &str| (k == "OPENDIVE_SECRET_PASSWORD").then(|| "pw".to_string());
        let a = arguments(&b, &["user=ana".into()], env).unwrap();
        assert_eq!(a["user"], "ana");
        assert_eq!(a["password"], "pw");
        let e = arguments(&b, &["user=ana".into(), "password=pw".into()], env).unwrap_err();
        assert!(e.contains("$OPENDIVE_SECRET_PASSWORD"), "{e}");
        let e = arguments(&b, &["user=ana".into()], |_| None).unwrap_err();
        assert!(
            e.contains("password (a secret: set $OPENDIVE_SECRET_PASSWORD)"),
            "{e}"
        );
        let e = arguments(&b, &[], env).unwrap_err();
        assert!(e.contains("recorded as \"sam\""), "{e}");
        let e = arguments(&b, &["who=x".into()], env).unwrap_err();
        assert!(e.contains("it has: user, password"), "{e}");
        assert!(arguments(&b, &["user".into()], env).is_err());
    }
}
