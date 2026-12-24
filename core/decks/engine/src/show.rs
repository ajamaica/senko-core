//! Shared presenter clock, navigation and rendering. Native surfaces supply controls and displays.
use crate::{Deck, Result};
use deckcraft_anim::{LinkJump, ShowAction, ShowState, Timeline, TriggerPlay};
use deckcraft_engine::{model, render};
use serde_json::{Value, json};
use std::{sync::Arc, time::Instant};

pub struct DeckShow {
    doc: Arc<model::Presentation>,
    pub revision: u64,
    state: ShowState,
    started: Instant,
    slide_clock: Instant,
    step_clock: Instant,
    previous: Option<usize>,
    transition_at: Instant,
    blank: Option<bool>,
    active: bool,
    rehearse: bool,
    timings: Vec<(usize, u64)>,
    triggers: Vec<(model::ShapeId, usize, Instant, bool)>,
    strokes: Vec<Vec<[f64; 2]>>,
    gif_clock: std::collections::HashMap<model::ShapeId, (Option<f64>, f64)>,
}
impl Deck {
    pub fn start_show(&self, from: Option<usize>) -> Result<DeckShow> {
        let doc = self.session.doc().map_err(|e| e.to_string())?.doc.clone();
        let state = from.map_or_else(|| ShowState::new(&doc), |i| ShowState::start_at(&doc, i));
        let now = Instant::now();
        let mut gif_clock = std::collections::HashMap::new();
        for slide in &doc.slides {
            model::walk(&slide.shapes, &mut |shape, _| {
                if let model::ShapeKind::Picture { fill } = &shape.kind
                    && doc.media(fill.media).is_some_and(|media| media.content_type == "image/gif")
                {
                    let time = self.gif_time(shape.id);
                    gif_clock.insert(shape.id, if self.session.gif_paused.contains(&shape.id) { (Some(time), 0.0) } else { (None, -time) });
                }
            });
        }
        Ok(DeckShow {
            doc,
            revision: self.revision(),
            state,
            started: now,
            slide_clock: now,
            step_clock: now,
            previous: None,
            transition_at: now,
            blank: None,
            active: true,
            rehearse: false,
            timings: Vec::new(),
            triggers: Vec::new(),
            strokes: Vec::new(),
            gif_clock,
        })
    }
    /// Presenter navigation and GIF transport are session state, not saved document edits.
    pub fn finish_show(&mut self, show: &DeckShow) -> Result<()> {
        self.check_revision(show.revision)?;
        if show.active {
            return Err("End the slide show before returning to the editor.".into());
        }
        for (id, (paused, _)) in &show.gif_clock {
            let time = show.gif_time(*id);
            if paused.is_some() {
                self.session.gif_paused.insert(*id);
                self.gif_clock.insert(*id, (Some(time), 0.0));
            } else {
                self.session.gif_paused.remove(id);
                self.gif_clock.insert(*id, (None, self.clock.elapsed().as_secs_f64() - time));
            }
        }
        self.session.execute("slide.go", &json!({"index":show.current_slide()})).map_err(|e| e.to_string())?;
        Ok(())
    }
}
impl DeckShow {
    fn gif_time(&self, id: model::ShapeId) -> f64 {
        self.gif_clock.get(&id).map(|(paused, offset)| paused.unwrap_or(self.started.elapsed().as_secs_f64() - offset)).unwrap_or(0.0)
    }
    pub fn current_slide(&self) -> usize {
        self.state.slide
    }
    pub fn is_active(&self) -> bool {
        self.active
    }

