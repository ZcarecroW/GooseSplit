//! The Windows interface font, read from the system's font folder when the app starts.
//!
//! GooseSplit draws its text in Segoe UI, the face Windows draws its own interface in, and
//! addresses in Consolas. The fonts belong to Windows and are not shipped with the app; where one
//! is missing, the window falls back to egui's own face.

use std::io::Read as _;
use std::path::Path;

use crate::util::windows_dir;

/// The largest font file read. Segoe UI is about 1 MB.
const MAX_FONT_BYTES: u64 = 32 * 1024 * 1024;

/// The faces of the interface font, as the bytes of their font files.
#[derive(Default)]
pub struct UiFonts {
    pub regular: Option<Vec<u8>>,
    pub semibold: Option<Vec<u8>>,
    /// For addresses and paths: Consolas.
    pub mono: Option<Vec<u8>>,
}

/// Segoe UI Regular and Semibold and Consolas, each `None` where the file is missing or unreadable.
pub fn ui_fonts() -> UiFonts {
    let folder = windows_dir().join("Fonts");
    UiFonts { regular: read(&folder.join("segoeui.ttf")), semibold: read(&folder.join("seguisb.ttf")), mono: read(&folder.join("consola.ttf")) }
}

fn read(path: &Path) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_FONT_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (!bytes.is_empty() && bytes.len() as u64 <= MAX_FONT_BYTES).then_some(bytes)
}
