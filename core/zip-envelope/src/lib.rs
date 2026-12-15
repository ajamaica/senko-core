//! The zip checks Sheets and Docs run before their engine reads a package (design §5.2).
//!
//! An engine's zip reader (the `zip` crate, as GridCraft and WordCraft use it) trusts the archive's
//! directory: it falls back to an earlier end record when the last one fails it, reads bytes
//! before the archive, keeps one entry per exact name, and believes the sizes the directory
//! declares until it inflates. [`open`] reads the archive's own records first, strictly, and
//! refuses anything the reader would read differently from the checks: more than one valid end
//! record, bytes before the archive, a directory that disagrees with its end record, more
//! entries than [`Limits::max_entries`], two names for one part, a part or a total over the size
//! limits, and a part compressed too tightly. [`Measured`] and [`finish`] then prove, while an
//! engine's own scan inflates each entry, that it holds exactly the bytes it declares.
//!
//! The checks report a [`Refusal`]; each engine turns it into its own error, with its own words
//! for the limits.
#![forbid(unsafe_code)]
use std::cell::Cell;
use std::collections::HashMap;
use std::io::{Cursor, Read};

/// A package opened by [`open`]: the archive, each normalized part name's entry index, and the
/// declared uncompressed total.
pub struct Package<'a> {
    pub zip: zip::ZipArchive<Cursor<&'a [u8]>>,
    pub parts: HashMap<String, usize>,
    pub total: u64,
}

/// Sizes a package must stay within.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Most entries, from the end record.
    pub max_entries: usize,
    /// Largest declared uncompressed part.
    pub max_part: u64,
    /// Largest declared uncompressed total.
    pub max_total: u64,
    /// Highest compression ratio for a part over [`Limits::ratio_floor`] bytes.
    pub max_ratio: u64,
    pub ratio_floor: u64,
}

/// Why [`open`] or [`finish`] refused a package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No valid end record, more than one, data after it, a split archive, inconsistent ZIP64
    /// records, or a directory that disagrees with it. Broken.
    EndRecord(&'static str),
    /// The archive doesn't start at the first byte. Broken.
    Offset,
    /// More entries than [`Limits::max_entries`]. A limit.
    Entries,
    /// Two entries name the same part (exactly, or after [`normalize`]). Broken. Holds the
    /// message.
    Duplicate(String),
    /// The zip crate can't read the archive or an entry. Broken. Holds its error.
    Damaged(String),
    /// A part declares more than [`Limits::max_part`]. A limit.
    PartSize,
    /// More than [`Limits::max_total`] declared in total. A limit.
    TotalSize,
    /// A part over [`Limits::ratio_floor`] compressed more than [`Limits::max_ratio`]:1. A limit.
    Ratio,
    /// A part holds more bytes than declared. Broken.
    More,
    /// A part holds fewer bytes than declared. Broken.
    Fewer,
    /// A part can't be inflated. Broken. Holds the error.
    Unreadable(String),
}

/// Every zip signature GridCraft's sniffer accepts as a package.
pub fn is_zip(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") || bytes.starts_with(b"PK\x07\x08")
}

/// A part name's key: `\` as `/`, no leading `/`, ASCII lower case. It is GridCraft's
/// `package::normalize`; WordCraft trims the leading `/` and falls back to ASCII case when it
/// looks a part up, so two names equal under this key are one part to both.
pub fn normalize(name: &str) -> String {
    name.replace('\\', "/").trim_start_matches('/').to_ascii_lowercase()
}