    fn advance(&mut self, action: ShowAction, old: usize) {
        let now = Instant::now();
        match action {
            ShowAction::Slide(_) => {
                self.record_timing(old);
                self.triggers.clear();
                self.strokes.clear();
                self.previous = Some(old);
                self.transition_at = now;
                self.slide_clock = now;
                self.step_clock = now;
            }
            ShowAction::PlayStep(_) => self.step_clock = now,
            ShowAction::End | ShowAction::Exit => {
                if action == ShowAction::End {
                    self.record_timing(old);
                }
                if action == ShowAction::Exit {
                    self.active = false;
                }
            }
            _ => {}
        }
    }
    pub fn configure(&mut self, params: &Value) -> Result<()> {
        if let Some(name) = params["customShow"].as_str() {
            if !self.doc.custom_shows.iter().any(|show| show.name == name) {
                return Err("Choose an existing custom show.".into());
            }
            Arc::make_mut(&mut self.doc).show.custom_show = Some(name.to_string());
            self.state = ShowState::new(&self.doc);
        }
        self.rehearse = params["rehearse"].as_bool().unwrap_or(false);
        Ok(())
    }
    fn record_timing(&mut self, index: usize) {
        if self.rehearse && self.active {
            let ms = self.slide_clock.elapsed().as_millis().clamp(1, 86_400_000) as u64;
            if let Some(previous) = self.timings.iter_mut().find(|(slide, _)| *slide == index) {
                previous.1 = ms;
            } else {
                self.timings.push((index, ms));
            }
        }
    }
    fn trigger_plays(&self) -> Vec<TriggerPlay> {
        self.triggers
            .iter()
            .map(|(trigger, step, clock, playing)| TriggerPlay {
                trigger: *trigger,
                step: *step,
                t: if *playing { clock.elapsed().as_secs_f64() } else { 0.0 },
            })
            .collect()
    }
    pub fn control(&mut self, params: &Value) -> Result<Value> {
        let mut open_url = None;
        let mut media_action = None;
        match params["action"].as_str().unwrap_or("tick") {
            "next" => {
                let old = self.state.slide;
                let a = self.state.next(&self.doc);
                self.advance(a, old);
                self.blank = None;
            }
            "previous" => {
                let old = self.state.slide;
                let a = self.state.prev(&self.doc);
                self.advance(a, old);
                self.blank = None;
            }
            "goto" => {
                let i = params["slide"].as_u64().ok_or("Select a slide.")? as usize;
                if i >= self.doc.slides.len() {
                    return Err("Select an existing slide.".into());
                }
                let old = self.state.slide;
                let a = self.state.goto(&self.doc, i);
                self.advance(a, old);
                self.blank = None;
            }
            "black" => self.blank = if self.blank == Some(false) { None } else { Some(false) },
            "white" => self.blank = if self.blank == Some(true) { None } else { Some(true) },
            "end" => {
                if !self.state.ended {
                    self.record_timing(self.state.slide);
                }
                self.active = false;
            }
            "click" => {
                if self.blank.is_some() {
                    self.blank = None;
                } else if self.state.ended {
                    self.active = false;
                } else {
                    let x = params["x"].as_f64().filter(|x| x.is_finite()).ok_or("Invalid slide point.")?;
                    let y = params["y"].as_f64().filter(|y| y.is_finite()).ok_or("Invalid slide point.")?;
                    let timeline = ShowState::timeline(&self.doc, self.state.slide);
                    let mut hit = None;
                    if let Some(slide) = self.doc.slides.get(self.state.slide)
                        && let Some(ctx) = model::resolve::Ctx::for_slide(&self.doc, slide)
                    {
                        model::walk(&slide.shapes, &mut |shape, _| {
                            let bounds = model::resolve::xfrm(&ctx, shape);
                            let a = timeline.state_with(
                                shape.id,
                                None,
                                self.state.step,
                                if self.state.playing { self.step_clock.elapsed().as_secs_f64() } else { 0.0 },
                                &self.trigger_plays(),
                            );
                            if !shape.hidden
                                && a.visible
                                && a.opacity > 0.0
                                && x >= bounds.x + a.offset_x
                                && x <= bounds.x + bounds.w + a.offset_x
                                && y >= bounds.y + a.offset_y
                                && y <= bounds.y + bounds.h + a.offset_y
                            {
                                hit = Some(shape.id);
                            }
                        });
                    }
                    if let Some(id)=hit && self.doc.slides.get(self.state.slide).and_then(|slide|model::find_shape(&slide.shapes,id)).is_some_and(|shape|matches!(&shape.kind,model::ShapeKind::Picture{fill} if self.doc.media(fill.media).is_some_and(|m|m.content_type=="image/gif"))) {
                        let time = self.gif_time(id);
                        let entry = self.gif_clock.entry(id).or_insert((None, 0.0));
                        *entry = if entry.0.is_some() { (None, self.started.elapsed().as_secs_f64() - time) } else { (Some(time), 0.0) };
                    } else if let Some(id) = hit
                        && timeline.trigger_shapes().contains(&id)
                    {
                        if let Some((_, step, clock, playing)) = self.triggers.iter_mut().find(|(trigger, _, _, _)| *trigger == id) {
                            if *playing {
                                *step = (*step + 1).min(timeline.trigger_steps(id));
                                *playing = false;
                            } else if *step < timeline.trigger_steps(id) {
                                *clock = Instant::now();
                                *playing = true;
                            }
                        } else {
                            self.triggers.push((id, 0, Instant::now(), true));
                        }
                    } else if let Some(id) = hit
                        && self
                            .doc
                            .slides
                            .get(self.state.slide)
                            .and_then(|slide| model::find_shape(&slide.shapes, id))
                            .is_some_and(|shape| matches!(shape.kind, model::ShapeKind::Media(_)))
                    {
                        media_action = Some(json!({"action":"toggle","id":id}));
                    } else if let Some(link) = render::place_slide(&self.doc, self.state.slide)
                        .links
                        .into_iter()
                        .rev()
                        .find(|link| x >= link.rect.x0 && x <= link.rect.x1 && y >= link.rect.y0 && y <= link.rect.y1)
                    {
                        let old = self.state.slide;
                        match self.state.follow(&self.doc, &link.link.action, self.previous) {
                            LinkJump::Show(action) => self.advance(action, old),
                            LinkJump::Open(url) => open_url = Some(url),
                            LinkJump::Exit => self.active = false,
                            LinkJump::None => {}
                        }
                    } else {
                        let old = self.state.slide;
                        let action = self.state.next(&self.doc);
                        self.advance(action, old);
                    }
                }
            }
            "ink" => {
                let points: Vec<[f64; 2]> = serde_json::from_value(params["points"].clone()).map_err(|e| e.to_string())?;
                if points.len() > 2000
                    || self.strokes.iter().map(Vec::len).sum::<usize>() + points.len() > 24000
                    || points.iter().flatten().any(|n| !n.is_finite() || n.abs() > 100_000.0)
                {
                    return Err("Too many presenter pen points. Clear ink before drawing more.".into());
                }
                self.strokes.push(points);
            }
            "clearInk" => self.strokes.clear(),
            "tick" => {
                let timeline = ShowState::timeline(&self.doc, self.state.slide);
                if self.state.playing && self.step_clock.elapsed().as_secs_f64() >= timeline.step_duration(self.state.step) {
                    self.state.step_done(&self.doc);
                    if timeline.step_is_auto(self.state.step) && self.state.step < timeline.steps() {
                        self.state.playing = true;
                        self.step_clock = Instant::now();
                    }
                }
                for (id, step, clock, playing) in &mut self.triggers {
                    if *playing && clock.elapsed().as_secs_f64() >= timeline.trigger_step_duration(*id, *step) {
                        *playing = false;
                        *step = (*step + 1).min(timeline.trigger_steps(*id));
                    }
                }
                if !self.rehearse && self.state.auto_advance_due(&self.doc, self.slide_clock.elapsed().as_secs_f64()) {
                    let old = self.state.slide;
                    let a = self.state.next(&self.doc);
                    self.advance(a, old);
                }
            }
            _ => return Err("Unknown presenter action.".into()),
        }
        let slide = self.doc.slides.get(self.state.slide);
        let order = deckcraft_anim::show_order(&self.doc);
        let next = order.iter().position(|i| *i == self.state.slide).and_then(|i| order.get(i + 1)).copied();
        let mut media_boxes = Vec::new();
        if self.blank.is_none()
            && !self.state.ended
            && self.active
            && let Some(slide) = slide
            && let Some(ctx) = model::resolve::Ctx::for_slide(&self.doc, slide)
        {
            let timeline = ShowState::timeline(&self.doc, self.state.slide);
            let t = if self.state.playing { self.step_clock.elapsed().as_secs_f64() } else { 0.0 };
            model::walk(&slide.shapes, &mut |shape, _| {
                if let model::ShapeKind::Media(clip) = &shape.kind
                    && clip.video
                {
                    let a = state_for(&timeline, shape.id, self.state.step, t);
                    let mut x = model::resolve::xfrm(&ctx, shape);
                    if clip.full_screen {
                        x.x = 0.0;
                        x.y = 0.0;
                        x.w = self.doc.slide_size.width;
                        x.h = self.doc.slide_size.height;
                    }
                    x.x += a.offset.x + x.w * (1.0 - a.scale.0) / 2.0;
                    x.y += a.offset.y + x.h * (1.0 - a.scale.1) / 2.0;
                    x.w *= a.scale.0;
                    x.h *= a.scale.1;
                    x.rot += a.rotate;
                    if a.visible && a.opacity > 0.0 {
                        media_boxes.push(json!({"id":shape.id,"box":[x.x,x.y,x.w,x.h],"rotation":x.rot,"opacity":a.opacity}));
                    }
                }
            });
        }
        Ok(json!({"active":self.active,"slide":self.state.slide,"step":self.state.step,"playing":self.state.playing,
            "ended":self.state.ended,"blank":self.blank,"elapsed":self.started.elapsed().as_secs_f64(),
            "slideElapsed":self.slide_clock.elapsed().as_secs_f64(),"notes":slide.map(|s|s.notes_text()),
            "title":slide.map(|s|s.title()),"next":next,"count":order.len(),"order":order,
            "rehearse":self.rehearse,"timings":self.timings.iter().map(|(index,ms)|json!({"index":index,"ms":ms})).collect::<Vec<_>>(),
            "openUrl":open_url,"mediaAction":media_action,"ink":self.strokes,
            "steps":ShowState::steps(&self.doc,self.state.slide),"mediaBoxes":media_boxes,"slideSize":[self.doc.slide_size.width,self.doc.slide_size.height]}))
    }
    pub fn frame(&self, max_side: u32) -> Result<render::Image> {
        self.render_frame(max_side, &self.doc, &[])
    }
    pub fn frame_playback(&self, max_side: u32, playback: &mut crate::DeckPlayback) -> Result<render::Image> {
        let doc = playback.render_document(&self.doc, true)?;
        self.render_frame(max_side, doc.as_ref().unwrap_or(&self.doc), &playback.hidden_show_shapes(&self.doc))
    }
    fn render_frame(&self, max_side: u32, doc: &model::Presentation, hidden: &[model::ShapeId]) -> Result<render::Image> {
        if !(64..=4096).contains(&max_side) {
            return Err("Presenter size must be 64–4096 pixels.".into());
        }
        let scale = max_side as f64 / self.doc.slide_size.width.max(self.doc.slide_size.height);
        let opts = render::RenderOpts { scale, threads: 0, skip: hidden, ..Default::default() };
        if self.blank.is_some() || self.state.ended || !self.active {
            let width = (self.doc.slide_size.width * scale).round().max(1.0) as u32;
            let height = (self.doc.slide_size.height * scale).round().max(1.0) as u32;
            return Ok(render::Image { width, height, pixels: vec![0; width as usize * height as usize * 4] }
                .solid_blank(self.blank == Some(true)));
        }
        let index = self.state.slide;
        let timeline = ShowState::timeline(doc, index);
        let t = if self.state.playing { self.step_clock.elapsed().as_secs_f64() } else { 0.0 };
        let triggers = self.trigger_plays();
        let animated = |id| state_with(&timeline, id, self.state.step, t, &triggers);
        let gif_times: Vec<_> = self
            .doc
            .slides
            .get(index)
            .map(|slide| {
                let mut times = Vec::new();
                model::walk(&slide.shapes, &mut |shape, _| times.push((shape.id, self.gif_time(shape.id))));
                times
            })
            .unwrap_or_default();
        let opts = render::RenderOpts { state: (!self.doc.show.without_animation).then_some(&animated), gif_times: &gif_times, ..opts };
        let slide = doc.slides.get(index).ok_or("Show has no slides.")?;
        let transition = slide.transition.as_ref();
        let duration = transition.map(|tr| tr.duration_ms as f64 / 1000.0).unwrap_or(0.0);
        let progress = if duration > 0.0 { self.transition_at.elapsed().as_secs_f64() / duration } else { 1.0 };
        if progress < 1.0
            && !self.doc.show.without_animation
            && let (Some(old), Some(tr)) = (self.previous, transition)
        {
            if tr.kind == "morph" {
                let old_slide = doc.slides.get(old).ok_or("Previous slide no longer exists.")?;
                let hidden = |id| {
                    let s = state_for(&timeline, id, 0, 0.0);
                    !s.visible || s.opacity <= 0.0
                };
                let morph = deckcraft_anim::morph_frame(doc, old_slide, slide, progress, &hidden);
                let opacity = |id| render::ShapeState { opacity: morph.opacity_of(id), ..Default::default() };
                let text: Vec<_> = morph
                    .text
                    .iter()
                    .map(|x| render::TextMorph { old: x.old, new: x.new, from: x.from, to: x.to, chars: x.chars, t: morph.mix })
                    .collect();
                let paths: Vec<_> = morph
                    .paths
                    .iter()
                    .map(|x| render::PathMorph { id: x.id, from: x.from.clone(), from_box: x.from_box, to_box: x.to_box, t: morph.mix })
                    .collect();
                return Ok(render::render_blend(
                    doc,
                    (old, index),
                    morph.mix,
                    &morph.shapes,
                    &text,
                    &paths,
                    &render::RenderOpts { state: Some(&opacity), ..opts },
                ));
            }
            // Drawn as the engine's own headless frames are: the layers for this slide's shape, composited from the two
            // slides, or from their backgrounds and contents for the transitions that move those apart.
            let plain = render::RenderOpts { scale, threads: 0, ..Default::default() };
            let old_image = render::render_slide(doc, old, &plain);
            let new_image = render::render_slide(doc, index, &opts);
            let parts = render::uses_slide_parts(&tr.kind, &tr.option).then(|| render::SlideParts {
                old_back: Some(render::render_slide_part(doc, old, render::SlidePart::Backdrop, &plain)),
                old_content: Some(render::render_slide_part(doc, old, render::SlidePart::Content, &plain)),
                new_back: render::render_slide_part(doc, index, render::SlidePart::Backdrop, &opts),
                new_content: render::render_slide_part(doc, index, render::SlidePart::Content, &opts),
            });
            let aspect = doc.slide_size.width / doc.slide_size.height.max(1.0);
            let layers = render::transition_frame(&tr.kind, &tr.option, progress, aspect);
            return Ok(render::composite_transition(Some(&old_image), &new_image, parts.as_ref(), &layers));
        }
        Ok(render::render_slide(doc, index, &opts))
    }
}
trait Blank {
    fn solid_blank(self, white: bool) -> Self;
}
impl Blank for render::Image {
    fn solid_blank(mut self, white: bool) -> Self {
        for p in self.pixels.chunks_exact_mut(4) {
            p.copy_from_slice(if white { &[255, 255, 255, 255] } else { &[0, 0, 0, 255] });
        }
        self
    }
}
fn state_for(tl: &Timeline, id: model::ShapeId, step: usize, t: f64) -> render::ShapeState {
    state_with(tl, id, step, t, &[])
}
fn state_with(tl: &Timeline, id: model::ShapeId, step: usize, t: f64, triggers: &[TriggerPlay]) -> render::ShapeState {
    let a = tl.state_with(id, None, step, t, triggers);
    render::ShapeState {
        visible: a.visible,
        opacity: a.opacity,
        offset: deckcraft_engine::geom::Vec2::new(a.offset_x, a.offset_y),
        scale: (a.scale_x, a.scale_y),
        rotate: a.rotate,
        clip: a.clip,
        tint: a.tint,
        paras: tl
            .paragraph_targets(id)
            .into_iter()
            .map(|p| {
                let a = tl.state_with(id, Some(p), step, t, triggers);
                (
                    p,
                    render::ParaState {
                        visible: a.visible,
                        opacity: a.opacity,
                        offset: deckcraft_engine::geom::Vec2::new(a.offset_x, a.offset_y),
                    },
                )
            })
            .collect(),
    }
}
