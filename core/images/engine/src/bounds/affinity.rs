use super::{
    MAX_DECODED_BYTES,
    affinity_stream::{self, Stream, Tag, Value},
    check_size, decode, invalid,
};
use crate::{Result, upstream};
use photocraft_affinity::model::{Affine, Point};
use photocraft_affinity::{Archive, Error, Limits};

fn field<'a>(s: &'a Stream, id: usize, tag: &[u8; 4]) -> Option<&'a Value> {
    s.objects.get(id)?.get(Tag::of(tag))
}
fn object(s: &Stream, id: usize, tag: &[u8; 4]) -> Option<usize> {
    match field(s, id, tag)? {
        Value::Obj(id) => *id,
        _ => None,
    }
}
fn objects(s: &Stream, id: usize, tag: &[u8; 4]) -> Vec<usize> {
    match field(s, id, tag) {
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|v| match v {
                Value::Obj(Some(id)) => Some(*id),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}
fn integer(s: &Stream, id: usize, tag: &[u8; 4]) -> Option<u64> {
    match field(s, id, tag)? {
        Value::Int(n) => u64::try_from(*n).ok(),
        Value::UInt(n) => Some(*n),
        _ => None,
    }
}
fn floats<const N: usize>(s: &Stream, id: usize, tag: &[u8; 4]) -> Option<[f64; N]> {
    match field(s, id, tag)? {
        Value::Floats(v) if v.len() == N && v.iter().all(|v| v.is_finite()) => {
            v.as_slice().try_into().ok()
        }
        _ => None,
    }
}
fn account(total: &mut u64, n: u64) -> Result<()> {
    *total = total.saturating_add(n);
    if *total > MAX_DECODED_BYTES {
        return Err(invalid(
            "Affinity decoded content exceeds the 512 MiB working budget",
        ));
    }
    Ok(())
}
fn area(m: Affine, w: f64, h: f64, canvas: (f64, f64)) -> u64 {
    let points = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)].map(|(x, y)| m.apply(Point { x, y }));
    let x0 = points
        .iter()
        .map(|p| p.x)
        .fold(f64::INFINITY, f64::min)
        .floor()
        .max(0.0);
    let y0 = points
        .iter()
        .map(|p| p.y)
        .fold(f64::INFINITY, f64::min)
        .floor()
        .max(0.0);
    let x1 = points
        .iter()
        .map(|p| p.x)
        .fold(f64::NEG_INFINITY, f64::max)
        .ceil()
        .min(canvas.0);
    let y1 = points
        .iter()
        .map(|p| p.y)
        .fold(f64::NEG_INFINITY, f64::max)
        .ceil()
        .min(canvas.1);
    ((x1 - x0).max(0.0) as u64).saturating_mul((y1 - y0).max(0.0) as u64)
}

