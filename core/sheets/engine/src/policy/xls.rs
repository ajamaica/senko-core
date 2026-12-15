//! The `.xls` (BIFF8) pre-scan (spec §5.2 rule 3). GridCraft's `.xls` reader decodes a shared
//! formula again for every cell that uses it, and each copy keeps its own text and tree: a few
//! kilobytes of followers of one long master built about 1.6 GB. Its own budget counts cells,
//! records and text, not that. This walks the `Workbook` stream first, as the reader will walk it,
//! and refuses the file before GridCraft builds anything when what the reader would build is over
//! Senko's limits:
//!
//! - **Formula units,** as for a package (`MAX_FORMULA_UNITS`): for every formula the reader would
//!   keep, the characters it prints plus [`FORMULA_OVERHEAD`]. A shared formula's follower costs
//!   its master's characters, an array formula counts once, and defined names count too. The
//!   characters are an upper bound read from the tokens (`rgce`): a cell's own references as they
//!   print, every other token at its longest printing (a function at the longest name, an
//!   operator with room for parentheses, a shared formula's or a name's relative references at
//!   `$IV$65536`, since they print against another cell), with the workbook's own sheet and name
//!   lengths. A formula is charged at most 8,192 characters, the longest GridCraft keeps (patch
//!   0008). The bound is stricter than a package's, which counts the text the file holds: `A2*B2`
//!   is 19 units in a cell (13 as `.xlsx`), and a shared formula's followers are charged their
//!   master's bound. A workbook near the formula limit as `.xlsx` can be refused as `.xls`; saving
//!   it as `.xlsx` in Excel opens it. GridCraft's function names aren't published to Senko, so
//!   they stay at the longest.
//! - **Decoded token bytes** ([`MAX_DECODED_BYTES`]): the reader's work, the token bytes it decodes
//!   (a follower decodes its master's). Tokens that print nothing (`PtgAttrSpace`) cost work too.
//! - **Cells** (`MAX_CELLS`): the cell records the reader stores (a blank cell only with a number
//!   format other than General).
//! - **Text** (`MAX_TOTAL_BYTES`): twice the bytes of the records that hold text (shared strings,
//!   labels, string results, number formats), an upper bound of their UTF-8 size.
//! - **Records walked** ([`MAX_RECORDS`], and at most twice the records the stream can hold): one
//!   budget for the globals and every sheet, as the reader's. A workbook walks each record once
//!   (each sheet from its BOF to its EOF); a stream whose sheets all point into one long tail
//!   would make the walk run once per sheet.
//! - **External workbooks** ([`MAX_BOOKS`] `SupBook` records): each is a table the reader keeps.
//!
//! The stream comes from GridCraft itself (`xls_workbook_stream`, Senko patch 0011), so the scan
//! reads the bytes the reader will parse. The records, their `Continue` parts and the strings in
//! them are read with copies of the reader's own framing (`xls/records.rs` at the pin), and the
//! tokens as its `xls/formula.rs` reads them. Where the reader would refuse a formula (an unknown
//! token, an external reference, a missing name), the formula costs only its decoding. A stream
//! the scan can't follow is refused as damaged, never passed on unchecked.
use std::cell::Cell;
use std::collections::HashMap;

use crate::{Error, ErrorCode, Reason, Result};

use super::xml::FORMULA_OVERHEAD;
use super::{MAX_CELLS, MAX_FORMULA_LENGTH, MAX_FORMULA_UNITS, MAX_TOTAL_BYTES};

/// Most token bytes the reader may decode for the whole workbook (followers decode their master).
/// Ordinary workbooks at the formula budget decode a few MiB.
pub const MAX_DECODED_BYTES: u64 = 8 << 20;
/// GridCraft's reader's record budget (`xls::MAX_RECORDS`), shared by the globals and every sheet.
pub const MAX_RECORDS: u64 = 40_000_000;
/// Most `SupBook` records (the workbook itself, add-ins and external workbooks). Excel writes a
/// handful; GridCraft keeps a table for each, with no cap of its own.
pub const MAX_BOOKS: usize = 1_024;

/// The scan's caps (the tests use smaller ones on small files).
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub formula_units: u64,
    pub decoded_bytes: u64,
    pub cells: u64,
    pub text_bytes: u64,
    /// Records walked, before the stream's own bound ([`scan_stream`]).
    pub records: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            formula_units: MAX_FORMULA_UNITS,
            decoded_bytes: MAX_DECODED_BYTES,
            cells: MAX_CELLS,
            text_bytes: MAX_TOTAL_BYTES,
            records: MAX_RECORDS,
        }
    }
}

/// What the scan counted, for tests and the report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub formula_units: u64,
    pub decoded_bytes: u64,
    pub cells: u64,
    pub text_bytes: u64,
    pub records: u64,
}

// ---------------------------------------------------------------- the reader's framing

const BOF: u16 = 0x0809;
const EOF: u16 = 0x000A;
const CONTINUE: u16 = 0x003C;
const BIFF8: u16 = 0x0600;
/// GridCraft's `Continue` records per record at most.
const MAX_PARTS: usize = 1 << 16;
/// GridCraft's characters in one string at most.
const MAX_CHARS: usize = 1 << 20;
/// GridCraft's formula token bytes decoded at most per formula.
const MAX_RGCE: usize = 16 * 1024;
/// GridCraft's caps on the globals' tables.
const MAX_SHEETS: usize = 4096;
const MAX_NAMES: usize = 65_536;
const MAX_XFS: usize = 65_536;
/// GridCraft's grid for `.xls` cells: 65,536 rows of BIFF8 fit; columns past 256 are dropped.
const MAX_COLS: u16 = 256;

