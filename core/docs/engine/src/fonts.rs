//! Fonts from the host (`WD_ADD_FONT`).
//!
//! WordCraft shapes and draws text itself, so it needs font files, not names. Its database
//! (`FontDb::global`, one per process) holds the Latin fonts it compiles in. With Senko's patch
//! (patches/wordcraft 0001) it never lists a font folder on iOS or Android, so every other face,
//! for scripts the bundled fonts lack (CJK, Arabic, Thai…) and for a document's named fonts, comes
//! from the host's files through [`add_font`]. The database keeps every face it was given until
//! the process ends, so the bytes it may hold are capped.
use std::sync::Mutex;

use serde_json::{Value, json};
use wordcraft_fonts::FontDb;

use crate::{Error, Reason, Result};

/// Largest font file accepted (a large CJK collection is 20 to 56 MB on iOS and macOS).
pub const MAX_FONT_BYTES: usize = 64 << 20;
/// Most font bytes the database may be given in all.
pub const MAX_FONT_TOTAL: usize = 192 << 20;

/// Font bytes the database kept (files that added at least one face).
static KEPT: Mutex<usize> = Mutex::new(0);

/// Adds a font file's faces (TTF, OTF, TTC or OTC bytes) to WordCraft's database. Faces already
/// present (the same family and style) are skipped; a file that adds none isn't kept. Returns
/// `{faces}`, the number of faces added. Open documents must be laid out again afterwards.
pub fn add_font(bytes: Vec<u8>) -> Result<Value> {
    if bytes.is_empty() {
        return Err(Error::invalid("Send the bytes of a font file."));
    }
    if bytes.len() > MAX_FONT_BYTES {
        return Err(Error::limit(format!("Font files over {} MiB can't be added.", MAX_FONT_BYTES >> 20)).because(Reason::FontSize));
    }
    let mut kept = KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let len = bytes.len();
    if *kept + len > MAX_FONT_TOTAL {
        return Err(Error::limit(format!("Senko holds at most {} MiB of added fonts.", MAX_FONT_TOTAL >> 20)).because(Reason::FontSize));
    }
    let faces = FontDb::global().add_font(bytes);
    if faces > 0 {
        *kept += len;
    }
    Ok(json!({"faces": faces}))
}
