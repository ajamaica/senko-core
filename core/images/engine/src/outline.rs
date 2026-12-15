//! Selection outline ("marching ants") as closed polylines in document pixels.
//! Marching squares over a coverage grid sampled at pixel centers, downsampled
//! so the grid never exceeds 1024 cells per side, then Douglas–Peucker.
use std::collections::HashMap;

/// Simplification tolerance in document pixels.
const TOLERANCE: f32 = 0.75;
/// Longest grid side before downsampling.
const MAX_GRID: u32 = 1024;
/// Total simplified points beyond which inspect omits the selection outline.
pub const MAX_OUTLINE_POINTS: usize = 20_000;
/// Contour edge crossings traced before giving up on an outline. Noisy masks
/// would otherwise build ~10⁶-entry maps only to exceed `MAX_OUTLINE_POINTS`.
pub const MAX_OUTLINE_EDGES: usize = 4 * MAX_OUTLINE_POINTS;

/// Grid step for a `width`×`height` mask: `ceil(max(w,h)/1024)`, at least 1.
pub fn grid_step(width: u32, height: u32) -> u32 {
    width.max(height).div_ceil(MAX_GRID).max(1)
}

/// Trace `mask` (row-major, one byte per pixel) where coverage `>= threshold`
/// is inside. Each polyline is closed: its last point repeats the first.
pub fn outline(mask: &[u8], width: u32, height: u32, threshold: u8) -> Vec<Vec<[f32; 2]>> {
    if width == 0 || height == 0 || mask.len() < width as usize * height as usize {
        return Vec::new();
    }
    let step = grid_step(width, height);
    let (cols, rows) = (width.div_ceil(step), height.div_ceil(step));
    let mut grid = Vec::with_capacity(cols as usize * rows as usize);
    for j in 0..rows {
        let y = (j * step + step / 2).min(height - 1) as usize;
        for i in 0..cols {
            let x = (i * step + step / 2).min(width - 1) as usize;
            grid.push(mask[y * width as usize + x]);
        }
    }
    outline_grid(
        &grid,
        cols,
        rows,
        step,
        width,
        height,
        threshold,
        usize::MAX,
    )
    .unwrap_or_default()
}

/// Trace a grid already sampled at `(i·step + step/2, j·step + step/2)`.
/// Returns None as soon as more than `max_edges` edge crossings are found.
/// Each returned polyline repeats its first point at the end.
#[allow(clippy::too_many_arguments)]
pub(crate) fn outline_grid(
    grid: &[u8],
    cols: u32,
    rows: u32,
    step: u32,
    width: u32,
    height: u32,
    threshold: u8,
    max_edges: usize,
) -> Option<Vec<Vec<[f32; 2]>>> {
    if cols == 0 || rows == 0 || grid.len() < cols as usize * rows as usize {
        return Some(Vec::new());
    }
    // Padded lattice: a ring of zero coverage closes every contour.
    let (pw, ph) = (cols as i64 + 2, rows as i64 + 2);
    let value = |c: i64, r: i64| -> f32 {
        if c <= 0 || r <= 0 || c > cols as i64 || r > rows as i64 {
            0.0
        } else {
            f32::from(grid[(r - 1) as usize * cols as usize + (c - 1) as usize])
        }
    };
    let thr = f32::from(threshold.max(1));
    let inside = |c: i64, r: i64| value(c, r) >= thr;
    let s = step as f32;
    // Lattice index -> document coordinate of its sampled pixel's center
    // (grid index i samples pixel i·step + step/2; lattice index = i + 1).
    let pos = |i: i64| (i - 1) as f32 * s + (step / 2) as f32 + 0.5;
    // Edge keys: horizontal (c,r)-(c+1,r) = 0, vertical (c,r)-(c,r+1) = 1.
    let key = |kind: i64, c: i64, r: i64| ((r * pw + c) << 1 | kind) as u64;
    let mut links: HashMap<u64, [u64; 2]> = HashMap::new();
    fn join(links: &mut HashMap<u64, [u64; 2]>, a: u64, b: u64) {
        for (from, to) in [(a, b), (b, a)] {
            let entry = links.entry(from).or_insert([u64::MAX; 2]);
            if entry[0] == u64::MAX {
                entry[0] = to;
            } else {
                entry[1] = to;
            }
        }
    }
    for r in 0..ph - 1 {
        for c in 0..pw - 1 {
            let (tl, tr, br, bl) = (
                inside(c, r),
                inside(c + 1, r),
                inside(c + 1, r + 1),
                inside(c, r + 1),
            );
            let case = (tl as u8) << 3 | (tr as u8) << 2 | (br as u8) << 1 | bl as u8;
            let (top, bottom, left, right) = (
                key(0, c, r),
                key(0, c, r + 1),
                key(1, c, r),
                key(1, c + 1, r),
            );
            let center = || {
                (value(c, r) + value(c + 1, r) + value(c + 1, r + 1) + value(c, r + 1)) / 4.0 >= thr
            };
            match case {
                1 | 14 => join(&mut links, left, bottom),
                2 | 13 => join(&mut links, bottom, right),
                3 | 12 => join(&mut links, left, right),
                4 | 11 => join(&mut links, top, right),
                6 | 9 => join(&mut links, top, bottom),
                7 | 8 => join(&mut links, left, top),
                5 => {
                    if center() {
                        join(&mut links, left, top);
                        join(&mut links, bottom, right);
                    } else {
                        join(&mut links, left, bottom);
                        join(&mut links, top, right);
                    }
                }
                10 => {
                    if center() {
                        join(&mut links, top, right);
                        join(&mut links, left, bottom);
                    } else {
                        join(&mut links, left, top);
                        join(&mut links, bottom, right);
                    }
                }
                _ => {}
            }
            if links.len() > max_edges {
                return None;
            }
        }
    }
    let point = |k: u64| -> [f32; 2] {
        let kind = (k & 1) as i64;
        let cell = (k >> 1) as i64;
        let (c, r) = (cell % pw, cell / pw);
        let (c1, r1) = if kind == 0 { (c + 1, r) } else { (c, r + 1) };
        let (v0, v1) = (value(c, r), value(c1, r1));
        let t = if (v1 - v0).abs() < f32::EPSILON {
            0.5
        } else {
            ((thr - v0) / (v1 - v0)).clamp(0.0, 1.0)
        };
        let (x0, y0, x1, y1) = (pos(c), pos(r), pos(c1), pos(r1));
        [
            (x0 + (x1 - x0) * t).clamp(0.0, width as f32),
            (y0 + (y1 - y0) * t).clamp(0.0, height as f32),
        ]
    };
    let mut starts: Vec<u64> = links.keys().copied().collect();
    starts.sort_unstable();
    let mut visited = std::collections::HashSet::with_capacity(links.len());
    let mut out = Vec::new();
    for start in starts {
        if !visited.insert(start) {
            continue;
        }
        let mut ring = vec![point(start)];
        let (mut previous, mut current) = (start, links[&start][0]);
        while current != start && current != u64::MAX && visited.insert(current) {
            ring.push(point(current));
            let next = links[&current];
            let following = if next[0] == previous {
                next[1]
            } else {
                next[0]
            };
            previous = current;
            current = following;
        }
        if ring.len() >= 3 {
            out.push(simplify_ring(&ring));
        }
    }
    Some(out)
}

