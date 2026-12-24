//! DeckCraft codecs and mixer behind a native pull output; no egui, cpal or OS paths.
use crate::{Deck, Result};
use deckcraft_engine::{
    MediaStatus,
    media::{ClipParams, PlayState, Player, VideoFeed, VoiceSpec},
    model::{self, MediaClip, ShapeId, ShapeKind},
    render,
};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc};

pub struct DeckPlayback {
    player: Player,
    videos: HashMap<ShapeId, VideoFeed>,
    clips: HashMap<ShapeId, MediaClip>,
    audio_bytes: HashMap<usize, u64>,
    video_bytes: HashMap<ShapeId, u64>,
    media_keys: HashMap<ShapeId, usize>,
    latency: f64,
    tail_until: Option<std::time::Instant>,
}
impl Default for DeckPlayback {
    fn default() -> Self {
        Self {
            player: Player::new(None),
            videos: HashMap::new(),
            clips: HashMap::new(),
            audio_bytes: HashMap::new(),
            video_bytes: HashMap::new(),
            media_keys: HashMap::new(),
            latency: 0.0,
            tail_until: None,
        }
    }
}
impl DeckPlayback {
    pub fn stop_all(&mut self) {
        self.tail_until = None;
        self.player.stop_all();
        self.videos.clear();
        self.clips.clear();
        self.video_bytes.clear();
        self.media_keys.clear();
    }
    pub fn start_slide(&mut self, doc: &model::Presentation, index: usize, without_narration: bool) -> Result<()> {
        let stop: Vec<_> = self.clips.iter().filter(|(_, c)| !c.play_across_slides).map(|(id, _)| *id).collect();
        for id in stop {
            self.stop(id)
        }
        if let Some(slide) = doc.slides.get(index) {
            let mut clips = Vec::new();
            model::walk(&slide.shapes, &mut |shape, _| {
                if let ShapeKind::Media(clip) = &shape.kind
                    && clip.autoplay
                {
                    clips.push((shape.id, clip.clone()));
                }
            });
            for (id, mut clip) in clips {
                if without_narration {
                    clip.volume = 0.0;
                }
                self.play(doc, id, &clip, None)?;
            }
        }
        Ok(())
    }
    fn play(&mut self, doc: &model::Presentation, id: ShapeId, clip: &MediaClip, from: Option<f64>) -> Result<()> {
        let media = doc.media(clip.media).ok_or("Media no longer exists.")?;
        if media.data.is_empty() {
            return Err("Relink the media file before playing.".into());
        }
        let probe = deckcraft_engine::media::probe(&media.data).map_err(|e| e.to_string())?;
        let key = Arc::as_ptr(&media.data) as usize;
        if clip.volume > 0.0
            && let Some(audio) = &probe.audio
        {
            if !audio.decodable {
                return Err(format!("{} audio is not supported by DeckCraft.", audio.codec));
            }
            // Upstream caches complete PCM. Check the allocation before starting its decoder.
            let estimated =
                probe.duration_ms.saturating_mul(u64::from(audio.sample_rate)).saturating_mul(u64::from(audio.channels)).saturating_mul(4)
                    / 1000;
            if !self.audio_bytes.contains_key(&key) {
                if self.audio_bytes.values().sum::<u64>().saturating_add(estimated) > 256 << 20 {
                    if self.player.any_playing() {
                        return Err("Too much decoded audio is active. Stop another clip before playing this one.".into());
                    }
                    self.player = Player::new(None);
                    self.audio_bytes.clear();
                }
                if estimated > 256 << 20 {
                    return Err("This clip exceeds the on-device PCM decoding budget.".into());
                }
                self.audio_bytes.insert(key, estimated);
            }
        }
        if clip.video && !self.videos.contains_key(&id) {
            let video = probe.video.as_ref().ok_or("This file has no video.")?;
            if !video.decodable {
                return Err(format!("{} video is not supported by DeckCraft.", video.codec));
            }
            let estimated = u64::from(video.width) * u64::from(video.height) * 4 * 8;
            if estimated > 256 << 20 || self.video_bytes.values().sum::<u64>().saturating_add(estimated) > 384 << 20 {
                return Err("Too much decoded video is active. Stop another clip or use a smaller video copy.".into());
            }
            self.videos.insert(id, VideoFeed::new(media.data.clone()).map_err(|e| e.to_string())?);
            self.video_bytes.insert(id, estimated);
        }
        self.player.play(
            u64::from(id.0),
            key as u64,
            &media.data,
            VoiceSpec {
                clip: ClipParams::from_ms(clip.trim_start_ms, clip.trim_end_ms, clip.fade_in_ms, clip.fade_out_ms, clip.volume),
                looping: clip.loop_play,
                duration: probe.duration_ms as f64 / 1000.0,
                audio: probe.audio.is_some() && clip.volume > 0.0,
            },
            from,
        );
        if let Some(from) = from
            && let Some(feed) = self.videos.get_mut(&id)
        {
            feed.seek(from);
        }
        self.media_keys.insert(id, key);
        self.clips.insert(id, clip.clone());
        Ok(())
    }
    fn stop(&mut self, id: ShapeId) {
        self.player.stop(u64::from(id.0));
        self.videos.remove(&id);
        self.clips.remove(&id);
        self.video_bytes.remove(&id);
        self.media_keys.remove(&id);
    }
    fn flush_queue(&mut self) {
        self.tail_until = None;
        if self.latency > 0.0 {
            let positions: Vec<_> = self
                .clips
                .keys()
                .filter_map(|id| self.player.status(u64::from(id.0)).map(|status| (*id, (status.position - self.latency).max(0.0))))
                .collect();
            for (id, position) in positions {
                self.player.seek(u64::from(id.0), position);
                if let Some(feed) = self.videos.get_mut(&id) {
                    feed.seek(position);
                }
            }
            self.latency = 0.0;
        }
    }
    pub fn sync_document(&mut self, doc: &model::Presentation) -> Result<bool> {
        let clips: Vec<_> = self.clips.iter().map(|(id, clip)| (*id, clip.clone())).collect();
        let mut changed = false;
        for (id, old) in clips {
            let Some(clip) = find_clip(doc, id) else {
                self.stop(id);
                changed = true;
                continue;
            };
            let key = doc.media(clip.media).map(|media| Arc::as_ptr(&media.data) as usize);
            let replaced = key != self.media_keys.get(&id).copied();
            if clip != old || replaced {
                changed = true;
                let previous = self.player.status(u64::from(id.0));
                if replaced {
                    self.stop(id);
                }
                if let Some(previous) = previous
                    && matches!(previous.state, PlayState::Playing | PlayState::Paused | PlayState::Loading)
                {
                    self.play(doc, id, &clip, Some(previous.position))?;
                    if previous.state == PlayState::Paused {
                        self.player.pause(u64::from(id.0));
                    }
                }
            }
        }
        if changed && self.clips.is_empty() {
            self.tail_until = None;
        }
        Ok(changed)
    }
    pub fn control(&mut self, doc: &model::Presentation, params: &Value) -> Result<Value> {
        let action = params["action"].as_str().unwrap_or("status");
        if action == "stopAll" {
            self.stop_all();
            return Ok(self.status());
        }
        if action == "pauseAll" {
            self.flush_queue();
            for id in self.clips.keys() {
                self.player.pause(u64::from(id.0));
            }
            return Ok(self.status());
        }
        if action == "flush" {
            self.flush_queue();
            return Ok(self.status());
        }
        if action == "status" {
            return Ok(self.status());
        }
        self.flush_queue();
        let id = params["id"].as_u64().and_then(|n| u32::try_from(n).ok()).map(ShapeId).ok_or("Select an audio or video object.")?;
        let clip = find_clip(doc, id).ok_or("Select an audio or video object.")?;
        let key = u64::from(id.0);
        match action {
            "play" => self.play(doc, id, &clip, params["from"].as_f64().map(|ms| ms / 1000.0))?,
            "pause" => self.player.pause(key),
            "toggle" => {
                if self.player.status(key).is_some_and(|s| s.state == PlayState::Playing) {
                    self.player.pause(key)
                } else {
                    self.play(doc, id, &clip, None)?
                }
            }
            "stop" => self.stop(id),
            "seek" => {
                let ms = params["ms"].as_f64().filter(|n| n.is_finite() && *n >= 0.0).ok_or("Choose a valid media time.")?;
                if self.player.status(key).is_none() {
                    self.play(doc, id, &clip, Some(ms / 1000.0))?;
                    self.player.pause(key);
                }
                self.player.seek(key, ms / 1000.0);
                if let Some(feed) = self.videos.get_mut(&id) {
                    feed.seek(ms / 1000.0);
                }
            }
            _ => return Err("Unknown media action.".into()),
        }
        Ok(self.status())
    }
    pub fn status(&self) -> Value {
        json!({"playing":self.player.any_playing() || self.tail_until.is_some_and(|end|std::time::Instant::now()<end),"voices":self.clips.keys().filter_map(|id|self.player.status(u64::from(id.0)).map(|s|json!({"id":id,"state":s.state.name(),"positionMs":(s.position-self.latency).max(0.0)*1000.0,"durationMs":s.duration*1000.0,"error":s.error}))).collect::<Vec<_>>()})
    }
    pub fn mix(&mut self, params: &Value) -> Result<Vec<u8>> {
        let frames = params["frames"].as_u64().unwrap_or(4800) as usize;
        let rate = u32::try_from(params["rate"].as_u64().unwrap_or(48000)).map_err(|_| "Invalid audio rate.")?;
        if !(128..=48000).contains(&frames) || ![44100, 48000].contains(&rate) {
            return Err("Use 128–48000 audio frames at 44100 or 48000 Hz.".into());
        }
        self.latency = params["queuedFrames"].as_u64().unwrap_or(0).min(480000) as f64 / rate as f64;
        let mut samples = vec![0.0f32; frames * 2];
        let playing = self.player.any_playing();
        self.player.render(&mut samples, 2, rate);
        if playing && !self.player.any_playing() {
            self.tail_until =
                Some(std::time::Instant::now() + std::time::Duration::from_secs_f64(self.latency + frames as f64 / rate as f64 + 0.05));
        }
        let ended: Vec<_> = self
            .clips
            .iter()
            .filter(|(id, c)| {
                c.rewind && self.player.status(u64::from(id.0)).is_some_and(|s| s.state == PlayState::Ended) && self.latency == 0.0
            })
            .map(|(id, _)| *id)
            .collect();
        for id in ended {
            self.stop(id)
        }
        Ok(samples.into_iter().flat_map(f32::to_le_bytes).collect())
    }
    pub fn frame(&mut self, params: &Value) -> Result<Vec<u8>> {
        let id = params["id"].as_u64().and_then(|n| u32::try_from(n).ok()).map(ShapeId).ok_or("Choose a video object.")?;
        let t = params["ms"]
            .as_f64()
            .map(|ms| ms / 1000.0)
            .or_else(|| self.player.status(u64::from(id.0)).map(|s| (s.position - self.latency).max(0.0)))
            .unwrap_or(0.0);
        if !t.is_finite() || t < 0.0 {
            return Err("Choose a valid frame time.")?;
        }
        let feed = self.videos.get_mut(&id).ok_or("Play this video first.")?;
        let Some(frame) = feed.frame_at(t) else { return Ok(Vec::new()) };
        let side = params["maxSide"].as_u64().unwrap_or(960);
        if !(64..=4096).contains(&side) {
            return Err("Video preview must be 64–4096 pixels.".into());
        }
        let mut image = image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba.clone()).ok_or("Invalid decoded video frame.")?;
        if frame.width.max(frame.height) > side as u32 {
            let scale = side as f64 / frame.width.max(frame.height) as f64;
            image = image::imageops::resize(
                &image,
                (frame.width as f64 * scale).round().max(1.0) as u32,
                (frame.height as f64 * scale).round().max(1.0) as u32,
                image::imageops::FilterType::Triangle,
            );
        }
        Ok(render::Image { width: image.width(), height: image.height(), pixels: image.into_raw() }.to_png())
    }
    pub(crate) fn hidden_show_shapes(&self, doc: &model::Presentation) -> Vec<ShapeId> {
        let mut ids = Vec::new();
        for slide in &doc.slides {
            model::walk(&slide.shapes, &mut |shape, _| {
                if let ShapeKind::Media(clip) = &shape.kind
                    && clip.hide_while_not_playing
                    && !self.player.status(u64::from(shape.id.0)).is_some_and(|s| s.state != PlayState::Ended)
                {
                    ids.push(shape.id);
                }
            });
        }
        ids
    }
    /// Render live video through the upstream picture renderer on a private document copy.
    /// This retains group transforms, clipping, effects, animation and stacking order.
    pub(crate) fn render_document(&mut self, source: &model::Presentation, presenting: bool) -> Result<Option<model::Presentation>> {
        if self.videos.is_empty() {
            return Ok(None);
        }
        let mut doc = source.clone();
        let ids: Vec<_> = self.videos.keys().copied().collect();
        let mut fullscreen = Vec::new();
        for id in ids {
            let bytes = self.frame(&json!({"id":id,"maxSide":1200}))?;
            if bytes.is_empty() {
                continue;
            }
            // A presentation with every id in use shows the clip's poster instead of the live frame.
            let Some(media) = doc.add_media("live-video.png", "image/png", bytes) else { continue };
            for slide in &mut doc.slides {
                if let Some(shape) = model::find_shape_mut(&mut Arc::make_mut(slide).shapes, id)
                    && let ShapeKind::Media(clip) = &shape.kind
                {
                    if presenting && clip.full_screen && self.player.status(u64::from(id.0)).is_some_and(|s| s.state == PlayState::Playing)
                    {
                        fullscreen.push(id);
                    }
                    shape.kind = ShapeKind::Picture { fill: model::style::PictureFill { media, ..Default::default() } };
                }
            }
        }
        // Full-screen playback is an audience overlay. Extract it from its parent coordinate
        // space and append it in source order, so groups and later slide objects cannot clip it.
        for slide in &mut doc.slides {
            let shapes = &mut Arc::make_mut(slide).shapes;
            let mut overlays = Vec::new();
            extract_fullscreen(shapes, &fullscreen, false, &mut overlays);
            for mut shape in overlays {
                shape.xfrm = Some(model::Xfrm { x: 0.0, y: 0.0, w: doc.slide_size.width, h: doc.slide_size.height, ..Default::default() });
                shape.ph = None;
                shape.style = None;
                shape.effects = Some(Default::default());
                shape.line = Some(model::Line::none());
                shape.geom = Default::default();
                shape.text = None;
                shapes.push(shape);
            }
        }
        Ok(Some(doc))
    }
    pub fn wait_loaded(&self, id: u32) -> bool {
        self.player.wait_loaded(u64::from(id), std::time::Duration::from_secs(10))
    }
}
fn extract_fullscreen(shapes: &mut Vec<model::Shape>, ids: &[ShapeId], hidden: bool, overlays: &mut Vec<model::Shape>) {
    let mut index = 0;
    while index < shapes.len() {
        if ids.contains(&shapes[index].id) {
            let mut shape = shapes.remove(index);
            shape.hidden |= hidden;
            overlays.push(shape);
        } else {
            let hidden = hidden || shapes[index].hidden;
            if let ShapeKind::Group { children, .. } = &mut shapes[index].kind {
                extract_fullscreen(children, ids, hidden, overlays);
            }
            index += 1;
        }
    }
}
fn find_clip(doc: &model::Presentation, id: ShapeId) -> Option<MediaClip> {
    let mut result = None;
    for slide in &doc.slides {
        model::walk(&slide.shapes, &mut |shape, _| {
            if shape.id == id
                && let ShapeKind::Media(clip) = &shape.kind
            {
                result = Some(clip.clone());
            }
        });
    }
    result
}
impl Deck {
    pub fn playback_control(&mut self, playback: &mut DeckPlayback, params: &Value) -> Result<Value> {
        let result = playback.control(&self.session.doc().map_err(|e| e.to_string())?.doc, params)?;
        self.update_media_status(playback);
        Ok(result)
    }
    pub fn update_media_status(&mut self, playback: &DeckPlayback) {
        self.session.media_status = playback.status()["voices"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                v["id"].as_u64().and_then(|n| u32::try_from(n).ok()).map(|id| {
                    (
                        ShapeId(id),
                        MediaStatus {
                            state: v["state"].as_str().unwrap_or("stopped").into(),
                            position_ms: v["positionMs"].as_f64().unwrap_or(0.0) as u64,
                            duration_ms: v["durationMs"].as_f64().unwrap_or(0.0) as u64,
                            error: v["error"].as_str().map(String::from),
                        },
                    )
                })
            })
            .collect();
    }
    pub fn playback_start_slide(&self, playback: &mut DeckPlayback, index: usize) -> Result<()> {
        let doc = &self.session.doc().map_err(|e| e.to_string())?.doc;
        playback.start_slide(doc, index, doc.show.without_narration)
    }
}
