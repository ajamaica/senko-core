//! One pass over a package part with the XML reader GridCraft uses: quick-xml, with GridCraft's
//! settings (`xml::parse_streaming`: end names unchecked, unmatched end tags allowed, dangling
//! `&` allowed, text untrimmed) and its UTF-16 handling (`xml::to_utf8`). It counts what
//! GridCraft would build without building it. Every part is scanned, whatever its name, since
//! GridCraft reaches parts through relationships.
use std::cell::Cell;
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read};

use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

use super::{MAX_FORMULA_LENGTH, too_long};
use crate::Error;

/// GridCraft's `xml::MAX_DEPTH`: it refuses a part nested deeper, so the scan stops there.
const MAX_DEPTH: usize = 256;

/// Elements whose text GridCraft's reader parses as a formula at the pinned commit: cell and
/// chart formulas (`f`), conditional formats (`formula`), validations (`formula1`, `formula2`),
/// table columns and defined names. A `cfvo` element's `val` attribute is one too.
const FORMULA_ELEMENTS: [&[u8]; 7] =
    [b"f", b"formula", b"formula1", b"formula2", b"totalsRowFormula", b"calculatedColumnFormula", b"definedName"];

/// Longest formula text read at all, in characters, as GridCraft's parser reads it: files spell
/// some functions longer than they show (`_xlfn.` prefixes). Within it, the formula as it shows
/// must fit [`MAX_FORMULA_LENGTH`] (`gridcraft_formula::display_chars`, Senko patch 0008).
const MAX_FORMULA_TEXT: u64 = 8 * MAX_FORMULA_LENGTH;

/// Whether a formula's text is over the limit as it shows.
fn too_long_shown(text: &str, chars: u64) -> bool {
    chars > MAX_FORMULA_TEXT || (chars > MAX_FORMULA_LENGTH && gridcraft_formula::display_chars(text) as u64 > MAX_FORMULA_LENGTH)
}

/// What a formula costs beyond its characters, in characters: GridCraft keeps about 550 bytes
/// per formula plus about 70 per character.
pub(super) const FORMULA_OVERHEAD: u64 = 8;

/// What one part holds, as GridCraft's reader would see it.
#[derive(Default, Debug, PartialEq)]
pub(super) struct PartCounts {
    /// Elements whose local name is `c` (a cell in a worksheet).
    pub cells: u64,
    /// Elements plus attributes (not namespace declarations): what GridCraft keeps per element.
    pub nodes: u64,
    /// Formula characters plus [`FORMULA_OVERHEAD`] per formula, where a shared formula's
    /// follower costs its master's length (GridCraft copies the master's tree into each one).
    pub formula_units: u64,
    /// The UTF-8 copy GridCraft makes of a UTF-16 part.
    pub utf8_copy: u64,
}

/// Why a scan stopped.
pub(super) enum ScanStop {
    /// A cap refused the part (from `check`, or a formula over [`MAX_FORMULA_LENGTH`]).
    Refused(Error),
    /// The part's bytes couldn't be read (a damaged entry, or more bytes than declared).
    Read(io::Error),
}

struct Frame {
    formula: bool,
    /// For a shared cell formula, its `si` (when it parses as GridCraft parses it).
    shared: Option<Option<u32>>,
    chars: u64,
    /// A formula's text, for its shown length (see [`too_long_shown`]).
    text: String,
}

/// A part's bytes as GridCraft decodes them: a UTF-8 BOM skipped, and UTF-16 (by its BOM, or by
/// the zero bytes of its first characters) turned into UTF-8, counted in `produced`. The flag says
/// whether the part was UTF-16.
fn decoded<'a, R: Read + 'a>(mut part: R, produced: &'a Cell<u64>) -> io::Result<(Box<dyn BufRead + 'a>, bool)> {
    let mut head = [0u8; 4];
    let mut len = 0;
    while len < 4 {
        match part.read(&mut head[len..])? {
            0 => break,
            n => len += n,
        }
    }
    let head = &head[..len];
    let (utf16, skip) = match head {
        [0xEF, 0xBB, 0xBF, ..] => (None, 3),
        [0xFF, 0xFE, ..] => (Some(false), 2),
        [0xFE, 0xFF, ..] => (Some(true), 2),
        [a, 0, _, 0] if *a != 0 => (Some(false), 0),
        [0, b, 0, _] if *b != 0 => (Some(true), 0),
        _ => (None, 0),
    };
    let rest = io::Cursor::new(head[skip..].to_vec()).chain(part);
    Ok(match utf16 {
        None => (Box::new(BufReader::new(rest)), false),
        Some(big_endian) => {
            let reader = Utf16ToUtf8 { inner: rest, big_endian, odd: None, high: None, out: Vec::new(), at: 0, done: false, produced };
            (Box::new(BufReader::new(reader)), true)
        }
    })
}

