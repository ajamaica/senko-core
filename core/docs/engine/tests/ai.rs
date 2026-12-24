//! The AI actions on an open document: undo steps, revisions, the caret after an agent edit,
//! section breaks kept through edits, and Draft's Keep.
use senko_docs_engine::DocsDocument;
use senko_docs_engine::agent::{KeepRequest, ReadRequest};
use senko_docs_engine::ai::draft;
use serde_json::{Value, json};

fn ids(document: &mut DocsDocument) -> Vec<String> {
    let read = document.read_blocks(&ReadRequest::default()).expect("read");
    read["ids"].as_array().expect("ids").iter().map(|i| i.as_str().expect("id").to_string()).collect()
}

fn inspect(document: &mut DocsDocument) -> Value {
    document.inspect().expect("inspect")
}

fn caret(document: &mut DocsDocument, block: usize, off: usize) {
    let pos = json!({"story": "body", "path": [block], "off": off});
    let revision = document.revision();
    document.run(revision, "select.range", json!({"anchor": pos, "focus": pos})).expect("caret");
}

#[test]
fn an_agent_edit_is_one_undo_step_and_moves_the_caret_with_its_block() {
    let mut document = DocsDocument::create().expect("create");
    let set = document.set_markdown(1, "One\n\nTwo\n\nThree").expect("markdown");
    assert_eq!((set["revision"].as_u64(), set["blocks"].as_u64()), (Some(2), Some(3)));
    caret(&mut document, 2, 2);
    let before = ids(&mut document);
    let ops = json!([{"op": "insert_after", "id": before[0], "markdown": "New"}]).to_string();
    let edited = document.agent_edit(2, ops.as_bytes()).expect("edit");
    assert_eq!(edited["revision"], json!(3));
    assert_eq!(edited["changed"].as_array().map(Vec::len), Some(1));
    assert_eq!(edited["plainText"], json!("One New Two Three"));
    let state = inspect(&mut document);
    assert_eq!(state["undo"], json!("Senko Edit"));
    assert_eq!(state["selection"]["focus"]["path"], json!([3]), "the caret moves with its block");
    assert_eq!(state["selection"]["focus"]["off"], json!(2));
    // Ids are positional: those after the insertion are stale now.
    let later = json!([{"op": "delete", "id": before[2]}]).to_string();
    let stale = document.agent_edit(3, later.as_bytes()).unwrap_err();
    assert_eq!((stale.code, stale.ids.len()), (senko_docs_engine::ErrorCode::StaleIds, 1), "{}", stale.message);
    document.run(3, "edit.undo", json!({})).expect("undo");
    assert_eq!(document.markdown().expect("markdown"), "One\n\nTwo\n\nThree\n");
    assert_eq!(ids(&mut document), before);
}

#[test]
fn nested_lists_preserve_levels_and_share_multilevel_num_id() {
    let mut document = DocsDocument::create().expect("create");
    let md = "- Top A\n    - Child A1\n        - Grandchild A1a\n    - Child A2\n- Top B\n\t- Child B1\n\n• Unicode bullet\n-\tTab bullet\n- [ ] Todo\n- [x] Done\n\n3. Third\n    1. Sub-first\n4. Fourth\n";
    document.set_markdown(1, md).expect("markdown");
    let read = document.read_blocks(&ReadRequest { format: Some("json".into()), ..Default::default() }).expect("json read");
    let blocks = read["content"]["blocks"].as_array().expect("blocks");

    // 4-space and tab nested bullets step 0 -> 1 -> 2 -> 1 -> 0 -> 1 and all share one numId.
    let top_num = blocks[0]["block"]["list"]["numId"].as_u64().expect("numId");
    let expected = [(0, "Top A"), (1, "Child A1"), (2, "Grandchild A1a"), (1, "Child A2"), (0, "Top B"), (1, "Child B1")];
    for (idx, (level, text)) in expected.iter().enumerate() {
        let b = &blocks[idx]["block"];
        assert_eq!(b["list"]["kind"], json!("bullet"), "idx {idx}");
        assert_eq!(b["list"]["level"], json!(*level), "idx {idx} ({text})");
        assert_eq!(b["list"]["numId"].as_u64(), Some(top_num), "idx {idx} shares multilevel numId");
        assert_eq!(b["inlines"][0]["text"], json!(*text));
    }
    // Unicode bullets, tab-after-marker, and task checkboxes parse as list items.
    assert_eq!(blocks[6]["block"]["list"]["kind"], json!("bullet"));
    assert_eq!(blocks[6]["block"]["inlines"][0]["text"], json!("Unicode bullet"));
    assert_eq!(blocks[7]["block"]["list"]["kind"], json!("bullet"));
    assert_eq!(blocks[7]["block"]["inlines"][0]["text"], json!("Tab bullet"));
    assert_eq!(blocks[8]["block"]["inlines"][0]["text"], json!("☐ Todo"));
    assert_eq!(blocks[9]["block"]["inlines"][0]["text"], json!("☑ Done"));
    // Ordered list starts at 3, nested 4-space item is level 1 sharing the same numId.
    let ord_num = blocks[10]["block"]["list"]["numId"].as_u64().expect("ord numId");
    assert_eq!(blocks[10]["block"]["list"]["kind"], json!("number"));
    assert_eq!(blocks[10]["block"]["list"]["level"], json!(0));
    assert_eq!(blocks[11]["block"]["list"]["level"], json!(1));
    assert_eq!(blocks[11]["block"]["list"]["numId"].as_u64(), Some(ord_num));
    assert_eq!(blocks[12]["block"]["list"]["level"], json!(0));
    assert_eq!(blocks[12]["block"]["list"]["numId"].as_u64(), Some(ord_num));
    let num_entry = document.document().numbering.num(ord_num as u32).expect("num");
    assert_eq!(num_entry.start_overrides, vec![(0, 3)]);
}

