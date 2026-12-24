//! `deskmage models`, and the local models of a session: the one that
//! plans its tasks (`--planner local`) and the one that finds what a plan
//! describes (`--grounder`).
//!
//! Models are downloaded only here, by `deskmage models pull`, after the
//! user says yes. A session finds its model already on disk and checked
//! against its pinned SHA-256, or does not start.

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::Arc;

use deskmage_brain::grounder::{HttpGrounder, HttpGrounderConfig, PromptStyle};
use deskmage_brain::models::catalog::{self, CATALOG, CatalogModel, FileRole, Job, Runtime};
use deskmage_brain::models::store::{FileState, ModelStore, Progress, bytes};
use deskmage_brain::models::{ModelServer, ServerSpec, find_program};
use deskmage_brain::planner::local::{CONTEXT, LocalPlanner};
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

/// How a session is told to use `m`.
fn flags(m: &CatalogModel) -> String {
    match m.job {
        Job::Plan => format!("--planner local --planner-model {}", m.id),
        Job::Point => format!("--grounder {}", m.id),
    }
}

/// The catalog, and what is installed.
pub fn list(store: &ModelStore) -> String {
    let mut out = format!("Local models (folder: {})\n", store.dir().display());
    for (job, about) in [
        (
            Job::Plan,
            "Planning models carry out a request in words, step by step. `deskmage task` and\n\
             the command bar use the first one installed; --planner chooses another planner,\n\
             or none.",
        ),
        (
            Job::Point,
            "Grounding models find a control by its description, such as an icon with no\n\
             name: --grounder <model>, in `daemon`, `run`, `task` and `voice`.",
        ),
    ] {
        out.push_str(&format!("\n{about}\n\n"));
        for (i, m) in catalog::for_job(job).enumerate() {
            out.push_str(&entry(store, m, i == 0));
        }
    }
    out.push_str(
        "\n* recommended. `deskmage models pull <model>` downloads one (it asks first).\n\
         They run in llama.cpp's llama-server: `brew install llama.cpp`, or\n\
         https://github.com/ggml-org/llama.cpp/releases\n",
    );
    out
}

fn entry(store: &ModelStore, m: &CatalogModel, first: bool) -> String {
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
    format!(
        "{}{:<15} {:<18} {:>9}  {}\n    {}\n    runs on {}; {} from {}\n",
        if first { "* " } else { "  " },
        m.id,
        m.params,
        bytes(m.total_size()),
        state,
        m.summary,
        m.runtime.describe(),
        m.license,
        m.page(),
    )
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
        "{}: {}\n  {}, {} from {} ({}, commit {})\n  into {} ({} free)",
        m.id,
        m.summary,
        match m.files.len() {
            1 => "1 file".to_string(),
            n => format!("{n} files"),
        },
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
        "{} is installed: use it with {}\n",
        m.id,
        flags(m)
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

/// Where the file with `role` is, given the paths of `m`'s files.
fn path_of(m: &CatalogModel, paths: &[PathBuf], role: FileRole) -> Result<PathBuf, String> {
    m.files
        .iter()
        .position(|f| f.role == role)
        .and_then(|i| paths.get(i).cloned())
        .ok_or_else(|| format!("{} has no {role:?} file", m.id))
}

/// `chosen`, or the llama-server found on this machine.
fn llama_server(chosen: Option<&PathBuf>) -> Result<PathBuf, String> {
    chosen
        .cloned()
        .or_else(|| find_program("llama-server"))
        .ok_or_else(|| {
            "llama-server is not installed: `brew install llama.cpp` (or \
             https://github.com/ggml-org/llama.cpp/releases), or pass --llama-server <path>"
                .into()
        })
}

/// What to tell a user whose request needs a planner when there is none.
pub fn no_planner() -> String {
    let get = catalog::for_job(Job::Plan)
        .next()
        .map(|m| {
            format!(
                "`deskmage models pull {}` gets one that runs on this computer ({}). ",
                m.id,
                bytes(m.total_size())
            )
        })
        .unwrap_or_default();
    format!("that needs a planning model. {get}Or choose one with --planner.")
}

/// The planning model a session uses when it is told of none: the first
/// in the catalog that is installed.
pub fn installed_planner(store: &ModelStore) -> Option<&'static CatalogModel> {
    catalog::for_job(Job::Plan).find(|m| store.installed(m))
}

/// The local planner with the catalog model `id`, or without one with the
/// planning model that is installed. Nothing is downloaded, and nothing is
/// started: the model is loaded with the first question.
pub fn open_local(
    store: &ModelStore,
    id: Option<&str>,
    program: Option<&PathBuf>,
) -> Result<LocalPlanner, String> {
    let m = match id {
        Some(id) => model(id)?,
        None => installed_planner(store)
            .or_else(|| catalog::for_job(Job::Plan).next())
            .ok_or("deskmage knows no planning model")?,
    };
    if m.job != Job::Plan {
        let plans: Vec<&str> = catalog::for_job(Job::Plan).map(|m| m.id).collect();
        return Err(format!(
            "{} finds controls on the screen (--grounder {}); it cannot plan. Models that do: {}",
            m.id,
            m.id,
            plans.join(", ")
        ));
    }
    local_planner(store, m, program)
}

/// The local planner with `m`, a planning model whose files are in
/// `store`.
pub fn local_planner(
    store: &ModelStore,
    m: &CatalogModel,
    program: Option<&PathBuf>,
) -> Result<LocalPlanner, String> {
    let paths = store.ready(m).map_err(|e| e.to_string())?;
    let weights = path_of(m, &paths, FileRole::Model)?;
    let program = llama_server(program)?;
    eprintln!(
        "deskmage: planning with {} on this computer ({})",
        m.id,
        program.display()
    );
    Ok(LocalPlanner::new(
        m.id,
        ServerSpec::llama_text(program, &weights, CONTEXT),
    ))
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
        if m.job != Job::Point {
            return Err(format!(
                "{} plans tasks ({}); it cannot be the grounder",
                m.id,
                flags(m)
            ));
        }
        let Some(style) = m.style.filter(|_| m.runtime == Runtime::LlamaServer) else {
            return Err(format!(
                "{} runs on {}: it cannot be the grounder",
                m.id,
                m.runtime.describe()
            ));
        };
        let store = store()?;
        let paths = store.ready(m).map_err(|e| e.to_string())?;
        let (weights, projector) = (
            path_of(m, &paths, FileRole::Model)?,
            path_of(m, &paths, FileRole::Projector)?,
        );
        let program = llama_server(choice.llama_server.as_ref())?;
        eprintln!("deskmage: loading {} in {} …", m.id, program.display());
        let server = ModelServer::start(&ServerSpec::llama_vision(program, &weights, &projector))
            .map_err(|e| e.to_string())?;
        let mut cfg = HttpGrounderConfig::new(server.url(), m.id, style);
        cfg.key = Some(server.key().clone());
        let g = HttpGrounder::new(cfg).map_err(|e| e.to_string())?;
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
