// Modified by Senko: forked from lapce-core/src/syntax/util.rs. Ported to tree-sitter 0.27
// (the `TextProvider` signature is unchanged; the node range is clamped to the rope).
// Upstream: Lapce, Apache-2.0 (see ../../../vendor/lapce/LICENSE).

use lapce_xi_rope::{Rope, rope::ChunkIter};
use tree_sitter::TextProvider;

pub struct RopeChunksIterBytes<'a> {
    chunks: ChunkIter<'a>,
}
impl<'a> Iterator for RopeChunksIterBytes<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        self.chunks.next().map(str::as_bytes)
    }
}

/// Lets tree-sitter read node text straight from the rope, without making it contiguous.
pub struct RopeProvider<'a>(pub &'a Rope);
impl<'a> TextProvider<&'a [u8]> for RopeProvider<'a> {
    type I = RopeChunksIterBytes<'a>;

    fn text(&mut self, node: tree_sitter::Node) -> Self::I {
        let end = node.end_byte().min(self.0.len());
        let start = node.start_byte().min(end);
        RopeChunksIterBytes {
            chunks: self.0.iter_chunks(start..end),
        }
    }
}
