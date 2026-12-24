//! What a command may be given, and what it does with a wrong value: a clear refusal, never a silent guess.
use senko_decks_engine::Deck;
use serde_json::{Value, json};

fn run(deck: &mut Deck, id: &str, params: Value) -> Value {
    let revision = deck.revision();
    deck.execute(id, &params, revision).unwrap_or_else(|e| panic!("{id} {params}: {e}"))
}

/// The edit is refused and the presentation is byte for byte what it was.
fn refused(deck: &mut Deck, id: &str, params: Value) -> String {
    let before = deck.native_bytes().unwrap();
    let revision = deck.revision();
    let error = deck.execute(id, &params, revision).err().unwrap_or_else(|| panic!("{id} {params} was accepted"));
    assert!(!error.contains("internal error"), "{id} {params}: {error}");
    assert_eq!(deck.revision(), revision, "{id} {params}");
    assert_eq!(deck.native_bytes().unwrap(), before, "{id} {params} changed the presentation");
    error
}

fn document(deck: &Deck) -> Value {
    deck.query("document.inspect", &json!({})).unwrap()
}

#[test]
fn no_command_reads_a_host_file() {
    let mut deck = Deck::create(&json!({})).unwrap();
    let file = std::env::temp_dir().join("senko-decks-path-guard.txt");
    std::fs::write(&file, b"private host file").unwrap();
    let path = file.to_str().unwrap();
    for (id, params) in [
        ("design.background", json!({"picture":true,"path":path})),
        ("design.background", json!({"picture":null,"path":path,"all":true})),
        ("shape.fill", json!({"picture":true,"path":path})),
        ("insert.picture", json!({"path":path})),
        ("picture.change", json!({"path":path})),
        ("insert.audio", json!({"path":path})),
        ("insert.video", json!({"path":path})),
    ] {
        assert_eq!(refused(&mut deck, id, params), "Import media through the native file picker.", "{id}");
    }
    std::fs::remove_file(&file).unwrap();
    assert_eq!(document(&deck)["media"], json!([]));
}

fn shape(deck: &Deck, id: &Value) -> Value {
    deck.query("shape.inspect", &json!({"id":id})).unwrap()
}

