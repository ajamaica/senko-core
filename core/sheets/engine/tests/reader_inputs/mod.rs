//! Inputs shared by the reader tests (`reader.rs`, `reader_patches.rs`): the generated reader
//! workbooks and variants of them that Senko refuses before GridCraft, built here by editing parts.
#![allow(dead_code)]
use crate::support;

/// `xlsx` with each part's text passed through `edit(name, text)`.
pub fn edited(xlsx: &[u8], edit: impl Fn(&str, String) -> String) -> Vec<u8> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(xlsx)).expect("zip");
    let mut out = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).expect("entry");
        let name = entry.name().to_string();
        let mut body = String::new();
        std::io::Read::read_to_string(&mut entry, &mut body).expect("text");
        out.start_file(name.as_str(), zip::write::SimpleFileOptions::default()).expect("start");
        std::io::Write::write_all(&mut out, edit(&name, body).as_bytes()).expect("write");
    }
    out.finish().expect("finish").into_inner()
}

/// r01 with both `<sheet>` elements on the first sheet's relationship (Senko refuses this before
/// GridCraft; GridCraft itself reads it).
pub fn r01_one_sheet_part() -> Vec<u8> {
    edited(&support::read("reader/r01-shared-parts.xlsx"), |name, text| {
        if name == "xl/workbook.xml" { text.replace(r#"r:id="rId2""#, r#"r:id="rId1""#) } else { text }
    })
}

/// `r01_one_sheet_part` with a row past the grid's last row and a rule type GridCraft doesn't
/// read: each sheet read warns about both.
pub fn r01_one_sheet_part_with_warnings() -> Vec<u8> {
    edited(&r01_one_sheet_part(), |name, text| {
        if name == "xl/worksheets/sheet1.xml" {
            text.replace("</sheetData>", r#"<row r="1048577"><c r="A1048577"><v>1</v></c></row></sheetData>"#).replace(
                "<drawing ",
                r#"<conditionalFormatting sqref="A1"><cfRule type="futureKind" priority="9"/></conditionalFormatting><drawing "#,
            )
        } else {
            text
        }
    })
}

/// `r01_one_sheet_part_with_warnings` with the first sheet named like the rule type in one of
/// the warnings, `futureKind`.
pub fn r01_sheet_named_like_a_warning_word() -> Vec<u8> {
    edited(&r01_one_sheet_part_with_warnings(), |name, text| {
        if name == "xl/workbook.xml" { text.replace(r#"<sheet name="One""#, r#"<sheet name="futureKind""#) } else { text }
    })
}

/// The CSV text of `csv_fields_are_read_as_before`.
pub const FIELDS_CSV: &str = "a,,\"\",b\n,,\n\"x,y\",,3\n,,,\nlast,";
