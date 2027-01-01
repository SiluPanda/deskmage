//! `deskmage models`, and the local models of a session: the one that
//! plans its tasks (`--planner local`) and the one that finds what a plan
//! describes (`--grounder`).
//!
//! Models are downloaded only here, after the user says yes: to `deskmage
//! models pull`, or in the command bar, which asks when a request needs a
//! model and there is none ([`PlanningModel`]). llama-server, which runs
//! them, comes with the first one where the computer has none. A session
//! finds its model already on disk and checked against its pinned SHA-256,
//! or does not start.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use deskmage_brain::grounder::{HttpGrounder, HttpGrounderConfig, PromptStyle};
use deskmage_brain::models::catalog::{
    self, CATALOG, CatalogFile, CatalogModel, FileRole, Job, Runtime,
};
use deskmage_brain::models::runtime::{self, Build};
use deskmage_brain::models::store::{
    FileState, ModelStore, Progress, PullReport, StoreError, bytes,
};
use deskmage_brain::models::{Keeper, ModelServer, ServerSpec, find_program, has_card};
use deskmage_brain::planner::local::{CONTEXT, LocalPlanner};
use deskmage_core::ground::Grounder;
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::bar::Getter;

/// Names a mirror of Hugging Face, for Hugging Face's own tools and here.
const MIRROR: &str = "HF_ENDPOINT";

/// The store in the default folder (`$DESKMAGE_MODELS`, or the user's
/// Application Support).
pub fn store() -> Result<ModelStore, String> {
    ModelStore::default_dir()
        .map(ModelStore::new)
        .ok_or_else(|| "HOME is not set: no folder for models".into())
}

/// `store`, to download from: from the mirror that `$HF_ENDPOINT` names, if
/// it names one.
pub fn mirrored(store: ModelStore) -> Result<ModelStore, String> {
    let named = std::env::var(MIRROR).unwrap_or_default();
    match named.trim() {
        "" => Ok(store),
        at => store.with_mirror(at).map_err(|e| format!("{MIRROR}: {e}")),
    }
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
        "\n* recommended. `deskmage models pull` downloads the first, and `deskmage models pull \
         <model>`\nanother one (it asks first).\n",
    );
    out.push_str(&match (find_llama_server(store), build_to_get(store)) {
        (Some(p), _) => format!("They run in llama-server: {}\n", p.display()),
        (None, Some(b)) => format!(
            "They run in llama.cpp's llama-server, which comes with the first one ({}).\n",
            bytes(b.size)
        ),
        (None, None) => format!("They run in llama.cpp's llama-server: {INSTALL}\n"),
    });
    out
}

/// How to get llama-server where it does not come with a model.
const INSTALL: &str = if cfg!(target_os = "macos") {
    "`brew install llama.cpp`, or https://github.com/ggml-org/llama.cpp/releases"
} else if cfg!(windows) {
    "`winget install llama.cpp`, or https://github.com/ggml-org/llama.cpp/releases"
} else {
    "https://github.com/ggml-org/llama.cpp/releases"
};

/// The llama-server a model here runs in: the one that came with it, else
/// the one on this computer.
pub fn find_llama_server(store: &ModelStore) -> Option<PathBuf> {
    store
        .llama_server(Build::here())
        .or_else(|| find_program(runtime::PROGRAM))
}

/// What this PC must get before `program`, a llama-server that came with a
/// model, can start.
pub fn needed_first(store: &ModelStore, program: &Path) -> Option<&'static str> {
    let lacks = cfg!(windows)
        && program.starts_with(store.dir())
        && runtime::lacks_cpp_runtime(program, &runtime::system_folder());
    lacks.then_some(CPP_RUNTIME)
}

const CPP_RUNTIME: &str = if cfg!(target_arch = "aarch64") {
    "llama-server needs Microsoft's C++ runtime, which is not on this PC: \
     `winget install Microsoft.VCRedist.2015+.arm64` gets it"
} else {
    "llama-server needs Microsoft's C++ runtime, which is not on this PC: \
     `winget install Microsoft.VCRedist.2015+.x64` gets it"
};

