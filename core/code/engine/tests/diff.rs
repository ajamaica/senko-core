//! Line diffs for Senko's edit cards (`diff::diff_text`).
use senko_code_engine::diff::{MAX_DIFF_BYTES, MAX_DIFF_HUNKS, diff_text};

fn lines(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("line {i}")).collect()
}

fn text(lines: &[String]) -> String {
    let mut s = lines.join("\n");
    s.push('\n');
    s
}

#[test]
fn diff_basic() {
    let old = lines(20);
    let mut new = old.clone();
    new[10] = "changed".into();
    let d = diff_text(&text(&old), &text(&new), 3);
    assert_eq!(d.hunks.len(), 1);
    let h = &d.hunks[0];
    assert_eq!((h.old_start, h.new_start), (10, 10));
    assert_eq!(h.old, ["line 10"]);
    assert_eq!(h.new, ["changed"]);
    assert_eq!(h.before, ["line 7", "line 8", "line 9"]);
    assert_eq!(h.after, ["line 11", "line 12", "line 13"]);
    assert_eq!((d.added, d.removed, d.truncated), (1, 1, false));
    let json = serde_json::to_value(&d).unwrap();
    assert_eq!(json["hunks"][0]["oldStart"], 10);
    assert_eq!(json["hunks"][0]["newStart"], 10);
    for key in ["old", "new", "before", "after"] {
        assert!(json["hunks"][0][key].is_array(), "{key}");
    }
    assert_eq!(json["added"], 1);
    assert_eq!(json["removed"], 1);
    assert_eq!(json["truncated"], false);
}

#[test]
fn diff_context_is_clipped_at_the_ends_and_insertions_have_no_old_lines() {
    let old = lines(3);
    let mut new = old.clone();
    new.insert(0, "first".into());
    let d = diff_text(&text(&old), &text(&new), 3);
    assert_eq!(d.hunks.len(), 1);
    let h = &d.hunks[0];
    assert_eq!((h.old_start, h.new_start), (0, 0));
    assert!(h.old.is_empty() && h.before.is_empty());
    assert_eq!(h.new, ["first"]);
    assert_eq!(h.after, ["line 0", "line 1", "line 2"]);
    assert_eq!((d.added, d.removed), (1, 0));
    // Context 0.
    let d = diff_text(&text(&old), &text(&new), 0);
    assert!(d.hunks[0].after.is_empty());
}

#[test]
fn diff_close_changes_share_a_hunk_far_ones_do_not() {
    let old = lines(40);
    let mut new = old.clone();
    new[5] = "a".into();
    new[8] = "b".into();
    new[30] = "c".into();
    let d = diff_text(&text(&old), &text(&new), 3);
    assert_eq!(d.hunks.len(), 2);
    assert_eq!(d.hunks[0].old, ["line 5", "line 6", "line 7", "line 8"]);
    assert_eq!(d.hunks[0].new, ["a", "line 6", "line 7", "b"]);
    assert_eq!(d.hunks[1].old_start, 30);
    assert_eq!((d.added, d.removed), (3, 3));
}

#[test]
fn diff_identical_is_empty() {
    let t = text(&lines(50));
    let d = diff_text(&t, &t, 3);
    assert!(d.hunks.is_empty());
    assert_eq!((d.added, d.removed, d.truncated), (0, 0, false));
    let d = diff_text("", "", 3);
    assert!(d.hunks.is_empty());
}

#[test]
fn diff_crlf_vs_lf_is_empty() {
    let lf = text(&lines(10));
    let crlf = lf.replace('\n', "\r\n");
    let d = diff_text(&lf, &crlf, 3);
    assert!(d.hunks.is_empty(), "{:?}", d.hunks);
    assert_eq!((d.added, d.removed), (0, 0));
    // Lines never carry their endings.
    let d = diff_text("a\r\nb\r\n", "a\r\nc\r\n", 3);
    assert_eq!(d.hunks[0].old, ["b"]);
    assert_eq!(d.hunks[0].new, ["c"]);
    assert_eq!(d.hunks[0].before, ["a"]);
}

#[test]
fn diff_caps() {
    let big = "x".repeat(3 << 20);
    assert!(big.len() > MAX_DIFF_BYTES);
    let d = diff_text(&big, "small\n", 3);
    assert!(d.truncated);
    assert!(d.hunks.is_empty());
    let d = diff_text("small\n", &big, 3);
    assert!(d.truncated);
    assert!(d.hunks.is_empty());
}

#[test]
fn diff_hunk_limit() {
    let n = (MAX_DIFF_HUNKS + 50) * 10;
    let old = lines(n);
    let mut new = old.clone();
    for i in (0..n).step_by(10) {
        new[i] = format!("changed {i}");
    }
    let d = diff_text(&text(&old), &text(&new), 3);
    assert!(d.truncated);
    assert_eq!(d.hunks.len(), MAX_DIFF_HUNKS);
    // The counts cover the whole diff, not only the hunks kept.
    assert_eq!(d.added as usize, MAX_DIFF_HUNKS + 50);
    assert_eq!(d.removed as usize, MAX_DIFF_HUNKS + 50);
}

#[test]
fn diff_context_is_capped_at_ten() {
    let old = lines(60);
    let mut new = old.clone();
    new[30] = "x".into();
    let d = diff_text(&text(&old), &text(&new), 50);
    assert_eq!(d.hunks[0].before.len(), 10);
}
