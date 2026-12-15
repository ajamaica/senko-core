//! Automatic row heights: the height Excel gives a row that the file doesn't size, from its
//! content. GridCraft's model leaves such a row's size at `None` ("default: rows auto-fit to
//! content") until an edit in it runs GridCraft's own fit, so a file's rows with large or
//! wrapped text would show at the default height.
//!
//! # Which rows
//!
//! A row with a stored size keeps it exactly: a custom height (`customHeight`), the automatic
//! height Excel saved in the file (`ht` without `customHeight`, Excel's own measurement with the
//! real font), or the height GridCraft's fit stored after an edit. Only rows without one are
//! measured here. Hidden rows stay hidden; their measured height is the size they show at when
//! unhidden.
//!
//! # The measure (an approximation of Excel's, in GridCraft's 1/96-inch model unit)
//!
//! A row is as tall as its tallest non-empty cell, and never below the sheet's default height or
//! above Excel's 409.5 points. Cells inside a merge of more than one cell, and cells in hidden
//! columns, don't count (Excel's fit skips merges).
//!
//! - **One line** of a font is `ceil(s × m) + 2` pixels, `s` the font size in pixels (points ×
//!   4/3) and `m` the face's line spacing (Windows ascent plus descent over the em, from the
//!   faces' `OS/2` tables; Calibri's for faces not in [`LINE_EM`]). Calibri 11 gives 20 px
//!   (15 pt) and Arial 10 gives 17 px (12.75 pt), Excel's default heights for those fonts.
//! - **Wrapped text** (a text value in a cell that wraps) is one line per line it breaks into:
//!   words fill the column's width less its padding (`2 × ceil(d / 4) + 1` pixels, `d` the
//!   Normal font's digit width) and indent (9 px per level at `d` = 7), and a word wider than
//!   that breaks between characters. Each character is measured in digits of its own font, with
//!   patch 0010's per-face digit widths ([`digit_px`], a copy of `tables::max_digit_px`, which
//!   GridCraft doesn't export): a digit is 1, `i` or `.` 0.5, `m` or `W` 1.52, an East Asian wide
//!   character a full em, and so on ([`char_digits`]). Explicit line breaks always start a new
//!   line. Numbers, booleans and errors never wrap, as in Excel.
//! - **Rotated text** is as tall as its rotated extent: `w × |sin a| + l × |cos a|` with `w` the
//!   width of its longest line plus 4 px of margin and `l` one line. Vertical (stacked) text is
//!   one line per character of its longest line.
//! - Text without wrap is one line, line breaks included (Excel shows them only when it wraps).
//!
//! # Cache
//!
//! [`AutoRows`] keeps the measured heights per sheet and the sheet version they were measured
//! on. After an edit, a sheet whose columns, default height, merges and styles are unchanged
//! measures again only the rows `CellStore::diff` lists (it skips the 64-row bands both versions
//! still share); anything else measures the sheet again.
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use gridcraft_core::{CellRef, MAX_COLS, RangeRef, Value};
use gridcraft_model::{Font, Sheet, Style, StyleId, Workbook};

use crate::locale::SheetLocale;
use crate::numfmt;

/// Excel's tallest row, 409.5 points, in the model unit.
pub const MAX_HEIGHT: f32 = 546.0;
/// Rows measured one by one before a sheet is measured whole instead (bounds the cache).
const MAX_SINGLE_ROWS: usize = 50_000;

/// Digit advance widths in em of common faces, from their `hmtx` tables: a copy of GridCraft's
/// `tables::DIGIT_EM` (Senko patch 0010), which GridCraft doesn't export. Others use Calibri's.
const DIGIT_EM: [(&str, f64); 10] = [
    ("calibri", 1038.0 / 2048.0),
    ("arial", 1139.0 / 2048.0),
    ("helvetica", 1139.0 / 2048.0),
    ("liberation sans", 1139.0 / 2048.0),
    ("arimo", 1139.0 / 2048.0),
    ("times new roman", 1024.0 / 2048.0),
    ("courier new", 1229.0 / 2048.0),
    ("verdana", 1302.0 / 2048.0),
    ("tahoma", 1118.0 / 2048.0),
    ("georgia", 1257.0 / 2048.0),
];

