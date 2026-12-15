//! Range markers through replacing and deleting blocks: bookmarks and comment range starts.
//!
//! - A bookmark whose start and end are both in the removed blocks wraps their text. On a replace
//!   it is kept around the first place that text appears in a new paragraph (an empty bookmark at
//!   the start of the first new paragraph); when the text is gone, the bookmark goes with it.
//! - A marker whose other end lies outside the removed blocks (a bookmark that spans paragraphs,
//!   a comment's range start) is moved so the range stays whole: a start to the start of the first
//!   remaining paragraph after it, an end to the end of the last one before it.
use std::sync::Arc;

use wordcraft_doc::para::OBJ;
use wordcraft_doc::{Block, CharProps, InlineObject, Paragraph};

use super::{MAX_DEPTH, paragraphs};

#[derive(Clone, Debug, Default)]
pub struct Markers {
    /// Bookmarks inside the removed blocks: the text they wrap, their start and end.
    pub wrapped: Vec<(String, InlineObject, InlineObject)>,
    /// Range starts whose end lies after the removed blocks.
    pub starts: Vec<InlineObject>,
    /// Range ends whose start lies before them.
    pub ends: Vec<InlineObject>,
}

impl Markers {
    pub fn is_empty(&self) -> bool {
        self.wrapped.is_empty() && self.starts.is_empty() && self.ends.is_empty()
    }
}

/// The range markers of `blocks`, in document order.
pub fn collect(blocks: &[Arc<Block>]) -> Markers {
    let mut markers = Markers::default();
    // Open bookmarks: name, start, text so far.
    let mut open: Vec<(String, InlineObject, String)> = Vec::new();
    for (n, p) in blocks.iter().flat_map(|b| paragraphs(b)).enumerate() {
        if n > 0 {
            open.iter_mut().for_each(|(_, _, text)| text.push('\n'));
        }
        let mut k = 0;
        for c in p.text.chars() {
            if c != OBJ {
                open.iter_mut().for_each(|(_, _, text)| text.push(c));
                continue;
            }
            let Some(o) = p.objects.get(k) else { continue };
            k += 1;
            match o {
                InlineObject::BookmarkStart { name } => open.push((name.clone(), o.clone(), String::new())),
                InlineObject::BookmarkEnd { name } => match open.iter().position(|(n, _, _)| n == name) {
                    Some(i) => {
                        let (_, start, text) = open.remove(i);
                        markers.wrapped.push((text, start, o.clone()));
                    }
                    None => markers.ends.push(o.clone()),
                },
                InlineObject::CommentStart { .. } => markers.starts.push(o.clone()),
                _ => {}
            }
        }
    }
    markers.starts.extend(open.into_iter().map(|(_, start, _)| start));
    markers
}

fn first_paragraph(block: &mut Block, depth: usize) -> Option<&mut Paragraph> {
    match block {
        Block::Para(p) => Some(p),
        Block::Table(t) if depth < MAX_DEPTH => t
            .rows
            .iter_mut()
            .flat_map(|r| &mut r.cells)
            .flat_map(|c| &mut c.blocks)
            .find_map(|b| first_paragraph(Arc::make_mut(b), depth + 1)),
        Block::Table(_) => None,
    }
}

fn last_paragraph(block: &mut Block, depth: usize) -> Option<&mut Paragraph> {
    match block {
        Block::Para(p) => Some(p),
        Block::Table(t) if depth < MAX_DEPTH => t
            .rows
            .iter_mut()
            .rev()
            .flat_map(|r| r.cells.iter_mut().rev())
            .flat_map(|c| c.blocks.iter_mut().rev())
            .find_map(|b| last_paragraph(Arc::make_mut(b), depth + 1)),
        Block::Table(_) => None,
    }
}

fn insert(p: &mut Paragraph, at: usize, objects: impl IntoIterator<Item = InlineObject>) {
    let mut off = at;
    for o in objects {
        if p.insert_object(off, o, &CharProps::default()).is_ok() {
            off += OBJ.len_utf8();
        }
    }
}