/// The archive's own records first, before the zip crate reads its directory: the one valid end
/// record, where the archive starts and the entry count. Then the zip crate's directory must be
/// the same one, with no two names for one part, and with declared sizes within `limits`. The
/// entries aren't inflated: an engine's scan does that, through [`Measured`] and [`finish`].
pub fn open<'a>(bytes: &'a [u8], limits: &Limits) -> Result<Package<'a>, Refusal> {
    let end = EndRecord::find(bytes)?;
    if end.entries > limits.max_entries as u64 {
        return Err(Refusal::Entries);
    }
    end.walk_directory(bytes)?;
    let damaged = |e: zip::result::ZipError| Refusal::Damaged(e.to_string());
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(damaged)?;
    if zip.offset() != 0 {
        return Err(Refusal::Offset);
    }
    if zip.central_directory_start() != end.directory_offset {
        return Err(Refusal::EndRecord("The zip crate reads another end record than this one."));
    }
    // The zip crate keeps one entry per exact name, so an exact duplicate shows up as fewer
    // entries than the directory lists.
    if zip.len() as u64 != end.entries {
        return Err(Refusal::Duplicate("Two entries in the archive have the same name.".into()));
    }
    let mut parts = HashMap::new();
    for i in 0..zip.len() {
        let name = zip.name_for_index(i).unwrap_or("");
        if parts.insert(normalize(name), i).is_some() {
            return Err(Refusal::Duplicate(format!("Two entries name the part '{name}'.")));
        }
    }
    let mut total: u64 = 0;
    for i in 0..zip.len() {
        let entry = zip.by_index_raw(i).map_err(damaged)?;
        let size = entry.size();
        if size > limits.max_part {
            return Err(Refusal::PartSize);
        }
        total = total.saturating_add(size);
        if total > limits.max_total {
            return Err(Refusal::TotalSize);
        }
        if size > limits.ratio_floor && size / entry.compressed_size().max(1) > limits.max_ratio {
            return Err(Refusal::Ratio);
        }
    }
    Ok(Package { zip, parts, total })
}

/// Counts a part's bytes as they are read, and stops at one byte more than its declared size.
pub struct Measured<'a, R> {
    pub inner: &'a mut R,
    pub read: &'a Cell<u64>,
    pub declared: u64,
}

impl<R: Read> Read for Measured<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read.set(self.read.get() + n as u64);
        if self.read.get() > self.declared {
            return Err(std::io::Error::other("more bytes than declared"));
        }
        Ok(n)
    }
}

/// After a scan through [`Measured`] stopped (at the end, or early on an error of its own),
/// reads the rest of the entry and checks that it held exactly `declared` bytes.
pub fn finish(entry: &mut impl Read, read: &Cell<u64>, declared: u64, buffer: &mut [u8]) -> Result<(), Refusal> {
    loop {
        let n = entry.read(buffer).map_err(|e| Refusal::Unreadable(e.to_string()))?;
        if n == 0 {
            break;
        }
        read.set(read.get() + n as u64);
        if read.get() > declared {
            return Err(Refusal::More);
        }
    }
    if read.get() != declared {
        return Err(Refusal::Fewer);
    }
    Ok(())
}

/// Inflates entry `index` without keeping it, through [`Measured`] and [`finish`]: for an
/// engine that only needs every part's size proven.
pub fn inflate(zip: &mut zip::ZipArchive<Cursor<&[u8]>>, index: usize, buffer: &mut [u8]) -> Result<(), Refusal> {
    let mut entry = zip.by_index(index).map_err(|e| Refusal::Damaged(e.to_string()))?;
    let declared = entry.size();
    let read = Cell::new(0);
    let mut measured = Measured { inner: &mut entry, read: &read, declared };
    loop {
        match measured.read(buffer) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) if read.get() > declared => return Err(Refusal::More),
            Err(e) => return Err(Refusal::Unreadable(e.to_string())),
        }
    }
    finish(&mut entry, &read, declared, buffer)
}

fn le(bytes: &[u8], at: u64, width: usize) -> Option<u64> {
    let at = usize::try_from(at).ok()?;
    let field = bytes.get(at..at.checked_add(width)?)?;
    Some(field.iter().rev().fold(0u64, |n, &b| (n << 8) | u64::from(b)))
}

/// The directory's entry count, size and offset in the end record at `at`, through the ZIP64
/// locator and record when the classic fields defer to them. `None` when they can't be read.
fn directory_fields(bytes: &[u8], at: u64) -> Option<(u64, u64, u64)> {
    le(bytes, at.checked_add(20)?, 2)?;
    let (entries, size, offset) = (le(bytes, at + 10, 2)?, le(bytes, at + 12, 4)?, le(bytes, at + 16, 4)?);
    if entries != 0xFFFF && size != 0xFFFF_FFFF && offset != 0xFFFF_FFFF {
        return Some((entries, size, offset));
    }
    let locator = at.checked_sub(20).filter(|&l| le(bytes, l, 4) == Some(0x0706_4B50))?;
    let record = le(bytes, locator + 8, 8)?;
    if le(bytes, record, 4) != Some(0x0606_4B50) {
        return None;
    }
    Some((le(bytes, record.checked_add(32)?, 8)?, le(bytes, record.checked_add(40)?, 8)?, le(bytes, record.checked_add(48)?, 8)?))
}