#[test]
fn editing_a_list_continues_the_existing_list_and_new_ops_format_blocks() {
    let mut document = DocsDocument::create().expect("create");
    document.set_markdown(1, "1. First\n2. Second\n\n| Col A | Col B |\n|:---|---:|\n| a | 1 |\n| b | 2 |\n").expect("markdown");
    let before = ids(&mut document);
    let rev = document.revision();
    let orig_num = document.document().body[0].as_para().and_then(|p| p.props.numbering).expect("num").num;

    // Tiny valid 1x1 PNG (base64).
    let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let ops = json!([
        {"op": "insert_after", "id": before[1], "markdown": "3. Third"},
        {"op": "replace", "id": before[0], "markdown": "1. First updated"},
        {"op": "set_para_props", "id": before[1], "props": {"align": "center", "space_before": 6, "space_after": 12, "border_bottom": "0F4761", "shading": "F5F5F5"}},
        {"op": "set_list", "id": before[1], "kind": "number", "level": 1},
        {"op": "set_table_props", "id": before[2], "props": {"columns": [200, 268], "header_row": true, "header_shading": "1B365D", "stripe_shading": "F8FAFC", "borders": "horizontal"}},
        {"op": "insert_image", "id": before[2], "data": png_b64, "width": 144, "alt": "Pixel", "align": "center"}
    ])
    .to_string();
    let edited = document.agent_edit(rev, ops.as_bytes()).expect("agent_edit");
    assert!(edited["changed"].as_array().is_some_and(|c| c.len() >= 5));

    let body = &document.document().body;
    // Replaced item 0, modified item 1, and inserted item 2 all stayed on the original numId!
    assert_eq!(body[0].as_para().and_then(|p| p.props.numbering).map(|n| n.num), Some(orig_num));
    assert_eq!(body[1].as_para().and_then(|p| p.props.numbering).map(|n| (n.num, n.level)), Some((orig_num, 1)));
    assert_eq!(body[2].as_para().and_then(|p| p.props.numbering).map(|n| n.num), Some(orig_num));
    let p1 = body[1].as_para().expect("p1");
    assert_eq!(p1.props.align, Some(wordcraft_doc::Align::Center));
    assert_eq!(p1.props.space_before, Some(6.0));
    assert_eq!(p1.props.space_after, Some(12.0));
    assert!(p1.props.borders.as_ref().and_then(|b| b.bottom).is_some());
    assert_eq!(p1.props.shading, Some(wordcraft_doc::Rgb(0xF5, 0xF5, 0xF5)));

    let table = match &*body[3] {
        wordcraft_doc::Block::Table(t) => t,
        _ => panic!("expected table at 3"),
    };
    assert_eq!(table.grid, vec![200.0, 268.0]);
    assert!(table.rows[0].props.header);
    assert_eq!(table.rows[0].cells[0].props.shading, Some(wordcraft_doc::Rgb(0x1B, 0x36, 0x5D)));
    assert_eq!(table.rows[2].cells[0].props.shading, Some(wordcraft_doc::Rgb(0xF8, 0xFA, 0xFC)));

    let img_para = body[4].as_para().expect("image paragraph");
    assert_eq!(img_para.props.align, Some(wordcraft_doc::Align::Center));
    assert!(
        matches!(img_para.objects.first(), Some(wordcraft_doc::InlineObject::Image { w, h, alt, .. }) if (*w - 144.0).abs() < 0.1 && (*h - 144.0).abs() < 0.1 && alt == "Pixel")
    );

    // Round-trip save as docx succeeds cleanly.
    let saved = document.save_as("docx").expect("save docx");
    assert!(saved.bytes.starts_with(b"PK"));
}

