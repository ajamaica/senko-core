//! Mobile safety limits, checked before GridCraft parses anything.
//!
//! GridCraft's own caps (1 GiB per package, 512 MiB per part, 200,000 entries) are desktop-sized.
//! These bound what they count, and the measurements behind each number are in the design spec,
//! §5.2. They don't guarantee a memory bound: GridCraft copies data in places the counts don't
//! see, listed in §5.2 as residual risks. Each check reads the bytes the way GridCraft would: the
//! same routing as `io::open_bytes`, the same part names as `package::normalize`, the same XML
//! reader and settings, and the same text decoding.
use std::cell::Cell;
use std::io::{Cursor, Read};

use gridcraft_engine::io::FileKind;
use senko_zip_envelope::{Limits, Measured, Refusal};
pub use senko_zip_envelope::{is_zip, normalize};

use crate::{Error, ErrorCode, Reason, Result};

mod charts;
mod sheets;
mod text;
pub mod xls;
mod xml;

pub use charts::{EditAs, Marker, Placement, SkippedChart, skipped_charts};

pub use text::{check_text, check_text_with_cap};

/// Largest file the host may pass in, compressed or not.
pub const MAX_INPUT_BYTES: usize = 128 << 20;
/// Largest uncompressed part (the Docs "Package" rule). Never the only guard: it is above
/// [`MAX_TOTAL_BYTES`], so any part it refuses is over the total too.
pub const MAX_PART_BYTES: u64 = 256 << 20;
/// Largest workbook once uncompressed and decoded: a package's declared part sizes plus the
/// UTF-8 copy GridCraft makes of each UTF-16 part, or another input's decoded text length.
/// GridCraft holds one long text at about 6 times its size while it parses it.
pub const MAX_TOTAL_BYTES: u64 = 48 << 20;
/// Most zip entries in one package.
pub const MAX_ENTRIES: usize = 10_000;
/// Highest compression ratio for an entry bigger than [`RATIO_FLOOR`].
pub const MAX_RATIO: u64 = 1_000;
pub const RATIO_FLOOR: u64 = 1 << 20;
/// Most cells in a workbook (2^20, one full Excel column).
pub const MAX_CELLS: u64 = 1_048_576;
/// Most XML elements plus attributes in a package. GridCraft keeps every element of a part it
/// doesn't stream (about 111 bytes each, 72 per attribute), so 2^21 peaks near 240 MB.
pub const MAX_XML_NODES: u64 = 1 << 21;
/// Longest formula, in characters (Excel's own limit), counted as the formula shows: without
/// the `_xlfn.` and similar prefixes files add (`gridcraft_formula::display_chars`, Senko patch
/// 0010). GridCraft's parser applies the same limit. Printing and adjusting an 8,192-character
/// chain recurse: up to 3 MiB of stack in a release build and 10 MiB in a debug build, so call
/// GridCraft on a thread with at least 16 MiB.
pub const MAX_FORMULA_LENGTH: u64 = 8_192;
/// Most formula characters in a workbook, plus 8 per formula, a shared formula's followers
/// charged at their master's length. GridCraft keeps about 70 bytes per character. Edits can
/// add up past it (about 81,000 filled-down `=A2*B2`), so saves are checked against it too
/// (`SheetsWorkbook::save_as`, spec §5.2).
pub const MAX_FORMULA_UNITS: u64 = 1 << 20;
/// Longest file name in the open envelope, in UTF-8 bytes.
pub const MAX_NAME_BYTES: usize = 240;

const CFB_SIGNATURE: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

/// The whole open path: the name, the pre-parse checks, GridCraft's reader, then the cell cap.
pub fn open(name: &str, bytes: &[u8]) -> Result<(gridcraft_model::Workbook, Vec<String>)> {
    check_name(name)?;
    check_input(name, bytes)?;
    let (wb, warnings) = gridcraft_engine::io::open_bytes_as_stored(name, bytes).map_err(|e| classify_open_error(name, bytes, e))?;
    check_cells(&wb)?;
    Ok((wb, warnings))
}

/// What GridCraft's `open_bytes` would do with the input.
enum Route {
    /// A zip package: XLSX, XLSM, ODS or XLSB.
    Package,
    /// CSV or TSV text (GridCraft's fallback for anything else).
    Text { tab: bool },
    /// A compound file that isn't an `.xls` workbook: an encrypted workbook or another legacy
    /// binary, which GridCraft refuses itself.
    Compound,
    /// GridCraft's JSON debug format.
    Json,
}