/// A quick-xml reader with GridCraft's settings.
fn reader<B: BufRead>(input: B) -> Reader<B> {
    let mut reader = Reader::from_reader(input);
    let cfg = reader.config_mut();
    cfg.check_end_names = false;
    cfg.allow_unmatched_ends = true;
    cfg.allow_dangling_amp = true;
    cfg.trim_text_start = false;
    cfg.trim_text_end = false;
    reader
}

/// Scans one part. `check` runs after every event with the counts so far, so a cap stops the scan
/// as soon as it is passed. An XML error ends the scan quietly: GridCraft refuses the part at the
/// same point if it reads it, and builds nothing from it if it doesn't.
pub(super) fn scan_part<R: Read>(part: R, check: &mut dyn FnMut(&PartCounts) -> crate::Result<()>) -> Result<PartCounts, ScanStop> {
    let produced = Cell::new(0);
    let (input, utf16) = decoded(part, &produced).map_err(ScanStop::Read)?;
    let mut counts = PartCounts::default();
    events(input, utf16.then_some(&produced), &mut counts, check)?;
    Ok(counts)
}

/// One element as GridCraft's DOM keeps it: its local name, and its attributes by local name
/// (namespace declarations left out) with their values unescaped.
pub(super) struct Element {
    pub name: Vec<u8>,
    pub attributes: Vec<(Vec<u8>, String)>,
}

impl Element {
    /// GridCraft's `El::attr`: the first attribute with the local name.
    pub fn attr(&self, key: &[u8]) -> Option<&str> {
        self.attributes.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

/// Streams a part's root element and its descendants down to `max_depth` (the root is 0) to
/// `visit`, in document order, without keeping them. Returns false when GridCraft's parser would
/// refuse the part: an XML error, or nesting deeper than it allows.
pub(super) fn visit_elements<R: Read>(part: R, max_depth: usize, visit: &mut dyn FnMut(usize, &Element)) -> io::Result<bool> {
    let produced = Cell::new(0);
    let (input, _) = decoded(part, &produced)?;
    let mut reader = reader(input);
    let mut depth = 0;
    let mut buf = Vec::new();
    loop {
        let event = match reader.read_event_into(&mut buf) {
            Ok(event) => event,
            Err(quick_xml::Error::Io(e)) => return Err(io::Error::new(e.kind(), e.to_string())),
            Err(_) => return Ok(false),
        };
        match &event {
            Event::Start(e) | Event::Empty(e) => {
                if depth >= MAX_DEPTH {
                    return Ok(false);
                }
                if depth <= max_depth {
                    let attributes = e
                        .attributes()
                        .with_checks(false)
                        .flatten()
                        .filter(|a| a.key.as_ref() != b"xmlns" && !a.key.as_ref().starts_with(b"xmlns:"))
                        .map(|a| (local(a.key.as_ref()).to_vec(), value(&a)))
                        .collect();
                    visit(depth, &Element { name: local(e.name().as_ref()).to_vec(), attributes });
                }
                if matches!(event, Event::Start(_)) {
                    depth += 1;
                } else if depth == 0 {
                    return Ok(true);
                }
            }
            Event::End(_) if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    return Ok(true);
                }
            }
            Event::Eof => return Ok(true),
            _ => {}
        }
        buf.clear();
    }
}

/// An element kept whole, as GridCraft's DOM keeps it: local name, attributes by local name, its
/// own text (character references kept as `&`), and its child elements.
pub(super) struct Node {
    pub name: Vec<u8>,
    pub attributes: Vec<(Vec<u8>, String)>,
    pub text: String,
    pub children: Vec<Node>,
}

impl Node {
    pub fn attr(&self, key: &[u8]) -> Option<&str> {
        self.attributes.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
    pub fn child(&self, name: &[u8]) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }
    /// Every descendant, depth first, in document order.
    pub fn descendants(&self) -> Vec<&Node> {
        let mut out = Vec::new();
        let mut stack: Vec<&Node> = self.children.iter().rev().collect();
        while let Some(n) = stack.pop() {
            out.push(n);
            stack.extend(n.children.iter().rev());
        }
        out
    }
}

