use super::{MAX_DECODED_BYTES, check_size, invalid, pdn_nrbf};
use crate::Result;
use pdn_nrbf::{Graph, Reader, Value};

fn count(graph: &Graph, object: &Value, field: &str) -> Result<u64> {
    u64::try_from(graph.integer(graph.field(object, field)?)?)
        .map_err(|_| invalid(format!("negative PDN {field}")))
}

pub(super) fn check(bytes: &[u8]) -> Result<()> {
    let mut reader = Reader { bytes, pos: 0 };
    if reader.take(4)? != b"PDN3" {
        return Err(invalid("unsupported PDN signature"));
    }
    let mut size = [0; 4];
    size[..3].copy_from_slice(reader.take(3)?);
    reader.take(u32::from_le_bytes(size) as usize)?;
    if reader.take(2)? != [0, 1] {
        return Err(invalid("unsupported PDN serialization version"));
    }
    let graph = pdn_nrbf::parse(&mut reader, &photocraft_raster::Interrupt::NONE)?;
    let root = &graph.root;
    if graph.class_name(root)? != "PaintDotNet.Document" {
        return Err(invalid("invalid PDN document root"));
    }
    let width = count(&graph, root, "width")?;
    let height = count(&graph, root, "height")?;
    check_size(width, height)?;
    let list = graph.field(root, "layers")?;
    let len = count(&graph, list, "ArrayList+_size")?;
    if !(1..=1024).contains(&len) {
        return Err(invalid("PDN needs 1..1024 layers"));
    }
    let layers = graph.array(graph.field(list, "ArrayList+_items")?)?;
    let layers = layers
        .get(..len as usize)
        .ok_or_else(|| invalid("invalid PDN layer count"))?;
    let mut surface_total = 0u64;
    for layer in layers {
        let surface = graph.field(layer, "surface")?;
        let w = count(&graph, surface, "width")?;
        let h = count(&graph, surface, "height")?;
        check_size(w, h)?;
        let stride = count(&graph, surface, "stride")?;
        surface_total = surface_total.saturating_add(stride.saturating_mul(h));
        if surface_total > MAX_DECODED_BYTES {
            return Err(invalid("PDN layers exceed the 512 MiB working budget"));
        }
    }
    let mut total = 0u64;
    for (_, block) in graph.objects_of_class("PaintDotNet.MemoryBlock") {
        total = total.saturating_add(count(&graph, block, "length64")?);
        if total > MAX_DECODED_BYTES {
            return Err(invalid("PDN pixels exceed the 512 MiB working budget"));
        }
    }
    Ok(())
}