#[test]
fn an_edit_that_changes_nothing_keeps_the_revision() {
    let mut document = DocsDocument::create().expect("create");
    document.set_markdown(1, "Plain").expect("markdown");
    let id = ids(&mut document)[0].clone();
    let ops = json!([{"op": "set_style", "id": id, "style": null}]).to_string();
    let edited = document.agent_edit(2, ops.as_bytes()).expect("edit");
    assert_eq!(edited["revision"], json!(2));
    assert_eq!(document.revision(), 2);
}

#[test]
fn section_breaks_survive_replace_and_delete() {
    let mut document = DocsDocument::create().expect("create");
    document.set_markdown(1, "A\n\nB\n\nC").expect("markdown");
    caret(&mut document, 1, 1);
    document.run(2, "layout.break", json!({"kind": "nextPage"})).expect("section break");
    let sections = |d: &DocsDocument| d.document().sections().len();
    assert_eq!(sections(&document), 2);
    // B ends the first section; replacing it with a table keeps the break after the table.
    let ids_now = ids(&mut document);
    let revision = document.revision();
    let ops = json!([{"op": "replace", "id": ids_now[1], "markdown": "| x |\n|---|\n| 1 |"}]).to_string();
    document.agent_edit(revision, ops.as_bytes()).expect("replace");
    assert_eq!(sections(&document), 2);
    // Deleting the paragraph that ends the section moves the break to the paragraph before it,
    // or keeps an empty paragraph to end it.
    let ids_now = ids(&mut document);
    let with_break = document.document().sections()[0].0;
    let revision = document.revision();
    let ops = json!([{"op": "delete", "id": ids_now[with_break]}]).to_string();
    document.agent_edit(revision, ops.as_bytes()).expect("delete");
    assert_eq!(sections(&document), 2);
    // Draft's Keep over the paragraph that ends the section keeps the break too.
    let with_break = document.document().sections()[0].0;
    let request = draft::Request {
        instruction: Some("Rewrite.".into()),
        selection: Some(draft::Selection { anchor: json!({"block": 0, "off": 0}), focus: json!({"block": with_break, "off": 0}) }),
        ..draft::Request::default()
    };
    let asked = document.draft_request(&request).expect("request");
    let target: draft::Target = serde_json::from_value(asked["target"].clone()).expect("target");
    let revision = document.revision();
    document.draft_keep(revision, &KeepRequest { target, answer: "New text.".into() }).expect("keep");
    assert_eq!(sections(&document), 2);
}

#[test]
fn keep_replaces_the_selected_characters_in_their_look() {
    let mut document = DocsDocument::create().expect("create");
    document.set_markdown(1, "We ship in May.\n\nNext.").expect("markdown");
    let request = draft::Request {
        action: Some("rewrite".into()),
        selection: Some(draft::Selection { anchor: json!({"block": 0, "off": 3}), focus: json!({"block": 0, "off": 7}) }),
        ..draft::Request::default()
    };
    let asked = document.draft_request(&request).expect("request");
    assert_eq!((asked["mode"].as_str(), asked["selected"].as_str()), (Some("inline"), Some("ship")));
    let target: draft::Target = serde_json::from_value(asked["target"].clone()).expect("target");
    let kept = document.draft_keep(2, &KeepRequest { target: target.clone(), answer: "```\n**sell**\n```".into() }).expect("keep");
    assert_eq!(kept["revision"], json!(3));
    assert_eq!(kept["selection"]["focus"]["off"], json!(7));
    assert_eq!(document.markdown().expect("markdown"), "We **sell** in May.\n\nNext.\n");
    assert_eq!(inspect(&mut document)["undo"], json!("Draft with Senko"));
    // The same target again: its block changed.
    let again = document.draft_keep(3, &KeepRequest { target, answer: "x".into() }).unwrap_err();
    assert_eq!(again.message, draft::CHANGED_MESSAGE);
}

