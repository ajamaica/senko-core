//! What a document's markup holds, counted before WordCraft reads it: XML elements, the text
//! between them, and the paragraphs, runs and table cells WordCraft lays out. WordCraft's memory
//! grows with each (D1a measured, in the peak of opening a document and laying it out, about 130
//! bytes per byte of text, 3.8 KB per paragraph, 1.8 KB per run and 8 KB per table cell beyond
//! its paragraph; reading builds about 0.5 KB per element), so the caps in [`super`] bound them
//! rather than only the package's bytes. [`Counts::units`] weighs them into one measure.
//!
//! Each part that holds markup (its first bytes, after a byte-order mark and white space, are
//! `<`) is read once through quick-xml, the reader WordCraft uses, with its settings. A part
//! WordCraft would decode from UTF-16 is counted as all text, its bytes as elements' worth too,
//! without decoding it: such parts are rare, and the count only has to be no lower than what
//! WordCraft builds.
use std::io::{BufRead, BufReader, Read};

use quick_xml::Reader;
use quick_xml::events::Event;

/// A document's markup, counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// XML elements (start and empty tags).
    pub elements: u64,
    /// Text between tags, in UTF-8 bytes (an entity or character reference counts as one).
    pub text: u64,
    /// Paragraphs: elements whose local name is `p` or `h` (WordprocessingML, DrawingML and
    /// OpenDocument).
    pub paragraphs: u64,
    /// Runs: `r` or `span`.
    pub runs: u64,
    /// Table cells: `tc` or `table-cell`.
    pub cells: u64,
}

/// What a paragraph, a run and a table cell cost to lay out, in bytes of text (measured: 3.8 KB,
/// 1.8 KB and 8 KB against about 130 bytes per byte of text).
pub const PARAGRAPH_UNITS: u64 = 28;
pub const RUN_UNITS: u64 = 13;
pub const CELL_UNITS: u64 = 60;

impl Counts {
    pub fn add(&mut self, other: Counts) {
        self.elements += other.elements;
        self.text += other.text;
        self.paragraphs += other.paragraphs;
        self.runs += other.runs;
        self.cells += other.cells;
    }

    /// The cost of laying the document out, in bytes of text: its text plus each paragraph, run
    /// and table cell at [`PARAGRAPH_UNITS`], [`RUN_UNITS`] and [`CELL_UNITS`].
    pub fn units(&self) -> u64 {
        self.text + PARAGRAPH_UNITS * self.paragraphs + RUN_UNITS * self.runs + CELL_UNITS * self.cells
    }
}

/// Why a scan stopped early.
pub enum Stop {
    /// A cap refused the part (from `check`).
    Refused(crate::Error),
    /// The part's bytes couldn't be read (a damaged entry, or more bytes than declared).
    Read(std::io::Error),
}

/// Counts one part. `check` runs with the counts so far as they grow, so a cap stops the scan as
/// soon as it is passed. An XML error ends the scan quietly: WordCraft refuses the part at the
/// same point when it reads it, and builds nothing more from it.
pub fn scan(part: impl Read, declared: u64, check: &mut dyn FnMut(Counts) -> crate::Result<()>) -> Result<Counts, Stop> {
    let mut input = BufReader::with_capacity(64 * 1024, part);
    let head = input.fill_buf().map_err(Stop::Read)?;
    if head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) {
        let counts = Counts { elements: declared / 8, text: declared, paragraphs: declared / 8, ..Counts::default() };
        check(counts).map_err(Stop::Refused)?;
        return Ok(counts);
    }
    let start = head.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(head);
    if start.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'<') {
        return Ok(Counts::default());
    }
    let mut reader = Reader::from_reader(input);
    let config = reader.config_mut();
    config.trim_text_start = false;
    config.trim_text_end = false;
    config.expand_empty_elements = false;
    config.check_end_names = false;
    let mut counts = Counts::default();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let event = match reader.read_event_into(&mut buf) {
            Ok(event) => event,
            Err(quick_xml::Error::Io(e)) => return Err(Stop::Read(std::io::Error::new(e.kind(), e.to_string()))),
            Err(_) => break,
        };
        match event {
            Event::Start(e) | Event::Empty(e) => {
                counts.elements += 1;
                match e.local_name().as_ref() {
                    b"p" | b"h" => counts.paragraphs += 1,
                    b"r" | b"span" => counts.runs += 1,
                    b"tc" | b"table-cell" => counts.cells += 1,
                    _ => {}
                }
            }
            Event::Text(t) => counts.text += t.len() as u64,
            Event::CData(t) => counts.text += t.len() as u64,
            Event::GeneralRef(_) => counts.text += 1,
            Event::Eof => break,
            _ => continue,
        }
        check(counts).map_err(Stop::Refused)?;
    }
    Ok(counts)
}