/// Whether the end record at `at` validates: its directory offset and size point inside the file
/// at a central-directory record. An empty archive has no record to point at, so its end record
/// counts only when it closes the file.
fn points_at_directory(bytes: &[u8], at: u64) -> bool {
    let len = bytes.len() as u64;
    match directory_fields(bytes, at) {
        Some((0, 0, _)) => le(bytes, at + 20, 2).is_some_and(|comment| at + 22 + comment == len),
        Some((entries, size, offset)) => {
            entries > 0 && size >= 46 && offset.checked_add(size).is_some_and(|end| end <= len) && le(bytes, offset, 4) == Some(0x0201_4B50)
        }
        None => false,
    }
}

/// The archive's end record, read strictly: ending exactly at the end of the file, on one disk,
/// with ZIP64 records when it defers to them, and with the central directory right before it.
pub struct EndRecord {
    pub entries: u64,
    pub directory_offset: u64,
    pub directory_end: u64,
}

impl EndRecord {
    /// Every `PK 05 06` in the file is a candidate, and it counts only when it validates
    /// ([`points_at_directory`]), so the signature's bytes in stored data or a comment don't.
    /// Exactly one may count. The zip crate falls back to an earlier end record when the last one
    /// fails it, so a second valid one is refused before the zip crate reads anything.
    pub fn find(bytes: &[u8]) -> Result<EndRecord, Refusal> {
        let (mut valid, mut last, mut from) = (None, None, 0);
        while let Some(at) = bytes.get(from..).and_then(|rest| rest.windows(4).position(|w| w == b"PK\x05\x06")).map(|i| from + i) {
            from = at + 1;
            last = Some(at as u64);
            if points_at_directory(bytes, at as u64) && valid.replace(at as u64).is_some() {
                return Err(Refusal::EndRecord("The archive has more than one valid end record."));
            }
        }
        match (valid, last) {
            (Some(at), _) => EndRecord::read(bytes, at),
            // None validates. The strict reading of the last one says why when it can: bytes
            // before the archive shift its directory away from where the record points.
            (None, Some(at)) => EndRecord::read(bytes, at).and(Err(Refusal::EndRecord("The zip archive has no valid end record."))),
            (None, None) => Err(Refusal::EndRecord("The zip archive has no valid end record.")),
        }
    }

    fn read(bytes: &[u8], at: u64) -> Result<EndRecord, Refusal> {
        let missing = || Refusal::EndRecord("The zip archive has no valid end record.");
        let len = bytes.len();
        let at = usize::try_from(at).ok().filter(|&at| at.checked_add(22).is_some_and(|end| end <= len)).ok_or_else(missing)?;
        let field = |offset: u64, width: usize| le(bytes, at as u64 + offset, width).ok_or_else(missing);
        if at as u64 + 22 + field(20, 2)? != len as u64 {
            return Err(Refusal::EndRecord("Data follows the archive's end record."));
        }
        if field(4, 2)? != 0 || field(6, 2)? != 0 || field(8, 2)? != field(10, 2)? {
            return Err(Refusal::EndRecord("The archive is split across disks."));
        }
        let (mut entries, mut size, mut offset, mut directory_end) = (field(10, 2)?, field(12, 4)?, field(16, 4)?, at as u64);
        if entries == 0xFFFF || size == 0xFFFF_FFFF || offset == 0xFFFF_FFFF {
            let locator = (at as u64).checked_sub(20).filter(|&l| le(bytes, l, 4) == Some(0x0706_4B50)).ok_or_else(missing)?;
            let record = le(bytes, locator + 8, 8).ok_or_else(missing)?;
            let at64 = |offset: u64, width: usize| le(bytes, record.checked_add(offset)?, width);
            let consistent = le(bytes, locator + 4, 4) == Some(0)
                && le(bytes, locator + 16, 4) == Some(1)
                && at64(0, 4) == Some(0x0606_4B50)
                && at64(4, 8).is_some_and(|n| n >= 44 && record.checked_add(12).and_then(|r| r.checked_add(n)) == Some(locator))
                && at64(16, 4) == Some(0)
                && at64(20, 4) == Some(0)
                && at64(24, 8).is_some()
                && at64(24, 8) == at64(32, 8);
            if !consistent {
                return Err(Refusal::EndRecord("The archive's ZIP64 end records are inconsistent."));
            }
            (entries, size, offset, directory_end) =
                (at64(32, 8).ok_or_else(missing)?, at64(40, 8).ok_or_else(missing)?, at64(48, 8).ok_or_else(missing)?, record);
        }
        if offset.checked_add(size) != Some(directory_end) {
            // Bytes before the archive shift its directory by their length, so it still sits
            // right before the end record.
            let shifted = directory_end.checked_sub(size).is_some_and(|s| s > offset && le(bytes, s, 4) == Some(0x0201_4B50));
            return Err(if shifted {
                Refusal::Offset
            } else {
                Refusal::EndRecord("The archive's end record doesn't match its directory.")
            });
        }
        if entries > 0 && !bytes.starts_with(b"PK\x03\x04") {
            return Err(Refusal::Offset);
        }
        Ok(EndRecord { entries, directory_offset: offset, directory_end })
    }

