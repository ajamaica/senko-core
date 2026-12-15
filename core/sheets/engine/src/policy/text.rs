//! CSV and TSV, which GridCraft parses without limits: the decoded length, the fields on each
//! line, the lines, and an exact count of the cells its reader would store, computed from the
//! bytes without decoding them.
use gridcraft_core::{MAX_COLS, MAX_ROWS};

use super::{MAX_CELLS, MAX_TOTAL_BYTES, too_big};
use crate::{Error, Reason, Result};

#[derive(Clone, Copy, PartialEq)]
enum Encoding {
    Utf8,
    Utf16 { big_endian: bool },
}

/// UTF-8 length of one UTF-16 unit: 3 for each half of a surrogate pair, which is at least the
/// 4 the pair takes and the 3 of the U+FFFD a lone half becomes.
fn utf8_len(unit: u16) -> u64 {
    match unit {
        0..=0x7F => 1,
        0x80..=0x7FF => 2,
        _ => 3,
    }
}

/// How GridCraft's `csv::decode_text` reads the bytes: a UTF-8 BOM, a UTF-16 BOM, UTF-8, or
/// Windows-1252 when the bytes aren't UTF-8.
fn text_encoding(bytes: &[u8]) -> (Encoding, &[u8]) {
    let (encoding, skip) = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        (Encoding::Utf8, 3)
    } else if bytes.starts_with(&[0xFF, 0xFE]) {
        (Encoding::Utf16 { big_endian: false }, 2)
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        (Encoding::Utf16 { big_endian: true }, 2)
    } else {
        (Encoding::Utf8, 0)
    };
    (encoding, bytes.get(skip..).unwrap_or(&[]))
}

/// The decoded characters of CSV bytes, each as its ASCII byte or 0x80 for the rest.
fn text_chars(bytes: &[u8]) -> Box<dyn Iterator<Item = u8> + '_> {
    match text_encoding(bytes) {
        (Encoding::Utf16 { big_endian }, rest) => Box::new(rest.chunks_exact(2).map(move |p| {
            let unit = if big_endian { u16::from_be_bytes([p[0], p[1]]) } else { u16::from_le_bytes([p[0], p[1]]) };
            if unit < 0x80 { unit as u8 } else { 0x80 }
        })),
        (_, rest) => Box::new(rest.iter().copied()),
    }
}

/// Upper bound on the length of the UTF-8 text GridCraft decodes from CSV bytes.
pub(super) fn decoded_len(bytes: &[u8]) -> u64 {
    match text_encoding(bytes) {
        (Encoding::Utf16 { big_endian }, rest) => rest
            .chunks_exact(2)
            .map(|p| utf8_len(if big_endian { u16::from_be_bytes([p[0], p[1]]) } else { u16::from_le_bytes([p[0], p[1]]) }))
            .sum(),
        (_, rest) if std::str::from_utf8(rest).is_ok() => rest.len() as u64,
        // Lossy UTF-8 turns a bad byte into U+FFFD (3 bytes); Windows-1252 maps 0x80 to 0x9F to
        // up to 3 bytes and 0xA0 and up to 2.
        (_, rest) => rest.iter().map(|&b| if b < 0x80 { 1 } else { 3 }).sum(),
    }
}

/// One candidate delimiter's pass over the text, mirroring `csv::parse_records` and `read_csv`:
/// a quote opens a quoted field only at its start, `""` inside one is a literal quote, and CR LF
/// is one break. GridCraft builds a string for every field of a line, empty or not, before
/// `read_csv` stores the non-empty ones in the first `MAX_COLS` columns. It stops at `MAX_ROWS`
/// lines, so what one line costs is bounded by its field count, and the workbook by the cells it
/// stores.
struct Fields {
    delimiter: u8,
    quoted: bool,
    quote_pending: bool,
    filled: bool,
    started_quoted: bool,
    after_cr: bool,
    /// Fields ended on the current line.
    line_fields: u64,
    /// The most fields on any line so far.
    widest: u64,
    /// Lines ended so far.
    lines: u64,
    /// Non-empty fields inside `MAX_COLS` and `MAX_ROWS`: the cells GridCraft stores.
    cells: u64,
}