fn route(name: &str, bytes: &[u8]) -> Route {
    if bytes.starts_with(&CFB_SIGNATURE) {
        return Route::Compound;
    }
    // A package only by its first bytes or its extension, as GridCraft reads one. Bytes before an
    // archive in a file with a package extension are still checked here, and refused.
    if is_zip(bytes) || has_package_extension(name) {
        return Route::Package;
    }
    match FileKind::from_path(name) {
        Some(FileKind::Json) => Route::Json,
        Some(FileKind::Tsv) => Route::Text { tab: true },
        _ => Route::Text { tab: false },
    }
}

/// `.xlsx`, `.xlsm`, `.xltx`, `.xltm`, `.ods` and `.xlsb`: the names GridCraft reads as a package
/// whatever the first bytes are.
fn has_package_extension(name: &str) -> bool {
    matches!(FileKind::from_path(name), Some(FileKind::Xlsx | FileKind::Ods | FileKind::Xlsb))
}

/// An Excel 97-2003 workbook: a compound file GridCraft reads with its `.xls` reader (it has a
/// `Workbook` or `Book` stream), whatever its name. Text named `.xls` or `.xlt` (a TSV or HTML
/// export) is not one: GridCraft reads it as CSV, and so does the policy.
pub fn is_xls(bytes: &[u8]) -> bool {
    bytes.starts_with(&CFB_SIGNATURE) && gridcraft_xlsx::sniff(bytes) == gridcraft_xlsx::Format::Xls
}

/// Runs every pre-parse check that applies to the input's route.
pub fn check_input(name: &str, bytes: &[u8]) -> Result<()> {
    if bytes.len() > MAX_INPUT_BYTES {
        return Err(
            Error::limit(format!("Files over {} MiB can't be opened on this device.", MAX_INPUT_BYTES >> 20)).because(Reason::InputSize)
        );
    }
    match route(name, bytes) {
        Route::Package => check_package(bytes),
        Route::Text { tab } => check_text(bytes, if tab { b"\t" } else { b",;\t" }),
        Route::Compound if bytes.len() as u64 > MAX_TOTAL_BYTES => Err(too_big()),
        // An .xls workbook: the BIFF pre-scan bounds what GridCraft's reader builds (spec §5.2).
        Route::Compound if is_xls(bytes) => xls::check_xls(bytes),
        Route::Compound => Ok(()),
        Route::Json => Err(Error::new(ErrorCode::Unsupported, "Senko doesn't open GridCraft's JSON files.").because(Reason::Format)),
    }
}

/// Largest `docProps/app.xml` read to find the program that saved a package. GridCraft's own is a
/// few hundred bytes; a bigger one (Excel lists every sheet) is not read, which counts as unknown.
const MAX_APP_PROPERTIES_BYTES: u64 = 1 << 20;

/// The `Application` of a package's `docProps/app.xml`, as written: the program that last saved
/// it. `None` when the part is missing, too big, unreadable or has no such element. The package
/// was checked when it was opened ([`open`]); the part is still read with its declared size
/// capped, and never more bytes than that.
pub fn saved_by(bytes: &[u8]) -> Option<String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    let index = (0..zip.len()).find(|&i| zip.name_for_index(i).is_some_and(|n| normalize(n) == "docprops/app.xml"))?;
    let entry = zip.by_index(index).ok()?;
    if entry.size() > MAX_APP_PROPERTIES_BYTES {
        return None;
    }
    xml::child_text(entry.take(MAX_APP_PROPERTIES_BYTES), b"Application").ok().flatten()
}

fn too_big() -> Error {
    Error::limit(format!("The workbook is larger than {} MiB once uncompressed.", MAX_TOTAL_BYTES >> 20)).because(Reason::TotalSize)
}

fn too_long() -> Error {
    Error::limit(format!("A formula is longer than {MAX_FORMULA_LENGTH} characters.")).because(Reason::FormulaLength)
}