fn damaged() -> Error {
    Error::new(ErrorCode::Unreadable, "This Excel 97-2003 (.xls) workbook is damaged and can't be read.").because(Reason::Reader)
}

struct Record<'a> {
    id: u16,
    parts: Vec<&'a [u8]>,
}

fn too_many_records() -> Error {
    Error::limit("This Excel 97-2003 (.xls) workbook has more records than this device can read.").because(Reason::Records)
}

/// The records walked so far, against one budget for the whole scan.
struct Walked {
    seen: Cell<u64>,
    max: u64,
}

impl Walked {
    fn new(max: u64) -> Walked {
        Walked { seen: Cell::new(0), max }
    }
    fn one(&self) -> Result<()> {
        let seen = self.seen.get() + 1;
        self.seen.set(seen);
        if seen > self.max {
            return Err(too_many_records());
        }
        Ok(())
    }
}

/// `xls::records::Records`: a record and the payloads of the `Continue` records after it. Every
/// record read, `Continue` parts included, is charged to `walked`.
struct Records<'a, 'w> {
    stream: &'a [u8],
    pos: usize,
    walked: &'w Walked,
}

impl<'a> Records<'a, '_> {
    fn raw(&mut self) -> Result<Option<(u16, &'a [u8])>> {
        if self.pos >= self.stream.len() {
            return Ok(None);
        }
        self.walked.one()?;
        let head = self.stream.get(self.pos..self.pos.saturating_add(4)).ok_or_else(damaged)?;
        let id = u16::from_le_bytes([head[0], head[1]]);
        let len = usize::from(u16::from_le_bytes([head[2], head[3]]));
        let start = self.pos + 4;
        let data = self.stream.get(start..start.saturating_add(len)).ok_or_else(damaged)?;
        self.pos = start + len;
        Ok(Some((id, data)))
    }

    fn peek_id(&self) -> Option<u16> {
        let h = self.stream.get(self.pos..self.pos.checked_add(2)?)?;
        Some(u16::from_le_bytes([h[0], h[1]]))
    }

    fn next_record(&mut self) -> Result<Option<Record<'a>>> {
        let Some((id, data)) = self.raw()? else { return Ok(None) };
        let mut parts = vec![data];
        while self.peek_id() == Some(CONTINUE) && parts.len() < MAX_PARTS {
            if let Some((_, more)) = self.raw()? {
                parts.push(more);
            }
        }
        Ok(Some(Record { id, parts }))
    }
}

/// `xls::records::Cursor`: a record's payload across its `Continue` parts.
struct Cursor<'a, 'b> {
    parts: &'b [&'a [u8]],
    part: usize,
    pos: usize,
}

impl<'a, 'b> Cursor<'a, 'b> {
    fn new(parts: &'b [&'a [u8]]) -> Self {
        Cursor { parts, part: 0, pos: 0 }
    }
    fn settle(&mut self) -> bool {
        let mut moved = false;
        while self.parts.get(self.part).is_some_and(|p| self.pos >= p.len()) && self.part + 1 < self.parts.len() {
            self.part += 1;
            self.pos = 0;
            moved = true;
        }
        moved
    }
    fn u8(&mut self) -> Result<u8> {
        self.settle();
        let b = self.parts.get(self.part).and_then(|p| p.get(self.pos)).copied().ok_or_else(damaged)?;
        self.pos += 1;
        Ok(b)
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes([self.u8()?, self.u8()?]))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes([self.u8()?, self.u8()?, self.u8()?, self.u8()?]))
    }
    fn skip(&mut self, n: usize) -> Result<()> {
        for _ in 0..n {
            self.u8()?;
        }
        Ok(())
    }
    fn remaining(&self) -> usize {
        let here = self.parts.get(self.part).map_or(0, |p| p.len().saturating_sub(self.pos));
        here + self.parts.iter().skip(self.part + 1).map(|p| p.len()).sum::<usize>()
    }
    fn rest(&mut self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.remaining());
        if let Some(p) = self.parts.get(self.part) {
            out.extend_from_slice(p.get(self.pos..).unwrap_or(&[]));
        }
        for p in self.parts.iter().skip(self.part + 1) {
            out.extend_from_slice(p);
        }
        self.part = self.parts.len();
        self.pos = 0;
        out
    }
    /// `cch` characters, compressed or UTF-16, a `Continue` part starting with a fresh flag.
    fn chars(&mut self, cch: usize, mut high: bool) -> Result<String> {
        if cch > MAX_CHARS {
            return Err(damaged());
        }
        let mut units: Vec<u16> = Vec::with_capacity(cch.min(self.remaining()));
        while units.len() < cch {
            let at_end = self.parts.get(self.part).is_none_or(|p| self.pos >= p.len());
            if at_end && self.settle() {
                high = self.u8()? & 1 != 0;
            }
            units.push(if high { self.u16()? } else { u16::from(self.u8()?) });
        }
        Ok(String::from_utf16_lossy(&units))
    }
    fn short_string(&mut self) -> Result<String> {
        let cch = usize::from(self.u8()?);
        let high = self.u8()? & 1 != 0;
        self.chars(cch, high)
    }
    fn string(&mut self) -> Result<String> {
        let cch = usize::from(self.u16()?);
        let high = self.u8()? & 1 != 0;
        self.chars(cch, high)
    }
}