/// The llama-server build a pull gets: this version's, unless the computer
/// has a llama-server of its own.
fn build_to_get(store: &ModelStore) -> Option<&'static Build> {
    let b = Build::here().filter(|b| !store.has_runtime(b))?;
    let ours = store.llama_server(None).is_some();
    (ours || find_program(runtime::PROGRAM).is_none()).then_some(b)
}

fn entry(store: &ModelStore, m: &CatalogModel, first: bool) -> String {
    let state = if store.installed(m) {
        "installed"
    } else if store.partly(m) {
        "partly downloaded"
    } else {
        "not installed"
    };
    let newer = newer(store, m).map(|n| format!("    {n}\n"));
    format!(
        "{}{:<15} {:<18} {:>9}  {}\n    {}\n    runs on {}; {} from {}\n{}",
        if first { "* " } else { "  " },
        m.id,
        m.params,
        bytes(m.total_size()),
        state,
        m.summary,
        m.runtime.describe(),
        m.license,
        m.page(),
        newer.unwrap_or_default(),
    )
}

/// How to get what is newer than what an earlier deskmage got of `m`.
fn newer(store: &ModelStore, m: &CatalogModel) -> Option<String> {
    let size = bytes(store.newer(m)?);
    Some(format!(
        "there is a newer version of {0}: `deskmage models pull {0}` gets it ({size})",
        m.id
    ))
}

/// [`newer`], for the planning model that is used when none is named.
pub fn newer_planner() -> Option<String> {
    let store = store().ok()?;
    newer(&store, installed_planner(&store)?)
}

/// Download `id` (or the first planning model), and llama-server if there
/// is none, after the user agrees (or with `yes`). Never without a terminal
/// to ask on, unless `yes`.
pub fn pull(store: &ModelStore, id: Option<&str>, yes: bool) -> Result<String, String> {
    let m = match id {
        Some(id) => model(id)?,
        None => catalog::for_job(Job::Plan)
            .next()
            .ok_or("deskmage knows no planning model")?,
    };
    // (Once they are read, it is clear which versions they are.)
    let ready = store.installed(m) && store.ready(m).is_ok();
    let wanted: Vec<&CatalogFile> = m
        .files
        .iter()
        .filter(|f| store.state(m, f) != FileState::Present)
        .collect();
    let missing: u64 = wanted.iter().map(|f| f.size).sum();
    let here = missing == 0 && ready;
    let build = build_to_get(store).filter(|_| m.runtime == Runtime::LlamaServer);
    if here && build.is_none() {
        return Ok(format!("{} is already installed and verified\n", m.id));
    }
    let free = store.free_space().map_err(|e| e.to_string())?;
    eprintln!("{}: {}", m.id, m.summary);
    if !here {
        for line in sources(store, m, &wanted) {
            eprintln!("  {line}");
        }
        if let Some(host) = store.mirror() {
            eprintln!("  ({host} is the mirror of Hugging Face that {MIRROR} names)");
        }
    }
    if let Some(b) = build {
        eprintln!(
            "  llama-server, which runs it, {} from {} ({})",
            bytes(b.size),
            b.release().page(),
            runtime::LICENSE
        );
    }
    eprintln!("  into {} ({} free)", store.dir().display(), bytes(free));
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
    let report = waiting(async {
        let got = fetch(store, m, build, &mut progress).await;
        got.map_err(|e| with_a_way(&e))
    })?;
    let mut out = String::new();
    if let Some(b) = build {
        out.push_str(&format!(
            "downloaded and verified llama-server ({})\n",
            b.version
        ));
    }
    for f in &report.downloaded {
        out.push_str(&format!("downloaded and verified {f}\n"));
    }
    for f in &report.kept {
        out.push_str(&format!("already here and verified: {f}\n"));
    }
    out.push_str(&match m.job {
        Job::Plan => format!(
            "{} is installed: `deskmage task \"<what to do>\"`{} now use{} it\n",
            m.id,
            if cfg!(target_os = "macos") {
                " and the command bar"
            } else {
                ""
            },
            if cfg!(target_os = "macos") { "" } else { "s" },
        ),
        Job::Point => format!("{} is installed: use it with {}\n", m.id, flags(m)),
    });
    let first = find_llama_server(store).and_then(|p| needed_first(store, &p));
    if let Some(first) = first.filter(|_| m.runtime == Runtime::LlamaServer) {
        out.push_str(&format!("One thing first: {first}\n"));
    } else if m.job == Job::Plan
        && let Ok(spec) = planner_spec(store, m, None)
        && has_card(&spec.program)
    {
        eprintln!(
            "getting it ready for this computer's graphics card: that happens once, and can take \
             a few minutes …"
        );
        // If it cannot start here, the first question says why.
        let _ = prepare(LocalPlanner::new(m.id, spec));
    }
    Ok(out)
}

