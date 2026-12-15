//! Filmstrip tiles for the timeline (host op `clipFrames`): small JPEGs of a media item's source
//! picture, without effects, colour or fit. Kept in a per-workspace LRU that survives edits: a
//! tile depends only on the media, the source time (on a 250 ms grid) and the tile height, never
//! on the project's revision. A media epoch change (relink, re-import, media coming online)
//! empties it.
//!
//! Tiles decode in software from a media pool of the cache's own, never from the session's: the
//! engine keeps the decoder a source was first read with, so a tile read through the session's
//! source would leave the player a software decoder (see `crate::export_media`). The pool is
//! made on the first read and dropped with the tiles ([`FilmstripCache::clear`], memory warnings
//! through [`clear_all`]).
use filmcraft_engine::{
    MediaPool,
    project::{ItemId, Project},
    time::{TICKS_PER_SECOND, Tick},
};
use filmcraft_media::{FrameRequest, MediaSource, SharedSource};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError, Weak};

/// Encoded bytes the cache holds at most.
pub(crate) const BUDGET: usize = 32 << 20;
/// Tiles sit on this source-time grid (250 ms), so nearby requests share them.
pub(crate) const GRID: i64 = TICKS_PER_SECOND / 4;
const QUALITY: u8 = 70;

/// `tick` quantised down to the [`GRID`] (never below 0).
pub(crate) fn grid_tick(tick: Tick) -> Tick {
    Tick(tick.0.max(0).div_euclid(GRID) * GRID)
}

/// The tile width for `height` at the picture's display aspect (pixel aspect applied).
pub(crate) fn tile_width(source: &dyn MediaSource, height: u32) -> Option<u32> {
    let video = source.info().video.as_ref()?;
    if video.width == 0 || video.height == 0 {
        return None;
    }
    let (num, den) = match video.par {
        (n, d) if n > 0 && d > 0 => (n, d),
        _ => (1, 1),
    };
    let width = f64::from(height) * f64::from(video.width) * f64::from(num)
        / (f64::from(video.height) * f64::from(den));
    Some((width.round() as u32).clamp(1, height.saturating_mul(8)))
}

type Key = (ItemId, Tick, u32);

struct Entry {
    jpeg: Arc<Vec<u8>>,
    stamp: u64,
}

#[derive(Default)]
struct Tiles {
    entries: HashMap<Key, Entry>,
    /// Least recently used first.
    order: BTreeMap<u64, Key>,
    bytes: usize,
    clock: u64,
}

impl Tiles {
    fn remove(&mut self, key: &Key) {
        if let Some(entry) = self.entries.remove(key) {
            self.order.remove(&entry.stamp);
            self.bytes -= entry.jpeg.len();
        }
    }
}

/// What a memory warning can empty from any thread: the tiles and the cache's media pool.
#[derive(Default)]
struct Shared {
    tiles: Mutex<Tiles>,
    pool: Mutex<Option<Arc<MediaPool>>>,
}

impl Shared {
    fn clear(&self) {
        *self.tiles.lock().unwrap_or_else(PoisonError::into_inner) = Tiles::default();
        // The pool (its sources, decoders and decoded frames) is dropped outside the lock.
        let pool = self
            .pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(pool);
    }
}

/// Every live cache, emptied on memory warnings ([`clear_all`]).
static CACHES: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());

/// Memory warnings: drop every workspace's tiles and filmstrip media.
pub(crate) fn clear_all() {
    let caches: Vec<_> = CACHES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    for cache in caches {
        cache.clear();
    }
}

pub(crate) struct FilmstripCache {
    shared: Arc<Shared>,
    /// The playback cache's media epoch these tiles were decoded under.
    epoch: u64,
    #[cfg(feature = "test-hooks")]
    pub(crate) decodes: u64,
}

impl Default for FilmstripCache {
    fn default() -> Self {
        let shared = Arc::new(Shared::default());
        let mut caches = CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        caches.retain(|c| c.strong_count() > 0);
        caches.push(Arc::downgrade(&shared));
        Self {
            shared,
            epoch: 0,
            #[cfg(feature = "test-hooks")]
            decodes: 0,
        }
    }
}

impl FilmstripCache {
    /// Drops every tile when the workspace's media epoch moved since they were decoded.
    pub(crate) fn sync_epoch(&mut self, epoch: u64) {
        if epoch != self.epoch {
            self.clear();
            self.epoch = epoch;
        }
    }

    /// Drops every tile and the cache's media pool.
    pub(crate) fn clear(&mut self) {
        self.shared.clear();
    }

    /// The cache's own media pool, made on first use from `session`'s openers and proxy setting
    /// (`crate::export_media::pool`): nothing in it is shared with a player.
    fn pool(&self, session: &MediaPool) -> Arc<MediaPool> {
        let mut pool = self
            .shared
            .pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let pool = pool.get_or_insert_with(|| crate::export_media::pool(session));
        pool.set_use_proxies(session.use_proxies());
        pool.clone()
    }