/// A part as a tree, or `None` when GridCraft's parser would refuse it or it holds more than
/// `max_nodes` elements (the caller then treats it as unread). Used only for small parts read
/// after the open checks passed (drawings with an unsupported chart).
pub(super) fn tree<R: Read>(part: R, max_nodes: usize) -> io::Result<Option<Node>> {
    let produced = Cell::new(0);
    let (input, _) = decoded(part, &produced)?;
    let mut reader = reader(input);
    let mut stack: Vec<Node> = Vec::new();
    let mut nodes = 0usize;
    let mut buf = Vec::new();
    let element = |e: &BytesStart<'_>| Node {
        name: local(e.name().as_ref()).to_vec(),
        attributes: e
            .attributes()
            .with_checks(false)
            .flatten()
            .filter(|a| a.key.as_ref() != b"xmlns" && !a.key.as_ref().starts_with(b"xmlns:"))
            .map(|a| (local(a.key.as_ref()).to_vec(), value(&a)))
            .collect(),
        text: String::new(),
        children: Vec::new(),
    };
    loop {
        let event = match reader.read_event_into(&mut buf) {
            Ok(event) => event,
            Err(quick_xml::Error::Io(e)) => return Err(io::Error::new(e.kind(), e.to_string())),
            Err(_) => return Ok(None),
        };
        match &event {
            Event::Start(e) | Event::Empty(e) => {
                nodes += 1;
                if stack.len() >= MAX_DEPTH || nodes > max_nodes {
                    return Ok(None);
                }
                let node = element(e);
                if matches!(event, Event::Start(_)) {
                    stack.push(node);
                } else if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                } else {
                    return Ok(Some(node));
                }
            }
            Event::Text(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&String::from_utf8_lossy(t));
                }
            }
            Event::CData(t) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&String::from_utf8_lossy(t));
                }
            }
            Event::GeneralRef(_) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push('&');
                }
            }
            Event::End(_) => {
                let Some(done) = stack.pop() else { continue };
                match stack.last_mut() {
                    Some(parent) => parent.children.push(done),
                    None => return Ok(Some(done)),
                }
            }
            Event::Eof => return Ok(None),
            _ => {}
        }
        buf.clear();
    }
}

/// The text of the first child of the root element with the local name `child` (`None` when the
/// part has none, or GridCraft's parser would refuse it). A part nested deeper than the child is
/// not read further. A character reference inside the text is kept as a `&`, so it never reads as
/// the plain text it spells.
pub(super) fn child_text<R: Read>(part: R, child: &[u8]) -> io::Result<Option<String>> {
    let produced = Cell::new(0);
    let (input, _) = decoded(part, &produced)?;
    let mut reader = reader(input);
    let mut depth = 0;
    let mut inside = false;
    let mut text = String::new();
    let mut buf = Vec::new();
    loop {
        let event = match reader.read_event_into(&mut buf) {
            Ok(event) => event,
            Err(quick_xml::Error::Io(e)) => return Err(io::Error::new(e.kind(), e.to_string())),
            Err(_) => return Ok(None),
        };
        match &event {
            Event::Start(e) => {
                if depth >= MAX_DEPTH {
                    return Ok(None);
                }
                if depth == 1 && !inside && local(e.name().as_ref()) == child {
                    inside = true;
                }
                depth += 1;
            }
            Event::Empty(e) if depth == 1 && local(e.name().as_ref()) == child => return Ok(Some(String::new())),
            Event::Text(t) if inside && depth == 2 => text.push_str(&String::from_utf8_lossy(t)),
            Event::CData(t) if inside && depth == 2 => text.push_str(&String::from_utf8_lossy(t)),
            Event::GeneralRef(_) if inside && depth == 2 => text.push('&'),
            Event::End(_) if depth > 0 => {
                depth -= 1;
                if inside && depth == 1 {
                    return Ok(Some(text));
                }
            }
            Event::Eof => return Ok(None),
            _ => {}
        }
        buf.clear();
    }
}

