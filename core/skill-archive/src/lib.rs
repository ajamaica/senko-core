//! Bounded skill ZIP transport. See src/shared/skills/ARCHIVE.md for the contract.
use std::{
    collections::BTreeMap,
    io::{Cursor, Read, Seek, SeekFrom, Write},
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};
pub mod bridge;

pub const ARCHIVE_LIMIT: usize = 20 << 20;
pub const EXPANDED_LIMIT: usize = 40 << 20;
pub const ENTRY_LIMIT: usize = 2048;
pub const PACKET_LIMIT: usize = 64 << 20;
pub type Result<T> = std::result::Result<T, &'static str>;

#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub data: Vec<u8>,
}
impl Entry {
    pub fn is_directory(&self) -> bool {
        self.name.ends_with('/')
    }
}

fn validate_names<'a>(names: impl Iterator<Item = &'a str>) -> Result<()> {
    let mut paths = BTreeMap::new();
    for name in names {
        let path = name.strip_suffix('/').unwrap_or(name);
        if name.len() > u16::MAX as usize
            || path.is_empty()
            || path.contains(['\\', ':', '\0'])
            || path.split('/').any(|c| c.is_empty() || c == "." || c == "..")
            || paths.insert(path, name.ends_with('/')).is_some()
        {
            return Err("Invalid or duplicate skill archive path");
        }
    }
    for path in paths.keys() {
        for (index, _) in path.match_indices('/') {
            if paths.get(&path[..index]) == Some(&false) {
                return Err("Conflicting skill archive paths");
            }
        }
    }
    Ok(())
}

fn number(bytes: &[u8], at: usize, width: usize) -> Result<u64> {
    let part = bytes.get(at..at.checked_add(width).ok_or("Invalid ZIP offset")?).ok_or("Truncated ZIP record")?;
    Ok(part.iter().rev().fold(0, |n, b| (n << 8) | u64::from(*b)))
}

// Check the local record against the central metadata before the ZIP crate inflates.
// The library deliberately uses central metadata; skill imports must not accept two
// different names or sizes for the same payload.
fn local_extent<R: Read>(bytes: &[u8], file: &zip::read::ZipFile<'_, R>, directory: usize) -> Result<(usize, usize)> {
    let at = usize::try_from(file.header_start()).map_err(|_| "Invalid ZIP offset")?;
    let cd = usize::try_from(file.central_header_start()).map_err(|_| "Invalid ZIP offset")?;
    let flags = number(bytes, cd + 8, 2)?;
    if number(bytes, at, 4)? != 0x04034b50
        || flags & !0x080e != 0
        || number(bytes, at + 6, 2)? != flags
        || number(bytes, at + 8, 2)? != number(bytes, cd + 10, 2)?
        || number(bytes, cd + 34, 2)? != 0
    {
        return Err("Inconsistent or unsupported ZIP header");
    }
    let name_len = number(bytes, at + 26, 2)? as usize;
    let extra_len = number(bytes, at + 28, 2)? as usize;
    let extra_start = at.checked_add(30 + name_len).ok_or("Invalid ZIP offset")?;
    let data_start = extra_start.checked_add(extra_len).ok_or("Invalid ZIP offset")?;
    if data_start > directory || bytes.get(at + 30..extra_start) != Some(file.name_raw()) || data_start as u64 != file.data_start() {
        return Err("Inconsistent ZIP filename");
    }
    let mut compressed = number(bytes, at + 18, 4)?;
    let mut expanded = number(bytes, at + 22, 4)?;
    let zip64 = compressed == u32::MAX as u64 || expanded == u32::MAX as u64;
    if zip64 {
        let mut cursor = extra_start;
        let mut found = false;
        while cursor + 4 <= data_start {
            let tag = number(bytes, cursor, 2)?;
            let end = cursor + 4 + number(bytes, cursor + 2, 2)? as usize;
            if end > data_start {
                return Err("Truncated ZIP extra field");
            }
            if tag == 1 {
                let mut value = cursor + 4;
                if expanded == u32::MAX as u64 {
                    if value + 8 > end {
                        return Err("Truncated ZIP64 sizes");
                    }
                    expanded = number(bytes, value, 8)?;
                    value += 8;
                }
                if compressed == u32::MAX as u64 {
                    if value + 8 > end {
                        return Err("Truncated ZIP64 sizes");
                    }
                    compressed = number(bytes, value, 8)?;
                }
                found = true;
                break;
            }
            cursor = end;
        }
        if !found {
            return Err("Missing ZIP64 sizes");
        }
    }
    let crc = number(bytes, at + 14, 4)?;
    let descriptor = flags & 8 != 0;
    if (compressed != file.compressed_size() && !(descriptor && compressed == 0))
        || (expanded != file.size() && !(descriptor && expanded == 0))
        || (crc != u64::from(file.crc32()) && !(descriptor && crc == 0))
    {
        return Err("Inconsistent ZIP sizes or checksum");
    }
    let end = data_start
        .checked_add(usize::try_from(file.compressed_size()).map_err(|_| "Invalid ZIP size")?)
        .filter(|end| *end <= directory)
        .ok_or("ZIP payload overlaps directory")?;
    if !descriptor {
        return Ok((at, end));
    }
    // Both signed and unsigned data descriptors are valid; the CRC can itself
    // equal the optional signature. Try both without guessing from those bytes.
    let width = if zip64 { 8 } else { 4 };
    for signature in [0, 4] {
        let start = end + signature;
        let finish = start + 4 + width * 2;
        if finish <= directory
            && (signature == 0 || number(bytes, end, 4)? == 0x08074b50)
            && number(bytes, start, 4)? == u64::from(file.crc32())
            && number(bytes, start + 4, width)? == file.compressed_size()
            && number(bytes, start + 4 + width, width)? == file.size()
        {
            return Ok((at, finish));
        }
    }
    Err("Invalid ZIP data descriptor")
}