/// [`LocalPlanner::prepare`], until it is done.
fn prepare(planner: LocalPlanner) -> Result<(), String> {
    waiting(async move { planner.prepare().await.map_err(|e| e.to_string()) })
}

/// Download what is missing of `m`, and `build`, which is to run it.
async fn fetch(
    store: &ModelStore,
    m: &CatalogModel,
    build: Option<&Build>,
    progress: &mut (dyn FnMut(Progress<'_>) + Send),
) -> Result<PullReport, StoreError> {
    // The small one first: what cannot be had ends it before gigabytes are.
    if let Some(b) = build {
        store.pull_runtime(b, progress).await?;
    }
    store.pull(m, progress).await
}

/// `e`, and what helps where a network blocks the host.
fn with_a_way(e: &StoreError) -> String {
    let StoreError::Unreached { host, .. } = e else {
        return e.to_string();
    };
    let mirror = match host == "huggingface.co" || host.ends_with(".hf.co") {
        true => format!("{MIRROR} to a mirror of it, or "),
        false => String::new(),
    };
    format!("{e}. If your network blocks it, set {mirror}HTTPS_PROXY to a proxy")
}

/// What comes of `work`, on this thread.
fn waiting<T>(work: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?
        .block_on(work)
}

/// The planning model that the command bar offers to download, as `deskmage
/// models pull` does.
pub struct PlanningModel {
    store: ModelStore,
    model: &'static CatalogModel,
    /// The llama-server that is to run it, if the user chose one.
    llama_server: Option<PathBuf>,
}

impl PlanningModel {
    /// The one that is installed (what runs it may be missing), else the
    /// first of the catalog.
    pub fn new(llama_server: Option<PathBuf>) -> Option<Self> {
        let store = mirrored(store().ok()?).ok()?;
        let model = installed_planner(&store).or_else(|| catalog::for_job(Job::Plan).next())?;
        Some(PlanningModel {
            store,
            model,
            llama_server,
        })
    }

    fn build(&self) -> Option<&'static Build> {
        build_to_get(&self.store).filter(|_| self.llama_server.is_none())
    }
}

impl Getter for PlanningModel {
    fn left(&self) -> Option<String> {
        let left = self.store.left(self.model) + self.build().map_or(0, |b| b.size);
        (left > 0).then(|| bytes(left))
    }

    fn source(&self) -> String {
        format!(
            "{} and GitHub",
            self.store.mirror().unwrap_or("Hugging Face")
        )
    }

    fn get(
        &self,
        told: &mut (dyn FnMut(String) + Send),
        stop: &CancellationToken,
    ) -> Result<(), String> {
        let build = self.build();
        let missing = self.model.files.iter();
        let whole: u64 = missing
            .filter(|f| self.store.state(self.model, f) != FileState::Present)
            .map(|f| f.size)
            .chain(build.map(|b| b.size))
            .sum();
        // The files before this one, and this one.
        let (mut before, mut this) = (0, (String::new(), 0));
        let mut shown = None;
        let mut progress = |p: Progress<'_>| {
            if this.0 != p.file {
                before += this.1;
                this = (p.file.to_string(), p.total);
            }
            let pct = (before + p.done) * 100 / whole.max(1);
            if shown.replace(pct) != Some(pct) {
                told(format!("{pct}% of {}", bytes(whole)));
            }
        };
        waiting(async {
            tokio::select! {
                biased;
                () = stop.cancelled() => Err("it was stopped".into()),
                r = fetch(&self.store, self.model, build, &mut progress) => {
                    r.map(|_| ()).map_err(|e| e.to_string())
                }
            }
        })
    }
}