fn record_bytes(rec: &Record<'_>) -> u64 {
    rec.parts.iter().map(|p| p.len() as u64).sum()
}

// ---------------------------------------------------------------- globals

/// GridCraft's built-in name table (`xls::BUILTIN_NAMES`).
const BUILTIN_NAMES: [&str; 14] = [
    "Consolidate_Area",
    "Auto_Open",
    "Auto_Close",
    "Extract",
    "Database",
    "Criteria",
    "Print_Area",
    "Print_Titles",
    "Recorder",
    "Data_Form",
    "Auto_Activate",
    "Auto_Deactivate",
    "Sheet_Title",
    "_FilterDatabase",
];

struct Book {
    internal: bool,
    addin: bool,
    names: Vec<usize>,
}

/// What formulas refer to, as the reader's `Links`, with lengths instead of text.
#[derive(Default)]
struct Links {
    /// Each sheet's printed prefix length when quoted: its characters, its apostrophes doubled.
    sheets: Vec<usize>,
    /// Each defined name's characters (0: one formulas can't refer to).
    names: Vec<usize>,
    books: Vec<Book>,
    xti: Vec<(u16, i16, i16)>,
}

struct Name {
    rgce: Vec<u8>,
    rgcb: Vec<u8>,
}

#[derive(Default)]
struct Globals {
    /// Each worksheet's substream (BoundSheet8 `lbPlyPos`) and kind.
    sheets: Vec<(usize, u8)>,
    links: Links,
    names: Vec<Name>,
    /// Number formats by id: whether each is General.
    general: HashMap<u16, bool>,
    /// Each cell format's number format id.
    xf_formats: Vec<u16>,
}

impl Globals {
    /// Whether the reader stores an empty cell with this format: only one whose number format
    /// isn't General (it imports nothing else of a cell format). Unknown built-in ids count.
    fn keeps_blank(&self, ixfe: u16) -> bool {
        match self.xf_formats.get(usize::from(ixfe)) {
            None | Some(0) => false,
            Some(ifmt) => !self.general.get(ifmt).copied().unwrap_or(false),
        }
    }
}

/// `xls::label`'s name, as the characters it prints.
fn label(c: &mut Cursor<'_, '_>) -> Result<(usize, Name)> {
    let flags = c.u16()?;
    let _key = c.u8()?;
    let cch = usize::from(c.u8()?);
    let cce = usize::from(c.u16()?);
    c.skip(2)?;
    let _itab = c.u16()?;
    c.skip(4)?;
    let high = c.u8()? & 1 != 0;
    let raw = c.chars(cch, high)?;
    let chars = if flags & 0x0020 != 0 {
        let code = raw.chars().next().map_or(0, |ch| ch as u32);
        let code = u8::try_from(code).unwrap_or(u8::MAX);
        BUILTIN_NAMES.get(usize::from(code)).map_or(raw.chars().count(), |n| n.len())
    } else {
        raw.chars().count()
    };
    let rest = c.rest();
    let rgce = rest.get(..cce).unwrap_or(&rest).to_vec();
    let rgcb = rest.get(cce..).unwrap_or(&[]).to_vec();
    Ok((chars, Name { rgce, rgcb }))
}

/// A sheet name as a formula prints it, quoted: its characters plus its apostrophes (doubled),
/// plus the two quotes.
fn quoted(name: &str) -> usize {
    name.chars().count() + name.matches('\'').count() + 2
}

