//! Mobile safety limits, checked before WordCraft reads anything (design §7.2).
//!
//! WordCraft's own caps (256 MiB per part, 512 MiB per package, 20,000 entries, 8,000,000 XML
//! elements, 2 GB per file) are desktop-sized. Senko checks the Office limits first: 128 MiB of
//! input, 256 MiB per part and 128 MiB uncompressed in total, with the zip checks Sheets runs
//! (`senko-zip-envelope`). D1a then measured WordCraft's peak memory (task-d1a-report.md,
//! "Limits"): reading and laying out a document costs far more per byte of text, paragraph or
//! table cell than per byte of pictures, so a package's bytes alone don't bound it. Two caps
//! were added from those measurements: [`MAX_LAYOUT_UNITS`] (text, paragraphs, runs and table
//! cells, weighed by what they cost to lay out) and [`MAX_ELEMENTS`], counted by a pass over the
//! markup (`markup`), and encrypted files were held to [`MAX_ENCRYPTED_BYTES`]. They bound what
//! they count; they don't guarantee a memory bound.
//!
//! Each check reads the bytes the way WordCraft would: the file's extension picks the reader,
//! as in `wordcraft_engine::io::open_bytes`, and a Word package encrypted with a password is
//! decrypted first, so its zip package is checked like any other.
use std::cell::Cell;

use senko_zip_envelope::{Limits, Measured, Refusal};
use wordcraft_doc::Document;

use crate::{Error, ErrorCode, Reason, Result};

pub mod markup;

pub use markup::Counts;

/// Largest file the host may pass in, compressed or not.
pub const MAX_INPUT_BYTES: usize = 128 << 20;
/// Largest Word document encrypted with a password. Decrypting one holds the file, the
/// encrypted stream and the package at once, and saving encrypts a copy again: a 100 MB file of
/// photos peaked at 859 MB, against 483 MB unencrypted.
pub const MAX_ENCRYPTED_BYTES: usize = 64 << 20;
/// Largest uncompressed part (the Docs "Package" rule). Never the only guard: it is above
/// [`MAX_TOTAL_BYTES`], so any part it refuses is over the total too.
pub const MAX_PART_BYTES: u64 = 256 << 20;
/// Largest package once uncompressed: the parts' declared sizes added up.
pub const MAX_TOTAL_BYTES: u64 = 128 << 20;
/// Most XML elements in a package's markup (`markup::scan`): WordCraft reads each part into a
/// tree first, about 0.5 KB per element.
pub const MAX_ELEMENTS: u64 = 1 << 20;
/// Most layout units in a document (`markup::Counts::units`: its text, plus each paragraph, run
/// and table cell weighed by what it costs to lay out). Laying a document out at this cap peaked
/// at 0.6 to 0.9 GB in D1a's measurements, depending on its shape: about 1,100 pages of dense
/// text, or a table of about 75,000 cells. For a text format the file's bytes are its text, each
/// line, tag or control word a paragraph; for a `.doc`, twice its characters.
pub const MAX_LAYOUT_UNITS: u64 = 6 << 20;
/// Most zip entries in one package.
pub const MAX_ENTRIES: usize = 10_000;
/// Highest compression ratio for an entry bigger than [`RATIO_FLOOR`].
pub const MAX_RATIO: u64 = 1_000;
pub const RATIO_FLOOR: u64 = 1 << 20;
/// Longest file name in the open envelope, in UTF-8 bytes.
pub const MAX_NAME_BYTES: usize = 240;
/// Longest password in the open envelope, in UTF-8 bytes: Word's 255 characters, 4 bytes each.
pub const MAX_PASSWORD_BYTES: usize = 4 * wordcraft_docx::MAX_PASSWORD_CHARS;

const LIMITS: Limits = Limits {
    max_entries: MAX_ENTRIES,
    max_part: MAX_PART_BYTES,
    max_total: MAX_TOTAL_BYTES,
    max_ratio: MAX_RATIO,
    ratio_floor: RATIO_FLOOR,
};

const CFB_SIGNATURE: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// A document read by [`open`].
pub struct Opened {
    pub doc: Document,
    /// The password it was encrypted with, kept so a save as Word document encrypts it again
    /// (as Word does).
    pub password: Option<String>,
    /// What the host shows before overwriting the file.
    pub warnings: Vec<String>,
}

/// Which WordCraft reader the file goes to, by its extension, as `io::open_bytes` routes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// A Word package (`.docx`, `.docm`, `.dotx`, `.dotm`) or an OpenDocument text (`.odt`).
    Package,
    /// A Word package encrypted with a password (an agile-encrypted compound file).
    Encrypted,
    /// A Word 97-2003 document (`.doc`, `.dot`).
    Binary,
    /// Text: plain text, Markdown, HTML, RTF or LaTeX.
    Text,
}

