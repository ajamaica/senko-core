// Modified by Senko: forked from lapce-core/src/syntax/edit.rs. Instead of factoring a
// `RopeDelta`, edits are built from the already validated, sorted, non-overlapping byte ranges
// of one edit batch, and the row/column computation is fixed (Lapce measured the column from the
// end of the line). Columns are byte columns, as tree-sitter wants.
// Upstream: Lapce, Apache-2.0 (see ../../../vendor/lapce/LICENSE).

use floem_editor_core::buffer::rope_text::{RopeText, RopeTextRef};
use lapce_xi_rope::Rope;
use tree_sitter::{InputEdit, Point};

pub fn point_at_offset(text: &Rope, offset: usize) -> Point {
    let t = RopeTextRef::new(text);
    let offset = offset.min(text.len());
    let row = t.line_of_offset(offset);
    Point::new(row, offset - t.offset_of_line(row))
}

fn traverse(start: Point, text: &str) -> Point {
    match text.rfind('\n') {
        None => Point::new(start.row, start.column + text.len()),
        Some(i) => Point::new(
            start.row + text.bytes().filter(|&b| b == b'\n').count(),
            text.len() - i - 1,
        ),
    }
}

/// `old` is the text before the batch; `ranges` are `(start, end, replacement)` in its
/// coordinates, sorted and not overlapping. The result must be applied to the tree in order:
/// it runs from the last range to the first, so earlier ranges keep their old coordinates.
pub fn input_edits(old: &Rope, ranges: &[(usize, usize, &str)]) -> Vec<InputEdit> {
    ranges
        .iter()
        .rev()
        .map(|&(start, end, text)| {
            let start_position = point_at_offset(old, start);
            InputEdit {
                start_byte: start,
                old_end_byte: end,
                new_end_byte: start + text.len(),
                start_position,
                old_end_position: point_at_offset(old, end),
                new_end_position: traverse(start_position, text),
            }
        })
        .collect()
}
