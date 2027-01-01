//! The local models deskmage knows. Every file is pinned: the
//! repository's commit, the file's size and its SHA-256. A download that
//! does not match is thrown away, so what runs is exactly what is listed
//! here.

use crate::grounder::PromptStyle;

/// What a model does here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    /// Plans a task's next steps from the request and the screen's
    /// outline (`--planner local`), asked with the short prompt
    /// ([`crate::planner::compact`]).
    Plan,
    /// Points at a described control on a screenshot (`--grounder`).
    Point,
}

/// What runs a model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Runtime {
    /// llama.cpp's `llama-server` (Homebrew: `brew install llama.cpp`),
    /// with the model and, if it has one, its vision projector. deskmage
    /// starts it on a loopback port and stops it when it is done with it.
    LlamaServer,
    /// Dexter's own server (Python: `uv run dexter-server serve`). It
    /// answers with cursor actions over a websocket, a protocol deskmage
    /// does not speak yet: its weights can be fetched and verified here,
    /// but it cannot be the grounder.
    DexterServer,
}

impl Runtime {
    pub fn describe(self) -> &'static str {
        match self {
            Runtime::LlamaServer => "llama-server (llama.cpp)",
            Runtime::DexterServer => "dexter-server (Python; not drivable by deskmage yet)",
        }
    }
}

/// What a file is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileRole {
    /// The language model's weights.
    Model,
    /// The vision projector (llama.cpp's `--mmproj`).
    Projector,
    /// What more training added to the model, in a small file of its own
    /// that is put on top of its weights (llama.cpp's `--lora`).
    Adapter,
}

/// A release on GitHub.
#[derive(Clone, Copy, Debug)]
pub struct Release {
    /// `owner/name`.
    pub repo: &'static str,
    pub tag: &'static str,
}

impl Release {
    /// Its page.
    pub fn page(&self) -> String {
        format!("https://github.com/{}/releases/tag/{}", self.repo, self.tag)
    }
}

/// What a file was in an earlier deskmage.
#[derive(Clone, Copy, Debug)]
pub struct Earlier {
    pub size: u64,
    /// Lowercase hex.
    pub sha256: &'static str,
}

#[derive(Clone, Copy, Debug)]
pub struct CatalogFile {
    /// The path in the repository, or the name in the release.
    pub path: &'static str,
    pub size: u64,
    /// Lowercase hex.
    pub sha256: &'static str,
    pub role: FileRole,
    /// The release it is in, if it is not in the model's repository.
    pub release: Option<Release>,
    /// What it was before, under the same name. A computer that has one of
    /// these goes on with it until the user gets the new one.
    pub earlier: &'static [Earlier],
}