/// Line spacing in em of the same faces: `usWinAscent + usWinDescent` over the em, from their
/// `OS/2` tables. Others use Calibri's.
const LINE_EM: [(&str, f64); 10] = [
    ("calibri", 2500.0 / 2048.0),
    ("arial", 2288.0 / 2048.0),
    ("helvetica", 2288.0 / 2048.0),
    ("liberation sans", 2288.0 / 2048.0),
    ("arimo", 2288.0 / 2048.0),
    ("times new roman", 2268.0 / 2048.0),
    ("courier new", 2320.0 / 2048.0),
    ("verdana", 2489.0 / 2048.0),
    ("tahoma", 2472.0 / 2048.0),
    ("georgia", 2327.0 / 2048.0),
];

fn face(table: &[(&str, f64); 10], font: &Font) -> f64 {
    let name = font.name.to_ascii_lowercase();
    table.iter().find(|(f, _)| name == *f).map_or(table[0].1, |(_, em)| *em)
}

/// A font's size in pixels at 96 dpi (11 points when the file gives none that works).
fn size_px(font: &Font) -> f64 {
    let size = if font.size.is_finite() && font.size > 0.0 { f64::from(font.size) } else { 11.0 };
    size * 96.0 / 72.0
}

/// The maximum digit width in pixels of `font`, as patch 0010 measures it: the face's digit
/// advance at the font's pixel size, rounded.
pub fn digit_px(font: &Font) -> f64 {
    (face(&DIGIT_EM, font) * size_px(font)).round().clamp(1.0, 64.0)
}

/// One line of `font`, in pixels: its line spacing rounded up, plus 2 px.
pub fn line_px(font: &Font) -> f32 {
    ((face(&LINE_EM, font) * size_px(font)).ceil() + 2.0) as f32
}

/// A character's width in digits of its font (GridCraft's `approx_text_width` classes, divided by
/// the digit's 0.56 em), or `None` for an East Asian wide character, which is a full em.
fn char_digits(c: char) -> Option<f64> {
    Some(match c {
        'i' | 'l' | 'j' | '\'' | '.' | ',' | ':' | ';' | '!' | '|' => 0.5,
        'f' | 't' | 'r' | 'I' | ' ' | '(' | ')' | '-' => 0.68,
        'm' | 'w' | 'M' | 'W' => 1.52,
        c if c.is_ascii_uppercase() => 1.16,
        c if c.is_ascii_digit() => 1.0,
        c if c.is_ascii() => 0.93,
        c if wide(c) => return None,
        _ => 1.0,
    })
}

/// East Asian wide and full-width characters, and emoji.
fn wide(c: char) -> bool {
    matches!(u32::from(c),
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xA000..=0xA4CF
        | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x1F300..=0x1F64F
        | 0x1F900..=0x1F9FF | 0x20000..=0x3FFFD)
}

/// How a font measures text: a digit's width and an em, in pixels.
struct Measure {
    digit: f64,
    em: f64,
    bold: f64,
}

impl Measure {
    fn of(font: &Font) -> Measure {
        Measure { digit: digit_px(font), em: size_px(font), bold: if font.bold { 1.07 } else { 1.0 } }
    }
    fn char(&self, c: char) -> f64 {
        char_digits(c).map_or(self.em, |d| d * self.digit) * self.bold
    }
    fn text(&self, text: &str) -> f64 {
        text.chars().map(|c| self.char(c)).sum()
    }
}