/// The file's extension, lower case (`""` when it has none), as WordCraft reads it.
pub fn extension(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    if !lower.contains('.') {
        return String::new();
    }
    lower.rsplit('.').next().unwrap_or("").to_string()
}

/// The whole open path: the name, the pre-parse checks, then WordCraft's reader.
pub fn open(name: &str, bytes: &[u8], password: Option<&str>) -> Result<Opened> {
    check_name(name)?;
    let route = check_input(name, bytes)?;
    let mut warnings = Vec::new();
    let (doc, password) = match route {
        Route::Encrypted => {
            let Some(password) = password.filter(|p| !p.is_empty()) else {
                return Err(Error::new(
                    ErrorCode::Encrypted,
                    format!("'{name}' is protected with a password. Enter it to open the document."),
                )
                .because(Reason::Password));
            };
            let package = zeroize::Zeroizing::new(
                wordcraft_docx::decrypt(bytes, Some(password)).map_err(|e| classify_reader_error(name, &e.to_string()))?,
            );
            check_package(&package)?;
            // The package is read under its own name's flavor, or as .docx when the name is .doc.
            let inner =
                if wordcraft_docx::Flavor::from_ext(&extension(name)).is_some() { name.to_string() } else { "document.docx".into() };
            let doc = wordcraft_engine::io::open_bytes(&inner, &package).map_err(|e| classify_reader_error(name, &e))?;
            warnings.push("This document is protected with a password. Saving it as a Word document keeps the password.".into());
            (doc, Some(password.to_string()))
        }
        Route::Binary => {
            let doc = wordcraft_engine::io::open_bytes(name, bytes).map_err(|e| classify_reader_error(name, &e))?;
            warnings.push("This is a Word 97-2003 document (.doc). Senko saves it as a Word document (.docx).".into());
            (doc, None)
        }
        Route::Package | Route::Text => (wordcraft_engine::io::open_bytes(name, bytes).map_err(|e| classify_reader_error(name, &e))?, None),
    };
    Ok(Opened { doc, password, warnings })
}

/// Every pre-parse check that applies to the input, and the reader it goes to. Runs no reader.
pub fn check_input(name: &str, bytes: &[u8]) -> Result<Route> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(
            Error::limit(format!("Files over {} MiB can't be opened on this device.", MAX_INPUT_BYTES >> 20)).because(Reason::InputSize)
        );
    }
    let ext = extension(name);
    let compound = bytes.starts_with(&CFB_SIGNATURE);
    let word = matches!(ext.as_str(), "docx" | "docm" | "dotx" | "dotm");
    match ext.as_str() {
        _ if (word || matches!(ext.as_str(), "doc" | "dot")) && compound && wordcraft_docx::is_encrypted(bytes) => {
            check_encrypted_size(bytes.len())?;
            Ok(Route::Encrypted)
        }
        _ if word && compound => Err(Error::new(
            ErrorCode::Unsupported,
            format!(
                "'{name}' isn't a Word document (.docx) but an older compound file. If it is a Word 97-2003 document, rename it to .doc."
            ),
        )
        .because(Reason::Format)),
        _ if word || ext == "odt" => {
            check_package(bytes)?;
            Ok(Route::Package)
        }
        "doc" | "dot" => {
            // The FIB says how much text the reader will build; a file it can't read that far
            // is WordCraft's to refuse.
            if markup::doc_characters(bytes).is_some_and(|chars| chars.saturating_mul(2) > MAX_LAYOUT_UNITS) {
                return Err(too_much_layout());
            }
            Ok(Route::Binary)
        }
        "" | "txt" | "text" | "md" | "markdown" | "html" | "htm" | "xhtml" | "rtf" | "tex" | "latex" | "ltx" => {
            if text_units(&ext, bytes) > MAX_LAYOUT_UNITS {
                return Err(too_much_layout());
            }
            Ok(Route::Text)
        }
        "json" => Err(Error::new(ErrorCode::Unsupported, "Senko doesn't open WordCraft's JSON files.").because(Reason::Format)),
        other => Err(Error::new(ErrorCode::Unsupported, format!("Senko can't open .{other} files as documents.")).because(Reason::Format)),
    }
}

fn check_encrypted_size(len: usize) -> Result<()> {
    if len > MAX_ENCRYPTED_BYTES {
        return Err(Error::limit(format!(
            "Password-protected documents over {} MiB can't be opened on this device.",
            MAX_ENCRYPTED_BYTES >> 20
        ))
        .because(Reason::InputSize));
    }
    Ok(())
}