/// The globals substream, as `xls::globals` reads it. `None` when the reader would refuse the
/// stream outright (not BIFF8, not workbook globals, encrypted), which costs nothing.
fn globals(stream: &[u8], walked: &Walked, counts: &mut Counts) -> Result<Option<Globals>> {
    let mut recs = Records { stream, pos: 0, walked };
    let Some(first) = recs.next_record()? else { return Ok(None) };
    if first.id != BOF {
        return Ok(None);
    }
    let mut c = Cursor::new(&first.parts);
    if (c.u16()?, c.u16()?) != (BIFF8, 0x0005) {
        return Ok(None);
    }
    let mut g = Globals::default();
    while let Some(rec) = recs.next_record()? {
        let mut c = Cursor::new(&rec.parts);
        if matches!(rec.id, 0x00FC | 0x041E) {
            counts.text_bytes += 2 * record_bytes(&rec);
        }
        match rec.id {
            EOF => break,
            0x002F => return Ok(None),
            0x0085 => {
                if g.sheets.len() >= MAX_SHEETS {
                    return Ok(None);
                }
                let pos = c.u32()? as usize;
                if g.sheets.iter().any(|(p, _)| *p == pos) {
                    return Ok(None);
                }
                let _state = c.u8()?;
                let kind = c.u8()?;
                let name = c.short_string()?;
                g.links.sheets.push(quoted(&name));
                g.sheets.push((pos, kind));
            }
            0x041E => {
                let ifmt = c.u16()?;
                let code = c.string()?;
                g.general.insert(ifmt, code.eq_ignore_ascii_case("General"));
            }
            0x00E0 if g.xf_formats.len() < MAX_XFS => {
                c.u16()?;
                g.xf_formats.push(c.u16()?);
            }
            0x01AE => {
                if g.links.books.len() >= MAX_BOOKS {
                    return Err(Error::limit("This Excel 97-2003 (.xls) workbook links to more workbooks than this device can read.")
                        .because(Reason::Records));
                }
                let _ctab = c.u16()?;
                let cch = c.u16()?;
                g.links.books.push(Book { internal: cch == 0x0401, addin: cch == 0x3A01, names: vec![] });
            }
            0x0023 => {
                c.u16()?;
                c.skip(4)?;
                let name = c.short_string()?;
                if let Some(book) = g.links.books.last_mut()
                    && book.names.len() < MAX_NAMES
                {
                    book.names.push(name.chars().count());
                }
            }
            0x0017 => {
                let n = usize::from(c.u16()?);
                for _ in 0..n.min(c.remaining() / 6) {
                    let book = c.u16()?;
                    let first = c.u16()? as i16;
                    let last = c.u16()? as i16;
                    g.links.xti.push((book, first, last));
                }
            }
            0x0018 => {
                if g.names.len() >= MAX_NAMES {
                    continue;
                }
                let (chars, name) = label(&mut c)?;
                g.links.names.push(chars);
                g.names.push(name);
            }
            _ => {}
        }
    }
    Ok(Some(g))
}

// ---------------------------------------------------------------- formulas

/// What the reader does with a formula's tokens: keeps it (at most this many characters), or
/// refuses it (an unknown token, an external link, a missing name: the cell keeps its value).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Kept(u64),
    Refused,
}