/// What of `m` is to come from where: a line for its repository, and one
/// for each file that is published elsewhere. All of it, if every file is
/// here and one of them is not what it should be.
fn sources(store: &ModelStore, m: &CatalogModel, wanted: &[&CatalogFile]) -> Vec<String> {
    let all: Vec<&CatalogFile> = m.files.iter().collect();
    let files = if wanted.is_empty() { &all } else { wanted };
    let (elsewhere, own): (Vec<&CatalogFile>, Vec<&CatalogFile>) =
        files.iter().partition(|f| f.release.is_some());
    let mut out = Vec::new();
    if !own.is_empty() {
        out.push(format!(
            "{}, {} from {} ({}, commit {})",
            match own.len() {
                1 => "1 file".to_string(),
                n => format!("{n} files"),
            },
            bytes(own.iter().map(|f| f.size).sum()),
            store.page(m),
            m.license,
            &m.revision[..12],
        ));
    }
    out.extend(elsewhere.into_iter().filter_map(|f| {
        let page = f.release?.page();
        Some(format!("{}, {} from {page}", f.name(), bytes(f.size)))
    }));
    out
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
    if !store.remove(m).map_err(|e| e.to_string())? {
        return Ok(format!("{} was not installed\n", m.id));
    }
    let mut out = format!("removed {}\n", m.id);
    let left = |m: &CatalogModel| m.runtime == Runtime::LlamaServer && store.installed(m);
    if !CATALOG.iter().any(left) && store.remove_runtime().map_err(|e| e.to_string())? {
        out.push_str("removed llama-server, which nothing here runs in any more\n");
    }
    Ok(out)
}

/// Where the file with `role` is, given the paths of `m`'s files.
fn path_of(m: &CatalogModel, paths: &[PathBuf], role: FileRole) -> Result<PathBuf, String> {
    m.files
        .iter()
        .position(|f| f.role == role)
        .and_then(|i| paths.get(i).cloned())
        .ok_or_else(|| format!("{} has no {role:?} file", m.id))
}

/// `chosen`, or the llama-server found for `m`.
fn llama_server(
    store: &ModelStore,
    m: &CatalogModel,
    chosen: Option<&PathBuf>,
) -> Result<PathBuf, String> {
    if let Some(p) = chosen.cloned().or_else(|| find_llama_server(store)) {
        return match needed_first(store, &p) {
            Some(first) => Err(first.into()),
            None => Ok(p),
        };
    }
    let get = match build_to_get(store) {
        Some(b) => format!(
            "`deskmage models pull {}` gets it ({})",
            m.id,
            bytes(b.size)
        ),
        None => format!("{INSTALL}, or pass --llama-server <path>"),
    };
    Err(format!("llama-server, which runs it, is not: {get}"))
}

/// The models on this computer, and the program that runs them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Installed {
    /// The one that carries out requests in words.
    pub planning: Option<&'static str>,
    /// How to get what is newer than that, if anything is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newer: Option<String>,
    /// The ones that find a control by its description (`--grounder`).
    pub grounding: Vec<&'static str>,
    pub llama_server: Option<PathBuf>,
    /// What it needs that is not here ([`needed_first`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needed_first: Option<&'static str>,
}