/// A.3: the same document saved and opened again gives the same ids. A `.docx` holds lengths in
/// twips and line spacing in 240ths of a line, so the lengths Senko sets must already be on that
/// grid: the columns of an imported table (the resume template's text width is 518.4 pt, 51.84 pt
/// for each of ten columns), and those the edit ops take.
#[test]
fn ids_survive_a_save_whatever_lengths_the_ops_give() {
    let template = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/templates/resume.docx");
    let mut document = DocsDocument::open("resume.docx", &std::fs::read(template).expect("template"), None).expect("open");
    let header = "| a | b | c | d | e | f | g | h | i | j |\n|---|---|---|---|---|---|---|---|---|---|\n";
    document
        .set_markdown(
            1,
            &format!("{header}| 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 |\n\nText\n\n| x | y | z |\n|---|---|---|\n| 1 | 2 | 3 |\n"),
        )
        .expect("markdown");
    let before = ids(&mut document);
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let ops = json!([
        {"op": "set_para_props", "id": before[1], "props": {"space_before": 12.3, "space_after": 0.77, "indent_left": 10.01,
            "indent_right": 3.33, "indent_first": -7.777, "line_spacing": 1.33}},
        {"op": "set_table_props", "id": before[2], "props": {"columns": [100.33, 200.77, 150.123]}},
        {"op": "insert_image", "id": before[1], "data": png, "width": 100.01, "height": 33.333},
        {"op": "insert_image", "id": before[1], "data": png, "width": 77.77},
    ])
    .to_string();
    let revision = document.revision();
    document.agent_edit(revision, ops.as_bytes()).expect("edit");
    let edited = ids(&mut document);
    let saved = document.save_as("docx").expect("save");
    let mut again = DocsDocument::open("again.docx", &saved.bytes, None).expect("reopen");
    assert_eq!(ids(&mut again), edited);
}

/// E.2: a fence is a fence at any indent. One indented as far as a list item's text (4 spaces
/// under "1.  ", or under a nested item) belongs to the item: its lines keep their own indent, and
/// the list goes on after it.
#[test]
fn a_fence_in_a_list_item_is_code_and_the_list_goes_on() {
    let mut document = DocsDocument::create().expect("create");
    let md = "1. Install:\n\n    ```python\n    def f(x):\n        return x * 2\n    ```\n2. Run it\n   ```\n   f(2)\n   ```\n3. Done\n\n```\nplain\n```\n\n1. New list\n";
    document.set_markdown(1, md).expect("markdown");
    let body = &document.document().body;
    let text = |i: usize| body[i].as_para().expect("paragraph").text.clone();
    let texts: Vec<String> = (0..body.len()).map(text).collect();
    assert_eq!(texts, ["Install:", "def f(x):", "    return x * 2", "Run it", "f(2)", "Done", "plain", "New list"]);
    let list = |i: usize| body[i].as_para().and_then(|p| p.props.numbering).map(|n| n.num);
    let code = |i: usize| {
        let p = body[i].as_para().expect("paragraph");
        p.props.shading == Some(senko_docs_engine::ai::import::CODE_BLOCK_SHADING)
            && p.runs.iter().all(|r| r.props.font.as_deref() == Some(senko_docs_engine::ai::import::CODE_FONT))
    };
    assert!([1, 2, 4, 6].into_iter().all(code) && ![0, 3, 5, 7].into_iter().any(code));
    assert!(list(0).is_some() && list(0) == list(3) && list(3) == list(5), "one list through the code");
    assert!(list(7).is_some() && list(7) != list(0), "a fence at the margin closes the list");
}