/// The width of one line of `text` in points, in the face `family` at `size` points (the same
/// approximation as the row heights: digit widths per face, character classes). Charts measure
/// their labels with it.
pub fn text_points(text: &str, family: &str, size: f32, bold: bool) -> f32 {
    let font = Font { name: family.to_string(), size, bold, ..Font::default() };
    (Measure::of(&font).text(text) * 0.75) as f32
}

/// How many lines `text` takes in `width` pixels: words fill each line, a word wider than the
/// line breaks between characters, and a line break always starts a new line.
pub fn wrapped_lines(text: &str, width: f64, font: &Font) -> u32 {
    let m = Measure::of(font);
    let width = width.max(1.0);
    let space = m.char(' ');
    let mut lines = 0u32;
    for paragraph in text.split('\n') {
        let paragraph = paragraph.strip_suffix('\r').unwrap_or(paragraph);
        let mut count = 1u32;
        let mut used = 0.0f64;
        for word in paragraph.split(' ') {
            let w = m.text(word);
            let gap = if used > 0.0 { space } else { 0.0 };
            if used + gap + w <= width {
                used += gap + w;
                continue;
            }
            if used > 0.0 {
                count += 1;
                used = 0.0;
            }
            if w <= width {
                used = w;
                continue;
            }
            // A word wider than the line: as many characters as fit on each line.
            for c in word.chars() {
                let cw = m.char(c);
                if used > 0.0 && used + cw > width {
                    count += 1;
                    used = 0.0;
                }
                used += cw;
            }
        }
        lines = lines.saturating_add(count);
    }
    lines.max(1)
}

/// What a style needs to know about a cell: a fixed height (one line, no wrap, no rotation), or
/// that the cell's text must be measured.
#[derive(Clone, Copy)]
enum Need {
    Line(f32),
    Measure,
}

fn need(style: &Style) -> Need {
    let a = &style.align;
    if !a.wrap && a.rotation == 0 { Need::Line(line_px(&style.font)) } else { Need::Measure }
}

/// The merges of more than one cell that cover a row, for rows asked in ascending order (an
/// earlier row starts the sweep again). Sorted once, the first time a cell needs the check, so a
/// sheet whose cells never outgrow the default height never pays for its merges.
#[derive(Default)]
struct Merges {
    /// Merges of more than one cell, by first row; `None` until first needed.
    by_start: Option<Vec<RangeRef>>,
    next: usize,
    active: Vec<RangeRef>,
    row: Option<u32>,
}

impl Merges {
    fn covers(&mut self, sheet: &Sheet, at: CellRef) -> bool {
        let by_start = self.by_start.get_or_insert_with(|| {
            let mut merges: Vec<RangeRef> = sheet.merges.iter().filter(|m| !m.is_single()).copied().collect();
            merges.sort_by_key(|m| m.start.row);
            merges
        });
        if self.row.is_some_and(|r| at.row < r) {
            self.next = 0;
            self.active.clear();
        }
        if self.row != Some(at.row) {
            while let Some(m) = by_start.get(self.next).filter(|m| m.start.row <= at.row) {
                self.active.push(*m);
                self.next += 1;
            }
            self.active.retain(|m| m.end.row >= at.row);
            self.row = Some(at.row);
        }
        self.active.iter().any(|m| m.contains(at))
    }
}

/// Measures rows of one sheet. Per style, whether a cell needs measuring is worked out once.
struct Measurer<'a> {
    wb: &'a Workbook,
    sheet: &'a Sheet,
    /// The Normal font's digit, for column padding and indents.
    normal_digit: f64,
    needs: HashMap<StyleId, Need>,
    merges: Merges,
}