    /// Steps over exactly `entries` directory records and must land on the end of the directory.
    pub fn walk_directory(&self, bytes: &[u8]) -> Result<(), Refusal> {
        let bad = || Refusal::EndRecord("The archive's directory doesn't match its end record.");
        let mut at = self.directory_offset;
        for _ in 0..self.entries {
            if le(bytes, at, 4) != Some(0x0201_4B50) {
                return Err(bad());
            }
            let lengths: u64 = [28, 30, 32].iter().map(|&o| le(bytes, at + o, 2).unwrap_or(u64::MAX >> 2)).sum();
            at = at.saturating_add(46 + lengths);
            if at > self.directory_end {
                return Err(bad());
            }
        }
        if at != self.directory_end {
            return Err(bad());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const LIMITS: Limits = Limits { max_entries: 4, max_part: 1 << 20, max_total: 3 << 20, max_ratio: 1_000, ratio_floor: 1 << 20 };

    fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, body) in entries {
            out.start_file(*name, zip::write::SimpleFileOptions::default()).expect("start");
            out.write_all(body).expect("write");
        }
        out.finish().expect("finish").into_inner()
    }

    #[test]
    fn names_are_normalized_like_gridcraft() {
        assert_eq!(normalize("\\xl\\Styles.XML"), "xl/styles.xml");
        assert_eq!(normalize("/word/document.xml"), normalize("Word/Document.xml"));
    }

    #[test]
    fn opens_an_ordinary_package_and_proves_each_size() {
        let bytes = archive(&[("[Content_Types].xml", b"<Types/>"), ("word/document.xml", b"<w:document/>")]);
        let mut package = open(&bytes, &LIMITS).expect("opens");
        assert_eq!(package.total, 8 + 13);
        assert_eq!(package.parts.get("word/document.xml"), Some(&1));
        let mut buffer = [0u8; 7];
        for i in 0..package.zip.len() {
            inflate(&mut package.zip, i, &mut buffer).expect("declared size");
        }
    }

    #[test]
    fn refuses_what_the_reader_would_read_differently() {
        assert_eq!(open(b"plain text", &LIMITS).err(), Some(Refusal::EndRecord("The zip archive has no valid end record.")));
        let ok = archive(&[("a.xml", b"<a/>")]);
        assert_eq!(open(&[b"x".as_slice(), &ok].concat(), &LIMITS).err(), Some(Refusal::Offset));
        let names = archive(&[("word/a.xml", b"1"), ("Word\\A.xml", b"2")]);
        assert!(matches!(open(&names, &LIMITS).err(), Some(Refusal::Duplicate(_))));
        let many: Vec<(String, &[u8])> = (0..5).map(|i| (format!("{i}.xml"), b"x".as_slice())).collect();
        let many: Vec<(&str, &[u8])> = many.iter().map(|(n, b)| (n.as_str(), *b)).collect();
        assert_eq!(open(&archive(&many), &LIMITS).err(), Some(Refusal::Entries));
        let big = vec![b'a'; (1 << 20) + 1];
        assert_eq!(open(&archive(&[("big.xml", &big)]), &LIMITS).err(), Some(Refusal::PartSize));
        let part = vec![b'a'; 1 << 20];
        assert_eq!(
            open(&archive(&[("1.xml", &part), ("2.xml", &part), ("3.xml", &part), ("4.xml", b"x")]), &LIMITS).err(),
            Some(Refusal::TotalSize)
        );
        let loose = Limits { max_part: 4 << 20, max_total: 8 << 20, ..LIMITS };
        let tight = vec![b'a'; (1 << 20) + 4096];
        assert_eq!(open(&archive(&[("tight.xml", &tight)]), &loose).err(), Some(Refusal::Ratio));
    }
}