/// E.3: a line that ends with two or more spaces, or with a backslash, ends with a hard break when
/// the paragraph goes on: an address or a verse keeps its lines.
#[test]
fn hard_breaks_keep_the_lines_of_a_paragraph_apart() {
    let mut document = DocsDocument::create().expect("create");
    let md = "Jane Doe  \n123 Main St\\\nSpringfield\nUSA\n\n> To be  \n> or not\n\n- item   \n  more\n\nA path C:\\\\\nnext\n\nLast\\\n\nEnd  \n";
    document.set_markdown(1, md).expect("markdown");
    let body = &document.document().body;
    let texts: Vec<&str> = body.iter().map(|b| b.as_para().expect("paragraph").text.as_str()).collect();
    assert_eq!(texts, ["Jane Doe\n123 Main St\nSpringfield USA", "To be\nor not", "item\nmore", "A path C:\\ next", "Last\\", "End"]);
    // It reads back as <br>, which imports as the same break.
    let exported = document.markdown().expect("export");
    assert!(exported.starts_with("Jane Doe<br>123 Main St<br>Springfield USA\n\n> To be<br>or not\n\n- item<br>more\n"), "{exported}");
    let mut again = DocsDocument::create().expect("create");
    again.set_markdown(1, &exported).expect("markdown");
    assert_eq!(again.markdown().expect("export"), exported);
}

/// "Markdown export": a paragraph that starts like a numbered item, with `.` or with `)`, is
/// escaped, so it reads back as the paragraph it is.
#[test]
fn a_paragraph_that_starts_like_a_numbered_item_reads_back_as_a_paragraph() {
    let mut document = DocsDocument::create().expect("create");
    document.set_markdown(1, "1\\) Scope of work\n\n2\\. Fees\n\n3) a real item").expect("markdown");
    let lists: Vec<bool> = document.document().body.iter().map(|b| b.as_para().is_some_and(|p| p.props.numbering.is_some())).collect();
    assert_eq!(lists, [false, false, true]);
    let exported = document.markdown().expect("export");
    assert_eq!(exported, "1\\) Scope of work\n\n2\\. Fees\n\n3. a real item\n");
    let mut again = DocsDocument::create().expect("create");
    again.set_markdown(1, &exported).expect("markdown");
    assert_eq!(again.markdown().expect("export"), exported);
}

/// E.2: a table may be written without its outer pipes, as GFM allows.
#[test]
fn a_table_without_outer_pipes_is_a_table() {
    let mut document = DocsDocument::create().expect("create");
    let md = "Totals:\nName | Value\n--- | ---:\nalpha | 1\nbeta \\| gamma | 2\n\nNot a | table\n---\n\n| x | y |\n|---|---|\n| 1 | 2 |\nafter | it\n";
    document.set_markdown(1, md).expect("markdown");
    let exported = document.markdown().expect("export");
    assert_eq!(
        exported,
        "Totals:\n\n| **Name** | **Value** |\n| --- | --- |\n| alpha | 1 |\n| beta \\| gamma | 2 |\n\nNot a \\| table\n\n---\n\n| **x** | **y** |\n| --- | --- |\n| 1 | 2 |\n\nafter \\| it\n"
    );
    let wordcraft_doc::Block::Table(table) = &*document.document().body[1] else { panic!("a table") };
    let align = table.rows[1].cells[1].blocks[0].as_para().and_then(|p| p.props.align);
    assert_eq!(align, Some(wordcraft_doc::Align::Right));
}