/// Token bytes of a formula: the stream positions `xls::formula::decode` reads.
struct Bytes<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Bytes<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.b.get(self.pos..self.pos.checked_add(n)?)?;
        self.pos += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1)?.first().copied()
    }
    fn u16(&mut self) -> Option<u16> {
        let s = self.take(2)?;
        Some(u16::from_le_bytes([s[0], s[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from(self.u16()?) | (u32::from(self.u16()?) << 16))
    }
    /// The printed length of `cch` characters in quotes: each `"` doubled.
    fn quoted_chars(&mut self, cch: usize, high: bool) -> Option<u64> {
        let quotes = if high {
            self.take(cch.checked_mul(2)?)?.chunks_exact(2).filter(|c| c == &[b'"', 0]).count()
        } else {
            self.take(cch)?.iter().filter(|&&b| b == b'"').count()
        };
        Some((cch + quotes + 2) as u64)
    }
}

/// The longest printing of each token kind, in characters. A binary or unary operator may need
/// parentheses around it when the printer restores precedence; every operand may be followed by
/// a separator.
const OPERATOR: u64 = 2 + 2 + 1;
const UNARY: u64 = 1 + 2 + 1;
const PAREN: u64 = 2;
const ERROR: u64 = 13 + 1; // #GETTING_DATA
const BOOL: u64 = 5 + 1;
const INT: u64 = 5 + 1;
const NUMBER: u64 = 32 + 1;
const FUNCTION: u64 = 17 + 2 + 1; // GridCraft's longest built-in name is 17 characters
const CELL: u64 = 9 + 1; // $IV$65536
const AREA: u64 = 19 + 1; // $IV$65536:$IV$65536
const REF_ERROR: u64 = 5 + 1;

impl Links {
    /// A 3-D reference's sheet prefix (`'A':'B'!`), or `None` when the reader refuses it.
    fn sheet_prefix(&self, ixti: u16) -> Option<u64> {
        let (book, first, last) = *self.xti.get(usize::from(ixti))?;
        if !self.books.get(usize::from(book))?.internal {
            return None;
        }
        let len = |i: i16| usize::try_from(i).ok().and_then(|i| self.sheets.get(i)).copied();
        Some(match (len(first), len(last)) {
            (Some(a), Some(_)) if first == last => a as u64 + 1,
            (Some(a), Some(b)) => (a + b + 1) as u64 + 1,
            // A deleted sheet: #REF!.
            _ => 0,
        })
    }

    fn extern_name(&self, ixti: u16, index: u32) -> Option<u64> {
        let (book, _, _) = *self.xti.get(usize::from(ixti))?;
        let book = self.books.get(usize::from(book))?;
        if !book.internal && !book.addin {
            return None;
        }
        let i = usize::try_from(index).ok()?.checked_sub(1)?;
        book.names.get(i).map(|n| *n as u64)
    }
}

/// An array constant's printing (`xls::formula::array_constant`), from the extra data.
fn array_constant(b: &mut Bytes<'_>) -> Option<u64> {
    let cols = usize::from(b.u8()?) + 1;
    let rows = usize::from(b.u16()?) + 1;
    if cols.saturating_mul(rows) > 65_536 {
        return None;
    }
    let mut chars = 2u64;
    for _ in 0..rows * cols {
        chars += 1 + match b.u8()? {
            0x00 => {
                b.take(8)?;
                0
            }
            0x01 => {
                b.take(8)?;
                32
            }
            0x02 => {
                let cch = usize::from(b.u16()?);
                let high = b.u8()? & 1 != 0;
                b.quoted_chars(cch, high)?
            }
            0x04 | 0x10 => {
                b.take(8)?;
                13
            }
            _ => return None,
        };
    }
    Some(chars)
}

/// The longest text the reader prints for `rgce` (with `rgcb`), or `Refused` where its decoder
/// refuses the formula. Mirrors `xls::formula::decode` token by token: the bytes each token reads
/// and the tokens it refuses. Malformed stacks and nesting it refuses too are charged as kept.
fn shown(rgce: &[u8], rgcb: &[u8], links: &Links, at: Origin) -> Shown {
    if rgce.len() > MAX_RGCE {
        return Shown::Refused;
    }
    match shown_tokens(rgce, rgcb, links, at) {
        Some(chars) => Shown::Kept(chars),
        None => Shown::Refused,
    }
}

/// Where a formula's tokens come from. A cell's own formula stores every reference as the cell
/// it names, so the scan charges its exact printing; a shared or array formula's master and a
/// defined name print relative references against another cell (each follower's, or the one in
/// use), so those are charged the longest a reference prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    Cell,
    Shared,
}

/// The printed length of a BIFF8 cell reference (`rw`, and `col` with its relative flags): the
/// column's letters, the row's digits and a `$` for each absolute part. Exact for a cell's own
/// formula and for absolute references; the longest (`$IV$65536`) for a relative one elsewhere.
fn reference(row: u16, col: u16, at: Origin) -> u64 {
    let (row_relative, col_relative) = (col & 0x8000 != 0, col & 0x4000 != 0);
    if at == Origin::Shared && (row_relative || col_relative) {
        return CELL - 1;
    }
    let c = u64::from(col & 0x3FFF);
    let letters = if c < 26 {
        1
    } else if c < 26 * 27 {
        2
    } else {
        3
    };
    let digits = u64::from(row).saturating_add(1).to_string().len() as u64;
    letters + digits + u64::from(!row_relative) + u64::from(!col_relative)
}

fn shown_tokens(rgce: &[u8], rgcb: &[u8], links: &Links, at: Origin) -> Option<u64> {
    let mut t = Bytes { b: rgce, pos: 0 };
    let mut extra = Bytes { b: rgcb, pos: 0 };
    let mut chars = 0u64;
    while t.pos < rgce.len() {
        let ptg = t.u8()?;
        let id = if ptg & 0x60 != 0 { 0x20 | (ptg & 0x1F) } else { ptg };
        chars += match id {
            0x03..=0x11 => OPERATOR,
            0x12..=0x14 => UNARY,
            0x15 => PAREN,
            0x16 => 1,
            0x17 => {
                let cch = usize::from(t.u8()?);
                let high = t.u8()? & 1 != 0;
                t.quoted_chars(cch, high)? + 1
            }
            0x19 => {
                let kind = t.u8()?;
                if kind & 0x04 != 0 {
                    let n = usize::from(t.u16()?) + 1;
                    t.take(n * 2)?;
                } else {
                    t.take(2)?;
                }
                if kind & 0x10 != 0 { 5 } else { 0 }
            }
            0x1C => {
                t.u8()?;
                ERROR
            }
            0x1D => {
                t.u8()?;
                BOOL
            }
            0x1E => {
                t.u16()?;
                INT
            }
            0x1F => {
                t.take(8)?;
                NUMBER
            }
            0x20 => {
                t.take(7)?;
                array_constant(&mut extra)? + 1
            }
            0x21 => {
                t.u16()?;
                FUNCTION
            }
            0x22 => {
                let _n = t.u8()?;
                let tab = t.u16()?;
                if tab & 0x8000 != 0 {
                    return None;
                }
                FUNCTION
            }
            0x23 => {
                let i = t.u32()?;
                let name = usize::try_from(i).ok()?.checked_sub(1).and_then(|i| links.names.get(i)).copied().filter(|n| *n > 0)?;
                name as u64 + 1
            }
            0x24 => {
                let (row, col) = (t.u16()?, t.u16()?);
                reference(row, col, at) + 1
            }
            0x25 => {
                let (first, last, from, to) = (t.u16()?, t.u16()?, t.u16()?, t.u16()?);
                reference(first, from, at) + 1 + reference(last, to, at) + 1
            }
            // Offsets from the cell that uses them (shared formulas, names): the longest.
            0x2C => {
                t.take(4)?;
                CELL
            }
            0x2D => {
                t.take(8)?;
                AREA
            }
            0x26 => {
                t.take(6)?;
                let n = usize::from(extra.u16()?);
                extra.take(n.checked_mul(8)?)?;
                0
            }
            0x27 | 0x28 => {
                t.take(6)?;
                0
            }
            0x29 => {
                t.take(2)?;
                0
            }
            0x2A => {
                t.take(4)?;
                REF_ERROR
            }
            0x2B => {
                t.take(8)?;
                REF_ERROR
            }
            0x39 => {
                let ixti = t.u16()?;
                let i = t.u32()?;
                links.extern_name(ixti, i)? + 1
            }
            0x3A => {
                let ixti = t.u16()?;
                let (row, col) = (t.u16()?, t.u16()?);
                links.sheet_prefix(ixti)? + reference(row, col, at) + 1
            }
            0x3B => {
                let ixti = t.u16()?;
                let (first, last, from, to) = (t.u16()?, t.u16()?, t.u16()?, t.u16()?);
                links.sheet_prefix(ixti)? + reference(first, from, at) + 1 + reference(last, to, at) + 1
            }
            0x3C => {
                t.take(6)?;
                REF_ERROR
            }
            0x3D => {
                t.take(10)?;
                REF_ERROR
            }
            // Nested shared or array references, data tables, natural-language formulas and
            // unknown tokens: the reader refuses the formula.
            _ => return None,
        };
    }
    Some(chars)
}

/// What a formula costs: its decoding always, and its characters (at most the longest formula
/// GridCraft keeps) plus the overhead when it is kept.
#[derive(Clone, Copy, Debug)]
struct Cost {
    shown: Shown,
    decoded: u64,
}

impl Cost {
    fn of(rgce: &[u8], rgcb: &[u8], links: &Links, at: Origin) -> Cost {
        let decoded = if rgce.len() > MAX_RGCE { 0 } else { rgce.len() as u64 };
        Cost { shown: shown(rgce, rgcb, links, at), decoded }
    }
}

struct Tally<'l> {
    limits: &'l Limits,
    counts: Counts,
}

