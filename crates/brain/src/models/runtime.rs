//! llama.cpp's `llama-server`, the program that runs the local models, for
//! computers that have none: the llama.cpp project's own build, pinned by
//! size and SHA-256 like the models' files. `deskmage models pull` gets it
//! with the first model, and it stays in the models' folder: nothing is
//! installed in the system.

use std::path::{Path, PathBuf};

use super::catalog::Release;

/// One release of llama.cpp for one kind of computer.
#[derive(Clone, Copy, Debug)]
pub struct Build {
    /// As in [`std::env::consts::OS`].
    pub os: &'static str,
    /// As in [`std::env::consts::ARCH`].
    pub arch: &'static str,
    /// The release's tag.
    pub version: &'static str,
    /// The archive's name in the release.
    pub archive: &'static str,
    pub size: u64,
    /// Lowercase hex.
    pub sha256: &'static str,
    /// The folder in the archive that has the program in it. Empty if it
    /// is not in one.
    pub folder: &'static str,
}

/// The program's name.
pub const PROGRAM: &str = "llama-server";

/// Its file name here.
pub const PROGRAM_FILE: &str = if cfg!(windows) {
    "llama-server.exe"
} else {
    PROGRAM
};

pub const LICENSE: &str = "MIT";

/// Where the builds come from.
pub const REPO: &str = "ggml-org/llama.cpp";

const VERSION: &str = "b13681";
const FOLDER: &str = "llama-b13681";

/// The builds deskmage gets. On Linux and Windows they use the graphics
/// card through Vulkan where there is one, and the processor where there is
/// not.
pub const BUILDS: &[Build] = &[
    Build {
        os: "macos",
        arch: "aarch64",
        version: VERSION,
        archive: "llama-b13681-bin-macos-arm64.tar.gz",
        size: 17_906_490,
        sha256: "7394369cf68fb72757fe7308c6a0546b1f764e6f152010f68e0888e8ee02f1fd",
        folder: FOLDER,
    },
    Build {
        os: "linux",
        arch: "x86_64",
        version: VERSION,
        archive: "llama-b13681-bin-ubuntu-vulkan-x64.tar.gz",
        size: 29_505_467,
        sha256: "f09b0a991430c0335274bb9ebc33608119658c9f53f51f506c9b78522a7c7e93",
        folder: FOLDER,
    },
    Build {
        os: "linux",
        arch: "aarch64",
        version: VERSION,
        archive: "llama-b13681-bin-ubuntu-vulkan-arm64.tar.gz",
        size: 24_937_268,
        sha256: "fd9401fff95406d1726ddce0e4d459e8551e0851ad27d0ef36853800132a4a9b",
        folder: FOLDER,
    },
    Build {
        os: "windows",
        arch: "x86_64",
        version: VERSION,
        archive: "llama-b13681-bin-win-vulkan-x64.zip",
        size: 31_161_222,
        sha256: "72d6a5738ddfbd59f6682d13efef675646c78dc7bbb926c0a061e8a4b92b5351",
        folder: "",
    },
    Build {
        os: "windows",
        arch: "aarch64",
        version: VERSION,
        archive: "llama-b13681-bin-win-vulkan-arm64.zip",
        size: 20_319_285,
        sha256: "6b42ddd41e5ab5498271fbc33dafd365de9a3fd16d977949d05b4c67699baa1c",
        folder: "",
    },
];

/// What these builds need of Windows that not every PC has: Microsoft's
/// C++ runtime.
const CPP_RUNTIME: [&str; 3] = ["msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"];

/// Whether Microsoft's C++ runtime is missing: neither beside `program` nor
/// in `system`, Windows' own folder for libraries.
pub fn lacks_cpp_runtime(program: &Path, system: &Path) -> bool {
    let beside = program.parent().unwrap_or(Path::new(""));
    let there = |dll: &str| beside.join(dll).is_file() || system.join(dll).is_file();
    !CPP_RUNTIME.iter().all(|dll| there(dll))
}

/// Windows' own folder for libraries and programs.
pub fn system_folder() -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    Path::new(&root).join("System32")
}

impl Build {
    /// The one for this computer, if there is one.
    pub fn here() -> Option<&'static Build> {
        BUILDS
            .iter()
            .find(|b| b.os == std::env::consts::OS && b.arch == std::env::consts::ARCH)
    }

    pub fn release(&self) -> Release {
        Release {
            repo: REPO,
            tag: self.version,
        }
    }
}