/// "Markdown export" and C: code reads back as code. A code block is a fence with its lines as
/// they are (indent, `*`, `_`, `|` and all), a code span is in backticks, and the agent reads each
/// line of a block as a one-line fence it can replace without the block coming apart.
#[test]
fn code_is_exported_as_code_and_edited_line_by_line() {
    let mut document = DocsDocument::create().expect("create");
    let md = "Run `x = a_b * c` or `` `tick` `` now:\n\n```python\ndef f(a_b):\n    return a_b * 2  # *not* emphasis\n\nprint(f\"{f(2)} | ```\")\n```\n\n| Call | Result |\n|---|---|\n| `a \\| b` | `**` |\n";
    document.set_markdown(1, md).expect("markdown");
    let exported = document.markdown().expect("export");
    assert_eq!(
        exported,
        "Run `x = a_b * c` or `` `tick` `` now:\n\n````\ndef f(a_b):\n    return a_b * 2  # *not* emphasis\n\nprint(f\"{f(2)} | ```\")\n````\n\n| **Call** | **Result** |\n| --- | --- |\n| `a \\| b` | `**` |\n"
    );
    let mut again = DocsDocument::create().expect("create");
    again.set_markdown(1, &exported).expect("markdown");
    assert_eq!(again.document().body, document.document().body, "the export reads back as the same blocks");
    // The agent's read of one line, and a replace with what it read.
    let before = ids(&mut document);
    let read = document.read_blocks(&ReadRequest { blocks: Some(vec![before[2].clone()]), ..Default::default() }).expect("read");
    assert_eq!(read["content"], json!(format!("<!-- b:{} -->\n```\n    return a_b * 2  # *not* emphasis\n```\n", before[2])));
    let ops = json!([
        {"op": "replace", "id": before[2], "markdown": "```\n    return a_b * 3\n```"},
        {"op": "insert_after", "id": before[4], "markdown": "```\nprint(1)\n```"},
        {"op": "delete", "id": before[3]},
    ])
    .to_string();
    let revision = document.revision();
    document.agent_edit(revision, ops.as_bytes()).expect("edit");
    let body = &document.document().body;
    let lines: Vec<(&str, Option<f32>)> =
        (1..5).map(|i| body[i].as_para().expect("line")).map(|p| (p.text.as_str(), p.props.space_after)).collect();
    assert_eq!(
        lines,
        [("def f(a_b):", Some(0.0)), ("    return a_b * 3", Some(0.0)), ("print(f\"{f(2)} | ```\")", Some(0.0)), ("print(1)", Some(6.0))],
        "one block still: only its last line has space after it"
    );
}

#[test]
fn two_code_blocks_in_a_row_are_exported_as_two_fences() {
    let md = "```\na = 1\nb = 2\n```\n\n```\nc = 3\n```\n";
    let mut document = DocsDocument::create().expect("create");
    document.set_markdown(1, md).expect("markdown");
    let exported = document.markdown().expect("export");
    assert_eq!(exported, md);
    let mut again = DocsDocument::create().expect("create");
    again.set_markdown(1, &exported).expect("markdown");
    assert_eq!(again.document().body, document.document().body, "the export reads back as the same blocks");
}

#[test]
fn numbered_lists_keep_their_numbers_and_their_items_blocks() {
    // A list that starts at 3, with a code block and a loose paragraph in its items, a nested
    // list, and a paragraph it goes on after.
    let md = "3. Third\n4. Fourth\n\n   ```\n   let x = 1;\n\n     indented\n   ```\n\n5. Fifth\n\n   Loose under fifth.\n\n6. Sixth\n  1. nested\n  2. nested two\n\nBetween.\n\n7. Seventh\n\n```\nnot in the item\n```\n\n1. Another list\n";
    let mut document = DocsDocument::create().expect("create");
    document.set_markdown(1, md).expect("markdown");
    let exported = document.markdown().expect("export");
    assert_eq!(exported, md);
    let mut again = DocsDocument::create().expect("create");
    again.set_markdown(1, &exported).expect("markdown");
    assert_eq!(again.document().body, document.document().body, "the export reads back as the same blocks");

    // What the agent reads has the numbers too, and an item replaced with what was read (or with
    // the `1.` many write for every item) stays in its list, at its place.
    let before = ids(&mut document);
    let read = document
        .read_blocks(&ReadRequest { blocks: Some(vec![before[0].clone(), before[1].clone(), before[5].clone()]), ..Default::default() })
        .expect("read");
    assert_eq!(
        read["content"],
        json!(format!("<!-- b:{} -->\n3. Third\n\n<!-- b:{} -->\n4. Fourth\n\n<!-- b:{} -->\n5. Fifth\n", before[0], before[1], before[5]))
    );
    let ops = json!([
        {"op": "replace", "id": before[0], "markdown": "3. Third, changed"},
        {"op": "replace", "id": before[1], "markdown": "4. Fourth, changed"},
        {"op": "replace", "id": before[5], "markdown": "1. Fifth, changed"},
    ])
    .to_string();
    let revision = document.revision();
    document.agent_edit(revision, ops.as_bytes()).expect("edit");
    let changed = md.replace("Third", "Third, changed").replace("Fourth", "Fourth, changed").replace("Fifth\n", "Fifth, changed\n");
    assert_eq!(document.markdown().expect("export"), changed);
}

