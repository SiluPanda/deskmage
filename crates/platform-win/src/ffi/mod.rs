//! The Windows API: every `unsafe` use of the crate is in these modules.

pub mod a11y;
pub mod audio;
pub mod capture;
pub mod com;
pub mod cred;
pub mod input;
pub mod overlay;
pub mod pipe;
pub mod shell;
pub mod system;

use deskmage_core::overlay::Font;

use crate::doctor::Facts;

/// What `deskmage doctor` reports on Windows, read without asking for
/// anything: no prompt, no microphone opened, no capture started.
pub fn gather() -> Facts {
    system::dpi_aware();
    Facts {
        version: system::version(),
        elevated: system::elevated(),
        uia: a11y::WinAccessibility::probe(),
        outputs: capture::output_names(),
        ocr: capture::ocr_languages(),
        microphone: system::microphone_access(),
        audio: audio::default_devices(),
        font: Font::find(&Font::system_dirs(), None).and_then(|(regular, _)| {
            regular
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        }),
    }
}