impl<'a> Measurer<'a> {
    fn new(wb: &'a Workbook, sheet: &'a Sheet) -> Measurer<'a> {
        Measurer {
            wb,
            sheet,
            normal_digit: digit_px(&wb.styles.get(StyleId::DEFAULT).font),
            needs: HashMap::new(),
            merges: Merges::default(),
        }
    }

    /// One cell's height, or `None` when it doesn't count. Rows must come in ascending order
    /// (see [`Merges`]).
    fn cell(&mut self, at: CellRef, cell: &gridcraft_model::Cell) -> Option<f32> {
        if cell.value.is_empty() && cell.formula.is_none() {
            return None;
        }
        let style = self.wb.styles.get(cell.style);
        let need = *self.needs.entry(cell.style).or_insert_with(|| need(style));
        if let Need::Line(h) = need
            && h <= self.sheet.default_row_height
        {
            return None;
        }
        // Excel's fit skips merged cells and the content of hidden columns: checked before any
        // text is measured.
        if self.sheet.is_col_hidden(at.col) || self.merges.covers(self.sheet, at) {
            return None;
        }
        match need {
            Need::Line(h) => Some(h),
            Need::Measure => self.measure(at.col, style, &cell.value),
        }
    }

    /// A wrapped or rotated cell's height.
    fn measure(&self, col: u32, style: &Style, value: &Value) -> Option<f32> {
        let font = &style.font;
        let line = line_px(font);
        let a = &style.align;
        let text = match value {
            Value::Text(t) => t.to_string(),
            Value::Empty => return None,
            _ if a.rotation == 0 => return Some(line),
            other => numfmt::format(other, &style.num_fmt.0, self.wb.date_system, &SheetLocale::en_us()).text,
        };
        if a.rotation == 255 {
            let chars = text.split('\n').map(|l| l.chars().count()).max().unwrap_or(1).max(1);
            return Some(line * chars as f32);
        }
        if a.rotation != 0 {
            let m = Measure::of(font);
            let width = text.split('\n').map(|l| m.text(l)).fold(0.0, f64::max) + 4.0;
            let angle = f64::from(a.rotation.clamp(-90, 90)).to_radians();
            return Some((width * angle.sin().abs() + f64::from(line) * angle.cos().abs()).ceil() as f32);
        }
        // Wrapped text.
        let d = self.normal_digit;
        let padding = 2.0 * (d / 4.0).ceil() + 1.0;
        let indent = f64::from(a.indent) * 9.0 * d / 7.0;
        let width = f64::from(self.sheet.col_width(col)) - padding - indent;
        Some(line * wrapped_lines(&text, width, font) as f32)
    }

    /// A row's automatic height: its tallest counting cell, at least the default, at most
    /// [`MAX_HEIGHT`].
    fn row(&mut self, row: u32) -> f32 {
        let sheet = self.sheet;
        let mut height = sheet.default_row_height;
        for (col, cell) in sheet.cells.row(row, 0, MAX_COLS - 1) {
            if let Some(h) = self.cell(CellRef::new(row, col), cell) {
                height = height.max(h);
            }
        }
        height.min(MAX_HEIGHT.max(sheet.default_row_height))
    }

    /// Every row whose automatic height isn't the default, rows with a stored size included: a
    /// stored size can go away without any cell changing (auto-fit, an undone row height), and
    /// the readers leave stored rows out themselves.
    fn sheet(&mut self) -> BTreeMap<u32, f32> {
        let sheet = self.sheet;
        let default = sheet.default_row_height;
        let mut out = BTreeMap::new();
        let mut current: Option<(u32, f32)> = None;
        for (at, cell) in sheet.cells.iter() {
            // A new row: the one before it is done.
            if current.is_some_and(|(row, _)| row != at.row)
                && let Some((row, h)) = current.take()
                && h != default
            {
                out.insert(row, h);
            }
            let (_, h) = current.get_or_insert((at.row, default));
            if let Some(cell_h) = self.cell(at, cell) {
                *h = h.max(cell_h).min(MAX_HEIGHT.max(default));
            }
        }
        if let Some((row, h)) = current
            && h != default
        {
            out.insert(row, h);
        }
        out
    }
}