    /// `item`'s media source from the cache's own pool (never the session's).
    pub(crate) fn source(
        &self,
        session: &MediaPool,
        project: &Project,
        services: &dyn filmcraft_engine::Services,
        item: ItemId,
    ) -> Option<SharedSource> {
        self.pool(session).source_for(project, item, services)
    }

    /// Whether the cache's pool found `item`'s media missing or unreadable.
    pub(crate) fn offline(&self, item: ItemId) -> bool {
        self.shared
            .pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|pool| pool.offline_status(item).is_some())
    }

    /// Drops `item`'s tiles (its media turned out to be unreadable).
    pub(crate) fn forget(&mut self, item: ItemId) {
        let mut tiles = self
            .shared
            .tiles
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let keys: Vec<Key> = tiles
            .entries
            .keys()
            .filter(|k| k.0 == item)
            .copied()
            .collect();
        for key in keys {
            tiles.remove(&key);
        }
    }

    /// The JPEG tile of `item`'s picture at `source_tick` (quantised down to the grid), `height`
    /// px tall; decoded on a miss. None when the source has no picture or the frame fails.
    pub(crate) fn get_or_decode(
        &mut self,
        source: &dyn MediaSource,
        item: ItemId,
        source_tick: Tick,
        height: u32,
    ) -> Option<Arc<Vec<u8>>> {
        let key = (item, grid_tick(source_tick), height);
        {
            let mut tiles = self
                .shared
                .tiles
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            tiles.clock += 1;
            let stamp = tiles.clock;
            if let Some(entry) = tiles.entries.get_mut(&key) {
                let old = std::mem::replace(&mut entry.stamp, stamp);
                let jpeg = entry.jpeg.clone();
                tiles.order.remove(&old);
                tiles.order.insert(stamp, key);
                return Some(jpeg);
            }
        }
        // Decoded outside the lock, so a memory warning never waits for a decode.
        let jpeg = Arc::new(decode(source, key.1, height)?);
        #[cfg(feature = "test-hooks")]
        {
            self.decodes += 1;
        }
        let mut tiles = self
            .shared
            .tiles
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        tiles.clock += 1;
        let stamp = tiles.clock;
        tiles.remove(&key);
        while tiles.bytes + jpeg.len() > BUDGET {
            let Some((_, oldest)) = tiles.order.pop_first() else {
                break;
            };
            if let Some(entry) = tiles.entries.remove(&oldest) {
                tiles.bytes -= entry.jpeg.len();
            }
        }
        tiles.bytes += jpeg.len();
        tiles.order.insert(stamp, key);
        tiles.entries.insert(
            key,
            Entry {
                jpeg: jpeg.clone(),
                stamp,
            },
        );
        Some(jpeg)
    }
}

/// One tile: the source frame at `time`, scaled to `height` (aspect kept), over black, as JPEG.
fn decode(source: &dyn MediaSource, time: Tick, height: u32) -> Option<Vec<u8>> {
    let width = tile_width(source, height)?;
    let video = source.info().video.as_ref()?;
    let scale = (height as f32 / video.height as f32).min(1.0);
    let frame =
        crate::hwdec::software_only(|| source.video_frame(FrameRequest { time, scale })).ok()?;
    if frame.width == 0 || frame.height == 0 {
        return None;
    }
    let rgba = image::RgbaImage::from_raw(frame.width, frame.height, frame.to_rgba8())?;
    let tile = image::imageops::resize(&rgba, width, height, image::imageops::FilterType::Triangle);
    // Straight alpha over black: JPEG has no alpha.
    let rgb: Vec<u8> = tile
        .pixels()
        .flat_map(|p| {
            let a = u16::from(p[3]);
            [0, 1, 2].map(|c| ((u16::from(p[c]) * a + 127) / 255) as u8)
        })
        .collect();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, QUALITY)
        .encode(&rgb, width, height, image::ExtendedColorType::Rgb8)
        .ok()?;
    Some(jpeg)
}

impl crate::workspace::Workspace {
    /// Test probe: filmstrip tiles decoded (not served from the cache) so far.
    #[cfg(feature = "test-hooks")]
    pub fn filmstrip_decodes(&self) -> u64 {
        self.filmstrip.decodes
    }

    /// Test probe: whether the session's media pool (the player's) holds a source for `item`.
    #[cfg(feature = "test-hooks")]
    pub fn session_has_source(&self, item: u64) -> bool {
        self.session.media.cached(ItemId(item)).is_some()
    }

    /// Test hook: forget the session pool's sources, as a fresh launch has none.
    #[cfg(feature = "test-hooks")]
    pub fn forget_session_sources(&self) {
        self.session.media.clear();
    }

    /// Test probe: whether the filmstrip's own pool holds a source for `item`.
    #[cfg(feature = "test-hooks")]
    pub fn filmstrip_has_source(&self, item: u64) -> bool {
        self.filmstrip
            .shared
            .pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|pool| pool.cached(ItemId(item)).is_some())
    }
}