/// The archive's own records first, before the zip crate reads its directory: the one valid end
/// record, where the archive starts and the entry count. Then names and declared sizes, every
/// entry inflated through the XML scan (which also proves its declared size), and last the
/// workbook's sheet targets.
pub fn check_package(bytes: &[u8]) -> Result<()> {
    let limits = Limits {
        max_entries: MAX_ENTRIES,
        max_part: MAX_PART_BYTES,
        max_total: MAX_TOTAL_BYTES,
        max_ratio: MAX_RATIO,
        ratio_floor: RATIO_FLOOR,
    };
    let senko_zip_envelope::Package { mut zip, parts, total } = senko_zip_envelope::open(bytes, &limits).map_err(refused)?;
    let damaged = |e: zip::result::ZipError| refused(Refusal::Damaged(e.to_string()));
    let mut totals = Totals::default();
    let mut buffer = vec![0u8; 64 * 1024];
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(damaged)?;
        let declared = entry.size();
        let read = Cell::new(0);
        let scanned = xml::scan_part(Measured { inner: &mut entry, read: &read, declared }, &mut |part| totals.check(part, total));
        let part = match scanned {
            Ok(part) => part,
            Err(xml::ScanStop::Refused(error)) => return Err(error),
            Err(xml::ScanStop::Read(_)) if read.get() > declared => return Err(refused(Refusal::More)),
            Err(xml::ScanStop::Read(e)) => return Err(refused(Refusal::Unreadable(e.to_string()))),
        };
        // The scan may stop early (an XML error); the rest of the entry still has to match.
        senko_zip_envelope::finish(&mut entry, &read, declared, &mut buffer).map_err(refused)?;
        totals.add(&part);
    }
    sheets::check_sheet_targets(&mut zip, &parts)
}

/// A zip check's refusal in Sheets' words, marked with the check that made it.
fn refused(refusal: Refusal) -> Error {
    let declared = |message: String| Error::broken(message).because(Reason::DeclaredSize);
    match refusal {
        Refusal::EndRecord(message) => Error::broken(message).because(Reason::EndRecord),
        Refusal::Offset => Error::broken("The archive doesn't start at the beginning of the file.").because(Reason::Offset),
        Refusal::Entries => Error::limit(format!("The package has more than {MAX_ENTRIES} entries.")).because(Reason::Entries),
        Refusal::Duplicate(message) => Error::broken(message).because(Reason::Duplicate),
        Refusal::Damaged(e) => Error::broken(format!("The zip archive is damaged: {e}")).because(Reason::EndRecord),
        Refusal::PartSize => Error::limit(format!("A part is larger than {} MiB.", MAX_PART_BYTES >> 20)).because(Reason::PartSize),
        Refusal::TotalSize => too_big(),
        Refusal::Ratio => Error::limit("A part is compressed too tightly to be safe to open.").because(Reason::Ratio),
        Refusal::More => declared("A part holds more bytes than the archive records.".into()),
        Refusal::Fewer => declared("A part holds fewer bytes than the archive records.".into()),
        Refusal::Unreadable(e) => declared(format!("A part can't be read: {e}")),
    }
}

/// Package-wide totals of the per-part scans.
#[derive(Default)]
struct Totals {
    cells: u64,
    nodes: u64,
    formula_units: u64,
    utf8_copies: u64,
}

impl Totals {
    fn check(&self, part: &xml::PartCounts, declared_total: u64) -> Result<()> {
        if self.cells + part.cells > MAX_CELLS {
            return Err(Error::limit(format!("The workbook has more than {MAX_CELLS} cells.")).because(Reason::Cells));
        }
        if self.nodes + part.nodes > MAX_XML_NODES {
            return Err(
                Error::limit(format!("The workbook has more than {MAX_XML_NODES} XML elements and attributes.")).because(Reason::Elements)
            );
        }
        if self.formula_units + part.formula_units > MAX_FORMULA_UNITS {
            return Err(Error::limit("The workbook has more formulas than this device can hold.").because(Reason::Formulas));
        }
        if declared_total + self.utf8_copies + part.utf8_copy > MAX_TOTAL_BYTES {
            return Err(too_big());
        }
        Ok(())
    }

    fn add(&mut self, part: &xml::PartCounts) {
        self.cells += part.cells;
        self.nodes += part.nodes;
        self.formula_units += part.formula_units;
        self.utf8_copies += part.utf8_copy;
    }
}