/// A text format's layout units: its bytes, plus a paragraph for each line (plain text,
/// Markdown, LaTeX), tag (HTML) or control word (RTF), whichever its reader can turn into one.
pub fn text_units(ext: &str, bytes: &[u8]) -> u64 {
    let breaks = match ext {
        "html" | "htm" | "xhtml" => b'<',
        "rtf" => b'\\',
        _ => b'\n',
    };
    let paragraphs = bytes.iter().filter(|&&b| b == breaks).count() as u64;
    bytes.len() as u64 + markup::PARAGRAPH_UNITS * paragraphs
}

fn too_much_layout() -> Error {
    Error::limit("The document has more text, paragraphs and table cells than this device can lay out.").because(Reason::Layout)
}

fn too_many_elements() -> Error {
    Error::limit(format!("The document's markup has more than {MAX_ELEMENTS} elements.")).because(Reason::Elements)
}

/// The zip checks, then every entry inflated once: its markup counted against [`MAX_ELEMENTS`]
/// and [`MAX_LAYOUT_UNITS`], and its declared size proven.
pub fn check_package(bytes: &[u8]) -> Result<()> {
    package_counts(bytes, true).map(|_| ())
}

/// What a package's markup holds, after the zip checks; with `capped`, refused at the caps.
pub fn package_counts(bytes: &[u8], capped: bool) -> Result<Counts> {
    let mut package = senko_zip_envelope::open(bytes, &LIMITS).map_err(refused)?;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut totals = Counts::default();
    for i in 0..package.zip.len() {
        let mut entry = package.zip.by_index(i).map_err(|e| refused(Refusal::Damaged(e.to_string())))?;
        let declared = entry.size();
        let read = Cell::new(0);
        let so_far = totals;
        let mut check = move |part: Counts| {
            if !capped {
                return Ok(());
            }
            let mut all = so_far;
            all.add(part);
            if all.elements > MAX_ELEMENTS {
                return Err(too_many_elements());
            }
            if all.units() > MAX_LAYOUT_UNITS {
                return Err(too_much_layout());
            }
            Ok(())
        };
        let part = match markup::scan(Measured { inner: &mut entry, read: &read, declared }, declared, &mut check) {
            Ok(part) => part,
            Err(markup::Stop::Refused(error)) => return Err(error),
            Err(markup::Stop::Read(_)) if read.get() > declared => return Err(refused(Refusal::More)),
            Err(markup::Stop::Read(e)) => return Err(refused(Refusal::Unreadable(e.to_string()))),
        };
        // The scan may stop early (not markup, or an XML error); the rest still has to match.
        senko_zip_envelope::finish(&mut entry, &read, declared, &mut buffer).map_err(refused)?;
        totals.add(part);
    }
    Ok(totals)
}

/// A zip check's refusal in Docs' words, marked with the check that made it.
fn refused(refusal: Refusal) -> Error {
    let declared = |message: String| Error::broken(message).because(Reason::DeclaredSize);
    match refusal {
        Refusal::EndRecord(message) => Error::broken(message).because(Reason::EndRecord),
        Refusal::Offset => Error::broken("The archive doesn't start at the beginning of the file.").because(Reason::Offset),
        Refusal::Entries => Error::limit(format!("The document has more than {MAX_ENTRIES} parts.")).because(Reason::Entries),
        Refusal::Duplicate(message) => Error::broken(message).because(Reason::Duplicate),
        Refusal::Damaged(e) => Error::broken(format!("The zip archive is damaged: {e}")).because(Reason::EndRecord),
        Refusal::PartSize => Error::limit(format!("A part is larger than {} MiB.", MAX_PART_BYTES >> 20)).because(Reason::PartSize),
        Refusal::TotalSize => {
            Error::limit(format!("The document is larger than {} MiB once uncompressed.", MAX_TOTAL_BYTES >> 20)).because(Reason::TotalSize)
        }
        Refusal::Ratio => Error::limit("A part is compressed too tightly to be safe to open.").because(Reason::Ratio),
        Refusal::More => declared("A part holds more bytes than the archive records.".into()),
        Refusal::Fewer => declared("A part holds fewer bytes than the archive records.".into()),
        Refusal::Unreadable(e) => declared(format!("A part can't be read: {e}")),
    }
}