pub(super) fn check(bytes: &[u8]) -> Result<()> {
    // Malformed native metadata may still contain a valid flattened preview.
    // Only an allocation limit prevents the pinned importer's preview fallback.
    if let Err(e @ Error::Limit(_)) = metadata(bytes) {
        return Err(upstream(e));
    }
    let mut archive = match Archive::open(
        bytes,
        Limits {
            max_entry: 128 << 20,
            max_total: MAX_DECODED_BYTES as usize,
        },
    ) {
        Ok(a) => a,
        Err(e @ Error::Limit(_)) => return Err(upstream(e)),
        Err(_) => return Ok(()),
    };
    let mut declared = 0;
    for name in archive.entry_names() {
        if let Some(entry) = archive.entry(name) {
            account(&mut declared, entry.size())?;
        }
    }
    let data = match archive.read("doc.dat") {
        Ok(d) => d,
        Err(e @ Error::Limit(_)) => return Err(upstream(e)),
        Err(_) => return Ok(()),
    };
    let stream = match affinity_stream::parse(&data) {
        Ok(s) => s,
        Err(e @ Error::Limit(_)) => return Err(upstream(e)),
        Err(_) => return Ok(()),
    };
    let Some(doc) = object(&stream, stream.root, b"DocR") else {
        return Ok(());
    };
    let spreads = objects(&stream, doc, b"Chld");
    let mut width = 0.0f64;
    let mut height = 0.0f64;
    let mut roots = Vec::new();
    for spread in spreads {
        if stream
            .objects
            .get(spread)
            .is_none_or(|o| o.class != Tag::of(b"Sprd"))
        {
            continue;
        }
        let pages = object(&stream, spread, b"SpMd")
            .map(|md| objects(&stream, md, b"PagR"))
            .unwrap_or_default();
        let page_bounds = pages
            .into_iter()
            .filter_map(|p| floats::<4>(&stream, p, b"rctp"))
            .filter(|r| r[2] > r[0] && r[3] > r[1])
            .reduce(|a, b| {
                [
                    a[0].min(b[0]),
                    a[1].min(b[1]),
                    a[2].max(b[2]),
                    a[3].max(b[3]),
                ]
            });
        let bounds = floats::<4>(&stream, spread, b"SprB")
            .or(page_bounds)
            .or_else(|| {
                floats::<2>(&stream, doc, b"DfSz")
                    .filter(|[w, h]| *w > 0.0 && *h > 0.0)
                    .map(|[w, h]| [0.0, 0.0, w, h])
            })
            .unwrap_or([0.0; 4]);
        let w = (bounds[2] - bounds[0]).max(1.0);
        let h = (bounds[3] - bounds[1]).max(1.0);
        let gap = if roots.is_empty() { 0.0 } else { 64.0 };
        roots.push((
            spread,
            Affine([1.0, 0.0, 0.0, 1.0, width + gap - bounds[0], -bounds[1]]),
        ));
        width += w + gap;
        height = height.max(h);
    }
    if !roots.is_empty() {
        check_size(width.ceil() as u64, height.ceil() as u64)?;
    }
    let mut count = 0;
    let mut total = 0;
    let mut stack: Vec<_> = roots.into_iter().map(|(id, m)| (id, 0usize, m)).collect();
    while let Some((id, depth, parent)) = stack.pop() {
        count += 1;
        if count > 2048 || depth > 64 {
            return Err(invalid("Affinity exceeds 2048 nodes or 64 nested groups"));
        }
        let local = floats::<6>(&stream, id, b"Xfrm")
            .map(|m| Affine([m[0], m[3], m[1], m[4], m[2], m[5]]))
            .unwrap_or(Affine::IDENTITY);
        let world = local.then(parent);
        for child in objects(&stream, id, b"Chld")
            .into_iter()
            .chain(objects(&stream, id, b"AdCh"))
        {
            stack.push((child, depth + 1, world));
        }
        if let Some(frame) = object(&stream, id, b"TxtH")
            && let Some(r) = floats::<4>(&stream, frame, b"FrmB")
        {
            let w = (r[2] - r[0]).abs().max(1.0);
            let h = (r[3] - r[1]).abs().max(1.0);
            let scale = world.scale().max(1.0);
            check_size((w * scale).ceil() as u64, (h * scale).ceil() as u64)?;
            account(
                &mut total,
                ((w * scale).ceil() as u64)
                    .saturating_mul((h * scale).ceil() as u64)
                    .saturating_mul(8),
            )?;
        }
        let Some(mut bitmap) = object(&stream, id, b"Bitm") else {
            continue;
        };
        if let Some(cache) = object(&stream, bitmap, b"Cach") {
            bitmap = cache;
        }
        let (Some(w), Some(h)) = (
            integer(&stream, bitmap, b"BmpW"),
            integer(&stream, bitmap, b"BmpH"),
        ) else {
            continue;
        };
        if w == 0 || h == 0 {
            continue;
        }
        check_size(w, h)?;
        // Covers planar decode, RGBA, resampling scratch and retained output.
        account(&mut total, w.saturating_mul(h).saturating_mul(32))?;
        account(
            &mut total,
            area(world, w as f64, h as f64, (width, height)).saturating_mul(8),
        )?;
        if let Some(Value::Entry(name)) = field(&stream, bitmap, b"Bckg") {
            let original = match archive.read(name) {
                Ok(b) => b,
                Err(e @ Error::Limit(_)) => return Err(upstream(e)),
                Err(_) => continue,
            };
            let source = match affinity_stream::parse(&original) {
                Ok(s) => s,
                Err(e @ Error::Limit(_)) => return Err(upstream(e)),
                Err(_) => continue,
            };
            if let Some(Value::Blob(data)) = field(&source, source.root, b"Data") {
                account(&mut total, (data.len() as u64).saturating_mul(2))?;
                if photocraft_codecs::detect(data).is_some() {
                    let image = decode(data)?;
                    let (w, h) = image.dimensions();
                    account(
                        &mut total,
                        u64::from(w).saturating_mul(h.into()).saturating_mul(24),
                    )?;
                }
            }
        }
    }
    Ok(())
}

fn metadata(bytes: &[u8]) -> std::result::Result<(), Error> {
    // Bound the allocation-table metadata before Archive builds its hash maps.
    if photocraft_affinity::container::header(bytes).is_ok() {
        use super::affinity_stream::cursor::Cursor;
        let mut c = Cursor::new(bytes, 16);
        let mut next = c.u64()?;
        let mut seen = std::collections::HashSet::new();
        let mut ids = std::collections::HashSet::new();
        let mut named = std::collections::HashSet::new();
        let mut name_bytes = 0usize;
        while next != 0 {
            if !seen.insert(next) {
                break;
            }
            if seen.len() > 4096 {
                return Err(Error::Limit("Affinity exceeds 4096 saved revisions"));
            }
            let mut c = Cursor::new(
                bytes,
                usize::try_from(next).map_err(|_| Error::Malformed("offset overflow"))?,
            );
            let tag = c.array::<4>()?;
            let level = match &tag {
                b"#FAT" => 1,
                b"#FT2" => 2,
                b"#FT3" => 3,
                b"#FT4" => 4,
                _ => break,
            };
            next = c.u64()?;
            c.take(32)?;
            let count = c.u32()?;
            c.take(11)?;
            for _ in 0..count {
                let id = c.u32()?;
                let flag = c.u8()?;
                ids.insert(id);
                if ids.len() > 32768 {
                    return Err(Error::Limit("Affinity exceeds 32768 archive records"));
                }
                match flag {
                    0 | 1 => {
                        c.take(
                            29 + if level >= 2 { 4 } else { 0 } + if level >= 4 { 4 } else { 0 },
                        )?;
                    }
                    2 => (),
                    _ => return Ok(()),
                }
                if flag == 0 {
                    let n = usize::from(c.u16()?);
                    c.take(n)?;
                    if named.insert(id) {
                        name_bytes = name_bytes.saturating_add(n);
                        if name_bytes > 8 << 20 {
                            return Err(Error::Limit(
                                "Affinity archive names exceed the 8 MiB metadata budget",
                            ));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