/// The characters a Word document holds, from its FIB, or `None` when the file isn't one
/// WordCraft's `.doc` reader would read that far. The container is opened with the reader
/// WordCraft uses, so every file it reads is counted. A Word 97-2003 document: main text,
/// footnotes, headers, comments, endnotes and text boxes (\[MS-DOC\] 2.5.4 FibRgLw97). A Word 6.0
/// or 95 document: the main text, which is all WordCraft reads of one.
pub fn doc_characters(bytes: &[u8]) -> Option<u64> {
    let file = craft_cfb::CompoundFile::open(bytes).ok()?;
    let stream = file.find("WordDocument").ok()?;
    let mut fib = Vec::with_capacity(0x6C);
    file.copy_stream_range(stream, 0, 0x6C, &mut fib).ok()?;
    let u32_at = |at: usize| fib.get(at..at + 4).map(|b| u64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])));
    match fib.get(0..2)? {
        // Word 6.0/95: ccpText.
        [0xDC, 0xA5] => u32_at(0x34),
        // The Word 97 FIB's fixed shape: FibBase, csw = 14, cslw = 22 before FibRgLw97 at 0x40.
        [0xEC, 0xA5] if fib.get(0x20..0x22)? == [0x0E, 0x00] && fib.get(0x3E..0x40)? == [0x16, 0x00] => {
            // ccpText, ccpFtn, ccpHdd, ccpAtn, ccpEdn, ccpTxbx, ccpHdrTxbx. WordCraft reads a
            // negative count as none.
            [0x4C, 0x50, 0x54, 0x5C, 0x60, 0x64, 0x68].iter().map(|&at| u32_at(at).map(|n| if n > i32::MAX as u64 { 0 } else { n })).sum()
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(xml: &[u8]) -> Counts {
        match scan(xml, xml.len() as u64, &mut |_| Ok(())) {
            Ok(counts) => counts,
            Err(_) => panic!("scan"),
        }
    }

    #[test]
    fn counts_elements_and_text() {
        let xml =
            br#"<?xml version="1.0"?><w:document><w:body><w:p><w:r><w:t>Caf&#233; &amp; t</w:t></w:r></w:p><w:p/></w:body></w:document>"#;
        let counted = Counts { elements: 6, text: 3 + 1 + 1 + 1 + 2, paragraphs: 2, runs: 1, cells: 0 };
        assert_eq!(count(xml), counted, "Caf, &#233;, a space, &amp;, \" t\"");
        assert_eq!(counted.units(), 8 + 2 * PARAGRAPH_UNITS + RUN_UNITS);
        let cells = count(b"<w:tbl><w:tr><w:tc><w:p/></w:tc></w:tr></w:tbl><table:table-cell><text:p><text:span>x</text:span></text:p></table:table-cell>");
        assert_eq!((cells.cells, cells.paragraphs, cells.runs, cells.elements), (2, 2, 1, 7));
        assert_eq!(
            count(b"\xEF\xBB\xBF  <a>xy</a>"),
            Counts { elements: 1, text: 4, ..Counts::default() },
            "white space before the root counts"
        );
        assert_eq!(count(b"\xFF\xD8\xFF\xE0 a JPEG"), Counts::default(), "not markup");
        let utf16 = Counts { elements: 1, text: 10, paragraphs: 1, ..Counts::default() };
        assert_eq!(count(b"\xFF\xFE<\x00a\x00/\x00>\x00"), utf16, "UTF-16 counts all its bytes");
        // An XML error ends the scan with what was counted.
        assert_eq!(count(b"<a>text</a><<<"), Counts { elements: 1, text: 4, ..Counts::default() });
    }

    #[test]
    fn a_cap_stops_the_scan() {
        let xml = b"<a><b/><b/><b/></a>";
        let stopped = scan(&xml[..], xml.len() as u64, &mut |c| if c.elements > 2 { Err(crate::Error::limit("cap")) } else { Ok(()) });
        assert!(matches!(stopped, Err(Stop::Refused(_))));
    }

    #[test]
    fn a_word97_document_counts_its_characters() {
        let file = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../docs/wordcraft/d01-word97.doc")).expect("d01");
        let chars = doc_characters(&file).expect("a Word 97 FIB");
        assert!((100..200).contains(&chars), "{chars}");
        // The same document in the container TextEdit writes, which WordCraft reads too.
        let file = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../docs/wordcraft/d03-textedit.doc")).expect("d03");
        assert_eq!(doc_characters(&file), Some(chars));
        assert_eq!(doc_characters(b"not a compound file"), None);
    }
}