pub fn decode(bytes: &[u8]) -> Result<Vec<Entry>> {
    decode_ordered(bytes, false)
}

/// Android's streaming reader historically exposed local-record order, which
/// need not match central-directory order. Keep that observable selection policy.
pub fn decode_in_local_order(bytes: &[u8]) -> Result<Vec<Entry>> {
    decode_ordered(bytes, true)
}

fn decode_ordered(bytes: &[u8], local_order: bool) -> Result<Vec<Entry>> {
    if bytes.len() > ARCHIVE_LIMIT {
        return Err("Skill archive exceeds 20 MiB");
    }
    let end = senko_zip_envelope::EndRecord::find(bytes).map_err(|_| "Invalid ZIP end record")?;
    if end.entries > ENTRY_LIMIT as u64 {
        return Err("Too many skill archive entries");
    }
    end.walk_directory(bytes).map_err(|_| "Invalid ZIP directory")?;
    let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(|_| "Invalid ZIP archive")?;
    if zip.offset() != 0 || zip.len() as u64 != end.entries || zip.central_directory_start() != end.directory_offset {
        return Err("Inconsistent ZIP directory");
    }
    let mut total = 0u64;
    let mut ranges = Vec::new();
    let mut entries = Vec::new();
    // Check every declared size and name before allocating expanded payloads.
    for index in 0..zip.len() {
        let file = zip.by_index_raw(index).map_err(|_| "Invalid ZIP entry")?;
        let name = std::str::from_utf8(file.name_raw()).map_err(|_| "Skill paths must be UTF-8")?.to_owned();
        if file.encrypted()
            || !matches!(file.compression(), CompressionMethod::Stored | CompressionMethod::Deflated)
            || file.unix_mode().is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o100000 | 0o040000))
        {
            return Err("Unsupported skill archive entry");
        }
        total = total.checked_add(file.size()).filter(|n| *n <= EXPANDED_LIMIT as u64).ok_or("Skill archive exceeds 40 MiB expanded")?;
        if name.ends_with('/') && file.size() != 0 {
            return Err("Nonempty ZIP directory");
        }
        ranges.push(local_extent(bytes, &file, end.directory_offset as usize)?);
        entries.push(Entry { name, data: Vec::new() });
    }
    validate_names(entries.iter().map(|e| e.name.as_str()))?;
    let positions: Vec<_> = ranges.iter().map(|range| range.0).collect();
    ranges.sort_unstable();
    if ranges.windows(2).any(|w| w[0].1 > w[1].0) {
        return Err("Overlapping ZIP entries");
    }
    for (index, entry) in entries.iter_mut().enumerate() {
        let file = zip.by_index(index).map_err(|_| "Unreadable ZIP entry")?;
        let declared = file.size();
        file.take(declared + 1).read_to_end(&mut entry.data).map_err(|_| "Invalid ZIP payload or checksum")?;
        if entry.data.len() as u64 != declared {
            return Err("Incorrect ZIP expanded size");
        }
    }
    if local_order {
        let mut physical: Vec<_> = positions.into_iter().zip(entries).collect();
        physical.sort_by_key(|(offset, _)| *offset);
        return Ok(physical.into_iter().map(|(_, entry)| entry).collect());
    }
    Ok(entries)
}