impl Tally<'_> {
    fn formula(&mut self, cost: Cost) -> Result<()> {
        self.counts.decoded_bytes += cost.decoded;
        if let Shown::Kept(chars) = cost.shown {
            self.counts.formula_units += chars.min(MAX_FORMULA_LENGTH) + FORMULA_OVERHEAD;
        }
        if self.counts.formula_units > self.limits.formula_units || self.counts.decoded_bytes > self.limits.decoded_bytes {
            return Err(Error::limit("The workbook has more formulas than this device can hold.").because(Reason::Formulas));
        }
        Ok(())
    }

    fn cells(&mut self, n: u64) -> Result<()> {
        self.counts.cells += n;
        if self.counts.cells > self.limits.cells {
            return Err(Error::limit(format!("The workbook has more than {} cells.", self.limits.cells)).because(Reason::Cells));
        }
        Ok(())
    }

    fn text(&mut self, bytes: u64) -> Result<()> {
        self.counts.text_bytes += bytes;
        if self.counts.text_bytes > self.limits.text_bytes {
            return Err(Error::limit(format!("The workbook is larger than {} MiB once uncompressed.", self.limits.text_bytes >> 20))
                .because(Reason::TotalSize));
        }
        Ok(())
    }
}

/// A cell position the reader keeps (rows past BIFF8's always fit; columns past 256 don't).
fn in_grid(col: u16) -> bool {
    col < MAX_COLS
}

/// One worksheet substream, as `xls::worksheet` and `sheet_record` read it.
fn worksheet(stream: &[u8], pos: usize, g: &Globals, walked: &Walked, tally: &mut Tally<'_>) -> Result<()> {
    if pos >= stream.len() {
        // The reader refuses the workbook.
        return Err(damaged());
    }
    let mut recs = Records { stream, pos, walked };
    let first = recs.next_record()?.ok_or_else(damaged)?;
    if first.id != BOF {
        return Err(damaged());
    }
    let mut c = Cursor::new(&first.parts);
    if (c.u16()?, c.u16()?) != (BIFF8, 0x0010) {
        // A dialog or chart sheet the reader skips.
        return Ok(());
    }
    // Followers waiting for their master: (cell, master cell).
    let mut pending: Vec<((u16, u16), (u16, u16))> = Vec::new();
    let mut shared: HashMap<(u16, u16), Cost> = HashMap::new();
    let mut arrays: HashMap<(u16, u16), Cost> = HashMap::new();
    let mut last_formula: Option<(u16, u16)> = None;
    let mut depth = 1usize;
    while let Some(rec) = recs.next_record()? {
        match rec.id {
            BOF => {
                depth += 1;
                continue;
            }
            EOF => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
                continue;
            }
            _ if depth > 1 => continue,
            _ => {}
        }
        let mut c = Cursor::new(&rec.parts);
        match rec.id {
            0x0203 | 0x027E | 0x00FD | 0x0204 | 0x0205 => {
                let (_r, col) = (c.u16()?, c.u16()?);
                if in_grid(col) {
                    tally.cells(1)?;
                }
                if rec.id == 0x0204 {
                    tally.text(2 * record_bytes(&rec))?;
                }
            }
            0x00BD => {
                let _r = c.u16()?;
                let first = c.u16()?;
                let n = c.remaining().saturating_sub(2) / 6;
                let kept = (0..n).filter(|i| usize::from(first) + i < usize::from(MAX_COLS)).count();
                tally.cells(kept as u64)?;
            }
            0x0201 => {
                let (_r, col, x) = (c.u16()?, c.u16()?, c.u16()?);
                if in_grid(col) && g.keeps_blank(x) {
                    tally.cells(1)?;
                }
            }
            0x00BE => {
                let _r = c.u16()?;
                let first = c.u16()?;
                let n = c.remaining().saturating_sub(2) / 2;
                let mut kept = 0u64;
                for i in 0..n {
                    let x = c.u16()?;
                    if usize::from(first) + i < usize::from(MAX_COLS) && g.keeps_blank(x) {
                        kept += 1;
                    }
                }
                tally.cells(kept)?;
            }
            0x0006 => {
                let (r, col, _x) = (c.u16()?, c.u16()?, c.u16()?);
                c.skip(8)?;
                let _flags = c.u16()?;
                c.skip(4)?;
                let cce = usize::from(c.u16()?);
                let rest = c.rest();
                if cce > rest.len() {
                    return Err(damaged());
                }
                if !in_grid(col) {
                    continue;
                }
                tally.cells(1)?;
                last_formula = Some((r, col));
                let rgce = &rest[..cce];
                if rgce.len() == 5 && rgce[0] == 0x01 {
                    let anchor = (u16::from_le_bytes([rgce[1], rgce[2]]), u16::from_le_bytes([rgce[3], rgce[4]]));
                    pending.push(((r, col), anchor));
                } else {
                    tally.formula(Cost::of(rgce, &rest[cce..], &g.links, Origin::Cell))?;
                }
            }
            0x0207 => tally.text(2 * record_bytes(&rec))?,
            0x04BC | 0x0221 => {
                c.skip(if rec.id == 0x04BC { 8 } else { 12 })?;
                let cce = usize::from(c.u16()?);
                let rest = c.rest();
                if cce > rest.len() {
                    return Err(damaged());
                }
                let cost = Cost::of(&rest[..cce], &rest[cce..], &g.links, Origin::Shared);
                if let Some(at) = last_formula {
                    if rec.id == 0x04BC {
                        shared.insert(at, cost);
                    } else {
                        arrays.insert(at, cost);
                    }
                }
            }
            _ => {}
        }
    }
    // The followers: an array formula is kept once, at its first cell; a shared formula is
    // decoded and kept again for every cell that uses it.
    for (cell, anchor) in pending {
        if let Some(cost) = arrays.get(&anchor) {
            if cell == anchor {
                tally.formula(*cost)?;
            }
        } else if let Some(cost) = shared.get(&anchor) {
            tally.formula(*cost)?;
        }
    }
    Ok(())
}

