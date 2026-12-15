//! Bounded raw video/audio blocks for the mobile codec and speech hosts.
use crate::workspace::{Result, Workspace};
pub const MAX_VIDEO_BLOCK: usize = 64 << 20;
use filmcraft_engine::{
    project::ItemId,
    render::{Image, RenderOptions},
};
use serde_json::Value;
impl Workspace {
    pub fn angle_preview(&self, input: &Value) -> Result<Vec<u8>> {
        use filmcraft_engine::{project::ItemId, time::Tick};
        let time = self
            .session
            .sequence_rate()
            .tick_of(input["frame"].as_i64().unwrap_or(0).max(0));
        let details = filmcraft_engine::multicam::inspect_at(&self.session, time);
        let source = ItemId(
            details["source"]
                .as_u64()
                .ok_or("There is no camera source at this frame.")?,
        );
        let seq = self
            .session
            .project
            .sequence(source)
            .ok_or("This camera source is no longer present.")?;
        let angle = input["angle"].as_u64().ok_or("Choose a camera.")? as usize;
        if angle >= seq.cameras().cameras.len() {
            return Err("This camera is no longer present.".into());
        }
        let provider = self
            .session
            .media
            .provider(self.session.project.clone(), self.session.services.clone());
        let opts = RenderOptions {
            scale: (320.0 / seq.settings.width.max(seq.settings.height) as f32).min(1.0),
            captions: true,
            ..Default::default()
        };
        let image = filmcraft_engine::render::multicam::render_angle(
            &self.session.project,
            seq,
            angle,
            Tick(details["sourceTime"].as_i64().unwrap_or(0)),
            opts,
            &provider,
        );
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, image.w as u32, image.h as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .map_err(|e| e.to_string())?
            .write_image_data(&image.to_rgba8())
            .map_err(|e| e.to_string())?;
        Ok(bytes)
    }
    pub fn raw_frame(&self, input: &Value) -> Result<Vec<u8>> {
        if input["expected"].as_u64() != Some(self.revision()) {
            return Err("The timeline changed while preparing playback. Try again.".into());
        }
        let seq = self
            .session
            .active_sequence()
            .ok_or("Open a sequence first.")?;
        let frame = input["frame"]
            .as_i64()
            .unwrap_or(0)
            .clamp(0, seq.settings.frame_rate.frame_at(seq.duration()));
        let scale = input["scale"].as_f64().unwrap_or(0.5);
        if !scale.is_finite() || !(0.01..=1.0).contains(&scale) {
            return Err("Choose a render scale between 0.01 and 1.".into());
        }
        let (width, height) = filmcraft_engine::render::output_size(seq, scale as f32);
        let hdr = input["hdr"].as_bool().unwrap_or(false);
        let pixel_bytes = if hdr { 8 } else { 4 };
        if width
            .checked_mul(height)
            .and_then(|n| n.checked_mul(pixel_bytes))
            .is_none_or(|n| n > MAX_VIDEO_BLOCK - 8)
        {
            return Err("This picture exceeds the 64 MiB native frame budget.".into());
        }
        let time = seq.settings.frame_rate.tick_of(frame);
        let opts = RenderOptions {
            scale: scale as f32,
            working_output: hdr,
            captions: true,
            ..Default::default()
        };
        // The native export loops render here: full-resolution media (no proxies) in the run's
        // own pool, decoded in software, apart from playback's.
        let provider = crate::export_media::SoftwareProvider(
            self.export_media()
                .full_res_provider(self.session.project.clone(), self.session.services.clone()),
        );
        let id = self
            .session
            .state
            .active_sequence
            .ok_or("Open a sequence first.")?;
        let mut renderer = self.gpu.lock().map_err(|_| "GPU preview unavailable.")?;
        if input["gpu"].as_bool().unwrap_or(false) && renderer.is_none() {
            *renderer = filmcraft_gpu::ExportRenderer::new();
        }
        let image: Image = (if input["gpu"].as_bool().unwrap_or(false) {
            renderer
                .as_mut()
                .and_then(|r| r.render(&self.session.project, id, time, opts, &provider))
        } else {
            None
        })
        .unwrap_or_else(|| {
            filmcraft_engine::render::render_sequence(
                &self.session.project,
                id,
                time,
                opts,
                &provider,
            )
        });
        let mut bytes = Vec::with_capacity(8 + image.w * image.h * pixel_bytes);
        bytes.extend_from_slice(&(image.w as u32).to_le_bytes());
        bytes.extend_from_slice(&(image.h as u32).to_le_bytes());
        if hdr {
            let output = filmcraft_color::OutputTransform::new(
                &seq.settings.color,
                filmcraft_color::ColorSpace::Rec2100Pq,
            );
            for pixel in image.px.chunks_exact(4) {
                let rgb = output.encode([pixel[0], pixel[1], pixel[2]]);
                for channel in rgb.into_iter().chain([1.0]) {
                    bytes.extend_from_slice(&filmcraft_gpu::f32_to_f16(channel).to_le_bytes());
                }
            }
        } else {
            bytes.extend_from_slice(&image.over_black_rgba8());
        }
        Ok(bytes)
    }
    pub fn raw_audio(&self, input: &Value) -> Result<Vec<u8>> {
        if input["expected"].as_u64() != Some(self.revision()) {
            return Err("The project changed during audio processing. Try again.".into());
        }
        let start = input["start"].as_i64().unwrap_or(0).max(0);
        let count = input["frames"].as_u64().unwrap_or(4096).clamp(1, 4096) as usize;
        let buffer = if let Some(item) = input["item"].as_u64() {
            self.session
                .source(ItemId(item))
                .ok_or("Choose audio media.")?
                .audio(start, count, 16000)
                .map_err(|e| e.to_string())?
        } else {
            let seq = self
                .session
                .active_sequence()
                .ok_or("Open a sequence first.")?;
            // The native export's mix: full-resolution media in the run's own pool, as frames.
            let provider = crate::export_media::SoftwareProvider(
                self.export_media()
                    .full_res_provider(self.session.project.clone(), self.session.services.clone()),
            );
            filmcraft_engine::render::audio::mix_sequence(
                &self.session.project,
                seq,
                start,
                count,
                &provider,
            )
        };
        let mono = input["item"].is_u64();
        let channels = if mono { 1 } else { 2 };
        let mut bytes = Vec::with_capacity(8 + count * channels * 2);
        bytes.extend_from_slice(&buffer.sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(channels as u32).to_le_bytes());
        for frame in 0..count {
            for channel in 0..channels {
                let sample = if mono {
                    buffer
                        .channels
                        .iter()
                        .map(|c| c.get(frame).copied().unwrap_or(0.0))
                        .sum::<f32>()
                        / buffer.channels.len().max(1) as f32
                } else {
                    buffer
                        .channels
                        .get(channel)
                        .and_then(|c| c.get(frame))
                        .copied()
                        .unwrap_or(0.0)
                };
                let sample = if sample.is_finite() {
                    sample.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                bytes.extend_from_slice(&((sample * 32767.0).round() as i16).to_le_bytes());
            }
        }
        Ok(bytes)
    }
}