/// D.2: a nested list item replaced with what the agent read of it, indent and all, or with an
/// item written at the margin, stays at its level in its list.
#[test]
fn a_nested_item_replaced_stays_at_its_level() {
    let md = "1. Top\n  1. Child\n    - Grandchild\n    - Second grandchild\n  2. Second child\n2. Second top\n";
    let mut document = DocsDocument::create().expect("create");
    document.set_markdown(1, md).expect("markdown");
    let before = ids(&mut document);
    let read = document.read_blocks(&ReadRequest { blocks: Some(vec![before[2].clone()]), ..Default::default() }).expect("read");
    assert_eq!(read["content"], json!(format!("<!-- b:{} -->\n    - Grandchild\n", before[2])));
    let ops = json!([
        {"op": "replace", "id": before[1], "markdown": "1. Child, changed"},
        {"op": "replace", "id": before[2], "markdown": "    - Grandchild, changed\n      - and one below it"},
        {"op": "replace", "id": before[4], "markdown": "  2. Second child, changed"},
        {"op": "replace", "id": before[3], "markdown": "A paragraph now"},
    ])
    .to_string();
    let revision = document.revision();
    document.agent_edit(revision, ops.as_bytes()).expect("edit");
    assert_eq!(
        document.markdown().expect("export"),
        "1. Top\n  1. Child, changed\n    - Grandchild, changed\n      - and one below it\n\nA paragraph now\n\n  2. Second child, changed\n2. Second top\n"
    );
}

/// D.1: a key the op doesn't know in `props` refuses the batch, naming the op and the key.
#[test]
fn a_property_the_op_does_not_know_is_refused_by_name() {
    let mut document = DocsDocument::create().expect("create");
    document.set_markdown(1, "One\n\n| a |\n|---|\n| 1 |").expect("markdown");
    let before = ids(&mut document);
    let cases = [
        (
            json!({"op": "set_run_props", "id": before[0], "props": {"bold": true, "fontSize": 14}}),
            "op 2: set_run_props has no props.fontSize. It takes: bold, italic, strike, underline, size, font, color, highlight",
        ),
        (
            json!({"op": "set_para_props", "id": before[0], "props": {"alignment": "center"}}),
            "op 2: set_para_props has no props.alignment. It takes: align, space_before, space_after, line_spacing, indent_left, indent_right, indent_first, shading, border_bottom, border_left, keep_next, page_break_before",
        ),
        (
            json!({"op": "set_table_props", "id": before[1], "props": {"widths": [100]}}),
            "op 2: set_table_props has no props.widths. It takes: columns, header_row, header_shading, stripe_shading, borders",
        ),
    ];
    for (bad, message) in cases {
        let ops = json!([{"op": "replace", "id": before[0], "markdown": "Changed"}, bad]).to_string();
        let error = document.agent_edit(2, ops.as_bytes()).expect_err("an unknown property");
        assert_eq!((error.code, error.message.as_str()), (senko_docs_engine::ErrorCode::InvalidOps, message));
        assert_eq!(document.revision(), 2);
        assert_eq!(document.markdown().expect("export"), "One\n\n| **a** |\n| --- |\n| 1 |\n");
    }
    // Fields of the op itself that it doesn't know are still ignored.
    let ops = json!([{"op": "set_run_props", "id": before[0], "props": {"bold": true}, "note": "why"}]).to_string();
    document.agent_edit(2, ops.as_bytes()).expect("edit");
}

/// E.3: a picture by URL isn't inserted; its alt text stays as text and no gap is left.
#[test]
fn a_picture_by_url_leaves_its_alt_text() {
    let mut document = DocsDocument::create().expect("create");
    document
        .set_markdown(1, "See ![Q3 *revenue* \\[draft\\]](https://example.com/q3.png \"Chart\") for growth and ![](https://example.com/x.png) nothing else.\n\n![](a.png) Leading.\n\n![Only a chart](a.png)")
        .expect("markdown");
    assert_eq!(
        document.markdown().expect("export"),
        "See Q3 \\*revenue\\* \\[draft\\] for growth and nothing else.\n\nLeading.\n\nOnly a chart\n"
    );
}

/// E.2: a paragraph over a line of `=` is a level 1 heading; a line of `-` stays a page break.
#[test]
fn a_paragraph_underlined_with_equals_signs_is_a_heading() {
    let mut document = DocsDocument::create().expect("create");
    document
        .set_markdown(
            1,
            "Annual *Report*\n==============\n\nIntro\nover two lines\n===\nBody text\n---\nAfter the break.\n\n===\n\na == b\n==\n",
        )
        .expect("markdown");
    assert_eq!(
        document.markdown().expect("export"),
        "# Annual *Report*\n\n# Intro over two lines\n\nBody text\n\n---\n\nAfter the break.\n\n===\n\na == b ==\n"
    );
}