/// Write through a bounded seekable buffer: ZipWriter patches local headers.
struct Output(Cursor<Vec<u8>>);
impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.0.position().saturating_add(bytes.len() as u64) > ARCHIVE_LIMIT as u64 {
            return Err(std::io::Error::other("Skill archive exceeds 20 MiB"));
        }
        self.0.write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Seek for Output {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(position)
    }
}

pub fn encode(entries: &[Entry], deflate: bool) -> Result<Vec<u8>> {
    if entries.len() > ENTRY_LIMIT {
        return Err("Too many skill archive entries");
    }
    validate_names(entries.iter().map(|e| e.name.as_str()))?;
    entries
        .iter()
        .try_fold(0usize, |total, entry| total.checked_add(entry.data.len()))
        .filter(|n| *n <= EXPANDED_LIMIT)
        .ok_or("Skill archive exceeds 40 MiB expanded")?;
    let method = if deflate { CompressionMethod::Deflated } else { CompressionMethod::Stored };
    let options = SimpleFileOptions::default().compression_method(method);
    let mut writer = ZipWriter::new(Output(Cursor::new(Vec::new())));
    for entry in entries {
        if entry.is_directory() {
            if !entry.data.is_empty() {
                return Err("Nonempty ZIP directory");
            }
            writer.add_directory(&entry.name, options).map_err(|_| "Cannot encode ZIP directory")?;
        } else {
            writer.start_file(&entry.name, options).map_err(|_| "Cannot encode ZIP entry")?;
            writer.write_all(&entry.data).map_err(|_| "Cannot encode ZIP payload")?;
        }
    }
    Ok(writer.finish().map_err(|_| "Cannot finish skill archive")?.0.into_inner())
}

// A versioned binary packet avoids base64 and JSON copies across the native ABI:
// SKA1, entry count u32 LE, then (name length u32, data length u32, UTF-8 name, data).
pub fn pack(entries: &[Entry]) -> Result<Vec<u8>> {
    let mut output = b"SKA1".to_vec();
    output.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for entry in entries {
        if output.len().saturating_add(8 + entry.name.len() + entry.data.len()) > PACKET_LIMIT {
            return Err("Skill packet too large");
        }
        output.extend_from_slice(&(entry.name.len() as u32).to_le_bytes());
        output.extend_from_slice(&(entry.data.len() as u32).to_le_bytes());
        output.extend_from_slice(entry.name.as_bytes());
        output.extend_from_slice(&entry.data);
    }
    Ok(output)
}
pub fn unpack(bytes: &[u8]) -> Result<Vec<Entry>> {
    if bytes.len() > PACKET_LIMIT || bytes.get(..4) != Some(b"SKA1") {
        return Err("Invalid skill packet");
    }
    let count = number(bytes, 4, 4)? as usize;
    if count > ENTRY_LIMIT {
        return Err("Too many skill archive entries");
    }
    let mut entries = Vec::new();
    let mut cursor = 8;
    let mut total = 0usize;
    for _ in 0..count {
        let name_len = number(bytes, cursor, 4)? as usize;
        let data_len = number(bytes, cursor + 4, 4)? as usize;
        cursor += 8;
        total = total.checked_add(data_len).filter(|n| *n <= EXPANDED_LIMIT).ok_or("Skill packet payload too large")?;
        let name_end = cursor.checked_add(name_len).filter(|n| *n <= bytes.len()).ok_or("Truncated skill packet")?;
        let data_end = name_end.checked_add(data_len).filter(|n| *n <= bytes.len()).ok_or("Truncated skill packet")?;
        let name = std::str::from_utf8(&bytes[cursor..name_end]).map_err(|_| "Skill paths must be UTF-8")?.to_owned();
        entries.push(Entry { name, data: bytes[name_end..data_end].to_vec() });
        cursor = data_end;
    }
    if cursor != bytes.len() {
        return Err("Trailing skill packet bytes");
    }
    Ok(entries)
}