/// The pre-scan of a `Workbook` stream with `limits`. A stream the reader would refuse outright
/// passes (the reader refuses it, at no cost). The records walked are bounded by
/// `limits.records` and by twice the records the stream can hold (each is at least 4 bytes), so
/// the walk is linear in the stream whatever its sheets point at.
pub fn scan_stream(stream: &[u8], limits: &Limits) -> Result<Counts> {
    let walked = Walked::new(limits.records.min(2 * (stream.len() as u64 / 4) + 64));
    let mut tally = Tally { limits, counts: Counts::default() };
    let mut text = Counts::default();
    let scanned = scan_with(stream, &walked, &mut tally, &mut text);
    tally.counts.records = walked.seen.get();
    scanned.map(|()| tally.counts)
}

fn scan_with(stream: &[u8], walked: &Walked, tally: &mut Tally<'_>, text: &mut Counts) -> Result<()> {
    let Some(g) = globals(stream, walked, text)? else { return Ok(()) };
    tally.text(text.text_bytes)?;
    for name in &g.names {
        tally.formula(Cost::of(&name.rgce, &name.rgcb, &g.links, Origin::Shared))?;
    }
    for &(pos, kind) in &g.sheets {
        if kind == 0 {
            worksheet(stream, pos, &g, walked, tally)?;
        }
    }
    Ok(())
}