/// Checked after parsing, for anything the pre-parse counts missed.
pub fn check_cells(wb: &gridcraft_model::Workbook) -> Result<()> {
    let cells: u64 = wb.sheets.iter().map(|s| s.cells.len() as u64).sum();
    if cells > MAX_CELLS {
        return Err(Error::limit(format!("The workbook has more than {MAX_CELLS} cells.")).because(Reason::ParsedCells));
    }
    Ok(())
}

/// Turns a GridCraft open error into a Senko code, using GridCraft's own sniffing, and its own
/// size refusals (`IoError::TooLarge`) into `limit`.
pub fn classify_open_error(name: &str, bytes: &[u8], error: impl std::fmt::Display) -> Error {
    let message = error.to_string();
    let detail = [format!("We can't open '{name}': "), format!("We can't import '{name}': ")]
        .iter()
        .find_map(|prefix| message.strip_prefix(prefix.as_str()))
        .unwrap_or(&message);
    if detail.starts_with("the file is too large: ") {
        return Error::new(ErrorCode::Limit, message.clone()).because(Reason::ReaderLimit);
    }
    let code = match gridcraft_xlsx::sniff(bytes) {
        gridcraft_xlsx::Format::Encrypted => ErrorCode::Encrypted,
        gridcraft_xlsx::Format::LegacyBinary => ErrorCode::Unsupported,
        _ => ErrorCode::Unreadable,
    };
    Error::new(code, message).because(Reason::Reader)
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

    fn scan(bytes: &[u8]) -> xml::PartCounts {
        xml::scan_chunks(&[bytes])
    }

    fn one_by_one(bytes: &[u8]) -> xml::PartCounts {
        xml::scan_chunks(&bytes.chunks(1).collect::<Vec<_>>())
    }

    #[test]
    fn the_scan_counts_cells_and_nodes_across_chunks() {
        let xml = b"<row><c r=\"A1\"/><x:c r=\"B1\"><v>1</v></x:c><col/><c>";
        let s = xml::scan_chunks(&[&xml[..20], &xml[20..]]);
        assert_eq!((s.cells, s.nodes), (3, 8));
        assert_eq!(one_by_one(xml), s);
    }

    #[test]
    fn a_cell_is_any_element_whose_local_name_is_c() {
        let long_prefix = [b"<".as_slice(), "é".repeat(40).as_bytes(), b":c/>"].concat();
        for cell in [&b"<c/>"[..], b"<c>", b"<c\n r='1'>", b"<x:c/>", b"<a:b:c/>", b"<p\"x>\":c>", &long_prefix] {
            assert_eq!(scan(cell).cells, 1, "{}", String::from_utf8_lossy(cell));
        }
        for other in [
            &b"</c>"[..],
            b"<cc/>",
            b"<C/>",
            b"<c/x>",
            b"<p:/c>",
            b"<?c?>",
            b"c",
            b"<c:>",
            b"<!-- <c/> -->",
            b"<![CDATA[<c/>]]>",
            b"<p\"x:c>",
        ] {
            assert_eq!(scan(other).cells, 0, "{}", String::from_utf8_lossy(other));
        }
    }

    #[test]
    fn nodes_are_elements_and_attributes_without_namespace_declarations() {
        let s = scan(b"<?xml version=\"1.0\"?><a xmlns=\"u\" xmlns:p=\"v\" b=\"1\" p:c='2'><!-- <x/> --><d/></a>");
        assert_eq!(s.nodes, 4);
    }

    #[test]
    fn utf16_parts_are_read_as_gridcraft_decodes_them() {
        let xml = "<row><c r=\"A1\"/><é:c/>\u{1F600}</row>";
        let le: Vec<u8> = xml.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let be: Vec<u8> = xml.encode_utf16().flat_map(u16::to_be_bytes).collect();
        for bytes in [[&[0xFF, 0xFE][..], &le].concat(), [&[0xFE, 0xFF][..], &be].concat(), le.clone(), be.clone()] {
            for s in [scan(&bytes), one_by_one(&bytes), xml::scan_chunks(&[&bytes[..3], &bytes[3..]])] {
                assert_eq!((s.cells, s.nodes, s.utf8_copy), (2, 4, xml.len() as u64));
            }
        }
        assert_eq!(scan(xml.as_bytes()).utf8_copy, 0);
    }

    #[test]
    fn formulas_are_measured_by_their_text() {
        let s = scan(b"<sheetData><c><f>SUM(A1:A2)</f></c><c><f t=\"shared\" si=\"0\" ref=\"A1:A3\">B1*2</f></c><c><f t=\"shared\" si=\"0\"/></c></sheetData>");
        assert_eq!(s.formula_units, (10 + 8) + (4 + 8) + (4 + 8));
        // GridCraft joins a formula's text around comments and child elements.
        let split =
            [b"<f>".as_slice(), &b"1+".repeat(2_000), b"<!---->", &b"1+".repeat(2_000), b"<x/>", &b"1+".repeat(200), b"1</f>"].concat();
        let refused = xml::scan_part(split.as_slice(), &mut |_| Ok(()));
        assert!(matches!(refused, Err(xml::ScanStop::Refused(e)) if e.reason == Some(Reason::FormulaLength)));
        let cfvo = [b"<cfvo type=\"formula\" val=\"".as_slice(), &b"1".repeat(8_193), b"\"/>"].concat();
        assert!(matches!(xml::scan_part(cfvo.as_slice(), &mut |_| Ok(())), Err(xml::ScanStop::Refused(_))));
        let at_limit = [b"<definedName>".as_slice(), &b"1".repeat(8_192), b"</definedName>"].concat();
        assert_eq!(scan(&at_limit).formula_units, 8_192 + 8);
    }

    #[test]
    fn names_are_normalized_like_gridcraft() {
        assert_eq!(normalize("\\xl\\Styles.XML"), "xl/styles.xml");
        assert_eq!(normalize("/xl/styles.xml"), normalize("xl/styles.xml"));
    }

    #[test]
    fn csv_counts_match_gridcraft() {
        // Each sample with its widest line and its lines: every delimiter and line break ends a
        // field, empty or not. The stored cells must equal GridCraft's.
        let samples: [(&[u8], u64, u64); 9] = [
            (b"a,b,c\n1,,3\n", 3, 2),
            (b"\"a,b\",\"c\nd\",\"e\"\"f\"\r\n,,\r\n\"\"\n", 3, 3),
            (b"x\ry\r\nz\n\n\nlast", 1, 6),
            (b"a\"b,\"c\"d,\"\"\"\"", 3, 1),
            (b"\xEF\xBB\xBFa,b\n", 2, 1),
            (b"caf\xE9,\x80,\x93x\n", 3, 1),
            (b"\"open,quote\nnever,closed", 1, 1),
            (b"", 0, 0),
            (b",\n,", 2, 2),
        ];
        for (bytes, widest, lines) in samples {
            let opts = gridcraft_xlsx::CsvOptions { delimiter: b',', ..Default::default() };
            let wb = gridcraft_xlsx::read_csv(bytes, &opts).expect("csv");
            let cells: u64 = wb.sheets.iter().map(|s| s.cells.len() as u64).sum();
            let counted = text::text_counts(bytes, b",", u64::MAX);
            assert_eq!(counted, vec![text::TextCounts { cells, widest, lines }], "{}", String::from_utf8_lossy(bytes));
        }
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain("a,b\n\"c,d\"\n".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(text::text_counts(&utf16, b",", u64::MAX), vec![text::TextCounts { cells: 3, widest: 2, lines: 2 }]);
        assert_eq!(text::decoded_len(&utf16), 10);
    }

    #[test]
    fn gridcraft_size_refusals_are_limits() {
        let too_large = classify_open_error("a.ods", b"", "We can't import 'a.ods': the file is too large: ODS exceeds worksheet height");
        assert_eq!((too_large.code, too_large.reason), (ErrorCode::Limit, Some(Reason::ReaderLimit)));
        let name = "the file is too large: x.xlsx";
        let other = classify_open_error(name, b"", format!("We can't open '{name}': the file is not a valid zip package: no"));
        assert_eq!((other.code, other.reason), (ErrorCode::Unreadable, Some(Reason::Reader)));
    }

    #[test]
    fn names_are_checked() {
        assert!(check_name("Budget.xlsx").is_ok());
        assert_eq!(check_name("").unwrap_err().code, ErrorCode::Invalid);
        assert_eq!(check_name("a/b.xlsx").unwrap_err().reason, Some(Reason::Name));
        assert_eq!(check_name(&"é".repeat(121)).unwrap_err().code, ErrorCode::Invalid);
    }
}