/// Whether the file or an edit stored this row's size (custom or automatic).
fn stored(sheet: &Sheet, row: u32) -> bool {
    sheet.rows.get(&row).is_some_and(|i| i.size.is_some())
}

/// What a sheet's measurements depend on besides its cells. The style table only grows (an edit
/// interns new styles, never changes an id's style), so of the styles only the Normal one, which
/// sets the padding, is compared.
#[derive(Clone, PartialEq)]
struct Basis {
    normal: Style,
    default_height: f32,
    cols: BTreeMap<u32, gridcraft_model::LineInfo>,
    merges: Vec<gridcraft_core::RangeRef>,
}

impl Basis {
    fn of(wb: &Workbook, sheet: &Sheet) -> Basis {
        Basis {
            normal: wb.styles.get(StyleId::DEFAULT).clone(),
            default_height: sheet.default_row_height,
            cols: sheet.cols.clone(),
            merges: sheet.merges.clone(),
        }
    }
}

/// One sheet's measured rows, for one version of it.
struct Measured {
    sheet: Arc<Sheet>,
    basis: Basis,
    /// Rows measured one at a time (default heights included).
    rows: HashMap<u32, f32>,
    /// The whole sheet, once measured: rows whose height isn't the default.
    all: Option<BTreeMap<u32, f32>>,
}

/// The automatic heights of each sheet of one workbook, kept between calls (see the module doc).
#[derive(Default)]
pub struct AutoRows {
    /// By sheet index; checked against the sheet's current version before use.
    sheets: HashMap<usize, Measured>,
}

impl AutoRows {
    /// The cache for sheet `index`, brought up to the sheet's current version.
    fn current(&mut self, wb: &Workbook, index: usize) -> Option<&mut Measured> {
        let sheet = wb.sheets.get(index)?;
        let basis_now = || Basis::of(wb, sheet);
        match self.sheets.get_mut(&index) {
            Some(m) if Arc::ptr_eq(&m.sheet, sheet) => {}
            Some(m) => {
                let basis = basis_now();
                if basis == m.basis {
                    // Same columns, merges and styles: only the rows whose cells changed.
                    let mut changed: Vec<u32> = m.sheet.cells.diff(&sheet.cells).into_iter().map(|c| c.row).collect();
                    changed.sort_unstable();
                    changed.dedup();
                    let mut measurer = Measurer::new(wb, sheet);
                    for row in changed {
                        m.rows.remove(&row);
                        if let Some(all) = m.all.as_mut() {
                            let h = measurer.row(row);
                            if h == sheet.default_row_height {
                                all.remove(&row)
                            } else {
                                all.insert(row, h)
                            };
                        }
                    }
                } else {
                    m.basis = basis;
                    m.rows.clear();
                    m.all = None;
                }
                m.sheet = Arc::clone(sheet);
            }
            None => {
                self.sheets.insert(index, Measured { sheet: Arc::clone(sheet), basis: basis_now(), rows: HashMap::new(), all: None });
            }
        }
        self.sheets.get_mut(&index)
    }

    /// Automatic heights (model unit) of the rows `first..=last` of sheet `index` that have no
    /// stored size and aren't the default height.
    pub fn rows(&mut self, wb: &Workbook, index: usize, first: u32, last: u32) -> BTreeMap<u32, f32> {
        let Some(sheet) = wb.sheets.get(index) else { return BTreeMap::new() };
        let Some(m) = self.current(wb, index) else { return BTreeMap::new() };
        let default = sheet.default_row_height;
        if m.all.is_none() && m.rows.len() + (last - first) as usize >= MAX_SINGLE_ROWS {
            m.all = Some(Measurer::new(wb, sheet).sheet());
            m.rows.clear();
        }
        if let Some(all) = &m.all {
            return all.range(first..=last).filter(|(row, _)| !stored(sheet, **row)).map(|(r, h)| (*r, *h)).collect();
        }
        let mut measurer = Measurer::new(wb, sheet);
        let mut out = BTreeMap::new();
        // Only rows that hold cells can differ from the default.
        let rows: Vec<u32> = sheet
            .cells
            .iter_range(gridcraft_core::RangeRef::new(CellRef::new(first, 0), CellRef::new(last, MAX_COLS - 1)))
            .map(|(at, _)| at.row)
            .fold(Vec::new(), |mut v, r| {
                if v.last() != Some(&r) {
                    v.push(r);
                }
                v
            });
        for row in rows {
            if stored(sheet, row) {
                continue;
            }
            let h = *m.rows.entry(row).or_insert_with(|| measurer.row(row));
            if h != default {
                out.insert(row, h);
            }
        }
        out
    }

