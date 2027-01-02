use crate::{
    Access, Error,
    fs::{DEMAND_PAGE_MIN, Data},
    memory::{Memory, PAGE, READ, WRITE},
};
use std::{borrow::Cow, rc::Rc};
fn bytes<const N: usize>(input: &[u8], at: usize) -> Result<[u8; N], Error> {
    input
        .get(at..at.checked_add(N).ok_or(Error::InvalidElf("offset overflow"))?)
        .and_then(|v| v.try_into().ok())
        .ok_or(Error::InvalidElf("truncated file"))
}
fn u16_at(b: &[u8], at: usize) -> Result<u16, Error> {
    Ok(u16::from_le_bytes(bytes(b, at)?))
}
fn u32_at(b: &[u8], at: usize) -> Result<u32, Error> {
    Ok(u32::from_le_bytes(bytes(b, at)?))
}
fn u64_at(b: &[u8], at: usize) -> Result<u64, Error> {
    Ok(u64::from_le_bytes(bytes(b, at)?))
}
struct Header {
    kind: u16,
    entry: u64,
    phoff: usize,
    count: usize,
}
fn header(b: &[u8]) -> Result<Header, Error> {
    if bytes::<4>(b, 0)? != *b"\x7fELF" {
        return Err(Error::InvalidElf("magic"));
    }
    if bytes::<3>(b, 4)? != [2, 1, 1] {
        return Err(Error::UnsupportedElf("requires little-endian ELF64 version 1"));
    }
    if !matches!(bytes::<1>(b, 7)?[0], 0 | 3) {
        return Err(Error::UnsupportedElf("OS ABI"));
    }
    if u16_at(b, 18)? != 183 {
        return Err(Error::UnsupportedElf("requires AArch64"));
    }
    if u32_at(b, 20)? != 1 || u16_at(b, 52)? != 64 || u16_at(b, 54)? != 56 {
        return Err(Error::InvalidElf("header version or size"));
    }
    let kind = u16_at(b, 16)?;
    if !matches!(kind, 2 | 3) {
        return Err(Error::UnsupportedElf("ELF type"));
    }
    let phoff = usize::try_from(u64_at(b, 32)?).map_err(|_| Error::InvalidElf("program header offset"))?;
    let count = usize::from(u16_at(b, 56)?);
    if count == 0 || count > 128 {
        return Err(Error::InvalidElf("program header count"));
    }
    if phoff < 64 || phoff.checked_add(count * 56).is_none_or(|end| end > b.len()) {
        return Err(Error::InvalidElf("program header range"));
    }
    Ok(Header { kind, entry: u64_at(b, 24)?, phoff, count })
}
fn file_range(b: &[u8], offset: u64, size: u64) -> Result<&[u8], Error> {
    let end = offset.checked_add(size).filter(|end| *end <= b.len() as u64).ok_or(Error::InvalidElf("segment file range"))?;
    Ok(&b[offset as usize..end as usize])
}
/// Where to read an ELF file's headers: the start of a large file, and of a small one that is not
/// in memory. A small file that keeps its program headers or interpreter name further in than
/// that is read whole, as one in memory is.
const HEADERS: usize = 64 * 1024;
fn headers(data: &Data) -> Result<Cow<'_, [u8]>, Error> {
    if data.len() >= DEMAND_PAGE_MIN {
        return read_range(data, 0, HEADERS as u64);
    }
    if data.as_slice().is_none() && data.len() > HEADERS {
        let start = read_range(data, 0, HEADERS as u64)?;
        if headers_within(&start) {
            return Ok(start);
        }
    }
    read_range(data, 0, data.len() as u64)
}
/// Whether `b`, the start of a file, holds its program headers and every interpreter name whole.
fn headers_within(b: &[u8]) -> bool {
    let Ok(h) = header(b) else {
        return false;
    };
    (h.phoff..h.phoff + h.count * 56).step_by(56).all(|at| match (u32_at(b, at), u64_at(b, at + 8), u64_at(b, at + 32)) {
        (Ok(3), Ok(offset), Ok(size)) => file_range(b, offset, size).is_ok(),
        (Ok(_), _, _) => true,
        _ => false,
    })
}
/// A range of the file: borrowed from one in memory, read from one that is not.
fn read_range(data: &Data, offset: u64, size: u64) -> Result<Cow<'_, [u8]>, Error> {
    if let Some(whole) = data.as_slice() {
        return file_range(whole, offset, size).map(Cow::Borrowed);
    }
    let end = offset.checked_add(size).filter(|end| *end <= data.len() as u64).ok_or(Error::InvalidElf("segment file range"))?;
    let mut bytes = vec![0; (end - offset) as usize];
    data.read_at(offset as usize, &mut bytes).map_err(|_| Error::InvalidElf("unreadable file"))?;
    Ok(Cow::Owned(bytes))
}
pub(crate) fn interpreter(data: &Data) -> Result<Option<String>, Error> {
    let b = &*headers(data)?;
    let h = header(b)?;
    let mut result = None;
    for at in (h.phoff..h.phoff + h.count * 56).step_by(56) {
        if u32_at(b, at)? == 3 {
            if result.is_some() {
                return Err(Error::InvalidElf("multiple interpreters"));
            }
            let name = file_range(b, u64_at(b, at + 8)?, u64_at(b, at + 32)?)?;
            if name.last() != Some(&0) || name.len() > 4096 || name[..name.len() - 1].contains(&0) {
                return Err(Error::InvalidElf("interpreter path"));
            }
            result = Some(std::str::from_utf8(&name[..name.len() - 1]).map_err(|_| Error::InvalidElf("interpreter encoding"))?.to_owned());
        }
    }
    Ok(result)
}
/// Demand-pages a segment's file bytes, leaving only a partial last page and any .bss to load now.
/// Like `image`, it maps whole pages, so a page's other bytes show the file around the segment.
fn map_large_segment(
    memory: &mut Memory,
    data: &Data,
    address: u64,
    offset: u64,
    filesz: u64,
    memsz: u64,
    flags: u32,
) -> Result<(), Error> {
    let page = crate::memory::PAGE;
    if offset % page != address % page {
        return Err(Error::UnsupportedElf("unaligned large segment"));
    }
    let start = address & !(page - 1);
    let file_end = address.checked_add(filesz).ok_or(Error::InvalidElf("segment address overflow"))?;
    let end = address.checked_add(memsz).ok_or(Error::InvalidElf("segment address overflow"))?;
    offset.checked_add(filesz).filter(|end| *end <= data.len() as u64).ok_or(Error::InvalidElf("segment file range"))?;
    // Without .bss the last page can come from the file too.
    let paged_end = if memsz == filesz { file_end.next_multiple_of(page) } else { file_end & !(page - 1) };
    let shared = Rc::new(data.clone());
    memory.map_file(start, paged_end - start, flags, shared, offset - (address - start), false)?;
    if end > paged_end {
        let contents = read_range(data, offset + (paged_end - address), file_end.saturating_sub(paged_end))?;
        memory.map(paged_end, end - paged_end, flags, &contents)?;
    }
    Ok(())
}
struct Image {
    entry: u64,
    phdr: u64,
    phnum: usize,
    base: u64,
    end: u64,
}
fn image(data: &Data, memory: &mut Memory, bias: u64, dynamic: bool) -> Result<Image, Error> {
    let b = &*headers(data)?;
    let h = header(b)?;
    if h.kind == 3 && !dynamic {
        return Err(Error::UnsupportedElf("requires static ET_EXEC; PIE is not implemented in standalone mode"));
    }
    let base = if h.kind == 3 { bias } else { 0 };
    let mut image =
        Image { entry: h.entry.checked_add(base).ok_or(Error::InvalidElf("entry overflow"))?, phdr: 0, phnum: h.count, base, end: 0 };
    for at in (h.phoff..h.phoff + h.count * 56).step_by(56) {
        let kind = u32_at(b, at)?;
        if !dynamic && matches!(kind, 2 | 3 | 7) {
            return Err(Error::UnsupportedElf("dynamic ELF needs a rootfs"));
        }
        if kind != 1 {
            continue;
        }
        let flags = u32_at(b, at + 4)?;
        let offset = u64_at(b, at + 8)?;
        let va = u64_at(b, at + 16)?;
        let filesz = u64_at(b, at + 32)?;
        let memsz = u64_at(b, at + 40)?;
        let align = u64_at(b, at + 48)?;
        if filesz > memsz {
            return Err(Error::InvalidElf("segment file size exceeds memory size"));
        }
        if align > 1 && (!align.is_power_of_two() || va % align != offset % align) {
            return Err(Error::InvalidElf("segment alignment"));
        }
        let address = va.checked_add(base).ok_or(Error::InvalidElf("segment address overflow"))?;
        // Like Linux, map whole file pages: the first page's head before the segment, and for a segment
        // without .bss the last page's tail after it, show the neighbouring file bytes.
        let page = crate::memory::PAGE;
        let head = if offset % page == address % page && offset >= address % page { address % page } else { 0 };
        let end = offset.checked_add(filesz).ok_or(Error::InvalidElf("segment range"))?;
        let demand_page = filesz >= DEMAND_PAGE_MIN as u64
            || (flags & WRITE == 0
                && filesz >= page
                && offset % page == address % page
                && offset >= address % page
                && !matches!(data, Data::Spool(_)));
        if demand_page {
            map_large_segment(memory, data, address, offset, filesz, memsz, flags)?;
            image.end = image.end.max(address.checked_add(memsz).ok_or(Error::InvalidElf("segment end overflow"))?);
            if offset <= h.phoff as u64 && (h.phoff + h.count * 56) as u64 <= offset + filesz {
                image.phdr = address + (h.phoff as u64 - offset);
            }
            continue;
        }
        let segment_end = address.checked_add(filesz).ok_or(Error::InvalidElf("segment address overflow"))?;
        let tail = if memsz == filesz && segment_end % page != 0 {
            (page - segment_end % page).min((data.len() as u64).saturating_sub(end))
        } else {
            0
        };
        let contents = read_range(data, offset - head, head + filesz + tail)?;
        memory.map(address - head, (head + tail).checked_add(memsz).ok_or(Error::InvalidElf("segment size"))?, flags, &contents)?;
        image.end = image.end.max(address.checked_add(memsz).ok_or(Error::InvalidElf("segment end overflow"))?);
        if offset <= h.phoff as u64 && (h.phoff + h.count * 56) as u64 <= offset + filesz {
            image.phdr = address + (h.phoff as u64 - offset);
        }
    }
    if image.entry & 3 != 0 {
        return Err(Error::InvalidElf("unaligned entry point"));
    }
    memory.check(image.entry, 4, Access::Execute)?;
    Ok(image)
}
/// Processor features the interpreter runs, as HWCAP bits and /proc/cpuinfo names. OpenSSL, Node and
/// others choose their fast ciphers and hashes from these.
const FEATURES: [(u32, &str); 7] = [(0, "fp"), (1, "asimd"), (3, "aes"), (4, "pmull"), (5, "sha1"), (6, "sha2"), (7, "crc32")];
fn hwcap() -> u64 {
    FEATURES.iter().fold(0, |bits, (bit, _)| bits | 1 << bit)
}
pub(crate) fn features() -> String {
    FEATURES.map(|(_, name)| name).join(" ")
}
fn stack(
    memory: &mut Memory,
    args: &[String],
    env: &[String],
    image: &Image,
    interpreter_base: u64,
    random: &[u8; 16],
) -> Result<u64, Error> {
    const TOP: u64 = 0x0000_7fff_ffff_0000;
    const SIZE: u64 = 1024 * 1024;
    memory.map(TOP - SIZE, SIZE, READ | WRITE, &[])?;
    let mut cursor = TOP;
    let mut put = |data: &[u8]| -> Result<u64, Error> {
        cursor = cursor.checked_sub(data.len() as u64).filter(|at| *at >= TOP - SIZE).ok_or(Error::Limit("initial stack"))?;
        memory.write_bytes(cursor, data)?;
        Ok(cursor)
    };
    let random_at = put(random)?;
    let mut argv = Vec::new();
    let mut envp = Vec::new();
    // Linux lays out argv strings in ascending order, followed by env strings.
    // libuv uses this contiguous range when changing the process title.
    for (strings, pointers) in [(env, &mut envp), (args, &mut argv)] {
        for value in strings.iter().rev() {
            if value.as_bytes().contains(&0) {
                return Err(Error::InvalidElf("NUL in process argument"));
            }
            let mut data = value.as_bytes().to_vec();
            data.push(0);
            pointers.push(put(&data)?);
        }
        pointers.reverse();
    }
    let mut words = vec![args.len() as u64];
    words.extend(&argv);
    words.push(0);
    words.extend(envp);
    words.push(0);
    words.extend([
        3,
        image.phdr,
        4,
        56,
        5,
        image.phnum as u64,
        6,
        PAGE,
        7,
        interpreter_base,
        9,
        image.entry,
        11,
        0,
        12,
        0,
        13,
        0,
        14,
        0,
        16,
        hwcap(),
        17,
        100,
        23,
        0,
        25,
        random_at,
        31,
        argv.first().copied().unwrap_or(0),
        0,
        0,
    ]);
    let sp = cursor.checked_sub((words.len() * 8) as u64).filter(|at| *at >= TOP - SIZE).ok_or(Error::Limit("initial stack"))? & !15;
    for (i, value) in words.into_iter().enumerate() {
        memory.write(sp + (i * 8) as u64, 8, value)?;
    }
    Ok(sp)
}
pub(crate) fn load(b: &[u8], budget: usize) -> Result<(Memory, u64, u64), Error> {
    if b.len() > 128 * 1024 * 1024 {
        return Err(Error::Limit("ELF file exceeds 128 MiB"));
    }
    let mut memory = Memory::new(budget);
    let main = image(&Data::from(b.to_vec()), &mut memory, 0, false)?;
    let sp = stack(&mut memory, &["senko-guest".into()], &[], &main, 0, &[0; 16])?;
    Ok((memory, main.entry, sp))
}
const LINKER_BASE: u64 = 0x1000_0000;
const HIGH_LINKER_BASE: u64 = 0x7000_0000_0000;
pub(crate) fn load_dynamic(
    program: &Data,
    linker: Option<&Data>,
    args: &[String],
    env: &[String],
    budget: usize,
    random: &[u8; 16],
) -> Result<(Memory, u64, u64, u64), Error> {
    let mut memory = Memory::new(budget);
    let main = image(program, &mut memory, 0x400000, true)?;
    let (entry, base) = if let Some(linker) = linker {
        // A large non-PIE image can cover the usual base; it fixes its own addresses, so the linker moves.
        let bias = if main.end > LINKER_BASE { HIGH_LINKER_BASE } else { LINKER_BASE };
        let interpreter = image(linker, &mut memory, bias, true)?;
        (interpreter.entry, interpreter.base)
    } else {
        (main.entry, 0)
    };
    let sp = stack(&mut memory, args, env, &main, base, random)?;
    let brk = (main.end + PAGE - 1) & !(PAGE - 1);
    memory.map(
        crate::linux::SIGRETURN,
        4096,
        crate::memory::READ | crate::memory::EXEC,
        &[0x68, 0x11, 0x80, 0xd2, 0x01, 0x00, 0x00, 0xd4],
    )?;
    Ok((memory, entry, sp, brk))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-segment read/execute ELF whose entry is the word after its headers.
    fn elf(kind: u16, address: u64, size: u64) -> Vec<u8> {
        let mut b = vec![0u8; 124];
        b[..8].copy_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1, 1, 0]);
        b[16..18].copy_from_slice(&kind.to_le_bytes());
        b[18..20].copy_from_slice(&183u16.to_le_bytes());
        b[20..24].copy_from_slice(&1u32.to_le_bytes());
        b[24..32].copy_from_slice(&(address + 120).to_le_bytes());
        b[32..40].copy_from_slice(&64u64.to_le_bytes());
        b[52..54].copy_from_slice(&64u16.to_le_bytes());
        b[54..56].copy_from_slice(&56u16.to_le_bytes());
        b[56..58].copy_from_slice(&1u16.to_le_bytes());
        b[64..68].copy_from_slice(&1u32.to_le_bytes());
        b[68..72].copy_from_slice(&5u32.to_le_bytes());
        b[80..88].copy_from_slice(&address.to_le_bytes());
        b[96..104].copy_from_slice(&124u64.to_le_bytes());
        b[104..112].copy_from_slice(&size.to_le_bytes());
        b[112..120].copy_from_slice(&4096u64.to_le_bytes());
        b
    }

    #[test]
    fn dynamic_linker_moves_above_an_image_that_covers_its_base() {
        let load = |main: Vec<u8>| {
            let linker = Data::from(elf(3, 0, 4096));
            load_dynamic(&Data::from(main), Some(&linker), &["a".into()], &[], 1 << 24, &[0; 16]).map(|(_, entry, _, _)| entry)
        };
        assert_eq!(load(elf(2, 0x20_0000, 4096)), Ok(LINKER_BASE + 120));
        assert_eq!(load(elf(2, 0x0ff0_0000, 0x20_0000)), Ok(HIGH_LINKER_BASE + 120));
    }

    #[test]
    fn large_segments_load_nothing_until_touched_and_keep_their_bss_zeroed() {
        let mut file = elf(2, 0x20_0000, 4096);
        // Grow the only segment past the threshold with a marker at each end of the file bytes.
        let size = DEMAND_PAGE_MIN + 5000;
        file.resize(size, 0);
        file[96..104].copy_from_slice(&(size as u64).to_le_bytes());
        file[104..112].copy_from_slice(&(size as u64 + 8192).to_le_bytes());
        file[68..72].copy_from_slice(&7u32.to_le_bytes());
        file[size - 1] = 0xaa;
        let budget = 8 << 20;
        let (memory, entry, _, brk) = load_dynamic(&Data::from(file), None, &["a".into()], &[], budget, &[0; 16]).unwrap();
        assert_eq!(entry, 0x20_0000 + 120);
        assert_eq!(brk, (0x20_0000 + size as u64 + 8192).next_multiple_of(4096));
        // Larger than the budget, yet only the partial page, .bss, stack and signal page are resident.
        assert!(memory.allocated() < 16 * 4096, "{}", memory.allocated());
        assert_eq!(memory.read(0x20_0000 + size as u64 - 1, 1, Access::Read), Ok(0xaa));
        assert_eq!(memory.read(0x20_0000 + size as u64, 1, Access::Read), Ok(0));
        assert_eq!(memory.read(0x20_0000, 4, Access::Read), Ok(0x464c_457f));
    }

    #[test]
    fn a_stored_program_that_is_not_in_memory_loads_by_range() {
        use sha2::Digest;
        let size = HEADERS + 3 * 4096 + 100;
        let program = |far_headers: bool| {
            let mut file = elf(2, 0x20_0000, 0);
            file.resize(size, 0);
            file[96..104].copy_from_slice(&(size as u64).to_le_bytes());
            file[104..112].copy_from_slice(&(size as u64).to_le_bytes());
            file[size - 1] = 0xaa;
            if far_headers {
                // The one program header, past what is read of a file's start.
                let header: Vec<u8> = file[64..120].to_vec();
                file[HEADERS + 512..HEADERS + 568].copy_from_slice(&header);
                file[32..40].copy_from_slice(&(HEADERS as u64 + 512).to_le_bytes());
            }
            file
        };
        for far_headers in [false, true] {
            let file = program(far_headers);
            let path = std::env::temp_dir().join(format!("senko-elf-test-{}-{far_headers}", std::process::id()));
            std::fs::write(&path, &file).unwrap();
            let stored = crate::fs::Stored::new(path.clone(), sha2::Sha256::digest(&file).into(), size);
            let data = Data::Stored(std::sync::Arc::new(stored));
            let loaded = load_dynamic(&data, None, &["a".into()], &[], 8 << 20, &[0; 16])
                .map(|(memory, entry, ..)| (entry, memory.read(0x20_0000 + size as u64 - 1, 1, Access::Read)));
            std::fs::remove_file(&path).unwrap();
            assert_eq!(loaded, Ok((0x20_0000 + 120, Ok(0xaa))), "far headers: {far_headers}");
            // Its pages were read as they were touched: the file was never held whole.
            assert!(data.as_slice().is_none());
        }
    }
}