/// E.2: a block quote holds list items and quotes of its own, and they export as written.
#[test]
fn a_quote_holds_lists_and_nested_quotes() {
    let md = "> Intro to the quote\n> - first point\n> - second *point*\n>   1. nested step\n>\n> > A nested quote\n> > on two lines\n> > > Deeper\n>\n> Back out.\n\n- outside\n> - inside\n> 4. numbered\n";
    let mut document = DocsDocument::create().expect("create");
    document.set_markdown(1, md).expect("markdown");
    let exported = document.markdown().expect("export");
    assert_eq!(
        exported,
        "> Intro to the quote\n\n> - first point\n> - second *point*\n>   1. nested step\n\n> > A nested quote on two lines\n\n> > > Deeper\n\n> Back out.\n\n- outside\n> - inside\n> 4. numbered\n"
    );
    let body = &document.document().body;
    let lists: Vec<Option<u32>> = body.iter().map(|b| b.as_para().and_then(|p| p.props.numbering).map(|n| n.num)).collect();
    assert_eq!(lists[1], lists[2], "the quote's two points are one list");
    assert_ne!(lists[7], lists[8], "an item outside the quote and one inside are two lists");
    assert!(body.iter().enumerate().all(|(i, b)| i == 7 || b.as_para().is_some_and(|p| p.props.style.as_deref() == Some("Quote"))));
    let mut again = DocsDocument::create().expect("create");
    again.set_markdown(1, &exported).expect("markdown");
    assert_eq!(again.document().body, document.document().body, "the export reads back as the same blocks");
}

/// SPEC "Block ids": paging through a document hashes each block once, not once per read, and a
/// read after a change hashes only the blocks that changed. The ids are the same either way.
#[test]
fn reading_on_hashes_only_the_blocks_that_are_new() {
    let md: String = (0..300).map(|i| format!("Paragraph {i}\n\n")).collect();
    let mut document = DocsDocument::create().expect("create");
    document.set_markdown(1, &md).expect("markdown");
    assert_eq!(document.hashed_blocks(), 0);
    let (mut reads, mut from) = (0, None);
    let all = loop {
        let read = document.read_blocks(&ReadRequest { from: from.clone(), limit: Some(600), ..Default::default() }).expect("read");
        reads += 1;
        match read["next"].as_str() {
            Some(next) => from = Some(next.to_string()),
            None => break ids(&mut document),
        }
    };
    assert!(reads > 10, "{reads} reads");
    assert_eq!(document.hashed_blocks(), 300, "every block once for {reads} reads");
    // The lists' numbers are counted once for the document, not once for each read or export.
    document.markdown().expect("export");
    assert_eq!(document.counted_lists(), 1);
    assert_eq!(all, senko_docs_engine::ai::ids::ids(&document.document().body));
    document.outline().expect("outline");
    assert_eq!(document.hashed_blocks(), 300);

    // An agent edit of one block, then typing in another: one block to hash each time.
    let ops = json!([{"op": "replace", "id": all[7], "markdown": "Seventh, changed"}]).to_string();
    let revision = document.revision();
    document.agent_edit(revision, ops.as_bytes()).expect("edit");
    let after_edit = ids(&mut document);
    assert_eq!(document.hashed_blocks(), 301);
    caret(&mut document, 20, 3);
    let revision = document.revision();
    document.run(revision, "text.insert", json!({"text": "typed "})).expect("type");
    let after_typing = ids(&mut document);
    assert_eq!(document.hashed_blocks(), 302);
    assert_eq!(document.counted_lists(), 3, "once more for each change");
    assert_eq!(after_typing, senko_docs_engine::ai::ids::ids(&document.document().body));
    assert_eq!((after_typing[7] == after_edit[7], after_typing[20] == after_edit[20]), (true, false));

    // Undone, the blocks are the ones read before the changes.
    for _ in 0..2 {
        let revision = document.revision();
        document.run(revision, "edit.undo", json!({})).expect("undo");
    }
    assert_eq!(ids(&mut document), all);
    assert!(document.hashed_blocks() <= 304, "{}", document.hashed_blocks());
}
