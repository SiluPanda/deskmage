//! `deskmage models` and the grounding model of a session (`--grounder`).
//!
//! Models are downloaded only here, by `deskmage models pull`, after the
//! user says yes. A session finds its model already on disk and checked
//! against its pinned SHA-256, or does not start.

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::Arc;

use deskmage_brain::grounder::catalog::{self, CATALOG, CatalogModel, FileRole, Runtime};
use deskmage_brain::grounder::store::{FileState, ModelStore, Progress, bytes};
use deskmage_brain::grounder::{
    HttpGrounder, HttpGrounderConfig, ModelServer, PromptStyle, ServerSpec, find_program,
};
use deskmage_core::ground::Grounder;

/// The store in the default folder (`$DESKMAGE_MODELS`, or the user's
/// Application Support).
pub fn store() -> Result<ModelStore, String> {
    ModelStore::default_dir()
        .map(ModelStore::new)
        .ok_or_else(|| "HOME is not set: no folder for models".into())
}

fn model(id: &str) -> Result<&'static CatalogModel, String> {
    catalog::find(id).ok_or_else(|| {
        let ids: Vec<&str> = CATALOG.iter().map(|m| m.id).collect();
        format!("no model {id:?}; deskmage knows {}", ids.join(", "))
    })
}

/// The catalog, and what is installed.
pub fn list(store: &ModelStore) -> String {
    let mut out = format!("Grounding models (folder: {})\n\n", store.dir().display());
    for (i, m) in CATALOG.iter().enumerate() {
        let state = if store.installed(m) {
            "installed"
        } else if m
            .files
            .iter()
            .any(|f| store.state(m, f) != FileState::Missing)
        {
            "partly installed"
        } else {
            "not installed"
        };
        out.push_str(&format!(
            "{}{:<15} {:<18} {:>9}  {}\n    {}\n    runs on {}; {} from {}\n",
            if i == 0 { "* " } else { "  " },
            m.id,
            m.params,
            bytes(m.total_size()),
            state,
            m.summary,
            m.runtime.describe(),
            m.license,
            m.page(),
        ));
    }
    out.push_str(
        "\n* the default. `deskmage models pull <model>` downloads one (it asks first);\n\
         `--grounder <model>` uses it in `daemon`, `run` and `voice` (needs llama-server:\n\
         `brew install llama.cpp`).\n",
    );
    out
}

/// Download `id` after the user agrees (or with `yes`). Never without a
/// terminal to ask on, unless `yes`.
pub fn pull(store: &ModelStore, id: &str, yes: bool) -> Result<String, String> {
    let m = model(id)?;
    let missing: u64 = m
        .files
        .iter()
        .filter(|f| store.state(m, f) != FileState::Present)
        .map(|f| f.size)
        .sum();
    if missing == 0 && store.ready(m).is_ok() {
        return Ok(format!("{} is already installed and verified\n", m.id));
    }
    let free = store.free_space().map_err(|e| e.to_string())?;
    eprintln!(
        "{}: {}\n  {} files, {} from {} ({}, commit {})\n  into {} ({} free)",
        m.id,
        m.summary,
        m.files.len(),
        bytes(missing.max(1)),
        m.page(),
        m.license,
        &m.revision[..12],
        store.model_dir(m).display(),
        bytes(free),
    );
    if !yes {
        let stdin = std::io::stdin();
        if !stdin.is_terminal() {
            return Err("not downloading without asking: pass --yes to agree".into());
        }
        eprint!("Download it? [y/N] ");
        let _ = std::io::stderr().flush();
        let mut answer = String::new();
        stdin
            .lock()
            .read_line(&mut answer)
            .map_err(|e| e.to_string())?;
        if !matches!(answer.trim(), "y" | "Y" | "yes" | "Yes") {
            return Err("not downloaded".into());
        }
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let tty = std::io::stderr().is_terminal();
    let mut shown = (String::new(), u64::MAX);
    let mut progress = |p: Progress<'_>| {
        let pct = p.done * 100 / p.total.max(1);
        if (p.file, pct) == (shown.0.as_str(), shown.1) {
            return;
        }
        if tty {
            eprint!("\r  {} {:>3}% of {}", p.file, pct, bytes(p.total));
            if p.done == p.total {
                eprintln!();
            }
        } else if pct.is_multiple_of(10) {
            eprintln!("  {} {pct}%", p.file);
        }
        shown = (p.file.to_string(), pct);
    };
    let report = rt
        .block_on(store.pull(m, &mut progress))
        .map_err(|e| e.to_string())?;
    let mut out = String::new();
    for f in &report.downloaded {
        out.push_str(&format!("downloaded and verified {f}\n"));
    }
    for f in &report.kept {
        out.push_str(&format!("already here and verified: {f}\n"));
    }
    out.push_str(&format!(
        "{} is installed: use it with --grounder {}\n",
        m.id, m.id
    ));
    Ok(out)
}