/// Turns a WordCraft reader error into a Senko code: its own limits are `limit`, a missing or
/// wrong password `encrypted`, an encrypted `.doc` (RC4 or XOR, which WordCraft doesn't read)
/// `unsupported`, anything else `unreadable`.
pub fn classify_reader_error(name: &str, error: &str) -> Error {
    let message = format!("We can't open '{name}': {error}");
    if error.contains(wordcraft_docx::PASSWORD_REQUIRED) || error.contains(wordcraft_docx::WRONG_PASSWORD) {
        let message = if error.contains(wordcraft_docx::WRONG_PASSWORD) {
            "The password is incorrect.".to_string()
        } else {
            format!("'{name}' is protected with a password. Enter it to open the document.")
        };
        return Error::new(ErrorCode::Encrypted, message).because(Reason::Password);
    }
    if error.contains("limit exceeded") {
        return Error::new(ErrorCode::Limit, message).because(Reason::ReaderLimit);
    }
    if error.contains("encrypted or password-protected .doc") || error.contains("encrypted document:") {
        return Error::new(ErrorCode::Unsupported, message).because(Reason::Reader);
    }
    Error::new(ErrorCode::Unreadable, message).because(Reason::Reader)
}

/// The file name in the open envelope: 1 to 240 UTF-8 bytes, no path separators or NUL.
pub fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > MAX_NAME_BYTES || name.contains(['/', '\\', '\0']) {
        return Err(Error::invalid("Use a file name of 1 to 240 bytes without slashes.").because(Reason::Name));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_extensions() {
        assert!(check_name("Report.docx").is_ok());
        assert_eq!(check_name("").unwrap_err().code, ErrorCode::Invalid);
        assert_eq!(check_name("a/b.docx").unwrap_err().reason, Some(Reason::Name));
        assert_eq!(check_name(&"é".repeat(121)).unwrap_err().code, ErrorCode::Invalid);
        assert_eq!(extension("Report.DOCX"), "docx");
        assert_eq!(extension("README"), "");
        assert_eq!(extension("notes.wcraft.json"), "json");
    }

    #[test]
    fn routes_follow_wordcraft() {
        assert_eq!(check_input("a.txt", b"PK\x03\x04 is text here").ok(), Some(Route::Text));
        assert_eq!(check_input("a", b"plain").ok(), Some(Route::Text));
        assert_eq!(check_input("a.md", b"# x").ok(), Some(Route::Text));
        assert_eq!(check_input("a.doc", &CFB_SIGNATURE).ok(), Some(Route::Binary));
        assert_eq!(check_input("a.json", b"{}").unwrap_err().reason, Some(Reason::Format));
        assert_eq!(check_input("a.xlsx", b"PK").unwrap_err().code, ErrorCode::Unsupported);
        assert_eq!(check_input("a.docx", &CFB_SIGNATURE).unwrap_err().code, ErrorCode::Unsupported);
        assert_eq!(check_input("a.docx", b"plain text").unwrap_err().reason, Some(Reason::EndRecord));
        let big = vec![0u8; MAX_INPUT_BYTES + 1];
        assert_eq!(check_input("a.txt", &big).unwrap_err().reason, Some(Reason::InputSize));
    }

    #[test]
    fn layout_units_and_encrypted_sizes_are_capped() {
        // Plain text: its bytes, and a paragraph per line.
        let lines = |n: usize| "a\n".repeat(n).into_bytes();
        let per_line = 2 + markup::PARAGRAPH_UNITS;
        assert_eq!(text_units("txt", &lines(10)), 10 * per_line);
        let fits = (MAX_LAYOUT_UNITS / per_line) as usize;
        assert_eq!(check_input("notes.txt", &lines(fits)).ok(), Some(Route::Text));
        assert_eq!(check_input("notes.txt", &lines(fits + 1)).unwrap_err().reason, Some(Reason::Layout));
        // HTML counts its tags as paragraphs, RTF its control words.
        assert_eq!(text_units("html", b"<p>ab</p>"), 9 + 2 * markup::PARAGRAPH_UNITS);
        assert_eq!(text_units("rtf", br"{\rtf1 a\par}"), 13 + 2 * markup::PARAGRAPH_UNITS);
        assert!(check_encrypted_size(MAX_ENCRYPTED_BYTES).is_ok());
        assert_eq!(check_encrypted_size(MAX_ENCRYPTED_BYTES + 1).unwrap_err().reason, Some(Reason::InputSize));
    }

    #[test]
    fn reader_errors_are_classified() {
        let limit = classify_reader_error("a.docx", "limit exceeded: 20001 zip entries");
        assert_eq!((limit.code, limit.reason), (ErrorCode::Limit, Some(Reason::ReaderLimit)));
        let pw = classify_reader_error("a.docx", wordcraft_docx::WRONG_PASSWORD);
        assert_eq!((pw.code, pw.reason), (ErrorCode::Encrypted, Some(Reason::Password)));
        let doc = classify_reader_error("a.doc", "encrypted or password-protected .doc files are not supported");
        assert_eq!(doc.code, ErrorCode::Unsupported);
        assert_eq!(classify_reader_error("a.docx", "not a valid zip package: x").code, ErrorCode::Unreadable);
    }
}
