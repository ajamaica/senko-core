//! Read current values for native property sheets, so editing one property keeps the others.
use crate::{Deck, Result};
use deckcraft_engine::model::ShapeId;
use serde_json::{Value, json};
impl Deck {
    pub fn gradient_presets(&self, p: &Value) -> Result<Value> {
        use deckcraft_engine::model::{
            ColorRef, ColorTransform, SchemeSlot,
            style::{Gradient, GradientShape, GradientStop},
        };
        let state = self.session.doc().map_err(|e| e.to_string())?;
        let ctx = crate::target_ctx(state);
        let fill = ctx.as_ref().and_then(|ctx| {
            if p["id"] == "design.background" {
                Some(deckcraft_engine::model::resolve::background(ctx, state.current_slide()).0)
            } else {
                state
                    .selection
                    .shapes
                    .first()
                    .and_then(|id| state.shape(*id))
                    .and_then(|shape| deckcraft_engine::model::resolve::fill(ctx, shape).0)
            }
        });
        let base = match fill {
            Some(deckcraft_engine::model::Fill::Gradient(g)) => {
                g.stops.first().map(|s| s.color.clone()).unwrap_or(ColorRef::scheme(SchemeSlot::Accent1))
            }
            _ => ColorRef::scheme(SchemeSlot::Accent1),
        };
        let mut light = base.clone();
        light.mods.extend([ColorTransform::LumMod(40000), ColorTransform::LumOff(60000)]);
        let mut dark = base.clone();
        dark.mods.push(ColorTransform::LumMod(50000));
        let mut shade = base.clone();
        shade.mods.push(ColorTransform::LumMod(60000));
        let mut clear = base.clone();
        clear.mods.retain(|m| !matches!(m, ColorTransform::Alpha(_)));
        clear.mods.push(ColorTransform::Alpha(0));
        let make = |colors: Vec<(f64, ColorRef)>, shape| Gradient {
            stops: colors.into_iter().map(|(pos, color)| GradientStop { pos, color }).collect(),
            shape,
            flip: None,
            rotate_with_shape: true,
            tile: [0.0; 4],
        };
        let linear = |angle| GradientShape::Linear { angle, scaled: false };
        let variants = [
            ("Vertical shade", make(vec![(0.0, base.clone()), (1.0, shade)], linear(90.0))),
            ("Light to color", make(vec![(0.0, light.clone()), (1.0, base.clone())], linear(90.0))),
            ("Horizontal shade", make(vec![(0.0, base.clone()), (1.0, dark.clone())], linear(0.0))),
            ("Diagonal three stops", make(vec![(0.0, light.clone()), (0.5, base.clone()), (1.0, dark.clone())], linear(45.0))),
            ("Radial shade", make(vec![(0.0, light), (1.0, dark)], GradientShape::Path { path: "circle".into(), focus: [0.5; 4] })),
            ("Fade to transparent", make(vec![(0.0, base), (1.0, clear)], linear(90.0))),
        ];
        Ok(json!(
            variants
                .into_iter()
                .map(|(label, g)| {
                    let stops = g.stops.iter().map(|stop| json!([stop.pos, color_parameter(&stop.color)])).collect::<Vec<_>>();
                    let mut gradient = json!({"stops":stops,"rotateWithShape":g.rotate_with_shape});
                    match g.shape {
                        GradientShape::Linear { angle, .. } => {
                            gradient["kind"] = json!("linear");
                            gradient["angle"] = json!(angle);
                        }
                        GradientShape::Path { focus, .. } => {
                            gradient["kind"] = json!("radial");
                            gradient["focus"] = json!(focus);
                        }
                    }
                    json!({"label":label,"params":{"gradient":gradient}})
                })
                .collect::<Vec<_>>()
        ))
    }
    /// The choices a form offers that depend on the presentation: the slides, the guides, the theme's variants, the
    /// ideas for this slide and the shapes of the selected diagram. Each entry's `name` is the value the command takes.
    pub(crate) fn form_galleries(&self) -> Vec<(&'static str, Value)> {
        let Ok(state) = self.session.doc() else { return Vec::new() };
        let slides: Vec<Value> = state
            .doc
            .slides
            .iter()
            .enumerate()
            .map(|(index, slide)| json!({"name":index,"label":format!("{}. {}", index + 1, slide.title())}))
            .collect();
        let guides: Vec<Value> = state
            .doc
            .guides
            .iter()
            .enumerate()
            .map(|(index, guide)| {
                let guide = serde_json::to_value(guide).unwrap_or_default();
                let axis = if guide["vertical"] == true { "x" } else { "y" };
                let at = (guide["pos"].as_f64().unwrap_or(0.0) * 10.0).round() / 10.0;
                json!({"name":index,"label":format!("{}: {axis} {at}", index + 1)})
            })
            .collect();
        let variants = self.query("design.variants", &json!({})).unwrap_or_default();
        let variants: Vec<Value> = variants["variants"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, variant)| {
                json!({"name":index,"label":variant["name"],"colors":variant["colors"],"current":variants["current"] == json!(index)})
            })
            .collect();
        let ideas: Vec<Value> = if state.selection.target == deckcraft_engine::Target::Slides {
            deckcraft_engine::cmd::ideas::ideas_for(&state.doc, state.selection.slide).into_iter().map(|idea| json!(idea.0)).collect()
        } else {
            Vec::new()
        };
        let nodes = if state.selection.shapes.len() == 1 { self.query("smartArt.nodes", &json!({})).ok() } else { None };
        let nodes: Vec<Value> = nodes
            .iter()
            .flat_map(|diagram| diagram["nodes"].as_array().into_iter().flatten())
            .enumerate()
            .map(|(index, node)| {
                let indent = "  ".repeat(node["level"].as_u64().unwrap_or(0) as usize);
                json!({"name":index,"label":format!("{indent}{}. {}", index + 1, node["text"].as_str().unwrap_or(""))})
            })
            .collect();
        vec![
            ("slides", json!(slides)),
            ("guides", json!(guides)),
            ("variants", json!(variants)),
            ("designIdeas", json!(ideas)),
            ("diagramNodes", json!(nodes)),
        ]
    }

    /// The icons of the Insert gallery, each with its outline in a 24 by 24 box: `M x y`, `L x y`, `Q x1 y1 x y`,
    /// `C x1 y1 x2 y2 x y` and `Z`, all absolute. The icons are drawn as lines of `stroke` width, not filled.
    pub(crate) fn icons(&self) -> Value {
        use deckcraft_engine::geom::PathEl;
        let number = |n: f64| format!("{}", (n * 100.0).round() / 100.0);
        json!(
            deckcraft_engine::icons::icons()
                .iter()
                .map(|icon| {
                    let mut path = String::new();
                    for element in deckcraft_engine::icons::outline(icon.name).into_iter().flat_map(|outline| outline.elements()) {
                        let (letter, points) = match element {
                            PathEl::MoveTo(p) => ("M", vec![*p]),
                            PathEl::LineTo(p) => ("L", vec![*p]),
                            PathEl::QuadTo(a, p) => ("Q", vec![*a, *p]),
                            PathEl::CurveTo(a, b, p) => ("C", vec![*a, *b, *p]),
                            PathEl::ClosePath => ("Z", Vec::new()),
                        };
                        if !path.is_empty() {
                            path.push(' ');
                        }
                        path.push_str(letter);
                        for point in points {
                            path.push_str(&format!(" {} {}", number(point.x), number(point.y)));
                        }
                    }
                    json!({"name":icon.name,"label":icon.label,"category":icon.category,"stroke":icon.stroke,"path":path})
                })
                .collect::<Vec<_>>()
        )
    }

    /// `text.find`, with what a list of results shows: the slide's number and the paragraph around each match.
    /// `before`, `match` and `after` are that paragraph cut at the match, trimmed to a line's worth.
    pub(crate) fn find(&self, p: &Value) -> Result<Value> {
        if p["text"].as_str().is_none_or(str::is_empty) {
            return Ok(json!([]));
        }
        let mut matches = self.query("text.find", p)?;
        let state = self.session.doc().map_err(|e| e.to_string())?;
        for found in matches.as_array_mut().into_iter().flatten() {
            let index = found["slide"].as_u64().unwrap_or(0) as usize;
            found["number"] = json!(index + 1);
            let Some(slide) = state.doc.slides.get(index) else { continue };
            let shape = found["shape"].as_u64().and_then(|id| deckcraft_engine::model::find_shape(&slide.shapes, ShapeId(id as u32)));
            let cell =
                found["cell"].as_array().map(|cell| (cell[0].as_u64().unwrap_or(0) as usize, cell[1].as_u64().unwrap_or(0) as usize));
            let body = match (shape, cell) {
                (Some(shape), Some((row, col))) => match &shape.kind {
                    deckcraft_engine::model::ShapeKind::Table(table) => {
                        table.rows.get(row).and_then(|row| row.cells.get(col)).map(|c| &c.text)
                    }
                    _ => None,
                },
                (Some(shape), None) => shape.text.as_ref(),
                (None, _) if found["shape"].is_null() => Some(&slide.notes),
                (None, _) => None,
            };
            found["notes"] = json!(found["shape"].is_null());
            let Some(paragraph) = body.and_then(|body| body.paragraphs.get(found["para"].as_u64().unwrap_or(0) as usize)) else { continue };
            let text: Vec<char> = paragraph.text().chars().collect();
            let start = (found["start"].as_u64().unwrap_or(0) as usize).min(text.len());
            let end = (found["end"].as_u64().unwrap_or(0) as usize).clamp(start, text.len());
            let (from, to) = (start.saturating_sub(24), (end + 40).min(text.len()));
            let part = |range: std::ops::Range<usize>| text[range].iter().collect::<String>();
            found["before"] = json!(format!("{}{}", if from > 0 { "…" } else { "" }, part(from..start)));
            found["match"] = json!(part(start..end));
            found["after"] = json!(format!("{}{}", part(end..to), if to < text.len() { "…" } else { "" }));
        }
        Ok(matches)
    }

    pub fn form_values(&self, p: &Value) -> Result<Value> {
        let id = p["id"].as_str().ok_or("Choose a property sheet.")?;
        let selected = self.query("shape.inspect", &json!({})).unwrap_or(Value::Null);
        let shape = &selected["shape"];
        let format = self.query("format.state", &json!({}))?;
        let state = self.session.doc().map_err(|e| e.to_string())?;
        let slide = state.doc.slides.get(state.selection.slide);
        let mut values = json!({});
        let mut put = |key: &str, value: Value| {
            if !value.is_null() {
                values[key] = value;
            }
        };
        match id {
            "shape.setBounds" | "shape.resize" | "shape.rotate" => {
                if let Some(sh) = state.selection.shapes.first().and_then(|id| state.shape(*id)) {
                    let x = deckcraft_engine::cmd::xfrm_of(&state.doc, &state.selection, sh);
                    for (key, value) in [("x", x.x), ("y", x.y), ("w", x.w), ("h", x.h), ("deg", x.rot)] {
                        put(key, json!(value));
                    }
                }
            }
            "shape.rename" => put("name", shape["name"].clone()),
            // A diagram's text, one shape a line; two spaces a level, which a phone's keyboard can type.
            "smartArt.setNodes" => {
                if let Ok(diagram) = self.query("smartArt.nodes", &json!({})) {
                    let lines: Vec<String> = diagram["nodes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|node| {
                            format!("{}{}", "  ".repeat(node["level"].as_u64().unwrap_or(0) as usize), node["text"].as_str().unwrap_or(""))
                        })
                        .collect();
                    put("lines", json!(lines.join("\n")));
                }
            }
            "design.variant" => put("index", self.query("design.variants", &json!({})).unwrap_or_default()["current"].clone()),
            "font.replace" => put("from", format["font"].clone()),
            "shape.altText" => {
                put("text", shape["descr"].clone());
                put("decorative", shape["decorative"].clone());
            }
            "shape.lock" => put("locked", shape["locked"].clone()),
            "shape.visible" => put("visible", json!(!shape["hidden"].as_bool().unwrap_or(false))),
            "shape.change" => put("preset", shape["geom"]["name"].clone()),
            "format.font" => put("family", format["font"].clone()),
            "format.size" => put("size", format["size"].clone()),
            "format.align" | "format.paragraph" => {
                let align = match format["align"].as_str().unwrap_or("l") {
                    "ctr" => "center",
                    "r" => "right",
                    "just" => "justify",
                    "justLow" => "justifyLow",
                    "dist" => "distributed",
                    _ => "left",
                };
                put("align", json!(align));
            }
            "text.set" => put("text", self.query("text.get", &json!({})).unwrap_or(Value::Null)["text"].clone()),
            "chart.data" | "chart.options" | "chart.type" => {
                if let Some(sh) = state.selection.shapes.first().and_then(|id| state.shape(*id))
                    && let deckcraft_engine::model::ShapeKind::Chart(chart) = &sh.kind
                {
                    put("type", json!(chart.kind));
                    put("title", json!(chart.title));
                    put("legend", json!(chart.legend));
                    put("dataLabels", json!(chart.data_labels));
                    put("gridlines", json!(chart.gridlines));
                    put("palette", json!(chart.palette));
                    put("categories", json!(chart.categories.join("\n")));
                    put("series", json!(chart.series.iter().map(|s| json!({"name":s.name,"values":s.values})).collect::<Vec<_>>()));
                }
            }
            "media.options" => {
                if let Some(sh) = state.selection.shapes.first().and_then(|id| state.shape(*id))
                    && let deckcraft_engine::model::ShapeKind::Media(clip) = &sh.kind
                {
                    for (key, value) in [
                        ("autoplay", clip.autoplay),
                        ("loop", clip.loop_play),
                        ("rewind", clip.rewind),
                        ("acrossSlides", clip.play_across_slides),
                        ("hide", clip.hide_while_not_playing),
                        ("fullScreen", clip.full_screen),
                    ] {
                        put(key, json!(value));
                    }
                    for (key, value) in [
                        ("trimStart", clip.trim_start_ms),
                        ("trimEnd", clip.trim_end_ms),
                        ("fadeIn", clip.fade_in_ms),
                        ("fadeOut", clip.fade_out_ms),
                    ] {
                        put(key, json!(value));
                    }
                    put("volume", json!(clip.volume));
                }
            }
            "transition.set" | "transition.options" | "transition.timing" => {
                if let Some(t) = slide.and_then(|s| s.transition.as_ref()) {
                    put("kind", json!(t.kind));
                    put("option", json!(t.option));
                    put("duration", json!(t.duration_ms));
                    put("onClick", json!(t.advance_on_click));
                    put("after", json!(t.advance_after_ms));
                }
            }
            "animation.set" | "animation.timing" | "animation.options" => {
                if let Some(a) = slide.and_then(|s| s.animations.iter().find(|a| state.selection.shapes.contains(&a.shape))) {
                    let class = match a.class.xml() {
                        "emph" => "emphasis",
                        "exit" => "exit",
                        "path" => "motionPath",
                        "mediacall" | "media" => "media",
                        _ => "entrance",
                    };
                    put("class", json!(class));
                    put("effect", json!(a.effect));
                    put("start", json!(a.start));
                    put("duration", json!(a.duration_ms));
                    put("delay", json!(a.delay_ms));
                    put("repeat", json!(a.repeat));
                    put("rewind", json!(a.rewind));
                    put("trigger", json!(a.trigger));
                    put("option", json!(a.option));
                    put("textBuild", json!(a.text_build));
                }
            }
            "show.setup" => {
                let show = &state.doc.show;
                put("type", json!(show.show_type));
                put("loop", json!(show.loop_until_esc));
                put("noNarration", json!(show.without_narration));
                put("noAnimation", json!(show.without_animation));
                put("useTimings", json!(show.use_timings));
                if let Some((from, to)) = show.range {
                    put("from", json!(from));
                    put("to", json!(to));
                }
            }
            "slide.layout" => {
                if let Some(slide) = slide {
                    put("layout", json!(slide.layout));
                }
            }
            "slide.rename" => {
                if let Some(slide) = slide {
                    put("name", json!(slide.name));
                }
            }
            "file.properties" => {
                let props = serde_json::to_value(&state.doc.props).map_err(|e| e.to_string())?;
                for key in ["title", "subject", "author", "keywords", "comments", "category", "company"] {
                    put(key, props[key].clone());
                }
            }
            _ => {}
        }
        if id == "shape.fill"
            && let Some(sh) = state.selection.shapes.first().and_then(|id| state.shape(*id))
        {
            let x = self.fork()?.inspect()?;
            if let Some(summary) = x["slide"]["shapes"].as_array().and_then(|a| a.iter().find(|s| s["id"] == json!(sh.id)))
                && summary["fill"].as_str().is_some_and(|s| s.starts_with('#'))
            {
                values["color"] = summary["fill"].clone();
            }
        }
        let property_ctx = crate::target_ctx(state);
        if let Some(ctx) = &property_ctx {
            use deckcraft_engine::model::{
                Fill, ShapeKind, resolve,
                style::Dash,
                text::{Anchor, AutoFit, Spacing, TextDir},
            };
            if let Some(shape) = state
                .selection
                .text
                .as_ref()
                .and_then(|t| state.shape(t.shape))
                .or_else(|| state.selection.shapes.first().and_then(|id| state.shape(*id)))
            {
                let text =
                    state.selection.text.as_ref().and_then(|t| deckcraft_engine::cmd::text::body_of(state, t)).or(shape.text.as_ref());
                let body = if state.selection.text.as_ref().is_some_and(|t| t.cell.is_some() || t.notes) {
                    text.map(|t| t.body.clone()).unwrap_or_default()
                } else {
                    resolve::body(ctx, shape)
                };
                match id {
                    "format.margins" => {
                        for (key, value) in [
                            ("left", body.inset_l.unwrap_or(7.2)),
                            ("top", body.inset_t.unwrap_or(3.6)),
                            ("right", body.inset_r.unwrap_or(7.2)),
                            ("bottom", body.inset_b.unwrap_or(3.6)),
                        ] {
                            values[key] = json!(value);
                        }
                    }
                    "format.anchor" => {
                        values["anchor"] = json!(match body.anchor.unwrap_or(Anchor::Top) {
                            Anchor::Middle => "middle",
                            Anchor::Bottom => "bottom",
                            _ => "top",
                        })
                    }
                    "format.direction" => {
                        values["dir"] = json!(match body.vert.unwrap_or(TextDir::Horizontal) {
                            TextDir::Vertical => "rotate90",
                            TextDir::Vertical270 => "rotate270",
                            TextDir::Stacked => "stacked",
                            _ => "horizontal",
                        })
                    }
                    "format.autofit" => {
                        values["mode"] = json!(match body.autofit {
                            Some(AutoFit::Shrink { .. }) => "shrink",
                            Some(AutoFit::Shape) => "resize",
                            _ => "none",
                        })
                    }
                    "format.wrap" => values["on"] = json!(body.wrap.unwrap_or(true)),
                    "format.columns" => {
                        values["count"] = json!(body.columns.unwrap_or(1));
                        values["spacing"] = json!(body.col_spacing.unwrap_or(0.0));
                    }
                    "shape.line" => {
                        let (line, ph) = resolve::line(ctx, shape);
                        if let Some(Fill::Solid { color }) = &line.fill {
                            values["color"] = json!(hex(ctx.color(color, ph)));
                        }
                        values["width"] = json!(line.width.unwrap_or(1.0));
                        if let Some(Dash::Preset { name }) = line.dash {
                            values["dash"] = json!(name);
                        }
                        values["cap"] = json!(line.cap.unwrap_or_default());
                        values["join"] = json!(line.join.unwrap_or_default());
                        values["head"] = json!(line.head.map(|end| end.kind).unwrap_or("none".into()));
                        values["tail"] = json!(line.tail.map(|end| end.kind).unwrap_or("none".into()));
                    }
                    "picture.crop" | "picture.adjust" => {
                        if let ShapeKind::Picture { fill } = &shape.kind {
                            for (key, value) in ["left", "top", "right", "bottom"].into_iter().zip(fill.crop) {
                                values[key] = json!(value);
                            }
                            values["brightness"] = json!(fill.adjust.brightness);
                            values["contrast"] = json!(fill.adjust.contrast);
                            values["saturation"] = json!(fill.adjust.saturation.unwrap_or(1.0));
                            values["grayscale"] = json!(fill.adjust.grayscale);
                            values["transparency"] = json!(1.0 - fill.alpha.unwrap_or(1.0));
                        }
                    }
                    "table.style" | "table.options" => {
                        if let ShapeKind::Table(table) = &shape.kind {
                            values["style"] = json!(table.style);
                            for (key, value) in [
                                ("headerRow", table.first_row),
                                ("totalRow", table.last_row),
                                ("bandedRows", table.band_row),
                                ("firstColumn", table.first_col),
                                ("lastColumn", table.last_col),
                                ("bandedColumns", table.band_col),
                            ] {
                                values[key] = json!(value);
                            }
                        }
                    }
                    _ => {}
                }
                if ["format.paragraph", "format.lineSpacing"].contains(&id)
                    && let Some(para) = text.and_then(|t| t.paragraphs.get(state.selection.text.as_ref().map(|t| t.caret.0).unwrap_or(0)))
                {
                    let para = resolve::para(ctx, shape, para);
                    values["indentLeft"] = json!(para.margin_left.unwrap_or(0.0));
                    values["indentFirst"] = json!(para.indent.unwrap_or(0.0));
                    for (key, spacing) in [("spaceBefore", para.space_before), ("spaceAfter", para.space_after)] {
                        if let Some(Spacing::Pts(value)) = spacing {
                            values[key] = json!(value);
                        }
                    }
                    match para.line_spacing {
                        Some(Spacing::Pts(value)) => values["pt"] = json!(value),
                        Some(Spacing::Pct(value)) => {
                            values["lines"] = json!(value);
                            values["lineSpacing"] = json!(value);
                        }
                        None => {
                            values["lines"] = json!(1.0);
                            values["lineSpacing"] = json!(1.0);
                        }
                    }
                }
            }
            if id == "design.slideSize" {
                values["w"] = json!(state.doc.slide_size.width);
                values["h"] = json!(state.doc.slide_size.height);
                if let Some((label, _, _)) = deckcraft_engine::model::defaults::SLIDE_SIZES
                    .iter()
                    .find(|(_, w, h)| *w == state.doc.slide_size.width && *h == state.doc.slide_size.height)
                {
                    values["preset"] = json!(label);
                }
            }
            let fill = if id == "design.background" {
                Some(deckcraft_engine::model::resolve::background(ctx, slide.map(|s| s.as_ref())).0)
            } else if id == "shape.fill" {
                state
                    .selection
                    .shapes
                    .first()
                    .and_then(|id| state.shape(*id))
                    .and_then(|shape| deckcraft_engine::model::resolve::fill(ctx, shape).0)
            } else {
                None
            };
            if let Some(Fill::Solid { color }) = &fill {
                values["color"] = json!(hex(ctx.color(color, None)));
                values["transparency"] = json!(1.0 - f64::from(ctx.color(color, None).a) / 255.0);
            }
            if let Some(Fill::Pattern(pattern)) = &fill {
                values["pattern.preset"] = json!(pattern.preset);
                values["pattern.fg"] = json!(hex(ctx.color(&pattern.fg, None)));
                values["pattern.bg"] = json!(hex(ctx.color(&pattern.bg, None)));
            }
            if let Some(deckcraft_engine::model::Fill::Gradient(g)) = fill {
                let stops = g.stops.iter().map(|stop| json!([stop.pos, hex(ctx.color(&stop.color, None))])).collect::<Vec<_>>();
                let mut gradient = json!({"stops":stops,"rotateWithShape":g.rotate_with_shape,"angle":0});
                match g.shape {
                    deckcraft_engine::model::style::GradientShape::Linear { angle, .. } => {
                        gradient["kind"] = json!("linear");
                        gradient["angle"] = json!(angle);
                    }
                    deckcraft_engine::model::style::GradientShape::Path { path, focus } => {
                        gradient["kind"] = json!(match path.as_str() {
                            "rect" => "rectangular",
                            "shape" => "shape",
                            _ => "radial",
                        });
                        gradient["focus"] = json!(focus);
                    }
                }
                values["gradient"] = gradient;
            }
        }
        if let Some(shape) = state.selection.shapes.first().and_then(|id| state.shape(*id)) {
            let ctx = crate::target_ctx(state);
            if let Some(ctx) = ctx
                && let Some(effects) = &shape.effects
            {
                if let Some(glow) = &effects.glow {
                    let c = ctx.color(&glow.color, None);
                    values["glow.color"] = json!(hex(c));
                    values["glow.radius"] = json!(glow.radius);
                }
                if let Some(shadow) = effects.inner_shadow.as_ref().or(effects.outer_shadow.as_ref()) {
                    let c = ctx.color(&shadow.color, None);
                    values["shadow.color"] = json!(hex(c));
                    values["shadow.blur"] = json!(shadow.blur);
                    values["shadow.dist"] = json!(shadow.dist);
                    values["shadow.dir"] = json!(shadow.dir);
                }
            }
        }
        Ok(values)
    }
    pub(crate) fn preserve_native_fill_colors(&mut self, original: &Deck, command: &str, params: &Value) -> Result<()> {
        use deckcraft_engine::{
            Target,
            model::{self, Background, Fill, resolve},
        };
        if params["_nativeForm"] != true || !["shape.fill", "design.background"].contains(&command) {
            return Ok(());
        }
        let before = original.session.doc().map_err(|e| e.to_string())?;
        let ctx = crate::target_ctx(before);
        let Some(ctx) = ctx else { return Ok(()) };
        let background = command == "design.background";
        let original_background = background.then(|| resolve::background(&ctx, before.current_slide()).0);
        let original_shapes: Vec<_> = before
            .selection
            .shapes
            .iter()
            .filter_map(|id| before.shape(*id).and_then(|shape| resolve::fill(&ctx, shape).0).map(|fill| (*id, fill)))
            .collect();
        let restore = |current: &mut Fill, old: &Fill| match (current, old) {
            (Fill::Gradient(gradient), Fill::Gradient(original)) => {
                for (index, stop) in gradient.stops.iter_mut().enumerate() {
                    let same =
                        original.stops.get(index).filter(|old| ctx.color(&old.color, None) == ctx.color(&stop.color, None)).or_else(|| {
                            original
                                .stops
                                .iter()
                                .find(|old| old.pos == stop.pos && ctx.color(&old.color, None) == ctx.color(&stop.color, None))
                        });
                    if let Some(old) = same {
                        stop.color = old.color.clone();
                    }
                }
                if let (model::style::GradientShape::Linear { scaled, .. }, model::style::GradientShape::Linear { scaled: old, .. }) =
                    (&mut gradient.shape, &original.shape)
                {
                    *scaled = *old;
                }
            }
            (Fill::Pattern(pattern), Fill::Pattern(original)) => {
                if ctx.color(&pattern.fg, None) == ctx.color(&original.fg, None) {
                    pattern.fg = original.fg.clone();
                }
                if ctx.color(&pattern.bg, None) == ctx.color(&original.bg, None) {
                    pattern.bg = original.bg.clone();
                }
            }
            _ => {}
        };
        let current = self.session.doc_mut().map_err(|e| e.to_string())?;
        let doc = std::sync::Arc::make_mut(&mut current.doc);
        if let Some(old) = original_background {
            let update = |background: &mut Option<Background>| {
                if let Some(Background::Fill { fill }) = background {
                    restore(fill, &old);
                }
            };
            match current.selection.target {
                Target::Slides => {
                    let indices: Vec<_> = if params["all"] == true {
                        (0..doc.slides.len()).collect()
                    } else {
                        vec![params["index"].as_u64().map(|index| index as usize).unwrap_or(current.selection.slide)]
                    };
                    for index in indices {
                        if let Some(slide) = doc.slides.get_mut(index) {
                            update(&mut std::sync::Arc::make_mut(slide).background);
                        }
                    }
                }
                Target::Master { master } => {
                    if let Some(master) = doc.masters.get_mut(master) {
                        update(&mut std::sync::Arc::make_mut(master).background);
                    }
                }
                Target::Layout { master, layout } => {
                    if let Some(layout) =
                        doc.masters.get_mut(master).and_then(|master| std::sync::Arc::make_mut(master).layouts.get_mut(layout))
                    {
                        update(&mut layout.background);
                    }
                }
                page @ (Target::Handout | Target::NotesMaster) => {
                    if let Some(master) = deckcraft_engine::page_master_mut(doc, page) {
                        update(&mut std::sync::Arc::make_mut(master).background);
                    }
                }
            }
        } else if !background {
            let shapes = deckcraft_engine::shapes_mut(doc, &current.selection).ok_or("No shapes on this target.")?;
            for (id, old) in original_shapes {
                if let Some(fill) = model::find_shape_mut(shapes, id).and_then(|shape| shape.fill.as_mut()) {
                    restore(fill, &old);
                }
            }
        }
        Ok(())
    }
    pub(crate) fn preserve_native_effect_colors(&mut self, original: &Deck, params: &Value) -> Result<()> {
        if params["_nativeForm"] != true {
            return Ok(());
        }
        let before = original.session.doc().map_err(|e| e.to_string())?;
        let ctx = crate::target_ctx(before);
        let Some(ctx) = ctx else { return Ok(()) };
        let mut colors = Vec::new();
        for id in &before.selection.shapes {
            if let Some(shape) = before.shape(*id)
                && let Some(effects) = &shape.effects
            {
                let glow = effects
                    .glow
                    .as_ref()
                    .filter(|glow| {
                        params["glow"]["color"].as_str().is_some_and(|color| color.eq_ignore_ascii_case(&hex(ctx.color(&glow.color, None))))
                    })
                    .map(|glow| glow.color.clone());
                let shadow = effects.inner_shadow.as_ref().or(effects.outer_shadow.as_ref()).filter(|_| params["shadow"].is_object()).map(
                    |shadow| {
                        (
                            shadow.clone(),
                            params["shadow"]["color"]
                                .as_str()
                                .is_some_and(|color| color.eq_ignore_ascii_case(&hex(ctx.color(&shadow.color, None)))),
                        )
                    },
                );
                colors.push((*id, glow, shadow));
            }
        }
        self.session
            .edit(|doc, selection| {
                let shapes = deckcraft_engine::shapes_mut(doc, selection)
                    .ok_or_else(|| deckcraft_engine::EngineError::Other("Select a slide.".into()))?;
                for (id, glow, shadow) in colors {
                    if let Some(shape) = deckcraft_engine::model::find_shape_mut(shapes, id)
                        && let Some(effects) = &mut shape.effects
                    {
                        if let (Some(color), Some(glow)) = (glow, effects.glow.as_mut()) {
                            glow.color = color;
                        }
                        if let Some((old, same_color)) = shadow {
                            if let Some(new) = effects.outer_shadow.as_mut().or(effects.inner_shadow.as_mut()) {
                                if same_color {
                                    new.color = old.color;
                                }
                                new.sx = old.sx;
                                new.sy = old.sy;
                                new.kx = old.kx;
                                new.ky = old.ky;
                                new.align = old.align;
                                new.rotate_with_shape = old.rotate_with_shape;
                                if params["shadow"].get("inner").is_none() {
                                    new.inner = old.inner;
                                }
                            }
                            if params["shadow"].get("inner").is_none()
                                && old.inner
                                && let Some(mut shadow) = effects.outer_shadow.take()
                            {
                                shadow.inner = true;
                                effects.inner_shadow = Some(shadow);
                            }
                        }
                    }
                }
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}
fn hex(color: deckcraft_engine::model::Rgba) -> String {
    format!("#{:02X}{:02X}{:02X}{:02X}", color.r, color.g, color.b, color.a)
}

fn color_parameter(color: &deckcraft_engine::model::ColorRef) -> Value {
    use deckcraft_engine::model::ColorBase;
    let mut value = match &color.base {
        ColorBase::Scheme { slot } => json!({"scheme":slot.xml_name()}),
        ColorBase::Rgb { rgb } => json!({"rgb":format!("#{}",rgb.hex())}),
        ColorBase::Preset { .. } => {
            let plain = deckcraft_engine::model::ColorRef { base: color.base.clone(), mods: Vec::new() };
            json!({"rgb":format!("#{}",plain.resolve(&deckcraft_engine::model::Theme::default().colors,None).hex())})
        }
        ColorBase::System { last, .. } => json!({"rgb":format!("#{}",last.hex())}),
    };
    for transform in &color.mods {
        if let Some(v) = transform.value() {
            value[transform.xml_name()] = json!(v);
        }
    }
    value
}
