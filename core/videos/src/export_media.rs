//! Media for exports: exports decode in software, hardware decoding is for playback only.
//!
//! FilmCraft keeps one source (and one decoder) per project item in the session's media pool,
//! and its decoder factory registry is process-wide. So an export renders from a pool of its own
//! ([`pool`]: its own sources, decoders and decoded frames, never shared with a player), and every
//! frame request goes through [`SoftwareSource`], which runs it inside
//! [`crate::hwdec::software_only`]: the decoders it creates, on whichever thread (the export job's
//! or a rayon worker rendering a batch), are FilmCraft's software ones. A player running at the
//! same time keeps the hardware decoders of the session's pool. Timeline filmstrip tiles
//! (`crate::filmstrip`) decode from a pool of their own made by [`pool`] for the same reason.

use filmcraft_engine::MediaPool;
use filmcraft_engine::render::SourceProvider;
use filmcraft_frame::{AudioBuffer, VideoFrame};
use filmcraft_media::{FrameRequest, MediaInfo, MediaSource, SharedSource};
use std::sync::Arc;

/// A fresh pool for an export, opening files as `session` does (same openers, same proxy
/// setting): nothing in it was decoded by a player.
pub(crate) fn pool(session: &MediaPool) -> Arc<MediaPool> {
    let pool = MediaPool::default();
    *pool
        .openers
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = session
        .openers
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    pool.set_use_proxies(session.use_proxies());
    Arc::new(pool)
}

/// The pools of native export runs in progress (`Workspace::raw_frame`), emptied on memory
/// warnings ([`clear_native_pools`]).
static NATIVE_POOLS: std::sync::Mutex<Vec<std::sync::Weak<MediaPool>>> =
    std::sync::Mutex::new(Vec::new());

/// A fresh pool for one native export run, emptied by [`clear_native_pools`] while it lives.
pub(crate) fn native_pool(session: &MediaPool) -> Arc<MediaPool> {
    let pool = self::pool(session);
    let mut pools = NATIVE_POOLS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    pools.retain(|p| p.strong_count() > 0);
    pools.push(Arc::downgrade(&pool));
    pool
}

/// Memory warnings: forget every native export run's opened sources (decoded stills, whole
/// WAV/MP3 files). A run in progress reopens what its next frame needs.
pub(crate) fn clear_native_pools() {
    let pools: Vec<_> = NATIVE_POOLS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter_map(std::sync::Weak::upgrade)
        .collect();
    for pool in pools {
        pool.clear();
    }
}

/// A provider whose sources decode in software (see the module docs).
pub(crate) struct SoftwareProvider<P>(pub P);

impl<P: SourceProvider> SourceProvider for SoftwareProvider<P> {
    fn source(&self, item: filmcraft_engine::project::ItemId) -> Option<SharedSource> {
        self.0
            .source(item)
            .map(|s| Arc::new(SoftwareSource(s)) as SharedSource)
    }
}

/// A source whose frame requests create only software decoders.
struct SoftwareSource(SharedSource);

impl MediaSource for SoftwareSource {
    fn info(&self) -> &MediaInfo {
        self.0.info()
    }
    fn video_frame(&self, req: FrameRequest) -> filmcraft_media::Result<Arc<VideoFrame>> {
        crate::hwdec::software_only(|| self.0.video_frame(req))
    }
    fn audio(
        &self,
        start: i64,
        frames: usize,
        sample_rate: u32,
    ) -> filmcraft_media::Result<AudioBuffer> {
        self.0.audio(start, frames, sample_rate)
    }
    fn audio_stream(
        &self,
        stream: usize,
        start: i64,
        frames: usize,
        sample_rate: u32,
    ) -> filmcraft_media::Result<AudioBuffer> {
        self.0.audio_stream(stream, start, frames, sample_rate)
    }
}