/// A blank slide holding two text boxes; the second is the selection.
fn two_boxes() -> (Deck, Value, Value) {
    let mut deck = Deck::create(&json!({})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    let first = run(&mut deck, "insert.textBox", json!({"text":"First box","rect":[40,40,300,80]}))["id"].clone();
    run(&mut deck, "text.exit", json!({}));
    let second = run(&mut deck, "insert.textBox", json!({"text":"Second box","rect":[40,200,300,80]}))["id"].clone();
    run(&mut deck, "text.exit", json!({}));
    assert_eq!(document(&deck)["selection"]["shapes"], json!([second]));
    (deck, first, second)
}

#[test]
fn formatting_reaches_the_named_object_not_the_selection() {
    let cases = [
        ("format.bold", json!({"on":true})),
        ("format.italic", json!({"on":true})),
        ("format.underline", json!({"on":true})),
        ("format.strikethrough", json!({"on":true})),
        ("format.font", json!({"family":"Liberation Serif"})),
        ("format.size", json!({"size":44})),
        ("format.color", json!({"color":"#FF0000"})),
        ("format.highlight", json!({"color":"#FFFF00"})),
        ("format.case", json!({"mode":"upper"})),
        ("format.caps", json!({"caps":"all"})),
        ("format.spacing", json!({"pt":3})),
        ("format.align", json!({"align":"center"})),
        ("format.alignRight", json!({})),
        ("format.bullets", json!({"on":true})),
        ("format.numbering", json!({"on":true})),
        ("format.lineSpacing", json!({"lines":2.0})),
        ("format.paragraph", json!({"spaceBefore":12})),
        ("format.anchor", json!({"anchor":"bottom"})),
        ("format.direction", json!({"dir":"rotate90"})),
        ("format.columns", json!({"count":2})),
        ("format.autofit", json!({"mode":"shrink"})),
        ("format.margins", json!({"left":20})),
        ("insert.hyperlink", json!({"url":"https://example.com"})),
    ];
    for (id, params) in cases {
        for key in ["id", "ids"] {
            let (mut deck, first, second) = two_boxes();
            let (first_before, second_before) = (shape(&deck, &first), shape(&deck, &second));
            let mut params = params.clone();
            params[key] = if key == "id" { first.clone() } else { json!([first]) };
            run(&mut deck, id, params);
            assert_ne!(shape(&deck, &first), first_before, "{id} by {key} left the named object as it was");
            assert_eq!(shape(&deck, &second), second_before, "{id} by {key} changed the selected object");
        }
    }
}

#[test]
fn formatting_by_id_needs_no_selection() {
    let (mut deck, first, second) = two_boxes();
    run(&mut deck, "edit.select", json!({"ids":[]}));
    run(&mut deck, "format.bold", json!({"ids":[first, second],"on":true}));
    run(&mut deck, "insert.hyperlink", json!({"id":first,"url":"https://example.com"}));
    for id in [&first, &second] {
        assert!(shape(&deck, id).to_string().contains("\"bold\":true"), "{}", shape(&deck, id));
    }
    run(&mut deck, "edit.undo", json!({}));
    run(&mut deck, "edit.undo", json!({}));
    assert!(!shape(&deck, &first).to_string().contains("\"bold\":true"));
}

#[test]
fn an_object_that_is_not_on_the_slide_is_refused() {
    let (mut deck, first, second) = two_boxes();
    for (id, params) in [
        ("format.bold", json!({"id":999_999,"on":true})),
        ("shape.fill", json!({"ids":[first, 999_999],"color":"#00FF00"})),
        ("shape.fill", json!({"id":999_999,"color":"#00FF00"})),
        ("animation.add", json!({"ids":[999_999],"effect":"fade"})),
        ("edit.select", json!({"ids":[999_999]})),
        ("edit.delete", json!({"ids":[first, 999_999]})),
        ("text.set", json!({"id":999_999,"text":"x"})),
        ("comment.add", json!({"id":999_999,"text":"x"})),
    ] {
        let error = refused(&mut deck, id, params);
        assert_eq!(error, "There is no object 999999 on this slide. Inspect the slide for the ids of its objects.", "{id}");
    }
    for (id, params) in [
        ("shape.fill", json!({"id":"12","color":"#00FF00"})),
        ("shape.fill", json!({"id":-1,"color":"#00FF00"})),
        ("shape.fill", json!({"ids":first,"color":"#00FF00"})),
        ("shape.fill", json!({"ids":["a"],"color":"#00FF00"})),
    ] {
        assert!(refused(&mut deck, id, params).contains("object id"), "{id}");
    }
    // An object on another slide is not on this one.
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    assert!(refused(&mut deck, "shape.fill", json!({"id":second,"color":"#00FF00"})).contains("no object"));
    assert_eq!(document(&deck)["slides"].as_array().unwrap().len(), 3);
}

#[test]
fn a_list_of_one_names_the_object_for_single_object_commands() {
    let (mut deck, first, second) = two_boxes();
    run(&mut deck, "text.set", json!({"ids":[first],"text":"Renamed"}));
    assert!(shape(&deck, &first).to_string().contains("Renamed"), "{}", shape(&deck, &first));
    assert!(shape(&deck, &second).to_string().contains("Second box"));
    let error = refused(&mut deck, "text.set", json!({"ids":[first, second],"text":"Both"}));
    assert_eq!(error, "`text.set` changes one object at a time. Give `id`, not a list of `ids`.");
}

fn slide(deck: &Deck) -> Value {
    deck.query("slide.inspect", &json!({})).unwrap()
}

#[test]
fn a_whole_number_written_as_a_decimal_is_read() {
    let mut deck = Deck::create(&json!({})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    let table = run(&mut deck, "insert.table", json!({"rows":4.0,"cols":2.0}))["id"].clone();
    let cells = slide(&deck)["shapes"][0]["table"]["cells"].clone();
    assert_eq!((cells.as_array().unwrap().len(), cells[0].as_array().unwrap().len()), (4, 2), "{cells}");
    run(&mut deck, "text.set", json!({"id":table,"cell":[3.0, 1.0],"text":"last"}));
    assert_eq!(slide(&deck)["shapes"][0]["table"]["cells"][3][1], "last");
    run(&mut deck, "slide.go", json!({"index":0.0}));
    assert_eq!(document(&deck)["selection"]["slide"], 0);
    // `at` is a slide number in some commands and a text position in others.
    run(&mut deck, "slide.new", json!({"layout":"blank","at":1.0}));
    let text = run(&mut deck, "insert.textBox", json!({"text":"two words","rect":[10, 10, 200, 40]}))["id"].clone();
    run(&mut deck, "text.edit", json!({"id":text,"at":[0, 4]}));
    run(&mut deck, "text.selectWord", json!({"at":[0, 6]}));
    assert_eq!(document(&deck)["selection"]["text"]["anchor"], json!([0, 4]));
}

#[test]
fn a_number_the_engine_would_ignore_is_refused() {
    let mut deck = Deck::create(&json!({})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    let table = run(&mut deck, "insert.table", json!({"rows":2,"cols":2}))["id"].clone();
    for (id, params, error) in [
        ("insert.table", json!({"rows":"3","cols":3}), "`rows` must be a number."),
        ("insert.table", json!({"rows":2.5,"cols":3}), "`rows` must be a whole number, 0 or more."),
        ("insert.table", json!({"rows":3,"cols":-2}), "`cols` must be a whole number, 0 or more."),
        ("slide.move", json!({"from":-1,"to":0}), "`from` must be a whole number, 0 or more."),
        ("slide.go", json!({"index":-1}), "`index` must be a whole number, 0 or more."),
        ("slide.go", json!({"index":"1"}), "`index` must be a number."),
        ("slide.delete", json!({"index":0.5}), "`index` must be a whole number, 0 or more."),
        ("transition.set", json!({"kind":"fade","duration":0.5}), "`duration` must be a whole number of milliseconds, 0 or more."),
        ("animation.timing", json!({"index":0,"delay":-100}), "`delay` must be a whole number of milliseconds, 0 or more."),
        (
            "text.set",
            json!({"id":table,"cell":"0,0","text":"x"}),
            "`cell` must be a table cell written `[row, column]`, both counted from 0.",
        ),
        (
            "text.set",
            json!({"id":table,"cell":[-1, 0],"text":"x"}),
            "`cell` must be a table cell written `[row, column]`, both counted from 0.",
        ),
        (
            "text.set",
            json!({"id":table,"cell":[0],"text":"x"}),
            "`cell` must be a table cell written `[row, column]`, both counted from 0.",
        ),
        (
            "table.merge",
            json!({"id":table,"from":[0, 0],"to":[1.5, 1]}),
            "`to` must be a table cell written `[row, column]`, both counted from 0.",
        ),
        (
            "table.cellFill",
            json!({"id":table,"color":"#FF0000","cells":[[0, 0], [0, -1]]}),
            "`cells` must be a table cell written `[row, column]`, both counted from 0.",
        ),
    ] {
        assert_eq!(refused(&mut deck, id, params.clone()), error, "{id} {params}");
    }
}

#[test]
fn a_word_the_engine_does_not_know_is_refused() {
    let (mut deck, first, second) = two_boxes();
    let table = run(&mut deck, "insert.table", json!({"rows":2,"cols":2}))["id"].clone();
    let chart = run(&mut deck, "insert.chart", json!({"type":"pie"}))["id"].clone();
    run(&mut deck, "animation.add", json!({"ids":[first],"effect":"fade"}));
    let _ = table;
    for (id, params, key) in [
        ("format.align", json!({"id":first,"align":"middle"}), "align"),
        ("format.paragraph", json!({"id":first,"align":"centre"}), "align"),
        ("format.anchor", json!({"id":first,"anchor":"centre"}), "anchor"),
        ("format.direction", json!({"id":first,"dir":"vertical"}), "dir"),
        ("format.autofit", json!({"id":first,"mode":"fit"}), "mode"),
        ("format.case", json!({"id":first,"mode":"UPPER"}), "mode"),
        ("format.caps", json!({"id":first,"caps":"smallCaps"}), "caps"),
        ("format.underline", json!({"id":first,"on":true,"style":"double"}), "style"),
        ("format.numbering", json!({"id":first,"on":true,"scheme":"roman"}), "scheme"),
        ("shape.flip", json!({"id":first,"axis":"x"}), "axis"),
        ("shape.line", json!({"id":first,"dash":"dotted"}), "dash"),
        ("shape.line", json!({"id":first,"head":"circle"}), "head"),
        ("shape.line", json!({"id":first,"tail":"open"}), "tail"),
        ("shape.line", json!({"id":first,"cap":"butt"}), "cap"),
        ("shape.line", json!({"id":first,"join":"mitre"}), "join"),
        ("shape.fill", json!({"id":first,"pattern":{"preset":"stripes","fg":"#000000","bg":"#FFFFFF"}}), "pattern.preset"),
        ("design.background", json!({"pattern":{"preset":"stripes","fg":"#000000","bg":"#FFFFFF"}}), "pattern.preset"),
        ("shape.fill", json!({"id":first,"gradient":{"kind":"conic","stops":[[0, "#000000"], [1, "#FFFFFF"]]}}), "gradient.kind"),
        ("shape.effects", json!({"id":first,"shadow":"drop"}), "shadow"),
        ("shape.effects", json!({"id":first,"reflection":"mirror"}), "reflection"),
        ("shape.effects", json!({"id":first,"bevel":"round"}), "bevel"),
        ("arrange.align", json!({"ids":[first, second],"edge":"centre"}), "edge"),
        ("arrange.align", json!({"ids":[first, second],"edge":"left","to":"page"}), "to"),
        ("arrange.distribute", json!({"ids":[first, second],"dir":"h"}), "dir"),
        ("insert.actionButton", json!({"kind":"play"}), "kind"),
        ("insert.smartArt", json!({"kind":"timeline","items":["a", "b"]}), "kind"),
        ("insert.chart", json!({"type":"gantt"}), "type"),
        ("chart.type", json!({"id":chart,"type":"spline"}), "type"),
        ("chart.options", json!({"id":chart,"legend":"middle"}), "legend"),
        ("animation.add", json!({"ids":[second],"effect":"fade","class":"enter"}), "class"),
        ("animation.add", json!({"ids":[second],"effect":"fade","start":"auto"}), "start"),
        ("animation.timing", json!({"index":0,"start":"click"}), "start"),
        ("animation.options", json!({"index":0,"textBuild":"byLine"}), "textBuild"),
        ("show.setup", json!({"type":"window"}), "type"),
        ("design.slideSize", json!({"preset":"Standard (4:3)","scale":"stretch"}), "scale"),
        ("format.align", json!({"id":first,"align":7}), "align"),
    ] {
        let error = refused(&mut deck, id, params.clone());
        assert!(error.starts_with(&format!("`{id}` has no {key} ")) && error.contains("Use one of: "), "{id} {params}: {error}");
    }
}

#[test]
fn the_other_spellings_the_engine_reads_still_work() {
    let (mut deck, first, second) = two_boxes();
    let chart = run(&mut deck, "insert.chart", json!({"type":"Line with markers"}))["id"].clone();
    for (id, params) in [
        ("format.align", json!({"id":first,"align":"centre"})),
        ("format.align", json!({"id":first,"align":"justLow"})),
        ("format.anchor", json!({"id":first,"anchor":"center"})),
        ("format.direction", json!({"id":first,"dir":"vert270"})),
        ("format.autofit", json!({"id":first,"mode":"shape"})),
        ("format.underline", json!({"id":first,"on":true,"style":"wavyDbl"})),
        ("shape.fill", json!({"id":first,"pattern":{"preset":"zigZag","fg":"#000000","bg":"#FFFFFF"}})),
        ("shape.fill", json!({"id":first,"gradient":{"kind":"rect","stops":[[0, "#000000"], [1, "#FFFFFF"]]}})),
        ("shape.effects", json!({"id":first,"shadow":{"color":"#000000","blur":6,"dist":2}})),
        ("shape.effects", json!({"id":first,"shadow":"bottom","bevel":"artDeco"})),
        ("insert.actionButton", json!({"kind":"next"})),
        ("chart.type", json!({"id":chart,"type":"stacked-bar"})),
        ("chart.type", json!({"id":chart,"type":"donut"})),
        ("chart.options", json!({"id":chart,"legend":"bottom"})),
        ("chart.options", json!({"id":chart,"legend":"none"})),
        ("chart.options", json!({"id":chart,"legend":null})),
        ("animation.add", json!({"ids":[second],"effect":"spin","class":"emph","start":"with"})),
        // The class names `animation.list` gives.
        ("animation.add", json!({"ids":[second],"effect":"fade","class":"entr"})),
        ("animation.add", json!({"ids":[second],"effect":"lines","class":"path"})),
        ("show.setup", json!({"type":"kiosk"})),
    ] {
        run(&mut deck, id, params);
    }
    run(&mut deck, "chart.options", json!({"id":chart,"legend":"right"}));
    assert_eq!(shape(&deck, &chart)["shape"]["kind"]["legend"], "r");
}

#[test]
fn a_color_the_engine_cannot_read_is_refused() {
    let (mut deck, first, _) = two_boxes();
    let table = run(&mut deck, "insert.table", json!({"rows":2,"cols":2}))["id"].clone();
    for (id, params, name) in [
        ("shape.fill", json!({"id":first,"color":"#GGHHII"}), "color"),
        ("shape.fill", json!({"id":first,"color":"accent9"}), "color"),
        ("shape.fill", json!({"id":first,"color":16711680}), "color"),
        ("shape.fill", json!({"id":first,"color":{"scheme":"accent9"}}), "color"),
        ("shape.line", json!({"id":first,"color":"rgb(255,0,0)"}), "color"),
        ("format.highlight", json!({"id":first,"color":"brightest"}), "color"),
        ("table.cellFill", json!({"id":table,"color":"nope","cells":[[0, 0]]}), "color"),
        ("design.background", json!({"color":"#12"}), "color"),
        ("shape.fill", json!({"id":first,"pattern":{"preset":"pct5","fg":"nope","bg":"#FFFFFF"}}), "pattern.fg"),
        ("shape.effects", json!({"id":first,"shadow":{"color":"nope"}}), "shadow.color"),
        ("shape.effects", json!({"id":first,"glow":{"color":"nope","radius":4}}), "glow.color"),
    ] {
        let error = refused(&mut deck, id, params.clone());
        assert!(error.starts_with(&format!("`{name}` is not a color: ")), "{id} {params}: {error}");
    }
    for gradient in
        [json!({"stops":[[0, "#000000"]]}), json!({"stops":[[0, "#000000"], [1, "nope"]]}), json!({"stops":"red,blue"}), json!("red")]
    {
        assert!(refused(&mut deck, "shape.fill", json!({"id":first,"gradient":gradient})).starts_with("`gradient.stops` is two or more"));
    }
    assert!(refused(&mut deck, "design.colors", json!({"colors":{"accent9":"#FF0000"}})).starts_with("`accent9` is not a theme color."));
    assert!(refused(&mut deck, "design.colors", json!({"colors":{"accent1":"red-ish"}})).starts_with("`colors.accent1` is not a color"));
    for color in [
        json!("#F00"),
        json!("FF0000"),
        json!("#FF000080"),
        json!("accent2"),
        json!("tx1"),
        json!("red"),
        json!({"scheme":"accent1","lumMod":75000}),
        json!({"rgb":"#336699"}),
    ] {
        run(&mut deck, "shape.fill", json!({"id":first,"color":color}));
    }
    run(&mut deck, "design.colors", json!({"colors":{"accent1":"#C26742"}}));
}

#[test]
fn an_index_past_the_end_is_refused() {
    let (mut deck, first, second) = two_boxes();
    let table = run(&mut deck, "insert.table", json!({"rows":2,"cols":3}))["id"].clone();
    let group = run(&mut deck, "arrange.group", json!({"ids":[first, second]}));
    let _ = group;
    for (id, params, error) in [
        ("slide.duplicate", json!({"index":9}), "There is no slide 9. The slides are numbered 0 to 1."),
        ("slide.hide", json!({"index":2,"hidden":true}), "There is no slide 2. The slides are numbered 0 to 1."),
        ("slide.notes", json!({"index":9,"text":"n"}), "There is no slide 9. The slides are numbered 0 to 1."),
        ("slide.move", json!({"from":0,"to":9}), "There is no slide 9. The slides are numbered 0 to 1."),
        ("transition.set", json!({"kind":"fade","index":9}), "There is no slide 9. The slides are numbered 0 to 1."),
        ("design.background", json!({"color":"#FF0000","index":9}), "There is no slide 9. The slides are numbered 0 to 1."),
        ("show.customShow", json!({"name":"Short","slides":[0, 9]}), "There is no slide 9. The slides are numbered 0 to 1."),
        ("show.customShow", json!({"name":"Missing","delete":true}), "There is no custom show named `Missing`."),
        ("view.slideMaster", json!({"master":7}), "There is no slide master 7."),
        ("view.slideMaster", json!({"master":0,"layout":99}), "That slide master has no layout 99. Its layouts are numbered 0 to 10."),
        ("design.background", json!({"style":0}), "`style` is one of the theme's backgrounds, 1 to 12."),
        ("design.background", json!({"style":13}), "`style` is one of the theme's backgrounds, 1 to 12."),
        ("shape.quickStyle", json!({"id":table,"index":42}), "`index` is one of the theme's quick styles, 0 to 41."),
        ("insert.table", json!({"rows":0,"cols":3}), "A table needs at least one row and one column."),
        (
            "table.insertRowBelow",
            json!({"id":table,"row":2}),
            "The table has 2 rows and 3 columns, both counted from 0; there is no row 2.",
        ),
        (
            "table.deleteColumn",
            json!({"id":table,"col":3}),
            "The table has 2 rows and 3 columns, both counted from 0; there is no column 3.",
        ),
        (
            "table.columnWidth",
            json!({"id":table,"col":5,"width":80}),
            "The table has 2 rows and 3 columns, both counted from 0; there is no column 5.",
        ),
        (
            "table.rowHeight",
            json!({"id":table,"row":5,"height":80}),
            "The table has 2 rows and 3 columns, both counted from 0; there is no row 5.",
        ),
        (
            "table.cellFill",
            json!({"id":table,"color":"#FF0000","cells":[[0, 0], [2, 0]]}),
            "The table has 2 rows and 3 columns, both counted from 0; there is no cell [2, 0].",
        ),
        (
            "table.merge",
            json!({"id":table,"from":[0, 0],"to":[1, 3]}),
            "The table has 2 rows and 3 columns, both counted from 0; there is no cell [1, 3].",
        ),
        (
            "text.set",
            json!({"id":table,"cell":[2, 2],"text":"x"}),
            "The table has 2 rows and 3 columns, both counted from 0; there is no cell [2, 2].",
        ),
    ] {
        assert_eq!(refused(&mut deck, id, params.clone()), error, "{id} {params}");
    }
    run(&mut deck, "table.insertRowBelow", json!({"id":table,"row":1}));
    run(&mut deck, "text.set", json!({"id":table,"cell":[2, 2],"text":"new row"}));
}

#[test]
fn a_shape_adjustment_must_exist_on_the_shape() {
    let mut deck = Deck::create(&json!({})).unwrap();
    let rounded = run(&mut deck, "shape.insert", json!({"preset":"roundRect","rect":[10, 10, 200, 100]}))["id"].clone();
    let plain = run(&mut deck, "shape.insert", json!({"preset":"rect","rect":[10, 200, 200, 100]}))["id"].clone();
    run(&mut deck, "shape.adjust", json!({"id":rounded,"index":0,"value":30000}));
    let error = refused(&mut deck, "shape.adjust", json!({"id":rounded,"index":99,"value":30000}));
    assert_eq!(error, format!("Object {rounded} has no adjustment 99. Its adjustments are numbered 0 to 0."));
    let error = refused(&mut deck, "shape.adjust", json!({"id":plain,"index":0,"value":30000}));
    assert_eq!(error, format!("Object {plain} has no shape adjustments."));
}

#[test]
fn a_transition_option_must_belong_to_the_transition() {
    let mut deck = Deck::create(&json!({})).unwrap();
    assert_eq!(
        refused(&mut deck, "transition.options", json!({"option":"l"})),
        "This slide has no transition yet. Set one with `transition.set`."
    );
    let error = refused(&mut deck, "transition.set", json!({"kind":"fade","option":"sideways"}));
    assert_eq!(error, "The fade transition has no option \"sideways\". Use one of: smoothly, throughBlack.");
    run(&mut deck, "transition.set", json!({"kind":"fade","option":"throughBlack"}));
    assert!(refused(&mut deck, "transition.options", json!({"option":"l"})).starts_with("The fade transition has no option"));
    run(&mut deck, "transition.options", json!({"option":"smoothly"}));
    assert_eq!(slide(&deck)["transition"]["option"], "smoothly");
}

#[test]
fn an_animation_starts_from_an_object_that_exists() {
    let (mut deck, first, second) = two_boxes();
    run(&mut deck, "animation.add", json!({"ids":[first],"effect":"fade"}));
    let error = refused(&mut deck, "animation.timing", json!({"index":0,"trigger":999_999}));
    assert_eq!(error, "There is no object 999999 on this slide to start the animation from.");
    run(&mut deck, "animation.timing", json!({"index":0,"trigger":second}));
    assert_eq!(slide(&deck)["animations"][0]["trigger"], second);
}

#[test]
fn an_edit_that_would_change_nothing_is_refused() {
    let (mut deck, first, _) = two_boxes();
    let table = first;
    for (id, params, error) in [
        ("shape.insert", json!({"preset":"rect","rect":[10, 10, 100]}), "`rect` is `[x, y, width, height]` in points."),
        ("insert.textBox", json!({"text":"x","rect":"10,10,100,50"}), "`rect` is `[x, y, width, height]` in points."),
        ("comment.add", json!({"text":"  "}), "Write the comment in `text`."),
        ("arrange.ungroup", json!({"id":table}), "None of these objects is a group."),
    ] {
        assert_eq!(refused(&mut deck, id, params.clone()), error, "{id} {params}");
    }
}

fn png(width: u32, height: u32) -> String {
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(width, height, image::Rgba([194, 103, 66, 255])))
        .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
        .unwrap();
    base64(&bytes)
}

fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, byte)| n | u32::from(*byte) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

#[test]
fn only_a_picture_is_stored_as_a_picture() {
    let (mut deck, first, _) = two_boxes();
    let picture = run(&mut deck, "insert.picture", json!({"data":png(8, 6),"name":"a.png"}))["id"].clone();
    let media = document(&deck)["media"].clone();
    let text = base64(b"just some text, not a picture at all");
    let broken = base64(b"\x89PNG\r\n\x1a\nthis only starts like a PNG");
    for (id, params, key) in [
        ("picture.change", json!({"id":picture,"data":text,"name":"a.png"}), "data"),
        ("picture.change", json!({"id":picture,"data":broken,"name":"a.png"}), "data"),
        ("insert.picture", json!({"data":broken,"name":"a.png"}), "data"),
        ("shape.fill", json!({"id":first,"picture":text}), "picture"),
        ("shape.fill", json!({"id":first,"picture":"/etc/hosts"}), "picture"),
        ("design.background", json!({"picture":text}), "picture"),
    ] {
        let error = refused(&mut deck, id, params);
        assert_eq!(
            error,
            format!("`{key}` is not a picture this presentation can show. Send a PNG, JPEG, GIF, WebP, BMP or TIFF file in base64."),
            "{id}"
        );
    }
    for (id, params, key) in [
        ("shape.fill", json!({"id":first,"picture":true}), "picture"),
        ("design.background", json!({"picture":{"name":"a.png"}}), "picture"),
        ("picture.change", json!({"id":picture,"data":"not base64 !!"}), "data"),
    ] {
        assert_eq!(refused(&mut deck, id, params), format!("`{key}` is the picture's bytes in base64."), "{id}");
    }
    assert_eq!(document(&deck)["media"], media);
    run(&mut deck, "picture.change", json!({"id":picture,"data":png(4, 4),"name":"b.png"}));
    run(&mut deck, "shape.fill", json!({"id":first,"picture":png(4, 4)}));
    run(&mut deck, "design.background", json!({"picture":png(4, 4)}));
    // The same bytes are stored once.
    assert_eq!(document(&deck)["media"].as_array().unwrap().len(), 2, "{}", document(&deck)["media"]);
    assert_ne!(slide(&deck)["background"], "#FFFFFF");
}

#[test]
fn a_picture_command_needs_a_picture() {
    let (mut deck, first, second) = two_boxes();
    let picture = run(&mut deck, "insert.picture", json!({"data":png(8, 6),"name":"a.png"}))["id"].clone();
    for (id, params) in [
        ("picture.crop", json!({"id":first,"left":0.1})),
        ("picture.crop", json!({"ids":[picture, first],"left":0.1})),
        ("picture.adjust", json!({"id":first,"brightness":0.2})),
        ("picture.change", json!({"id":first,"data":png(4, 4),"name":"b.png"})),
    ] {
        assert_eq!(refused(&mut deck, id, params), format!("Object {first} is not a picture."), "{id}");
    }
    // Sent for the selection, as the editor's forms and keys send it, it stays the quiet nothing the engine makes of it.
    run(&mut deck, "edit.select", json!({"ids":[second]}));
    let before = deck.native_bytes().unwrap();
    for id in ["picture.crop", "picture.adjust", "picture.reset", "media.options"] {
        run(&mut deck, id, json!({}));
    }
    assert_eq!(deck.native_bytes().unwrap(), before);
    assert_eq!(
        refused(&mut deck, "media.options", json!({"id":picture,"autoplay":true})),
        format!("Object {picture} is not a video or a sound.")
    );
    run(&mut deck, "picture.crop", json!({"id":picture,"left":0.1}));
}

#[test]
fn a_show_range_holds_slides_that_exist() {
    let mut deck = Deck::create(&json!({})).unwrap();
    for _ in 0..3 {
        run(&mut deck, "slide.new", json!({"layout":"blank"}));
    }
    let settings = |deck: &mut Deck| deck.inspect().unwrap()["document"]["showSettings"]["range"].clone();
    for params in [
        json!({"from":0,"to":2}),
        json!({"from":3,"to":2}),
        json!({"from":1,"to":5}),
        json!({"from":5}),
        json!({"to":0}),
        json!({"from":"1","to":"2"}),
    ] {
        let error = refused(&mut deck, "show.setup", params.clone());
        assert!(
            error.starts_with("`from` and `to` are the first and last slide to show") && error.contains("slides 1 to 4"),
            "{params}: {error}"
        );
    }
    // One end alone, as the editor's form sends the end a person changed: the other stays where it is.
    run(&mut deck, "show.setup", json!({"to":3}));
    assert_eq!(settings(&mut deck), json!([1, 3]));
    run(&mut deck, "show.setup", json!({"from":2}));
    assert_eq!(settings(&mut deck), json!([2, 3]));
    assert!(refused(&mut deck, "show.setup", json!({"to":1})).contains("`from` no later than `to`"));
    run(&mut deck, "show.setup", json!({"from":2,"to":4}));
    assert_eq!(settings(&mut deck), json!([2, 4]));
    let mut show = deck.start_show(None).unwrap();
    let mut seen = vec![show.control(&json!({"action":"tick"})).unwrap()["slide"].clone()];
    for _ in 0..10 {
        let state = show.control(&json!({"action":"next"})).unwrap();
        if state["ended"] == true {
            break;
        }
        seen.push(state["slide"].clone());
    }
    assert_eq!(seen, [json!(1), json!(2), json!(3)]);
    run(&mut deck, "show.setup", json!({"from":null,"to":null}));
    assert_eq!(settings(&mut deck), Value::Null);
    run(&mut deck, "show.setup", json!({"from":1,"to":1}));
    run(&mut deck, "show.setup", json!({"all":true}));
    assert_eq!(settings(&mut deck), Value::Null);
}

#[test]
fn a_render_uses_the_slide_and_size_it_is_given_or_refuses() {
    let mut deck = Deck::create(&json!({})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    for options in [json!({"slide":-1}), json!({"slide":0.5}), json!({"slide":"0"}), json!({"slide":2})] {
        assert_eq!(deck.render(&options).err().as_deref(), Some("Select an existing slide."), "{options}");
        assert_eq!(deck.export("png", &options).err().as_deref(), Some("Select an existing slide."), "{options}");
    }
    for options in [json!({"slide":0,"maxSide":-640}), json!({"slide":0,"maxSide":"640"}), json!({"slide":0,"maxSide":640.5})] {
        assert_eq!(deck.render(&options).err().as_deref(), Some("Preview size must be 64–4096 pixels."), "{options}");
    }
    let image = deck.render(&json!({"slide":1.0,"maxSide":640.0})).unwrap();
    assert_eq!((image.width, image.height), (640, 360));
}

#[test]
fn formatting_one_table_cell_leaves_the_other_cells() {
    let mut deck = Deck::create(&json!({})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    let table = run(&mut deck, "insert.table", json!({"rows":2,"cols":2}))["id"].clone();
    for (row, col) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
        run(&mut deck, "text.set", json!({"id":table,"cell":[row, col],"text":format!("r{row}c{col}")}));
    }
    let cells = |deck: &Deck| shape(deck, &table)["shape"]["kind"]["rows"].clone();
    let before = cells(&deck);
    run(&mut deck, "format.bold", json!({"id":table,"cell":[0, 1],"on":true}));
    run(&mut deck, "format.color", json!({"id":table,"cell":[0, 1],"color":"#FF0000"}));
    let after = cells(&deck);
    assert_ne!(after[0]["cells"][1], before[0]["cells"][1], "{after}");
    assert!(after[0]["cells"][1].to_string().contains("\"bold\":true"));
    for (row, col) in [(0, 0), (1, 0), (1, 1)] {
        assert_eq!(after[row]["cells"][col], before[row]["cells"][col], "cell [{row}, {col}]");
    }
    assert_eq!(document(&deck)["selection"]["text"], Value::Null, "the cell is not left open for typing");
    run(&mut deck, "edit.undo", json!({}));
    run(&mut deck, "edit.undo", json!({}));
    assert_eq!(cells(&deck), before);
    assert!(refused(&mut deck, "format.bold", json!({"id":table,"cell":[5, 5],"on":true})).contains("there is no cell [5, 5]"));
    let help = deck.commands();
    let help = help.as_array().unwrap().iter().find(|command| command["id"] == "format.bold").unwrap()["params"].as_str().unwrap();
    assert_eq!(help, "{on?: bool} + id? | ids?: objects to format, cell?: [row, col] of a table `id`");
    run(&mut deck, "format.bold", json!({"id":table,"on":true}));
    assert!((0..2).all(|row| (0..2).all(|col| cells(&deck)[row]["cells"][col].to_string().contains("\"bold\":true"))));
}
