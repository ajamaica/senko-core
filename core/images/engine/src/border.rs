//! Finds the photo inside a scan: `image.trim` with `"basedOn": "border"`. Upstream's Trim needs
//! every edge pixel to match within half a level, which scanned paper never does.
use photocraft_engine::doc::Rect;

/// How far (8-bit levels, any channel) a pixel may be from its line's median colour, and a line's
/// median from the paper: scanner noise, tint and uneven light, not a photo.
const TOLERANCE: u8 = 36;
/// Pixels per hundred of a line that must match, so dust and marks don't stop the trim.
const MATCHING: usize = 97;
/// A median that moves this much within `STEP_LINES` lines is the photo's edge, even when the photo
/// starts with a pale sky that would pass as paper.
const STEP: u8 = 14;
const STEP_LINES: usize = 4;
/// Lines at the very edge of the scan that may be something else (the scanner lid's dark line).
const EDGE_LINES: i32 = 12;

type Color = [u8; 3];

/// Which sides may be trimmed.
#[derive(Clone, Copy)]
pub struct Sides {
    pub left: bool,
    pub top: bool,
    pub right: bool,
    pub bottom: bool,
}

#[derive(Clone, Copy)]
enum Side {
    Left,
    Top,
    Right,
    Bottom,
}

struct Pixels<'a> {
    rgba: &'a [u8],
    width: usize,
}

impl Pixels<'_> {
    /// The pixel over white, so transparent areas read as white paper.
    fn at(&self, x: i32, y: i32) -> Color {
        let i = (y as usize * self.width + x as usize) * 4;
        let a = u32::from(self.rgba[i + 3]);
        [0, 1, 2].map(|c| ((u32::from(self.rgba[i + c]) * a + 255 * (255 - a)) / 255) as u8)
    }

    /// The line `depth` lines in from `side` of `r`.
    fn line(&self, r: Rect, side: Side, depth: i32) -> Vec<Color> {
        match side {
            Side::Left => (r.y0..r.y1).map(|y| self.at(r.x0 + depth, y)).collect(),
            Side::Right => (r.y0..r.y1).map(|y| self.at(r.x1 - 1 - depth, y)).collect(),
            Side::Top => (r.x0..r.x1).map(|x| self.at(x, r.y0 + depth)).collect(),
            Side::Bottom => (r.x0..r.x1).map(|x| self.at(x, r.y1 - 1 - depth)).collect(),
        }
    }
}

fn apart(a: Color, b: Color) -> u8 {
    (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0)
}

/// The line's median colour when nearly all of the line is that colour.
fn plain(line: &[Color]) -> Option<Color> {
    let median = [0, 1, 2].map(|c| {
        let mut values: Vec<u8> = line.iter().map(|p| p[c]).collect();
        let middle = values.len() / 2;
        *values.select_nth_unstable(middle).1
    });
    let matching = line
        .iter()
        .filter(|p| apart(**p, median) <= TOLERANCE)
        .count();
    (matching * 100 >= line.len() * MATCHING).then_some(median)
}

/// Paper or a scanner lid: nearly white or nearly black, with little colour. A plain blue sky at
/// the edge of a photo isn't.
fn paper(color: Color) -> bool {
    let (low, high) = (
        color.iter().min().copied().unwrap_or(0),
        color.iter().max().copied().unwrap_or(0),
    );
    high - low <= 48 && (low >= 184 || high <= 32)
}

fn length(r: Rect, side: Side) -> i32 {
    match side {
        Side::Left | Side::Right => r.x1 - r.x0,
        Side::Top | Side::Bottom => r.y1 - r.y0,
    }
}

fn cut(r: Rect, side: Side, lines: i32) -> Rect {
    match side {
        Side::Left => Rect::new(r.x0 + lines, r.y0, r.x1, r.y1),
        Side::Top => Rect::new(r.x0, r.y0 + lines, r.x1, r.y1),
        Side::Right => Rect::new(r.x0, r.y0, r.x1 - lines, r.y1),
        Side::Bottom => Rect::new(r.x0, r.y0, r.x1, r.y1 - lines),
    }
}

/// How many lines of border `side` of `r` has. `reference` is the paper, set by the first border
/// found; `first` allows for `EDGE_LINES`. True with it: the photo's edge itself was reached, so
/// the side is done.
fn border(
    pixels: &Pixels,
    r: Rect,
    side: Side,
    first: bool,
    reference: &mut Option<Color>,
) -> (i32, bool) {
    let length = length(r, side);
    let matches = |depth: i32, reference: Option<Color>| {
        plain(&pixels.line(r, side, depth)).filter(|c| match reference {
            Some(paper) => apart(*c, paper) <= TOLERANCE,
            None => paper(*c),
        })
    };
    let skipped = if first { EDGE_LINES.min(length) } else { 1 };
    let Some(start) = (0..skipped).find(|d| matches(*d, *reference).is_some()) else {
        return (0, false);
    };
    let mut medians: Vec<Color> = Vec::new();
    let mut depth = start;
    while depth < length {
        let Some(median) = matches(depth, *reference) else {
            break;
        };
        reference.get_or_insert(median);
        let before = medians.len().checked_sub(STEP_LINES).map(|i| medians[i]);
        if before.is_some_and(|b| apart(b, median) > STEP) {
            return (depth, true);
        }
        medians.push(median);
        depth += 1;
    }
    (depth, false)
}

/// The photo's rectangle in a `width` x `height` RGBA scan, or None without a border to trim or
/// with nothing but border. One side's border can hide another's (the white beside a photo in a
/// corner keeps the row above it from being plain), so the sides are gone over until none has any.
pub fn content(rgba: &[u8], width: u32, height: u32, sides: Sides) -> Option<Rect> {
    let pixels = Pixels {
        rgba,
        width: width as usize,
    };
    let canvas = Rect::new(0, 0, width as i32, height as i32);
    let allowed: Vec<Side> = [
        (sides.bottom, Side::Bottom),
        (sides.right, Side::Right),
        (sides.top, Side::Top),
        (sides.left, Side::Left),
    ]
    .into_iter()
    .filter_map(|(on, side)| on.then_some(side))
    .collect();
    let mut found = canvas;
    let mut reference = None;
    let mut trimmed = [false; 4];
    let mut done = [false; 4];
    loop {
        let before = found;
        for side in &allowed {
            if done[*side as usize] {
                continue;
            }
            let first = !trimmed[*side as usize];
            let (lines, edge) = border(&pixels, found, *side, first, &mut reference);
            done[*side as usize] = edge;
            if lines == 0 {
                continue;
            }
            trimmed[*side as usize] = true;
            found = cut(found, *side, lines);
            if found.is_empty() {
                return None;
            }
        }
        if found == before {
            break;
        }
    }
    if found == canvas {
        return None;
    }
    // The photo's edge is blurred into the paper: a hair more goes, so no pale line stays.
    let blur = (width.max(height) / 1000).clamp(1, 4) as i32;
    for side in allowed {
        if trimmed[side as usize] && length(found, side) > blur * 8 {
            found = cut(found, side, blur);
        }
    }
    Some(found)
}