/// Starts at the start of the first paragraph of `blocks`; false when there is none.
pub fn place_starts(blocks: &mut [Arc<Block>], starts: Vec<InlineObject>) -> bool {
    if starts.is_empty() {
        return true;
    }
    match blocks.iter_mut().find_map(|b| first_paragraph(Arc::make_mut(b), 0)) {
        Some(p) => {
            insert(p, 0, starts);
            true
        }
        None => false,
    }
}

/// Ends at the end of the last paragraph of `blocks`; false when there is none.
pub fn place_ends(blocks: &mut [Arc<Block>], ends: Vec<InlineObject>) -> bool {
    if ends.is_empty() {
        return true;
    }
    match blocks.iter_mut().rev().find_map(|b| last_paragraph(Arc::make_mut(b), 0)) {
        Some(p) => {
            let at = p.text.len();
            insert(p, at, ends);
            true
        }
        None => false,
    }
}

/// Puts the markers of replaced blocks into their replacement `new`: each wrapped bookmark around
/// the first occurrence of its text in a new top-level paragraph (dropped when the text is gone),
/// starts at the start and ends at the end of the new blocks. Returns the markers that found no
/// paragraph.
pub fn place(markers: Markers, new: &mut [Arc<Block>]) -> Markers {
    let mut left = Markers::default();
    let mut starts = Vec::new();
    for (text, start, end) in markers.wrapped {
        if text.is_empty() {
            starts.push(start);
            starts.push(end);
            continue;
        }
        for block in new.iter_mut() {
            let Block::Para(p) = &**block else { continue };
            let Some(at) = p.text.find(&text) else { continue };
            if let Block::Para(p) = Arc::make_mut(block) {
                insert(p, at + text.len(), [end]);
                insert(p, at, [start]);
            }
            break;
        }
    }
    starts.extend(markers.starts);
    if !place_starts(new, starts.clone()) {
        left.starts = starts;
    }
    if !place_ends(new, markers.ends.clone()) {
        left.ends = markers.ends;
    }
    left
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordcraft_doc::para_block;

    fn paragraph(parts: &[Result<&str, InlineObject>]) -> Paragraph {
        let mut p = Paragraph::new();
        for part in parts {
            let at = p.text.len();
            match part {
                Ok(text) => {
                    p.insert_text(at, text, &CharProps::default()).expect("text");
                }
                Err(o) => p.insert_object(at, o.clone(), &CharProps::default()).expect("object"),
            }
        }
        p
    }

    fn start(name: &str) -> InlineObject {
        InlineObject::BookmarkStart { name: name.into() }
    }
    fn end(name: &str) -> InlineObject {
        InlineObject::BookmarkEnd { name: name.into() }
    }

    #[test]
    fn a_bookmark_follows_its_text_or_goes_with_it() {
        let old = [para_block(paragraph(&[Ok("See "), Err(start("a")), Ok("the plan"), Err(end("a")), Ok(".")]))];
        let markers = collect(&old);
        assert_eq!(markers.wrapped.len(), 1);
        let mut kept = vec![para_block(paragraph(&[Ok("Intro")])), para_block(paragraph(&[Ok("Read the plan now")]))];
        assert!(place(markers.clone(), &mut kept).is_empty());
        let p = kept[1].as_para().expect("para");
        assert_eq!(p.objects, vec![start("a"), end("a")]);
        assert_eq!(p.text.find(OBJ), Some(5));
        let mut gone = vec![para_block(paragraph(&[Ok("Something else")]))];
        place(markers, &mut gone);
        assert!(gone[0].as_para().expect("para").objects.is_empty());
    }

    #[test]
    fn a_spanning_bookmark_keeps_its_open_end() {
        let old = [para_block(paragraph(&[Ok("A"), Err(start("b")), Ok("B")])), para_block(paragraph(&[Ok("C"), Err(end("c"))]))];
        let markers = collect(&old);
        assert_eq!((markers.starts.len(), markers.ends.len(), markers.wrapped.len()), (1, 1, 0));
        let mut new = vec![para_block(paragraph(&[Ok("X")]))];
        place(markers, &mut new);
        assert_eq!(new[0].as_para().expect("para").objects, vec![start("b"), end("c")]);
    }
}
