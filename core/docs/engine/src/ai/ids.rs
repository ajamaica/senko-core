//! Block ids: `{index}-{h}`, where `index` is the block's 0-based position in the body and `h` the
//! first 6 lowercase hex digits of SHA-256 over the block's JSON in WordCraft's own serialization
//! (`serde_json` of `wordcraft_doc::Block`: text, runs, paragraph and character properties,
//! inline objects, the section break a paragraph ends, and tables with their cells).
//!
//! Ids are positional, as before: an insertion above a block makes every later id stale. They
//! depend only on the document, so reading the same file twice gives the same ids.
use std::sync::Arc;

use sha2::{Digest, Sha256};
use wordcraft_doc::Block;

pub fn id(block: &Block, index: usize) -> String {
    let json = serde_json::to_vec(block).unwrap_or_default();
    let digest = Sha256::digest(&json);
    format!("{index}-{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2])
}

/// A block's content without its formatting: a paragraph's text and inline objects (a table's
/// whole JSON). Draft's insert and inline targets compare it, so formatting may change meanwhile.
pub fn content(block: &Block) -> String {
    let json = match block {
        Block::Para(p) => serde_json::to_vec(&(&p.text, &p.objects)),
        Block::Table(_) => serde_json::to_vec(block),
    }
    .unwrap_or_default();
    Sha256::digest(&json).iter().take(8).map(|b| format!("{b:02x}")).collect()
}

pub fn ids(body: &[Arc<Block>]) -> Vec<String> {
    body.iter().enumerate().map(|(i, b)| id(b, i)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wordcraft_doc::{CharProps, Paragraph, para_block};

    #[test]
    fn ids_are_positional_and_follow_the_content() {
        let a = para_block(Paragraph::with_text("Hello", CharProps::default()));
        let b = para_block(Paragraph::with_text("Hello", CharProps::default()));
        let c = para_block(Paragraph::with_text("Other", CharProps::default()));
        let ids = ids(&[a, b, c]);
        assert_eq!(&ids[0][2..], &ids[1][2..], "equal blocks hash alike");
        assert_ne!(&ids[0][2..], &ids[2][2..]);
        assert!(ids[0].starts_with("0-") && ids[1].starts_with("1-") && ids[2].starts_with("2-"));
        assert_eq!(ids[0].len(), 8);
    }
}
