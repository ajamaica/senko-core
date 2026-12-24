//! One long, dense document made and changed the way the agent tool and the editor do it: the
//! Markdown import on every template, reads and paging, the outline, every kind of op, saving and
//! opening again, both exports, the editor's commands with undo and redo, and large inputs.
use std::time::{Duration, Instant};

use senko_docs_engine::agent::ReadRequest;
use senko_docs_engine::{DocsDocument, Error, ErrorCode};
use serde_json::{Value, json};

/// A 1×1 PNG.
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

const TEMPLATES: [&str; 4] = ["blank", "letter", "resume", "report"];

/// What an agent writes for a long report: every construct of the dialect (SPEC E), Markdown the
/// dialect leaves as text, and the edge cases between them. `__` at the end of a line stands for
/// the two spaces of a hard break, which editors trim from a source file.
const SOURCE: &str = r#"# Quarterly Engineering Review — Q3 2026

Prepared by the **Platform** team. *Draft*, ~~not for distribution~~. See [the wiki](https://en.wikipedia.org/wiki/Rust_(programming_language)) and [titled](https://example.com/a "A title").

## 1. Summary

This is ***bold italic***, **bold with *nested italic* inside**, *italic with **nested bold** inside*, ~~struck **bold** text~~, and `inline code` with `a|b` and ``double `tick` code``.

Math: 2 * 3 * 4 = 24 and a*b*c, snake_case_name and file_name_v2.txt. Escapes: \*not italic\*, \_not\_, \[brackets\], back\\slash, 100% & more, AT&T, a < b > c, &amp; &lt;tag&gt;.

Unclosed **bold and *italic and `code and ~~strike.

Line one with two trailing spaces__
line two after hard break\
line three after backslash break<br>line four after br.

### 1.1 Unicode

中文段落：这是一个测试。日本語のテキスト。한국어 텍스트.

العربية: هذا نص من اليمين إلى اليسار. עברית: זהו טקסט מימין לשמאל.

Emoji: 👨‍👩‍👧‍👦 👍🏽 🏳️‍🌈 🇲🇽 é (combining) ñ ǘ Z̷a̴l̵g̶o̷.

#### 1.1.1 Level four

##### Level five

###### Level six

####### Seven hashes is not a heading

## 2. Lists

- Top A
  - Child A1
    - Grandchild A1a
      - Great-grandchild
  - Child A2
- Top B
  1. Numbered child
  2. Second numbered child
     - bullet under number
- Top C

1. First
2. Second
   continuation of second
3. Third

Paragraph between lists.

1. Restarted one
2. Restarted two

1) Paren one
2) Paren two

* Star bullet
+ Plus bullet

- [ ] Todo item
- [x] Done item
- [X] Done upper

- Loose item one

- Loose item two

  Continuation paragraph of loose item two.

1. Step with code:
   ```bash
   npm install
     indented line
   ```
2. Step with deeper code:

    ```python
    def f(x):
        return x * 2
    ```
3. Last step

## 3. Quotes and code

> A block quote with **bold**
> continued on a second line.
>
> Second quote paragraph.

```rust
fn main() {
    let x = vec![1, 2, 3];
    println!("{:?} | {}", x, "a_b * c");
}

// trailing comment
```

~~~
tilde fence with ``` inside
~~~

```
second block right after
```

## 4. Tables

| Name | Qty | Price | Notes |
|:-----|----:|:-----:|-------|
| **Widget** | 10 | $1.50 | has \| pipe |
| *Gadget* |  | $2.00 | `code \| pipe` |
| ~~Old~~ | 3 |  |  |
| [Link](https://example.com) | 0 | n/a | <br>break |
| short row |
| too | many | cells | here | extra | more |

Name | Value
--- | ---
no leading pipe | 1
second | 2

| A | B | C | D | E | F | G | H | I | J | K | L |
|---|---|---|---|---|---|---|---|---|---|---|---|
| 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | 11 | 12 |

---

## 5. Misc

Footnote reference[^1] and image ![Alt text](https://example.com/x.png) and <b>html</b> <span style="color:red">span</span>.

[^1]: The footnote text.

Auto link <https://example.com> and bare https://example.com/path?a=1&b=2.

1) foo is not a list in prose? 2024. A year.

Final paragraph with trailing table next.

| x | y |
|---|---|
| 1 | 2 |
"#;

/// Lines the export of [`SOURCE`] must hold: what was written, in the export's own spelling.
const EXPORTED: [&str; 38] = [
    "# Quarterly Engineering Review — Q3 2026",
    "See [the wiki](https://en.wikipedia.org/wiki/Rust_\\(programming_language\\)) and [titled](https://example.com/a).",
    "This is ***bold italic***, **bold with *nested italic* inside**, *italic with **nested bold** inside*, ~~struck **bold** text~~, and `inline code` with `a|b` and ``double `tick` code``.",
    "Math: 2 \\* 3 \\* 4 = 24 and a*b*c, snake\\_case\\_name and file\\_name\\_v2.txt. Escapes: \\*not italic\\*, \\_not\\_, \\[brackets\\], back\\\\slash, 100% \\& more, AT\\&T, a \\< b \\> c, \\& \\<tag\\>.",
    "Unclosed \\*\\*bold and \\*italic and \\`code and \\~\\~strike.",
    "Line one with two trailing spaces<br>line two after hard break<br>line three after backslash break<br>line four after br.",
    "中文段落：这是一个测试。日本語のテキスト。한국어 텍스트.",
    "العربية: هذا نص من اليمين إلى اليسار. עברית: זהו טקסט מימין לשמאל.",
    "Emoji: 👨‍👩‍👧‍👦 👍🏽 🏳️‍🌈 🇲🇽 é (combining) ñ ǘ Z̷a̴l̵g̶o̷.",
    // Levels 4 to 6 are level 3 (E.2).
    "### 1\\.1.1 Level four\n\n### Level five\n\n### Level six\n\n\\####### Seven hashes is not a heading",
    "- Top A\n  - Child A1\n    - Grandchild A1a\n      - Great-grandchild\n  - Child A2\n- Top B\n  1. Numbered child\n  2. Second numbered child\n    - bullet under number\n- Top C\n",
    // Items are written with the numbers they show; a list goes on over blank lines (E.5).
    "1. First\n2. Second continuation of second\n3. Third\n\nParagraph between lists.\n\n1. Restarted one\n2. Restarted two\n3. Paren one\n4. Paren two\n",
    "- Star bullet\n- Plus bullet\n- ☐ Todo item\n- ☑ Done item\n- ☑ Done upper\n- Loose item one\n- Loose item two\n\n  Continuation paragraph of loose item two.\n",
    // An item's code block is indented under it, and the list goes on.
    "1. Step with code:\n\n   ```\n   npm install\n     indented line\n   ```\n\n2. Step with deeper code:\n\n   ```\n   def f(x):\n       return x * 2\n   ```\n\n3. Last step\n",
    "> A block quote with **bold** continued on a second line.\n\n> Second quote paragraph.\n",
    "```\nfn main() {\n    let x = vec![1, 2, 3];\n    println!(\"{:?} | {}\", x, \"a_b * c\");\n}\n\n// trailing comment\n```\n",
    "````\ntilde fence with ``` inside\n````\n\n```\nsecond block right after\n```\n",
    "| **Name** | **Qty** | **Price** | **Notes** |\n| --- | --- | --- | --- |\n",
    "| **Widget** | 10 | $1.50 | has \\| pipe |\n",
    "| *Gadget* |  | $2.00 | `code \\| pipe` |\n",
    "| ~~Old~~ | 3 |  |  |\n",
    "| [Link](https://example.com) | 0 | n/a | <br>break |\n",
    "| short row |  |  |  |\n",
    // Cells past the header's width join the last one (E.2).
    "| too | many | cells | here \\| extra \\| more |\n",
    "| **Name** | **Value** |\n| --- | --- |\n| no leading pipe | 1 |\n| second | 2 |\n",
    // A table has at most 10 columns: the rest join the last (E.2).
    "| **A** | **B** | **C** | **D** | **E** | **F** | **G** | **H** | **I** | **J \\| K \\| L** |\n",
    "| 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 \\| 11 \\| 12 |\n",
    "\n---\n",
    // A picture by URL leaves its alt text (E.3); footnotes and HTML stay as text.
    "Footnote reference\\[^1\\] and image Alt text and \\<b\\>html\\</b\\> \\<span style=\"color:red\"\\>span\\</span\\>.",
    "\\[^1\\]: The footnote text.",
    "Auto link \\<https://example.com\\> and bare https://example.com/path?a=1\\&b=2.",
    "1. foo is not a list in prose? 2024. A year.\n",
    "Final paragraph with trailing table next.\n\n| **x** | **y** |\n| --- | --- |\n| 1 | 2 |\n",
    "## 1\\. Summary",
    "### 1\\.1 Unicode",
    "## 2\\. Lists",
    "## 3\\. Quotes and code",
    "## 4\\. Tables",
];

fn report() -> String {
    SOURCE.replace("__\n", "  \n")
}

fn created(markdown: &str) -> DocsDocument {
    let mut document = DocsDocument::create().expect("create");
    document.set_markdown(1, markdown).expect("markdown");
    document
}

fn template(name: &str) -> DocsDocument {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/templates").join(format!("{name}.docx"));
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    DocsDocument::open(&format!("{name}.docx"), &bytes, None).expect("open the template")
}

fn reopened(document: &mut DocsDocument) -> DocsDocument {
    let saved = document.save_as("docx").expect("save");
    DocsDocument::open("saved.docx", &saved.bytes, None).expect("open the saved file")
}

fn ids(document: &mut DocsDocument) -> Vec<String> {
    let read = document.read_blocks(&ReadRequest { limit: Some(1), ..Default::default() }).expect("read");
    read["ids"].as_array().expect("ids").iter().map(|i| i.as_str().expect("id").to_string()).collect()
}

/// The whole document as the agent reads it: read after read, following `next`, each of at most
/// `limit` characters (12,000 when `None`). Returns what each read held, and how many there were.
fn read_all(document: &mut DocsDocument, format: &str, limit: Option<usize>) -> (Vec<Value>, usize) {
    let mut pages = Vec::new();
    let mut from = None;
    loop {
        let read = document
            .read_blocks(&ReadRequest { format: Some(format.into()), from: from.clone(), limit, ..Default::default() })
            .expect("read");
        let next = read["next"].as_str().map(str::to_string);
        pages.push(read["content"].clone());
        assert!(next.is_none() || next != from, "paging must move on");
        match next {
            Some(next) => from = Some(next),
            None => return (pages.clone(), pages.len()),
        }
    }
}

fn read_markdown(document: &mut DocsDocument) -> String {
    read_all(document, "markdown", None).0.iter().map(|page| page.as_str().expect("markdown")).collect()
}

fn read_json(document: &mut DocsDocument) -> Vec<Value> {
    read_all(document, "json", None).0.iter().flat_map(|page| page["blocks"].as_array().expect("blocks").clone()).collect()
}

fn edit(document: &mut DocsDocument, ops: Value) -> Result<Value, Error> {
    let revision = document.revision();
    document.agent_edit(revision, ops.to_string().as_bytes())
}

fn run(document: &mut DocsDocument, id: &str, params: Value) -> Value {
    let revision = document.revision();
    document.run(revision, id, params).unwrap_or_else(|e| panic!("{id}: {:?} {}", e.code, e.message))
}

fn select(document: &mut DocsDocument, anchor: (Value, usize), focus: (Value, usize)) {
    let pos = |(path, off): (Value, usize)| json!({"story": "body", "path": path, "off": off});
    run(document, "select.range", json!({"anchor": pos(anchor), "focus": pos(focus)}));
}

fn pages(document: &mut DocsDocument) -> u64 {
    document.inspect().expect("inspect")["pages"].as_u64().expect("pages")
}

fn assert_pdf(document: &mut DocsDocument, least_pages: u64) {
    let pdf = document.save_as("pdf").expect("pdf");
    assert!(pdf.bytes.starts_with(b"%PDF-"), "a PDF header");
    assert!(pdf.bytes.len() > 1000, "a PDF with content: {} bytes", pdf.bytes.len());
    let count = pages(document);
    assert!(count >= least_pages, "{count} pages, expected at least {least_pages}");
}

#[test]
fn the_markdown_of_a_long_report_is_kept() {
    let mut document = created(&report());
    let exported = document.markdown().expect("export");
    for line in EXPORTED {
        assert!(exported.contains(line), "the export lacks {line:?}:\n{exported}");
    }

    // The export reads back as itself: nothing more is lost on a second trip.
    let mut again = created(&exported);
    assert_eq!(again.markdown().expect("export"), exported);

    // What the agent reads is every block once, in order, with its id; and it creates the same text.
    let all = ids(&mut document);
    assert_eq!(all.len(), document.document().body.len());
    let read = read_markdown(&mut document);
    let marked: Vec<&str> = read.lines().filter_map(|l| l.strip_prefix("<!-- b:")?.strip_suffix(" -->")).collect();
    assert_eq!(marked, all);
    // (`(empty)` is how a read shows the empty paragraph between two tables, SPEC C.)
    let unmarked: String = read.lines().filter(|l| !l.starts_with("<!-- b:") && *l != "(empty)").map(|l| format!("{l}\n")).collect();
    let mut from_read = created(&unmarked);
    assert_eq!(read_plain(&mut from_read), read_plain(&mut document), "a document created from a read has the same text");

    // Formatting the export doesn't write is in the model: alignment of the table's columns.
    let blocks = read_json(&mut document);
    assert_eq!(blocks.len(), all.len());
    let table = blocks.iter().map(|b| &b["block"]).find(|b| b["type"] == "table").expect("a table");
    let aligns: Vec<&Value> = table["rows"][1]["cells"].as_array().expect("cells").iter().map(|c| &c["blocks"][0]["align"]).collect();
    assert_eq!(aligns, [&json!("left"), &json!("right"), &json!("center"), &Value::Null]);

    // The outline has every block, and the headings with their levels.
    let outline = document.outline().expect("outline");
    let entries = outline["blocks"].as_array().expect("blocks");
    assert_eq!(entries.iter().map(|e| e["id"].as_str().expect("id")).collect::<Vec<_>>(), all);
    let headings: Vec<(&str, &str)> = entries
        .iter()
        .filter_map(|e| Some((e["style"].as_str()?, e["text"].as_str()?)))
        .filter(|(style, _)| style.starts_with("Heading"))
        .collect();
    assert_eq!(
        headings,
        [
            ("Heading1", "Quarterly Engineering Review — Q3 2026"),
            ("Heading2", "1. Summary"),
            ("Heading3", "1.1 Unicode"),
            ("Heading3", "1.1.1 Level four"),
            ("Heading3", "Level five"),
            ("Heading3", "Level six"),
            ("Heading2", "2. Lists"),
            ("Heading2", "3. Quotes and code"),
            ("Heading2", "4. Tables"),
            ("Heading2", "5. Misc"),
        ]
    );

    // Saved and opened again it is the same document, block for block.
    let mut saved = reopened(&mut document);
    assert_eq!(ids(&mut saved), all);
    assert_eq!(read_json(&mut saved), blocks);
    assert_eq!(saved.markdown().expect("export"), exported);
    assert_pdf(&mut document, 3);
}

fn read_plain(document: &mut DocsDocument) -> String {
    document.outline().expect("outline")["plainText"].as_str().expect("plain text").to_string()
}

#[test]
fn every_template_takes_the_report() {
    let blank = created(&report()).markdown().expect("export");
    for name in TEMPLATES {
        let mut document = template(name);
        assert!(!ids(&mut document).is_empty(), "{name}: the template has content");
        let set = document.set_markdown(1, &report()).expect("markdown");
        let all = ids(&mut document);
        assert_eq!(set["blocks"].as_u64(), Some(all.len() as u64), "{name}");
        assert_eq!(document.markdown().expect("export"), blank, "{name}: the same Markdown as on a blank document");
        let blocks = read_json(&mut document);
        let mut saved = reopened(&mut document);
        assert_eq!(ids(&mut saved), all, "{name}: ids after a save");
        assert_eq!(read_json(&mut saved), blocks, "{name}: blocks after a save");
        assert_pdf(&mut document, 3);
    }
}

#[test]
fn reads_page_through_the_document_and_pick_blocks() {
    let mut document = created(&report());
    let all = ids(&mut document);

    // The first block always comes, whatever the limit; `next` is the first block left out.
    let first = document.read_blocks(&ReadRequest { limit: Some(1), ..Default::default() }).expect("read");
    assert_eq!(first["content"].as_str().expect("content").matches("<!-- b:").count(), 1);
    assert_eq!(first["next"], json!(all[1]));

    for format in ["markdown", "json"] {
        // Whole blocks up to the cap; a block longer than the cap is a read of its own.
        let (reads, count) = read_all(&mut document, format, Some(1000));
        assert!(count > 3, "{format}: {count} reads");
        let mut seen = Vec::new();
        for read in &reads {
            let (size, held): (usize, Vec<String>) = match read.as_str() {
                Some(text) => (
                    text.chars().count(),
                    text.lines().filter_map(|l| Some(l.strip_prefix("<!-- b:")?.strip_suffix(" -->")?.to_string())).collect(),
                ),
                None => {
                    let blocks = read["blocks"].as_array().expect("blocks");
                    (
                        blocks.iter().map(|b| b["block"].to_string().chars().count()).sum(),
                        blocks.iter().map(|b| b["id"].as_str().expect("id").to_string()).collect(),
                    )
                }
            };
            assert!(size <= 1000 || held.len() == 1, "{format}: a read of {size} characters and {} blocks", held.len());
            seen.extend(held);
        }
        assert_eq!(seen, all, "{format}: every block once, in order");
    }

    // Chosen blocks come in document order; `from` cuts the choice.
    let picked = vec![all[40].clone(), all[3].clone(), all[17].clone()];
    let read = document
        .read_blocks(&ReadRequest { format: Some("json".into()), blocks: Some(picked.clone()), ..Default::default() })
        .expect("read");
    let got: Vec<&str> = read["content"]["blocks"].as_array().expect("blocks").iter().map(|b| b["id"].as_str().expect("id")).collect();
    assert_eq!(got, [&all[3], &all[17], &all[40]]);
    let read = document
        .read_blocks(&ReadRequest { format: Some("json".into()), blocks: Some(picked), from: Some(all[17].clone()), ..Default::default() })
        .expect("read");
    let got: Vec<&str> = read["content"]["blocks"].as_array().expect("blocks").iter().map(|b| b["id"].as_str().expect("id")).collect();
    assert_eq!(got, [&all[17], &all[40]]);

    // Ids that aren't current are named.
    for request in [
        ReadRequest { blocks: Some(vec![all[0].clone(), "999-abcdef".into()]), ..Default::default() },
        ReadRequest { from: Some("3-000000".into()), ..Default::default() },
    ] {
        let error = document.read_blocks(&request).expect_err("a stale id");
        assert_eq!(error.code, ErrorCode::StaleIds, "{}", error.message);
        assert_eq!(error.ids.len(), 1, "{}", error.message);
    }
    let error = document.read_blocks(&ReadRequest { format: Some("html".into()), ..Default::default() }).expect_err("an unknown format");
    assert_eq!(error.code, ErrorCode::Invalid, "{}", error.message);
}

#[test]
fn ops_of_every_kind_change_the_report() {
    let mut document = created(&report());
    let start = document.markdown().expect("export");
    let depth = document.undo_depth();
    let before = ids(&mut document);
    let outline = document.outline().expect("outline");
    let at = |text: &str| -> usize {
        let entries = outline["blocks"].as_array().expect("blocks");
        entries.iter().position(|e| e["text"].as_str().is_some_and(|t| t.starts_with(text))).unwrap_or_else(|| panic!("no block {text:?}"))
    };
    let (title, summary, unicode, first, table, last_table) =
        (at("Quarterly"), at("1. Summary"), at("中文段落"), at("First"), at("Name Qty"), before.len() - 1);
    let edited = edit(
        &mut document,
        json!({"ops": [
            {"op": "insert_after", "id": "start", "markdown": "Confidential"},
            {"op": "insert_after", "id": before[summary], "markdown": "### Added\n\n- new *bullet*\n  1. nested number\n\n| k | v |\n|---|---|\n| a | 1 |\n\n```\ncode line\n```\n\n> quoted"},
            {"op": "replace", "id": before[title], "markdown": "# Quarterly Engineering Review — **Final**"},
            {"op": "delete", "id": before[unicode + 1]},
            {"op": "set_style", "id": before[unicode], "style": "Quote"},
            {"op": "set_run_props", "id": before[unicode], "props": {"bold": true, "italic": true, "strike": true, "underline": "double", "size": 28, "font": "Georgia", "color": "C00000", "highlight": "yellow"}},
            {"op": "set_para_props", "id": before[unicode], "props": {"align": "justify", "space_before": 12, "space_after": 6, "line_spacing": 1.15, "indent_left": 36, "indent_right": 18, "indent_first": -18, "shading": "F5F5F5", "border_bottom": "CBD5E1", "border_left": "0F4761", "keep_next": true, "page_break_before": true}},
            {"op": "set_list", "id": before[first], "kind": "bullet", "level": 1},
            {"op": "set_list", "id": before[first + 1], "kind": "number", "level": 0, "restart": true},
            {"op": "set_list", "id": before[first + 2], "kind": "none"},
            {"op": "set_table_props", "id": before[table], "props": {"columns": [180, 96, 96, 96], "header_row": true, "header_shading": "1B365D", "stripe_shading": "F8FAFC", "borders": "horizontal"}},
            {"op": "insert_image", "id": before[table], "data": PNG, "width": 144, "alt": "Chart of Q3", "align": "center"},
            {"op": "insert_after", "id": before[last_table], "markdown": "Appended at the end."},
        ]}),
    )
    .expect("edit");
    assert_eq!(edited["revision"].as_u64(), Some(3));
    let after = ids(&mut document);
    // One block in at the top, 6 after the summary (the table brings no paragraph: one follows),
    // one out, a picture in and one at the end.
    assert_eq!(after.len(), before.len() + 1 + 6 - 1 + 1 + 1);
    let changed: Vec<&str> = edited["changed"].as_array().expect("changed").iter().map(|i| i.as_str().expect("id")).collect();
    assert!(changed.iter().all(|id| after.iter().any(|now| now == id)), "changed ids are current ids");
    assert_eq!(changed.len(), 1 + 6 + 1 + 1 + 3 + 1 + 1 + 1);

    let exported = document.markdown().expect("export");
    for line in [
        "Confidential\n\n# Quarterly Engineering Review — **Final**\n",
        "## 1\\. Summary\n\n### Added\n\n- new *bullet*\n  1. nested number\n\n| **k** | **v** |\n| --- | --- |\n| a | 1 |\n\n```\ncode line\n```\n\n> quoted\n",
        "> ***~~中文段落：这是一个测试。日本語のテキスト。한국어 텍스트.~~***\n\nEmoji:",
        "  - First\n1. Second continuation of second\n\nThird\n",
        "![Chart of Q3]()\n",
        "| 1 | 2 |\n\nAppended at the end.\n",
    ] {
        assert!(exported.contains(line), "the export lacks {line:?}:\n{exported}");
    }
    assert!(!exported.contains("العربية"), "the deleted block is gone");

    let blocks = read_json(&mut document);
    let styled = &blocks[unicode + 1 + 6]["block"];
    assert_eq!((&styled["style"], &styled["align"], &styled["indent"]), (&json!("Quote"), &json!("justify"), &json!(36.0)), "{styled}");
    assert_eq!(
        styled["inlines"][0]["props"],
        json!({"bold": true, "italic": true, "strike": true, "underline": "double", "size": 28, "font": "Georgia", "color": "C00000", "highlight": "yellow"})
    );
    let paragraph = document.document().body[unicode + 1 + 6].as_para().expect("paragraph").props.clone();
    assert_eq!((paragraph.space_before, paragraph.space_after), (Some(12.0), Some(6.0)));
    assert_eq!((paragraph.keep_next, paragraph.page_break_before), (Some(true), Some(true)));
    assert!(paragraph.shading.is_some() && paragraph.borders.is_some(), "{paragraph:?}");
    let picture = blocks.iter().map(|b| &b["block"]["inlines"][0]).find(|i| i["type"] == "image").expect("the picture");
    assert_eq!((&picture["width"], &picture["height"], &picture["alt"]), (&json!(144.0), &json!(144.0), &json!("Chart of Q3")));
    let widths = blocks.iter().map(|b| &b["block"]).find(|b| b["type"] == "table" && b["columns"][0] == 3600).expect("the table");
    assert_eq!(widths["columns"], json!([3600, 1920, 1920, 1920]));

    // The edited document saves, opens and exports like any other.
    let mut saved = reopened(&mut document);
    assert_eq!(ids(&mut saved), after);
    assert_eq!(read_json(&mut saved), blocks);
    assert_pdf(&mut document, 3);

    // Ids are positional: the ones read before the edit are refused, and named.
    let stale =
        edit(&mut document, json!([{"op": "delete", "id": before[last_table]}, {"op": "replace", "id": before[title], "markdown": "x"}]))
            .expect_err("stale ids");
    assert_eq!(stale.code, ErrorCode::StaleIds, "{}", stale.message);
    assert_eq!(stale.ids, [before[last_table].clone(), before[title].clone()]);

    // Removing the style, then one undo step for each edit, back to the start; and forward again.
    edit(&mut document, json!([{"op": "set_style", "id": after[unicode + 1 + 6], "style": null}])).expect("edit");
    let end = document.markdown().expect("export");
    assert!(end.contains("\n***~~中文段落"), "the Quote style is off");
    assert_eq!(document.undo_depth(), depth + 2);
    run(&mut document, "edit.undo", json!({}));
    assert_eq!(document.markdown().expect("export"), exported);
    run(&mut document, "edit.undo", json!({}));
    assert_eq!(document.markdown().expect("export"), start);
    assert_eq!(ids(&mut document), before);
    run(&mut document, "edit.redo", json!({}));
    run(&mut document, "edit.redo", json!({}));
    assert_eq!(document.markdown().expect("export"), end);
}

#[test]
fn a_batch_is_applied_whole_or_not_at_all() {
    let mut document = created(&report());
    let start = document.markdown().expect("export");
    let all = ids(&mut document);
    let revision = document.revision();
    let good = json!({"op": "replace", "id": all[0], "markdown": "# Changed"});
    let table = document.document().body.iter().position(|b| b.as_para().is_none()).expect("a table");

    // One op that can't be applied stops the whole batch, and the message says which and why.
    let refused: [(Value, ErrorCode, &str); 12] = [
        (json!({"op": "delete", "id": "999-abcdef"}), ErrorCode::StaleIds, "read"),
        (json!({"op": "set_style", "id": all[1], "style": "NoSuchStyle"}), ErrorCode::UnknownStyle, "Available: Normal"),
        (json!({"op": "frobnicate", "id": all[1]}), ErrorCode::InvalidOps, "op 2"),
        (json!({"op": "replace", "id": all[1]}), ErrorCode::InvalidOps, "markdown"),
        (json!({"op": "replace", "id": all[1], "markdown": ""}), ErrorCode::InvalidOps, "op 2"),
        (json!({"op": "set_run_props", "id": all[1], "props": {"color": "red"}}), ErrorCode::InvalidOps, "color"),
        (json!({"op": "set_run_props", "id": all[1], "props": {"fontSize": 14}}), ErrorCode::InvalidOps, "no props.fontSize"),
        (json!({"op": "set_para_props", "id": all[1], "props": {"space_before": -4}}), ErrorCode::InvalidOps, "space_before"),
        (json!({"op": "set_list", "id": all[1], "kind": "bullet", "level": 12}), ErrorCode::InvalidOps, "level"),
        (json!({"op": "set_table_props", "id": all[1], "props": {"borders": "all"}}), ErrorCode::InvalidOps, "table"),
        (json!({"op": "set_style", "id": all[table], "style": "Quote"}), ErrorCode::InvalidOps, "table"),
        (json!({"op": "insert_image", "id": all[1], "data": "bm90IGEgcGljdHVyZQ=="}), ErrorCode::InvalidOps, "op 2"),
    ];
    for (bad, code, said) in refused {
        let error = match edit(&mut document, json!([good, bad])) {
            Err(error) => error,
            Ok(_) => panic!("{bad} was applied"),
        };
        assert_eq!(error.code, code, "{bad}: {}", error.message);
        assert!(error.message.contains(said), "{bad}: {:?} should say {said:?}", error.message);
        assert_eq!(document.revision(), revision, "{bad}");
        assert_eq!(document.markdown().expect("export"), start, "{bad}");
    }
    assert_eq!(ids(&mut document), all);

    // 1 to 200 ops (D.1).
    for ops in [json!([]), json!({"ops": []}), Value::Array(vec![good.clone(); 201])] {
        let error = edit(&mut document, ops).expect_err("an ops file of the wrong size");
        assert_eq!(error.code, ErrorCode::InvalidOps, "{}", error.message);
        assert!(error.message.contains("1 to 200"), "{}", error.message);
    }
    assert_eq!(document.markdown().expect("export"), start);

    // 200 ops in one batch: every block the report has takes one or more.
    let ops: Vec<Value> = (0..200)
        .map(|n| match n % 4 {
            0 => json!({"op": "insert_after", "id": all[n % all.len()], "markdown": format!("Inserted {n}")}),
            1 => json!({"op": "set_para_props", "id": all[1], "props": {"space_after": n}}),
            2 => json!({"op": "set_run_props", "id": all[n % 5], "props": {"bold": n % 8 == 2}}),
            _ => json!({"op": "insert_after", "id": "start", "markdown": format!("- top {n}")}),
        })
        .collect();
    let edited = edit(&mut document, json!({"ops": ops})).expect("200 ops");
    assert_eq!(edited["revision"].as_u64(), Some(revision + 1));
    assert_eq!(ids(&mut document).len(), all.len() + 100);
    let exported = document.markdown().expect("export");
    assert_eq!(exported.matches("Inserted ").count(), 50);
    // Insertions at one place keep the order they were written in.
    assert!(exported.starts_with("- top 3\n- top 7\n- top 11\n"), "{}", &exported[..80]);
    // The last of the ops on one property wins.
    let spaced =
        document.document().body.iter().filter_map(|b| b.as_para()).find(|p| p.text.starts_with("Prepared by")).expect("the paragraph");
    assert_eq!(spaced.props.space_after, Some(197.0));
    let mut saved = reopened(&mut document);
    assert_eq!(ids(&mut saved), ids(&mut document));
    run(&mut document, "edit.undo", json!({}));
    assert_eq!(document.markdown().expect("export"), start);
}

#[test]
fn the_editor_s_commands_change_the_report_and_undo_step_by_step() {
    let mut document = created(&report());
    let start = document.markdown().expect("export");
    let depth = document.undo_depth();
    let outline = document.outline().expect("outline");
    let entries = outline["blocks"].as_array().expect("blocks");
    let at = |text: &str| entries.iter().position(|e| e["text"].as_str().is_some_and(|t| t.starts_with(text))).expect("the block");
    let (prepared, paragraph, table) = (at("Prepared by"), at("Paragraph between"), at("Name Value"));

    select(&mut document, (json!([prepared]), 0), (json!([prepared]), 8));
    for command in ["format.bold", "format.italic", "format.underline", "format.strikethrough", "format.superscript"] {
        run(&mut document, command, json!({}));
    }
    run(&mut document, "format.color", json!({"color": "C00000"}));
    run(&mut document, "format.highlight", json!({"color": "yellow"}));
    run(&mut document, "format.size", json!({"size": 18}));
    run(&mut document, "format.font", json!({"name": "Courier New"}));
    let run_props = read_json(&mut document)[prepared]["block"]["inlines"][0].clone();
    assert_eq!(run_props["text"], json!("Prepared"));
    for (key, value) in [
        ("bold", json!(true)),
        ("italic", json!(true)),
        ("strike", json!(true)),
        ("vertAlign", json!("superscript")),
        ("color", json!("C00000")),
    ] {
        assert_eq!(run_props["props"][key], value, "{key}: {run_props}");
    }
    assert_eq!((&run_props["props"]["size"], &run_props["props"]["font"]), (&json!(36), &json!("Courier New")));

    select(&mut document, (json!([paragraph]), 3), (json!([paragraph]), 3));
    for command in ["para.alignCenter", "para.numbering", "para.bullets", "para.indent", "para.heading2"] {
        run(&mut document, command, json!({}));
    }
    assert!(document.markdown().expect("export").contains("\n## Paragraph between lists.\n"));

    // The pipe-less table: 3 rows of 2. The caret goes into what is inserted, so the rows are
    // above and below each other, and the columns side by side.
    select(&mut document, (json!([table, 1, 1, 0]), 0), (json!([table, 1, 1, 0]), 0));
    for command in ["table.insertRowAbove", "table.insertRowBelow", "table.insertColumnLeft", "table.insertColumnRight"] {
        run(&mut document, command, json!({}));
    }
    let grown = "| **Name** |  |  | **Value** |\n| --- | --- | --- | --- |\n|  |  |  |  |\n|  |  |  |  |\n| no leading pipe |  |  | 1 |\n| second |  |  | 2 |\n";
    assert!(document.markdown().expect("export").contains(grown), "{}", document.markdown().expect("export"));
    select(&mut document, (json!([table, 0, 0, 0]), 0), (json!([table, 0, 1, 0]), 0));
    run(&mut document, "table.merge", json!({}));
    assert_eq!(read_json(&mut document)[table]["block"]["rows"][0]["cells"].as_array().map(Vec::len), Some(3), "two cells are one");
    run(&mut document, "table.split", json!({"columns": 2}));
    assert!(document.markdown().expect("export").contains(grown), "split again");
    select(&mut document, (json!([table, 2, 1, 0]), 0), (json!([table, 2, 1, 0]), 0));
    run(&mut document, "table.deleteRow", json!({}));
    select(&mut document, (json!([table, 1, 1, 0]), 0), (json!([table, 1, 1, 0]), 0));
    run(&mut document, "table.deleteColumn", json!({}));
    let shrunk = "| **Name** |  | **Value** |\n| --- | --- | --- |\n|  |  |  |\n| no leading pipe |  | 1 |\n| second |  | 2 |\n";
    assert!(document.markdown().expect("export").contains(shrunk), "{}", document.markdown().expect("export"));

    run(&mut document, "caret.docEnd", json!({}));
    run(&mut document, "insert.picture", json!({"data": PNG, "width": 100}));
    // The new picture is selected: the caret goes after it, or the table would take its place.
    run(&mut document, "caret.docEnd", json!({}));
    run(&mut document, "insert.table", json!({"rows": 3, "cols": 3}));
    run(&mut document, "text.insert", json!({"text": "cell text 👍🏽"}));
    run(&mut document, "insert.link", json!({"url": "https://example.com", "text": "link"}));
    let end = document.markdown().expect("export");
    assert!(end.contains("![image]()"), "the picture: {end}");
    assert!(end.contains("| cell text 👍🏽[link](https://example.com) |  |  |\n"), "{end}");

    let blocks = read_json(&mut document);
    let mut saved = reopened(&mut document);
    assert_eq!(read_json(&mut saved), blocks);
    assert_pdf(&mut document, 3);

    // Every step undone gives the first document; every step redone, the last.
    let mut steps = 0;
    while document.undo_depth() > depth {
        run(&mut document, "edit.undo", json!({}));
        steps += 1;
        assert!(steps <= 100, "undo never reaches the start");
    }
    assert!(steps >= 20, "{steps} steps");
    assert_eq!(document.markdown().expect("export"), start);
    for _ in 0..steps {
        run(&mut document, "edit.redo", json!({}));
    }
    assert_eq!(document.markdown().expect("export"), end);
    assert_eq!(read_json(&mut document), blocks);
}

/// `sections` sections of a heading, a paragraph and two list items, then a table of `rows` rows
/// and `columns` columns.
fn long_markdown(sections: usize, rows: usize, columns: usize) -> String {
    let mut markdown = String::new();
    for i in 0..sections {
        markdown.push_str(&format!(
            "## Section {i}\n\nParagraph {i} with **bold** and *italic* text that goes on for a while to fill the line and wrap around the page width at least once or twice.\n\n- item a {i}\n- item b {i}\n\n"
        ));
    }
    let row = |cell: &dyn Fn(usize) -> String| format!("| {} |\n", (0..columns).map(cell).collect::<Vec<_>>().join(" | "));
    markdown.push_str(&row(&|c| format!("H{c}")));
    markdown.push_str(&row(&|_| "---".into()));
    for r in 0..rows {
        markdown.push_str(&row(&|c| format!("r{r}c{c}")));
    }
    markdown
}

/// Imports, reads, edits, saves, opens and exports a document of `sections` sections and one
/// 100 × 20 table; each step within `budget`.
fn long_document(sections: usize, least_pages: u64, budget: Duration) {
    let timed = |what: &str, since: Instant| assert!(since.elapsed() < budget, "{what} took {:?}", since.elapsed());
    let markdown = long_markdown(sections, 100, 20);
    let now = Instant::now();
    let mut document = created(&markdown);
    timed("the import", now);
    let all = ids(&mut document);
    // Four blocks a section, the table, and the paragraph that follows a last table.
    assert_eq!(all.len(), sections * 4 + 2);

    // No cell's text is lost: the columns past the tenth are in the tenth (E.2).
    let exported = document.markdown().expect("export");
    for (r, c) in [(0, 0), (0, 19), (37, 9), (37, 10), (99, 0), (99, 19)] {
        assert!(exported.contains(&format!("r{r}c{c} ")), "r{r}c{c} is in the table");
    }
    assert_eq!(exported.matches("\n| r").count(), 100);
    assert!(exported.contains("| **H9 \\| H10 \\|"));

    let now = Instant::now();
    let (pages, count) = read_all(&mut document, "markdown", None);
    timed("reading every page", now);
    assert!(count > sections / 60, "{count} reads");
    let read: String = pages.iter().map(|page| page.as_str().expect("markdown")).collect();
    assert_eq!(read.matches("<!-- b:").count(), all.len());

    let now = Instant::now();
    let step = all.len() / 200;
    let ops: Vec<Value> = (0..200).map(|n| json!({"op": "replace", "id": all[n * step], "markdown": format!("Replaced {n}")})).collect();
    let edited = edit(&mut document, json!({"ops": ops})).expect("edit");
    timed("200 ops", now);
    assert_eq!(edited["changed"].as_array().map(Vec::len), Some(200));

    let now = Instant::now();
    let mut saved = reopened(&mut document);
    timed("saving and opening", now);
    assert_eq!(ids(&mut saved), ids(&mut document));
    assert_eq!(saved.markdown().expect("export"), document.markdown().expect("export"));

    let now = Instant::now();
    assert_pdf(&mut document, least_pages);
    timed("the PDF", now);
}

#[test]
fn a_long_document_with_a_wide_table_is_handled() {
    long_document(150, 30, Duration::from_secs(20));
}

#[test]
#[ignore = "takes tens of seconds in a test build: 12,000 blocks and 600 pages"]
fn a_document_of_hundreds_of_pages_is_handled() {
    long_document(3000, 500, Duration::from_secs(120));
}

#[test]
fn one_huge_paragraph_and_unbalanced_markers_are_handled() {
    // 750 KB in one paragraph.
    let mut document = created(&"word ".repeat(150_000));
    assert_eq!(ids(&mut document).len(), 1);
    let read = document.read_blocks(&ReadRequest::default()).expect("read");
    assert!(read["next"].is_null(), "the first block always comes whole");
    assert_eq!(read["content"].as_str().map(|text| text.matches("word").count()), Some(150_000));
    let mut saved = reopened(&mut document);
    assert_eq!(ids(&mut saved), ids(&mut document));

    // Openers that never close: read in linear time, kept as text.
    let unbalanced = "*a **b ".repeat(20_000) + &"[x](".repeat(20_000) + &"`".repeat(40_000);
    let now = Instant::now();
    let mut document = created(&unbalanced);
    assert!(now.elapsed() < Duration::from_secs(20), "the import took {:?}", now.elapsed());
    let text = read_plain(&mut document);
    assert_eq!(text.matches("[x](").count(), 20_000);
    assert_eq!(text.matches('`').count(), 40_000);
}
