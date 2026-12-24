//! Block ids: `{index}-{h}`, where `index` is the block's 0-based position in the body and `h` the
//! first 6 lowercase hex digits of SHA-256 over the block's JSON in WordCraft's own serialization
//! (`serde_json` of `wordcraft_doc::Block`: text, runs, paragraph and character properties,
//! inline objects, the section break a paragraph ends, and tables with their cells).
//!
//! Ids are positional, as before: an insertion above a block makes every later id stale. They
//! depend only on the document, so reading the same file twice gives the same ids.
use std::collections::HashMap;
use std::sync::Arc;

use sha2::{Digest, Sha256};
use wordcraft_doc::Block;

pub fn id(block: &Block, index: usize) -> String {
    spelled(index, digest(block))
}

fn digest(block: &Block) -> [u8; 3] {
    let json = serde_json::to_vec(block).unwrap_or_default();
    let digest = Sha256::digest(&json);
    [digest[0], digest[1], digest[2]]
}

fn spelled(index: usize, digest: [u8; 3]) -> String {
    format!("{index}-{:02x}{:02x}{:02x}", digest[0], digest[1], digest[2])
}

/// The digests of a body's blocks, kept from one call to the next, so paging through a long
/// document, or reading it again after an edit, hashes only the blocks that are new.
///
/// A block is known by its address. The cache holds the block (its `Arc`) for as long as it
/// holds the digest, so the address is never another block's, and the block is never changed in
/// place: a shared block is copied before it is written. The cached digest is the block's own,
/// whatever was done to the document in between: commands, edits, undo, a prepared edit.
#[derive(Default)]
pub struct Cache {
    digests: HashMap<usize, (Arc<Block>, [u8; 3])>,
    hashed: u64,
}

impl Cache {
    /// [`ids`] of `body`. The blocks that left the body are forgotten.
    pub fn ids(&mut self, body: &[Arc<Block>]) -> Vec<String> {
        let mut current = HashMap::with_capacity(body.len());
        let mut ids = Vec::with_capacity(body.len());
        for (index, block) in body.iter().enumerate() {
            let key = Arc::as_ptr(block) as usize;
            let digest = match self.digests.get(&key) {
                Some((_, digest)) => *digest,
                None => {
                    self.hashed += 1;
                    digest(block)
                }
            };
            ids.push(spelled(index, digest));
            current.insert(key, (block.clone(), digest));
        }
        self.digests = current;
        ids
    }

    /// How many blocks were hashed so far.
    pub fn hashed(&self) -> u64 {
        self.hashed
    }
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