impl CatalogFile {
    /// The file's name on disk (the last part of its path).
    pub fn name(&self) -> &'static str {
        self.path.rsplit('/').next().unwrap_or(self.path)
    }

    /// Whether a file with this hash is it, or was it once.
    pub fn is_or_was(&self, sha256: &str) -> bool {
        self.sha256 == sha256 || self.was(sha256)
    }

    /// Whether a file with this hash was it once.
    pub fn was(&self, sha256: &str) -> bool {
        self.earlier.iter().any(|e| e.sha256 == sha256)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CatalogModel {
    /// What `deskmage models`, `--planner-model` and `--grounder` call it.
    pub id: &'static str,
    pub job: Job,
    /// A Hugging Face repository.
    pub repo: &'static str,
    /// The repository's commit its files are taken from.
    pub revision: &'static str,
    pub license: &'static str,
    pub params: &'static str,
    pub runtime: Runtime,
    /// How it is asked (models that point on request).
    pub style: Option<PromptStyle>,
    pub files: &'static [CatalogFile],
    pub summary: &'static str,
}

impl CatalogModel {
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    pub fn file(&self, role: FileRole) -> Option<&CatalogFile> {
        self.files.iter().find(|f| f.role == role)
    }

    /// Its page.
    pub fn page(&self) -> String {
        format!("https://huggingface.co/{}", self.repo)
    }
}

/// The recommended model for each [`Job`] comes before the others.
pub const CATALOG: &[CatalogModel] = &[
    CatalogModel {
        id: "deskmage-e2b",
        job: Job::Plan,
        repo: "google/gemma-4-E2B-it-qat-q4_0-gguf",
        revision: "675cff42a74c774d6cb76f76d8eacb49b48c9b93",
        license: "Apache-2.0",
        params: "E2B (Q4_0)",
        runtime: Runtime::LlamaServer,
        style: None,
        files: &[
            CatalogFile {
                path: "gemma-4-E2B_q4_0-it.gguf",
                size: 3_349_516_256,
                sha256: "fa401b55b07ee70a54c6dae3903c783a6e65064312529ea57175cb5f8dec6634",
                role: FileRole::Model,
                release: None,
                earlier: &[],
            },
            CatalogFile {
                path: "deskmage-e2b.gguf",
                size: 48_344_960,
                sha256: "f95311f0b6486174aafddb5d30e3db1b2441c8dce4a40e114599dff6e0092470",
                role: FileRole::Adapter,
                release: Some(Release {
                    repo: "SiluPanda/deskmage",
                    tag: "deskmage-e2b-1",
                }),
                earlier: &[],
            },
        ],
        summary: "Google's Gemma 4 E2B with our own training for desktop work. The default.",
    },
    CatalogModel {
        id: "deixis-0.8b",
        job: Job::Point,
        repo: "eschatialabs/Deixis-0.8B-GGUF",
        revision: "135d12134a9e1d3a0f4449a2efdd7b07b7c9fa57",
        license: "Apache-2.0",
        params: "0.8B (Q4_K_M)",
        runtime: Runtime::LlamaServer,
        style: Some(PromptStyle::Deixis),
        files: &[
            CatalogFile {
                path: "Deixis-0.8B-Q4_K_M.gguf",
                size: 534_702_848,
                sha256: "bb1a5330b13f2731e3e4629ba6aa53fabe8d14d3cb6edc0911a19157d74b7254",
                role: FileRole::Model,
                release: None,
                earlier: &[],
            },
            CatalogFile {
                path: "mmproj-Deixis-0.8B-F16.gguf",
                size: 204_987_744,
                sha256: "9c95c816c443a52ad14aa3891b9783e3c96c69c585e1dbb3a8ece5aba03de614",
                role: FileRole::Projector,
                release: None,
                earlier: &[],
            },
        ],
        summary: "Points at a described control, and says when it is not on the screen \
                  (fine-tuned from Holo-3.1-0.8B). The default.",
    },
    CatalogModel {
        id: "holo-3.1-0.8b",
        job: Job::Point,
        repo: "mradermacher/Holo-3.1-0.8B-GGUF",
        revision: "a78bdf3064781ab564fcc7e189bd49765809820b",
        license: "Apache-2.0",
        params: "0.8B (Q4_K_M)",
        runtime: Runtime::LlamaServer,
        style: Some(PromptStyle::Holo),
        files: &[
            CatalogFile {
                path: "Holo-3.1-0.8B.Q4_K_M.gguf",
                size: 672_330_784,
                sha256: "b591d94d48d425170057668d35531db1f5556384f41b172009656b58b110df15",
                role: FileRole::Model,
                release: None,
                earlier: &[],
            },
            CatalogFile {
                path: "Holo-3.1-0.8B.mmproj-f16.gguf",
                size: 204_987_776,
                sha256: "e1df4bc8a7b5f560c22ecdd1d0f3ba78ade62fb37c965b4020b805df1a5231c7",
                role: FileRole::Projector,
                release: None,
                earlier: &[],
            },
        ],
        summary: "H Company's Holo-3.1: always points (it cannot say a target is missing).",
    },
    CatalogModel {
        id: "deixis-4b",
        job: Job::Point,
        repo: "eschatialabs/Deixis-4B-GGUF",
        revision: "7ff2c34ef4182b46b0f5a598fd6ae8bdfc090db1",
        license: "Apache-2.0",
        params: "4B (Q4_K_M)",
        runtime: Runtime::LlamaServer,
        style: Some(PromptStyle::Deixis),
        files: &[
            CatalogFile {
                path: "Deixis-4B-Q4_K_M.gguf",
                size: 2_741_242_976,
                sha256: "71e0277105cc83bdd83621f646b9e41cd12e158161f654d975e4f5116f163307",
                role: FileRole::Model,
                release: None,
                earlier: &[],
            },
            CatalogFile {
                path: "mmproj-Deixis-4B-F16.gguf",
                size: 672_424_256,
                sha256: "28e115f46aed05352b62a33c6cf65b5e2b0989bbebbcf9188ede05cba11ab448",
                role: FileRole::Projector,
                release: None,
                earlier: &[],
            },
        ],
        summary: "The larger Deixis: more accurate, about 3.4 GB and slower.",
    },
    CatalogModel {
        id: "dexter-1-0.8b",
        job: Job::Point,
        repo: "OsaurusAI/Dexter-1-0.8B-MXFP8",
        revision: "5fc06cd0a8b463a02b5b20e84f9e911200102f69",
        license: "Apache-2.0",
        params: "0.8B (MXFP8, MLX)",
        runtime: Runtime::DexterServer,
        style: None,
        files: &[CatalogFile {
            path: "pretrained_model/model.safetensors",
            size: 887_645_008,
            sha256: "665c29a726089d355da38ab0ff108a013a4e16518744c1169cf6b9bd2c248912",
            role: FileRole::Model,
            release: None,
            earlier: &[],
        }],
        summary: "A cursor-action model: answers with pointer moves, not points. Listed for \
                  its verified weights; deskmage cannot use it as the grounder yet.",
    },
];

/// The models that do `job`, the recommended one first.
pub fn for_job(job: Job) -> impl Iterator<Item = &'static CatalogModel> {
    CATALOG.iter().filter(move |m| m.job == job)
}

pub fn find(id: &str) -> Option<&'static CatalogModel> {
    CATALOG
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(id.trim()))
}