    /// Automatic heights of every row of sheet `index` without a stored size that isn't the
    /// default height.
    pub fn sheet(&mut self, wb: &Workbook, index: usize) -> BTreeMap<u32, f32> {
        let Some(sheet) = wb.sheets.get(index) else { return BTreeMap::new() };
        let Some(m) = self.current(wb, index) else { return BTreeMap::new() };
        if m.all.is_none() {
            m.all = Some(Measurer::new(wb, sheet).sheet());
            m.rows.clear();
        }
        m.all.as_ref().map(|all| all.iter().filter(|(row, _)| !stored(sheet, **row)).map(|(r, h)| (*r, *h)).collect()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn font(name: &str, size: f32, bold: bool) -> Font {
        Font { name: name.into(), size, bold, ..Font::default() }
    }

    #[test]
    fn one_line_is_excels_default_height_for_common_normal_fonts() {
        // 20 px = 15 pt, 17 px = 12.75 pt, 25 px = 18.75 pt, 35 px = 26.25 pt (Excel's own).
        assert_eq!(line_px(&font("Calibri", 11.0, false)), 20.0);
        assert_eq!(line_px(&font("Arial", 10.0, false)), 17.0);
        assert_eq!(line_px(&font("Calibri", 14.0, false)), 25.0);
        assert_eq!(line_px(&font("Calibri", 20.0, false)), 35.0);
        assert_eq!(line_px(&font("Aptos Narrow", 11.0, false)), 20.0, "Calibri's spacing");
    }

    #[test]
    fn digits_match_patch_0010() {
        for (name, size, px) in
            [("Calibri", 11.0, 7.0), ("Aptos Narrow", 11.0, 7.0), ("Arial", 10.0, 7.0), ("Arial", 12.0, 9.0), ("Calibri", 14.0, 9.0)]
        {
            assert_eq!(digit_px(&font(name, size, false)), px, "{name} {size}");
        }
    }

    #[test]
    fn text_wraps_by_words_then_characters() {
        let calibri = font("Calibri", 11.0, false);
        assert_eq!(wrapped_lines("short", 59.0, &calibri), 1);
        // "abc" is 3 × 0.93 digits (19.5 px) and a space 0.68 (4.8 px): two words to 59 px.
        assert_eq!(wrapped_lines("abc abc abc abc", 59.0, &calibri), 2);
        // "word" holds a wide `w` (1.52 digits): 28.4 px, so two and a space don't fit.
        assert_eq!(wrapped_lines("word word word word", 59.0, &calibri), 4);
        assert_eq!(wrapped_lines("one\ntwo\nthree", 59.0, &calibri), 3);
        // A long word breaks between characters: 30 digits in 59 px is about 4 lines of 8.
        assert_eq!(wrapped_lines(&"0".repeat(30), 59.0, &calibri), 4);
        // Wide characters take a full em (14.67 px): 4 to a 59 px line.
        assert_eq!(wrapped_lines("日本語のテキスト", 59.0, &calibri), 2);
        assert_eq!(wrapped_lines("", 59.0, &calibri), 1);
    }
}