/// Douglas–Peucker on a closed ring, split at its first point and the point
/// farthest from it. Returns the ring with the first point repeated last.
fn simplify_ring(ring: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let far = (1..ring.len())
        .max_by(|&a, &b| dist2(ring[0], ring[a]).total_cmp(&dist2(ring[0], ring[b])))
        .unwrap_or(0);
    let mut closed = ring.to_vec();
    closed.push(ring[0]);
    let mut keep = vec![false; closed.len()];
    keep[0] = true;
    keep[far] = true;
    keep[closed.len() - 1] = true;
    douglas_peucker(&closed, 0, far, &mut keep);
    douglas_peucker(&closed, far, closed.len() - 1, &mut keep);
    closed
        .into_iter()
        .zip(keep)
        .filter_map(|(p, k)| k.then_some(p))
        .collect()
}

fn dist2(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)
}

fn segment_distance(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    if len2 <= f32::EPSILON {
        return dist2(p, a).sqrt();
    }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0);
    dist2(p, [a[0] + t * dx, a[1] + t * dy]).sqrt()
}

fn douglas_peucker(points: &[[f32; 2]], first: usize, last: usize, keep: &mut [bool]) {
    let mut stack = vec![(first, last)];
    while let Some((a, b)) = stack.pop() {
        if b <= a + 1 {
            continue;
        }
        let (mut index, mut worst) = (a, 0.0f32);
        for i in a + 1..b {
            let d = segment_distance(points[i], points[a], points[b]);
            if d > worst {
                (index, worst) = (i, d);
            }
        }
        if worst > TOLERANCE {
            keep[index] = true;
            stack.push((a, index));
            stack.push((index, b));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traces_a_square_and_downsamples_large_masks() {
        let mut mask = vec![0u8; 32 * 32];
        for y in 8..24 {
            for x in 8..24 {
                mask[y * 32 + x] = 255;
            }
        }
        let rings = outline(&mask, 32, 32, 128);
        assert_eq!(rings.len(), 1);
        assert_eq!(rings[0].first(), rings[0].last());
        assert_eq!(grid_step(4096, 100), 4);
        assert_eq!(grid_step(1024, 1024), 1);
        assert!(outline(&[0; 16], 4, 4, 128).is_empty());
    }

    #[test]
    fn noisy_masks_bail_out_before_tracing() {
        let side = 1024u32;
        let grid: Vec<u8> = (0..side * side)
            .map(|i| {
                if (i % side + i / side).is_multiple_of(2) {
                    255
                } else {
                    0
                }
            })
            .collect();
        let started = std::time::Instant::now();
        let traced = outline_grid(&grid, side, side, 1, side, side, 128, MAX_OUTLINE_EDGES);
        assert!(traced.is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        // A clean square stays well under the bound.
        let mut square = vec![0u8; 64 * 64];
        for y in 8..56 {
            square[y * 64 + 8..y * 64 + 56].fill(255);
        }
        let traced = outline_grid(&square, 64, 64, 1, 64, 64, 128, MAX_OUTLINE_EDGES).unwrap();
        assert_eq!(traced.len(), 1);
    }
}