/// The pre-scan of an `.xls` file (a compound file with a `Workbook` stream), with Senko's
/// limits. The stream is GridCraft's own reading of the file.
pub fn check_xls(bytes: &[u8]) -> Result<()> {
    match gridcraft_xlsx::xls_workbook_stream(bytes) {
        Ok(Some(stream)) => scan_stream(&stream, &Limits::default()).map(|_| ()),
        // No Workbook stream (a BIFF5 `Book`), or not a compound file the reader opens: it refuses
        // the file itself.
        Ok(None) | Err(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn links() -> Links {
        Links {
            sheets: vec![quoted("Sheet1"), quoted("My Data"), quoted("It's")],
            names: vec![4, 0],
            books: vec![
                Book { internal: true, addin: false, names: vec![] },
                Book { internal: false, addin: true, names: vec![13] },
                Book { internal: false, addin: false, names: vec![5] },
            ],
            xti: vec![(0, 0, 1), (1, -2, -2), (2, 0, 0), (0, -1, -1), (0, 2, 2)],
        }
    }

    fn chars(rgce: &[u8], rgcb: &[u8]) -> Shown {
        shown(rgce, rgcb, &links(), Origin::Shared)
    }

    /// Each token's charge is at least what GridCraft prints (its own test's formulas).
    #[test]
    fn charges_cover_what_gridcraft_prints() {
        // {1,"a";TRUE,#N/A}: 17 characters.
        let extra = [
            &[1u8, 1, 0][..],
            &[1],
            &1f64.to_le_bytes(),
            &[2, 1, 0, 0, b'a'],
            &[4, 1, 0, 0, 0, 0, 0, 0, 0],
            &[0x10, 0x2A, 0, 0, 0, 0, 0, 0, 0],
        ]
        .concat();
        assert!(matches!(chars(&[0x60, 0, 0, 0, 0, 0, 0, 0], &extra), Shown::Kept(n) if n >= 17));
        // SUM('Sheet1:My Data'!$B:$B): 26 characters.
        let area3d = [&[0x3Bu8][..], &0u16.to_le_bytes(), &[0, 0, 0xFF, 0xFF, 1, 0, 1, 0]].concat();
        assert!(matches!(chars(&[area3d.as_slice(), &[0x19, 0x10, 0, 0]].concat(), &[]), Shown::Kept(n) if n >= 26));
        // 'It''s'!A1: 10 characters.
        let quote = [&[0x3Au8][..], &4u16.to_le_bytes(), &[0, 0, 0, 0]].concat();
        assert!(matches!(chars(&quote, &[]), Shown::Kept(n) if n >= 10));
        // IFERROR(5,) through an add-in name: 11 characters.
        let namex = [&[0x39u8][..], &1u16.to_le_bytes(), &1u32.to_le_bytes()].concat();
        assert!(matches!(chars(&[namex.as_slice(), &[0x1E, 5, 0, 0x16, 0x22, 3, 0xFF, 0]].concat(), &[]), Shown::Kept(n) if n >= 11));
        // A defined name (4 characters) and a string with a quote ("a""b": 6 characters).
        assert!(matches!(chars(&[0x23, 1, 0, 0, 0], &[]), Shown::Kept(n) if n >= 4));
        assert!(matches!(chars(&[0x17, 3, 0, b'a', b'"', b'b'], &[]), Shown::Kept(n) if n >= 6));
    }

    #[test]
    fn what_gridcraft_refuses_costs_no_characters() {
        // External sheets and names, a missing or blank name, data tables, macro commands, a
        // truncated token, an unknown token and an over-long formula.
        let external = [&[0x3Au8][..], &2u16.to_le_bytes(), &[0, 0, 0, 0]].concat();
        let external_name = [&[0x39u8][..], &2u16.to_le_bytes(), &1u32.to_le_bytes()].concat();
        for rgce in [
            external,
            external_name,
            vec![0x23, 2, 0, 0, 0],
            vec![0x23, 9, 0, 0, 0],
            vec![0x02, 0, 0, 0, 0],
            vec![0x22, 1, 0, 0x80],
            vec![0x24, 0],
            vec![0x18, 0],
            vec![0xFF],
        ] {
            assert_eq!(chars(&rgce, &[]), Shown::Refused, "{rgce:?}");
        }
        assert_eq!(chars(&vec![0x15; MAX_RGCE + 1], &[]), Shown::Refused);
        // A deleted sheet is #REF!, kept.
        assert!(matches!(chars(&[&[0x3Au8][..], &3u16.to_le_bytes(), &[0, 0, 0, 0]].concat(), &[]), Shown::Kept(_)));
    }

    /// A cell's own formula is charged its references' exact printing; a shared master the
    /// longest, since each follower prints them against its own cell. `A2*B2` (5 characters,
    /// 13 units as `.xlsx`) is 11 characters, 19 units, in a cell; 25 in a shared master.
    #[test]
    fn a_cells_own_references_are_charged_as_they_print() {
        let relative = 0xC000u16;
        let a2 = [&[0x24u8][..], &1u16.to_le_bytes(), &relative.to_le_bytes()].concat();
        let b2 = [&[0x24u8][..], &1u16.to_le_bytes(), &(relative | 1).to_le_bytes()].concat();
        let times = [&a2[..], &b2, &[0x05]].concat();
        assert_eq!(shown(&times, &[], &links(), Origin::Cell), Shown::Kept(11));
        assert_eq!(shown(&times, &[], &links(), Origin::Shared), Shown::Kept(25));
        // Absolute references print the same anywhere: $IV$65536.
        let corner = [&[0x24u8][..], &0xFFFFu16.to_le_bytes(), &0x00FFu16.to_le_bytes()].concat();
        assert_eq!(shown(&corner, &[], &links(), Origin::Shared), Shown::Kept(10));
        assert_eq!(reference(0, 0, Origin::Cell), 2 + 2);
        assert_eq!(reference(9, 0xC000 | 26, Origin::Cell), 2 + 2);
    }

    #[test]
    fn records_continue_and_strings_switch_width_as_gridcraft_reads_them() {
        // A Continue part restarts a string with its own compression flag.
        let first: &[u8] = &[4, 0, 0, b'a', b'b'];
        let second: &[u8] = &[1, 0xE7, 0, b'd', 0];
        let parts = [first, second];
        let mut c = Cursor::new(&parts);
        assert_eq!(c.string().expect("a string"), "abçd");
        // Records: a Continue joins the record before it; a truncated record is damaged.
        let stream = [&[0x18u8, 0, 2, 0, 1, 2][..], &[0x3C, 0, 1, 0, 3], &[0x0A, 0, 0, 0]].concat();
        let walked = Walked::new(u64::MAX);
        let mut recs = Records { stream: &stream, pos: 0, walked: &walked };
        let rec = recs.next_record().expect("ok").expect("a record");
        assert_eq!((rec.id, rec.parts.len()), (0x18, 2));
        let mut cut = Records { stream: &[0x18, 0, 9, 0, 1], pos: 0, walked: &walked };
        assert_eq!(cut.next_record().err().map(|e| e.code), Some(ErrorCode::Unreadable));
    }
}