impl Fields {
    fn new(delimiter: u8) -> Fields {
        Fields {
            delimiter,
            quoted: false,
            quote_pending: false,
            filled: false,
            started_quoted: false,
            after_cr: false,
            line_fields: 0,
            widest: 0,
            lines: 0,
            cells: 0,
        }
    }

    fn step(&mut self, c: u8) {
        if self.after_cr {
            self.after_cr = false;
            if c == b'\n' {
                return;
            }
        }
        if self.quoted {
            if !self.quote_pending {
                if c == b'"' {
                    self.quote_pending = true;
                } else {
                    self.filled = true;
                }
                return;
            }
            self.quote_pending = false;
            if c == b'"' {
                self.filled = true;
                return;
            }
            self.quoted = false;
        }
        if c == b'"' && !self.filled && !self.started_quoted {
            self.quoted = true;
            self.started_quoted = true;
        } else if c == self.delimiter {
            self.end_field();
        } else if c == b'\r' || c == b'\n' {
            self.end_line();
            self.after_cr = c == b'\r';
        } else {
            self.filled = true;
        }
    }

    fn end_field(&mut self) {
        if self.filled && self.line_fields < u64::from(MAX_COLS) && self.lines < u64::from(MAX_ROWS) {
            self.cells += 1;
        }
        self.line_fields += 1;
        self.widest = self.widest.max(self.line_fields);
        self.filled = false;
        self.started_quoted = false;
    }

    fn end_line(&mut self) {
        self.end_field();
        self.lines += 1;
        self.line_fields = 0;
    }

    fn finish(&mut self) {
        if self.filled || self.line_fields > 0 || self.started_quoted {
            self.end_line();
        }
    }

    fn over(&self, max_cells: u64) -> bool {
        self.cells > max_cells || self.widest > u64::from(MAX_COLS) || self.lines > u64::from(MAX_ROWS)
    }
}

/// What one delimiter's pass found.
#[derive(Debug, PartialEq)]
pub(super) struct TextCounts {
    pub cells: u64,
    pub widest: u64,
    pub lines: u64,
}

/// The counts with each delimiter, stopping early once any pass is over a cap (`max_cells`, or
/// `MAX_COLS` fields on a line, or `MAX_ROWS` lines).
pub(super) fn text_counts(bytes: &[u8], delimiters: &[u8], max_cells: u64) -> Vec<TextCounts> {
    let mut passes: Vec<Fields> = delimiters.iter().map(|&d| Fields::new(d)).collect();
    for (i, c) in text_chars(bytes).enumerate() {
        for pass in &mut passes {
            pass.step(c);
        }
        if i % 4096 == 0 && passes.iter().any(|p| p.over(max_cells)) {
            break;
        }
    }
    passes
        .iter_mut()
        .map(|pass| {
            pass.finish();
            TextCounts { cells: pass.cells, widest: pass.widest, lines: pass.lines }
        })
        .collect()
}

/// CSV and TSV: the decoded text against the total cap, then for every delimiter GridCraft's
/// sniffer may pick (comma, semicolon, tab), or the one it will use: at most `MAX_COLS` fields on
/// a line, at most `MAX_ROWS` lines, and the stored cells against the cell cap.
pub fn check_text(bytes: &[u8], delimiters: &[u8]) -> Result<()> {
    check_text_with_cap(bytes, delimiters, MAX_CELLS)
}

/// [`check_text`] with another cell cap, so a test can cross it with a small file.
pub fn check_text_with_cap(bytes: &[u8], delimiters: &[u8], max_cells: u64) -> Result<()> {
    if bytes.len() as u64 > MAX_TOTAL_BYTES || decoded_len(bytes) > MAX_TOTAL_BYTES {
        return Err(too_big());
    }
    for counts in text_counts(bytes, delimiters, max_cells) {
        if counts.widest > u64::from(MAX_COLS) {
            return Err(Error::limit(format!("A line has more than {MAX_COLS} fields.")).because(Reason::FieldsPerLine));
        }
        if counts.lines > u64::from(MAX_ROWS) {
            return Err(Error::limit(format!("The file has more than {MAX_ROWS} lines.")).because(Reason::Cells));
        }
        if counts.cells > max_cells {
            return Err(Error::limit(format!("The file has more than {max_cells} cells.")).because(Reason::Cells));
        }
    }
    Ok(())
}