/// What of the catalog is in `store`.
pub fn installed(store: &ModelStore) -> Installed {
    let llama_server = find_llama_server(store);
    let planning = installed_planner(store);
    Installed {
        planning: planning.map(|m| m.id),
        newer: planning.and_then(|m| newer(store, m)),
        grounding: catalog::for_job(Job::Point)
            .filter(|m| store.installed(m))
            .map(|m| m.id)
            .collect(),
        needed_first: llama_server.as_ref().and_then(|p| needed_first(store, p)),
        llama_server,
    }
}

/// How to get a planning model: the command, and its size.
pub fn get_planner() -> Option<String> {
    let m = catalog::for_job(Job::Plan).next()?;
    Some(format!(
        "`deskmage models pull` gets one that runs on this computer ({})",
        bytes(m.total_size())
    ))
}

/// What to tell a user whose request needs a planner when there is none.
pub fn no_planner() -> String {
    let get = get_planner().map(|g| g + ". ").unwrap_or_default();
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
    local_planner(store, planning(store, id)?, program)
}

/// The planning model called `id`, or without one the one that is installed.
fn planning(store: &ModelStore, id: Option<&str>) -> Result<&'static CatalogModel, String> {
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
    Ok(m)
}

/// The local planner with `m`, a planning model whose files are in
/// `store`.
pub fn local_planner(
    store: &ModelStore,
    m: &CatalogModel,
    program: Option<&PathBuf>,
) -> Result<LocalPlanner, String> {
    let planner = LocalPlanner::new(m.id, planner_spec(store, m, program)?);
    Ok(match kept_dir() {
        Ok(dir) => planner.with_kept_in(dir),
        // It loads the model itself.
        Err(_) => planner,
    })
}

/// How `m`, a planning model whose files are in `store`, is run.
fn planner_spec(
    store: &ModelStore,
    m: &CatalogModel,
    program: Option<&PathBuf>,
) -> Result<ServerSpec, String> {
    let paths = store.ready(m).map_err(|e| e.to_string())?;
    let weights = path_of(m, &paths, FileRole::Model)?;
    let program = llama_server(store, m, program)?;
    let mut spec = ServerSpec::llama_text(program, &weights, CONTEXT)
        .named(m.id)
        .for_memory(memory());
    if m.file(FileRole::Adapter).is_some() {
        spec = spec.with_adapter(&path_of(m, &paths, FileRole::Adapter)?);
    }
    Ok(spec)
}

/// How much memory this computer has, in bytes. Not asked on a Mac: its
/// graphics chip does the work there, so the model is not kept twice.
fn memory() -> Option<u64> {
    #[cfg(target_os = "linux")]
    return deskmage_platform_linux::memory::total();
    #[cfg(windows)]
    return deskmage_platform_win::memory();
    #[cfg(not(any(target_os = "linux", windows)))]
    None
}

/// Loads a planning model (blocking) and keeps it loaded for the other
/// commands, until what this returns is dropped.
pub fn keep(
    store: &ModelStore,
    id: Option<&str>,
    program: Option<&PathBuf>,
) -> Result<(&'static CatalogModel, Keeper), String> {
    let m = planning(store, id)?;
    let spec = planner_spec(store, m, program)?;
    let dir = kept_dir()?;
    let keeper = Keeper::start(&spec, &dir)?;
    if has_card(&spec.program) {
        // Asked again, it is quick. What does not work, the first task says.
        let _ = prepare(LocalPlanner::new(m.id, spec).with_kept_in(dir));
    }
    Ok((m, keeper))
}