/// Read installed files again and check them; every installed model, or
/// `id`.
pub fn verify(store: &ModelStore, id: Option<&str>) -> Result<String, String> {
    let models: Vec<&CatalogModel> = match id {
        Some(id) => vec![model(id)?],
        None => CATALOG.iter().filter(|m| store.installed(m)).collect(),
    };
    if models.is_empty() {
        return Ok("no models are installed\n".into());
    }
    let mut out = String::new();
    let mut bad = false;
    for m in models {
        for (file, r) in store.verify(m) {
            match r {
                Ok(()) => out.push_str(&format!("{}: {file} ok\n", m.id)),
                Err(e) => {
                    bad = true;
                    out.push_str(&format!("{}: {e}\n", m.id));
                }
            }
        }
    }
    if bad { Err(out) } else { Ok(out) }
}

pub fn remove(store: &ModelStore, id: &str) -> Result<String, String> {
    let m = model(id)?;
    Ok(if store.remove(m).map_err(|e| e.to_string())? {
        format!("removed {}\n", m.id)
    } else {
        format!("{} was not installed\n", m.id)
    })
}

/// Where a session's grounding model comes from.
#[derive(Clone, Debug, Default)]
pub struct GrounderChoice {
    /// A catalog model, run by llama-server for the session.
    pub model: Option<String>,
    /// Or a running OpenAI-compatible server.
    pub url: Option<String>,
    /// The model's name on that server.
    pub name: Option<String>,
    pub prompt: Option<String>,
    pub allow_remote: bool,
    pub llama_server: Option<PathBuf>,
}

/// A session's grounding model, and the server it runs on (stopped when
/// this is dropped).
#[derive(Default)]
pub struct Grounding {
    pub grounder: Option<Arc<dyn Grounder>>,
    pub server: Option<ModelServer>,
}

/// Open the grounding model `choice` names (blocking: a server may take a
/// few seconds to load). Nothing is downloaded.
pub fn open_grounder(choice: &GrounderChoice) -> Result<Grounding, String> {
    if let Some(id) = &choice.model {
        let m = model(id)?;
        let Some(style) = m.style.filter(|_| m.runtime == Runtime::LlamaServer) else {
            return Err(format!(
                "{} runs on {}: it cannot be the grounder",
                m.id,
                m.runtime.describe()
            ));
        };
        let store = store()?;
        let paths = store.ready(m).map_err(|e| e.to_string())?;
        let path_of = |role| {
            m.files
                .iter()
                .position(|f| f.role == role)
                .map(|i| paths[i].clone())
                .ok_or_else(|| format!("{} has no {role:?} file", m.id))
        };
        let (weights, projector) = (path_of(FileRole::Model)?, path_of(FileRole::Projector)?);
        let program = choice
            .llama_server
            .clone()
            .or_else(|| find_program("llama-server"))
            .ok_or(
                "llama-server is not installed: `brew install llama.cpp`, or pass \
                 --llama-server <path>",
            )?;
        eprintln!("deskmage: loading {} in {} …", m.id, program.display());
        let server = ModelServer::start(&ServerSpec::llama_server(program, &weights, &projector))
            .map_err(|e| e.to_string())?;
        let g = HttpGrounder::new(HttpGrounderConfig::new(server.url(), m.id, style))
            .map_err(|e| e.to_string())?;
        eprintln!("deskmage: grounding with {} at {}", m.id, server.url());
        return Ok(Grounding {
            grounder: Some(Arc::new(g)),
            server: Some(server),
        });
    }
    let Some(url) = &choice.url else {
        return Ok(Grounding::default());
    };
    let name = choice.name.clone().unwrap_or_else(|| "grounder".into());
    let style = match &choice.prompt {
        Some(p) => p.parse::<PromptStyle>()?,
        None if name.to_ascii_lowercase().contains("deixis") => PromptStyle::Deixis,
        None => PromptStyle::Holo,
    };
    let mut cfg = HttpGrounderConfig::new(url, name, style);
    cfg.allow_remote = choice.allow_remote;
    let g = HttpGrounder::new(cfg).map_err(|e| e.to_string())?;
    eprintln!(
        "deskmage: grounding with {} at {url} ({style} prompt)",
        g.model()
    );
    Ok(Grounding {
        grounder: Some(Arc::new(g)),
        server: None,
    })
}