fn events<B: BufRead>(
    input: B,
    produced: Option<&Cell<u64>>,
    counts: &mut PartCounts,
    check: &mut dyn FnMut(&PartCounts) -> crate::Result<()>,
) -> Result<(), ScanStop> {
    let mut reader = reader(input);
    let mut stack: Vec<Frame> = Vec::new();
    let mut masters: HashMap<u32, u64> = HashMap::new();
    let mut buf = Vec::new();
    loop {
        let event = match reader.read_event_into(&mut buf) {
            Ok(event) => event,
            Err(quick_xml::Error::Io(e)) => return Err(ScanStop::Read(io::Error::new(e.kind(), e.to_string()))),
            Err(_) => break,
        };
        match event {
            Event::Start(e) => {
                if stack.len() >= MAX_DEPTH {
                    break;
                }
                let frame = open(&e, counts)?;
                stack.push(frame);
            }
            Event::Empty(e) => {
                let frame = open(&e, counts)?;
                close(frame, &mut masters, counts)?;
            }
            Event::End(_) => {
                if let Some(frame) = stack.pop() {
                    close(frame, &mut masters, counts)?;
                }
            }
            Event::Text(t) => add(stack.last_mut(), chars(&t), &String::from_utf8_lossy(&t))?,
            Event::CData(t) => add(stack.last_mut(), chars(&t), &String::from_utf8_lossy(&t))?,
            Event::GeneralRef(r) => {
                let resolved = match (r.resolve_char_ref(), &*r) {
                    (Ok(Some(c)), _) => Some(c),
                    (_, b"amp") => Some('&'),
                    (_, b"lt") => Some('<'),
                    (_, b"gt") => Some('>'),
                    (_, b"quot") => Some('"'),
                    (_, b"apos") => Some('\''),
                    _ => None,
                };
                match resolved {
                    Some(c) => add(stack.last_mut(), 1, c.encode_utf8(&mut [0; 4]))?,
                    None => add(stack.last_mut(), r.len() as u64 + 2, &format!("&{};", String::from_utf8_lossy(&r)))?,
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
        if let Some(produced) = produced {
            counts.utf8_copy = produced.get();
        }
        check(counts).map_err(ScanStop::Refused)?;
    }
    // GridCraft closes what is still open at the end of a part.
    while let Some(frame) = stack.pop() {
        close(frame, &mut masters, counts)?;
    }
    if let Some(produced) = produced {
        counts.utf8_copy = produced.get();
    }
    check(counts).map_err(ScanStop::Refused)
}

/// GridCraft's `xml::local`: the name after the last `:`.
fn local(name: &[u8]) -> &[u8] {
    name.iter().rposition(|&b| b == b':').map_or(name, |i| &name[i + 1..])
}

/// UTF-8 characters in raw text (bytes that don't continue a character).
fn chars(text: &[u8]) -> u64 {
    text.iter().filter(|&&b| b & 0xC0 != 0x80).count() as u64
}

fn value(attribute: &quick_xml::events::attributes::Attribute<'_>) -> String {
    match attribute.normalized_value(XmlVersion::Explicit1_0) {
        Ok(v) => v.into_owned(),
        Err(_) => String::from_utf8_lossy(&attribute.value).into_owned(),
    }
}

/// An element start: one node per element and attribute (as GridCraft's `start_el` keeps them).
fn open(e: &BytesStart<'_>, counts: &mut PartCounts) -> Result<Frame, ScanStop> {
    let qname = e.name();
    let name = local(qname.as_ref());
    counts.nodes += 1;
    if name == b"c" {
        counts.cells += 1;
    }
    let is_f = name == b"f";
    let (mut kind, mut si) = (None, None);
    for attribute in e.attributes().with_checks(false).flatten() {
        let key = attribute.key.as_ref();
        if key == b"xmlns" || key.starts_with(b"xmlns:") {
            continue;
        }
        counts.nodes += 1;
        let key = local(key);
        // GridCraft's `El::attr` takes the first attribute with the name.
        if is_f && key == b"t" && kind.is_none() {
            kind = Some(value(&attribute));
        } else if is_f && key == b"si" && si.is_none() {
            si = Some(value(&attribute).trim().parse::<u32>().ok());
        } else if name == b"cfvo" && key == b"val" {
            let text = value(&attribute);
            let length = text.chars().count() as u64;
            if too_long_shown(&text, length) {
                return Err(ScanStop::Refused(too_long()));
            }
            counts.formula_units += length + FORMULA_OVERHEAD;
        }
    }
    let shared = (kind.as_deref() == Some("shared")).then(|| si.flatten());
    Ok(Frame { formula: FORMULA_ELEMENTS.contains(&name), shared, chars: 0, text: String::new() })
}

fn add(frame: Option<&mut Frame>, chars: u64, text: &str) -> Result<(), ScanStop> {
    if let Some(frame) = frame {
        frame.chars += chars;
        if frame.formula {
            if frame.chars > MAX_FORMULA_TEXT {
                return Err(ScanStop::Refused(too_long()));
            }
            frame.text.push_str(text);
        }
    }
    Ok(())
}

/// An element end. A shared follower (`t="shared"` with no text) gets its master's tree in
/// GridCraft; the scan charges the longest text seen for that `si`, an upper bound whether the
/// element turns out to be a master or a follower.
fn close(frame: Frame, masters: &mut HashMap<u32, u64>, counts: &mut PartCounts) -> Result<(), ScanStop> {
    if !frame.formula {
        return Ok(());
    }
    if too_long_shown(&frame.text, frame.chars) {
        return Err(ScanStop::Refused(too_long()));
    }
    let cost = match frame.shared {
        Some(Some(si)) => {
            let master = masters.entry(si).or_insert(0);
            *master = (*master).max(frame.chars);
            *master
        }
        _ => frame.chars,
    };
    if cost > 0 {
        counts.formula_units += cost + FORMULA_OVERHEAD;
    }
    Ok(())
}

/// GridCraft's UTF-16 decoding (`char::decode_utf16`, U+FFFD for a lone surrogate, an odd last
/// byte dropped), streamed, counting the UTF-8 it produces.
struct Utf16ToUtf8<'a, R> {
    inner: R,
    big_endian: bool,
    odd: Option<u8>,
    high: Option<u16>,
    out: Vec<u8>,
    at: usize,
    done: bool,
    produced: &'a Cell<u64>,
}

impl<R: Read> Utf16ToUtf8<'_, R> {
    fn push(&mut self, c: char) {
        let mut utf8 = [0u8; 4];
        let s = c.encode_utf8(&mut utf8);
        self.out.extend_from_slice(s.as_bytes());
        self.produced.set(self.produced.get() + s.len() as u64);
    }

    fn unit(&mut self, unit: u16) {
        match unit {
            0xD800..=0xDBFF => {
                if self.high.replace(unit).is_some() {
                    self.push('\u{FFFD}');
                }
            }
            0xDC00..=0xDFFF => match self.high.take() {
                Some(high) => {
                    let c = 0x10000 + ((u32::from(high) - 0xD800) << 10) + (u32::from(unit) - 0xDC00);
                    self.push(char::from_u32(c).unwrap_or('\u{FFFD}'));
                }
                None => self.push('\u{FFFD}'),
            },
            _ => {
                if self.high.take().is_some() {
                    self.push('\u{FFFD}');
                }
                self.push(char::from_u32(u32::from(unit)).unwrap_or('\u{FFFD}'));
            }
        }
    }
}

impl<R: Read> Read for Utf16ToUtf8<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.at == self.out.len() {
            if self.done {
                return Ok(0);
            }
            self.out.clear();
            self.at = 0;
            let mut raw = [0u8; 8192];
            let n = self.inner.read(&mut raw)?;
            if n == 0 {
                if self.high.take().is_some() {
                    self.push('\u{FFFD}');
                }
                self.done = true;
                continue;
            }
            let mut bytes = &raw[..n];
            if let Some(first) = self.odd.take() {
                let unit = if self.big_endian { u16::from_be_bytes([first, bytes[0]]) } else { u16::from_le_bytes([first, bytes[0]]) };
                self.unit(unit);
                bytes = &bytes[1..];
            }
            let mut pairs = bytes.chunks_exact(2);
            for pair in &mut pairs {
                let unit = if self.big_endian { u16::from_be_bytes([pair[0], pair[1]]) } else { u16::from_le_bytes([pair[0], pair[1]]) };
                self.unit(unit);
            }
            self.odd = pairs.remainder().first().copied();
        }
        let n = buf.len().min(self.out.len() - self.at);
        buf[..n].copy_from_slice(&self.out[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// Scans bytes delivered in the given chunks, with no caps (for tests).
#[cfg(test)]
pub(super) fn scan_chunks(chunks: &[&[u8]]) -> PartCounts {
    struct Chunks<'a>(Vec<&'a [u8]>);
    impl Read for Chunks<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let Some(chunk) = self.0.first_mut() else { return Ok(0) };
            let n = buf.len().min(chunk.len());
            buf[..n].copy_from_slice(&chunk[..n]);
            *chunk = &chunk[n..];
            if chunk.is_empty() {
                self.0.remove(0);
            }
            Ok(n)
        }
    }
    match scan_part(Chunks(chunks.to_vec()), &mut |_| Ok(())) {
        Ok(counts) => counts,
        Err(ScanStop::Refused(e)) => panic!("refused: {e}"),
        Err(ScanStop::Read(e)) => panic!("read: {e}"),
    }
}