/// The directory that says where a model is kept loaded: the daemon's, which
/// only this user can open.
#[cfg(unix)]
fn kept_dir() -> Result<PathBuf, String> {
    use crate::daemon;
    let socket = daemon::default_socket_path();
    let dir = socket.parent().ok_or("no directory for this user")?;
    daemon::own_uid()
        .and_then(|me| daemon::prepare_dir(dir, me))
        .map_err(|e| e.to_string())?;
    Ok(dir.into())
}

/// The directory that says where a model is kept loaded: in the user's own
/// profile.
#[cfg(windows)]
fn kept_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("LOCALAPPDATA").ok_or("%LOCALAPPDATA% is not set")?;
    let dir = PathBuf::from(home).join("deskmage");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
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
        let program = llama_server(&store, m, choice.llama_server.as_ref())
            .map_err(|e| format!("{} is installed, but {e}", m.id))?;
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

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use deskmage_brain::models::catalog::Earlier;
    use deskmage_brain::models::store::hash_file;
    use deskmage_brain::planner::mock::MockHttp;

    use super::*;

    fn leak<T>(t: T) -> &'static T {
        Box::leak(Box::new(t))
    }

    /// A planning model of `files`, and a folder for it: what is missing
    /// comes from `server`.
    fn planning_model(
        dir: &Path,
        server: &MockHttp,
        files: &[(&'static str, &[u8])],
    ) -> PlanningModel {
        let hash = |data: &[u8]| {
            let at = dir.join("hash-me");
            std::fs::write(&at, data).unwrap();
            leak(hash_file(&at).unwrap()).as_str()
        };
        let files: Vec<CatalogFile> = files
            .iter()
            .map(|(path, data)| CatalogFile {
                path,
                size: data.len() as u64,
                sha256: hash(data),
                role: FileRole::Model,
                release: None,
                earlier: &[],
            })
            .collect();
        PlanningModel {
            store: ModelStore::with_source(dir.join("models"), &server.url(""))
                .unwrap()
                .with_headroom(0),
            model: leak(CatalogModel {
                id: "test-model",
                job: Job::Plan,
                repo: "acme/test-GGUF",
                revision: "0123456789abcdef0123456789abcdef01234567",
                license: "MIT",
                params: "tiny",
                runtime: Runtime::LlamaServer,
                style: None,
                files: leak(files),
                summary: "",
            }),
            // One that the user chose: none is downloaded.
            llama_server: Some("llama-server".into()),
        }
    }

    /// Who has the add-on of an earlier deskmage goes on with it, and hears of
    /// the new one. The command bar counts only that as still to come.
    #[tokio::test]
    async fn an_earlier_version_is_used_and_the_new_one_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let server = MockHttp::start().await;
        let files: [(&str, &[u8]); 2] = [("model.gguf", b"weights"), ("added.gguf", b"new one")];
        let mut m = planning_model(dir.path(), &server, &files);
        let old = dir.path().join("old");
        std::fs::write(&old, b"old").unwrap();
        let mut files = m.model.files.to_vec();
        files[1].earlier = leak([Earlier {
            size: 3,
            sha256: leak(hash_file(&old).unwrap()).as_str(),
        }]);
        m.model = leak(CatalogModel {
            files: leak(files),
            ..*m.model
        });
        let folder = m.store.model_dir(m.model);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("model.gguf"), b"weights").unwrap();
        std::fs::write(folder.join("added.gguf"), b"old").unwrap();

        assert!(m.store.ready(m.model).is_ok());
        assert_eq!(m.left().as_deref(), Some("1 KB"));
        let told = "there is a newer version of test-model: `deskmage models pull test-model` gets \
                    it (1 KB)";
        assert_eq!(newer(&m.store, m.model).as_deref(), Some(told));
        let listed = entry(&m.store, m.model, true);
        assert!(listed.contains("  installed\n"), "{listed}");
        assert!(listed.ends_with(&format!("\n    {told}\n")), "{listed}");

        std::fs::write(folder.join("added.gguf"), b"new one").unwrap();
        assert_eq!((newer(&m.store, m.model), m.left()), (None, None));
        assert!(!entry(&m.store, m.model, true).contains("newer"));
    }

    #[test]
    fn a_host_out_of_reach_comes_with_what_may_help() {
        let told = |host: &str, kept| {
            with_a_way(&StoreError::Unreached {
                file: "a.gguf".into(),
                host: host.into(),
                kept,
            })
        };
        assert_eq!(
            told("huggingface.co", 0),
            "downloading a.gguf: huggingface.co cannot be reached. If your network blocks it, \
             set HF_ENDPOINT to a mirror of it, or HTTPS_PROXY to a proxy"
        );
        assert!(told("us.aws.cdn.hf.co", 5_000).contains("; 5 KB of it is kept"));
        assert!(told("us.aws.cdn.hf.co", 5_000).contains("HF_ENDPOINT"));
        let github = told("github.com", 0);
        assert!(github.contains("HTTPS_PROXY") && !github.contains("HF_ENDPOINT"));
    }

    /// `m.get`, beside the test. What it tells goes in `told`.
    fn begin(
        m: &Arc<PlanningModel>,
        told: &Arc<Mutex<Vec<String>>>,
        stop: &CancellationToken,
    ) -> tokio::task::JoinHandle<Result<(), String>> {
        let (m, stop, told) = (m.clone(), stop.clone(), told.clone());
        let mut hear = move |line| told.lock().unwrap().push(line);
        tokio::task::spawn_blocking(move || m.get(&mut hear, &stop))
    }

    #[tokio::test]
    async fn the_command_bars_download_is_told_as_one_and_goes_on_after_a_stop() {
        let dir = tempfile::tempdir().unwrap();
        let (big, small) = (vec![7u8; 30_000], vec![9u8; 10_000]);
        let mut server = MockHttp::start().await;
        let m = Arc::new(planning_model(
            dir.path(),
            &server,
            &[("big.gguf", &big), ("small.gguf", &small)],
        ));
        assert_eq!(m.left().as_deref(), Some("40 KB"));
        // It says where from: not Hugging Face, here.
        assert_eq!(m.source(), "127.0.0.1 and GitHub");

        // Stopped when a third of the big file is here: no answer is waited
        // for, and what there is is kept.
        let stop = CancellationToken::new();
        let run = begin(&m, &Arc::default(), &stop);
        let whole = |n: usize| format!("HTTP/1.1 200 OK\r\ncontent-length: {n}");
        let r = server.request().await;
        r.respond_raw(&whole(big.len()), &big[..10_000]).await;
        // It asks for the rest.
        let _unanswered = server.request().await;
        stop.cancel();
        assert_eq!(run.await.unwrap(), Err("it was stopped".into()));
        let began = Instant::now();
        while m.left().as_deref() != Some("30 KB") {
            assert!(began.elapsed() < Duration::from_secs(10), "{:?}", m.left());
            tokio::task::yield_now().await;
        }

        // The next one goes on from there. The two files are told as one.
        let told = Arc::default();
        let run = begin(&m, &told, &CancellationToken::new());
        let r = server.request().await;
        assert_eq!(r.header("range"), Some("bytes=10000-"));
        let rest = "HTTP/1.1 206 Partial Content\r\ncontent-length: 20000\r\n\
                    content-range: bytes 10000-29999/30000";
        r.respond_raw(rest, &big[10_000..]).await;
        let r = server.request().await;
        assert!(r.path.ends_with("/small.gguf"), "{}", r.path);
        r.respond_raw(&whole(small.len()), &small).await;
        run.await.unwrap().unwrap();
        let told = told.lock().unwrap().clone();
        assert!(told.contains(&"75% of 40 KB".to_string()), "{told:?}");
        assert_eq!(told.last().map(String::as_str), Some("100% of 40 KB"));
        assert_eq!(m.left(), None);
        assert!(m.store.ready(m.model).is_ok());
    }
}
