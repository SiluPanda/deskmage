//! llama.cpp's `llama-server`, the program that runs the local models, for
//! computers that have none: the llama.cpp project's own build, pinned by
//! size and SHA-256 like the models' files. `deskmage models pull` gets it
//! with the first model, and it stays in the models' folder: nothing is
//! installed in the system.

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
    /// The folder in the archive that has the program in it.
    pub folder: &'static str,
}

/// The program's file name.
pub const PROGRAM: &str = "llama-server";

pub const LICENSE: &str = "MIT";

/// Where the builds come from: `<here>/<version>/<archive>`.
pub const SOURCE: &str = "https://github.com/ggml-org/llama.cpp/releases/download";

const VERSION: &str = "b13681";
const FOLDER: &str = "llama-b13681";

/// The builds deskmage gets. On Linux they use the graphics card through
/// Vulkan where there is one, and the processor where there is not.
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
];

impl Build {
    /// The one for this computer, if there is one.
    pub fn here() -> Option<&'static Build> {
        BUILDS
            .iter()
            .find(|b| b.os == std::env::consts::OS && b.arch == std::env::consts::ARCH)
    }

    /// Its page.
    pub fn page(&self) -> String {
        format!(
            "https://github.com/ggml-org/llama.cpp/releases/tag/{}",
            self.version
        )
    }
}
