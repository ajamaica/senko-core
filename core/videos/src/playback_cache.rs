//! Process-wide cache of rendered playback frames.
//!
//! Frames are opaque RGBA8 at a long edge (`max_edge`), keyed by what makes their pixels: the
//! FilmCraft render-bar segment hash at that frame (`video_segments`), the frame's offset inside
//! the segment and the long edge, plus the owning workspace and its media epoch. Segment hashes
//! are relative to the segment start and survive edits elsewhere, so a later player (or a later
//! revision) reuses every frame whose segment did not change. Captions are drawn on top of the
//! program but are not part of segment hashes; when a sequence shows captions, keys also carry a
//! caption digest and the absolute frame. Changes the hash can't see (relinked or re-imported
//! files, media coming online, imported LUTs, the proxy switch) bump the workspace's media epoch.
//!
//! One budget, [`FRAME_BUDGET_BYTES`], covers every workspace. Frames stay after a player stops
//! (so an edit keeps unaffected ready ranges); hosts call [`playback_cache_clear_all`] on memory
//! warnings.
use filmcraft_engine::{
    project::{ItemId, Project, Sequence},
    render::preview::video_segments,
    time::FrameRate,
};
use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    sync::{
        Arc, LazyLock, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU64, Ordering},
    },
};

/// Frames just behind a running player's clock that are not evicted: hosts show the frame being
/// heard (`sv_play_video_at`), which trails the clock by the audio output's latency (a few frames;
/// Bluetooth about 8 at 30 fps).
pub const KEEP_BEHIND: i64 = 16;
/// Bytes of rendered frames the whole process keeps for playback.
pub const FRAME_BUDGET_BYTES: usize = 128 << 20;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Key {
    space: u64,
    epoch: u64,
    hash: Arc<str>,
    offset: i64,
    max_edge: u32,
}
impl Key {
    pub(crate) fn edge(&self) -> u32 {
        self.max_edge
    }
}

/// A rendered frame: opaque RGBA8, `width × height`.
#[derive(Clone)]
pub(crate) struct Frame {
    pub width: u32,
    pub height: u32,
    pub data: Arc<[u8]>,
}

/// A player as the cache sees it: its clock (frames behind it may go) and whether it still runs.
pub(crate) struct Owner {
    pub clock: AtomicI64,
    pub cancel: Arc<AtomicBool>,
}

struct Entry {
    frame: Frame,
    /// Player that last stored or reused this entry, and the latest sequence frame it maps to
    /// for that player.
    owner: u64,
    last_frame: i64,
    used: u64,
}

#[derive(Default)]
struct Store {
    map: HashMap<Key, Entry>,
    bytes: usize,
    space_bytes: HashMap<u64, usize>,
    tick: u64,
    owners: HashMap<u64, Weak<Owner>>,
    #[cfg(feature = "test-hooks")]
    limits: HashMap<u64, usize>,
}

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(Default::default);
static SPACES: AtomicU64 = AtomicU64::new(1);
/// Bumped whenever frames are dropped other than by eviction (clears); players then forget what
/// they had marked ready.
static GENERATION: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Set while a thread runs code that must not block (the playback clock path).
    static NO_BLOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` as code that must not block: in debug builds, taking the store lock inside panics.
pub(crate) fn no_block<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            NO_BLOCK.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(NO_BLOCK.with(|c| c.replace(true)));
    f()
}

fn store() -> MutexGuard<'static, Store> {
    debug_assert!(
        !NO_BLOCK.with(|c| c.get()),
        "the playback clock path took the cache lock"
    );
    STORE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Drop every cached playback frame of every workspace (memory warnings).
pub fn playback_cache_clear_all() {
    let mut s = store();
    s.map.clear();
    s.bytes = 0;
    s.space_bytes.clear();
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// Bytes of playback frames the process holds now (always within [`FRAME_BUDGET_BYTES`]).
pub fn playback_cache_bytes() -> usize {
    store().bytes
}

impl Store {
    fn budget(&self, _space: u64) -> usize {
        #[cfg(feature = "test-hooks")]
        if let Some(&limit) = self.limits.get(&_space) {
            return limit.min(FRAME_BUDGET_BYTES);
        }
        FRAME_BUDGET_BYTES
    }
    fn remove(&mut self, key: &Key) -> Option<Entry> {
        let e = self.map.remove(key)?;
        let n = e.frame.data.len();
        self.bytes -= n;
        if let Some(b) = self.space_bytes.get_mut(&key.space) {
            *b -= n;
        }
        Some(e)
    }
}

/// How sequence frames map to cache keys for one project snapshot. Keys are precomputed per
/// segment, so `key` never allocates.
pub(crate) struct KeyPlan {
    space: u64,
    epoch: u64,
    /// (first frame, frames, hash) per segment, sorted.
    segments: Vec<(i64, i64, Arc<str>)>,
    gap: Arc<str>,
    captions: bool,
    width: u32,
    height: u32,
    /// Frames in the sequence (the last frame is `frames - 1`).
    pub frames: i64,
    pub rate: FrameRate,
}

fn digest(bytes: &[u8]) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    format!("{:016x}", h.finish())
}

/// Frames in `seq`: the frame containing its end, rounded up.
pub(crate) fn frame_count(seq: &Sequence) -> i64 {
    let rate = seq.settings.frame_rate;
    let end = seq.duration();
    let f = rate.frame_at(end);
    if rate.tick_of(f) < end { f + 1 } else { f }
}

/// Render scale for a long edge (the same clamp as the paused preview).
pub(crate) fn scale_for(width: u32, height: u32, max_edge: u32) -> f32 {
    (max_edge.clamp(32, 640) as f32 / width.max(height).max(1) as f32).min(1.0)
}

impl KeyPlan {
    fn new(space: u64, epoch: u64, project: &Project, seq_id: ItemId) -> Option<Self> {
        let seq = project.sequence(seq_id)?;
        let captions = if seq.caption_tracks.iter().any(|t| t.enabled) {
            Some(digest(&serde_json::to_vec(&seq.caption_tracks).ok()?))
        } else {
            None
        };
        let (w, h) = (seq.settings.width, seq.settings.height);
        let segments = video_segments(project, seq_id)
            .into_iter()
            .map(|s| {
                let hash: Arc<str> = match &captions {
                    None => s.hash.into(),
                    Some(c) => format!("{}:{c}:{}", s.hash, s.first_frame).into(),
                };
                (s.first_frame, s.frames, hash)
            })
            .collect();
        let gap: Arc<str> = match &captions {
            None => format!("gap:{w}x{h}").into(),
            Some(c) => format!("gap:{w}x{h}:{c}").into(),
        };
        Some(Self {
            space,
            epoch,
            segments,
            gap,
            captions: captions.is_some(),
            width: w,
            height: h,
            frames: frame_count(seq),
            rate: seq.settings.frame_rate,
        })
    }
    /// Output size of a frame at `max_edge`.
    pub fn size(&self, max_edge: u32) -> (u32, u32) {
        let scale = scale_for(self.width, self.height, max_edge);
        (
            ((self.width as f32 * scale).round() as u32).max(1),
            ((self.height as f32 * scale).round() as u32).max(1),
        )
    }
    pub fn frame_bytes(&self, max_edge: u32) -> usize {
        let (w, h) = self.size(max_edge);
        w as usize * h as usize * 4
    }
    fn segment(&self, frame: i64) -> Option<&(i64, i64, Arc<str>)> {
        let i = self.segments.partition_point(|s| s.0 <= frame);
        let s = self.segments.get(i.checked_sub(1)?)?;
        (frame < s.0 + s.1).then_some(s)
    }
    pub fn key(&self, frame: i64, max_edge: u32) -> Key {
        let (hash, offset) = match self.segment(frame) {
            Some((first, _, hash)) => (hash.clone(), frame - first),
            // Gaps are black; without captions every gap frame is the same picture.
            None => (self.gap.clone(), if self.captions { frame } else { 0 }),
        };
        Key {
            space: self.space,
            epoch: self.epoch,
            hash,
            offset,
            max_edge,
        }
    }
    /// Every sequence frame that maps to `key` (several for gaps or repeated segments).
    pub fn frames_for(&self, key: &Key) -> Vec<i64> {
        if key.space != self.space || key.epoch != self.epoch {
            return Vec::new();
        }
        let mut out: Vec<i64> = self
            .segments
            .iter()
            .filter(|(_, frames, hash)| key.offset < *frames && *hash == key.hash)
            .map(|(first, _, _)| first + key.offset)
            .collect();
        if key.hash == self.gap {
            if self.captions {
                out.push(key.offset);
            } else {
                let mut next = 0;
                for (first, frames, _) in &self.segments {
                    out.extend(next..(*first).min(self.frames));
                    next = next.max(first + frames);
                }
                out.extend(next..self.frames);
            }
        }
        out
    }
}

/// One workspace's view of the process-wide playback cache.
pub struct PlaybackCache {
    space: u64,
    epoch: AtomicU64,
    /// Last proxy switch seen (0 unknown, 1 off, 2 on).
    proxies: AtomicU8,
}

impl Default for PlaybackCache {
    fn default() -> Self {
        Self {
            space: SPACES.fetch_add(1, Ordering::Relaxed),
            epoch: AtomicU64::new(0),
            proxies: AtomicU8::new(0),
        }
    }
}

impl Drop for PlaybackCache {
    fn drop(&mut self) {
        self.clear();
    }
}

impl PlaybackCache {
    /// Media changed in a way segment hashes don't see: earlier frames no longer match.
    pub(crate) fn bump_epoch(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }
    /// Note the media pool's proxy switch (frames rendered with proxies differ).
    pub(crate) fn note_proxies(&self, on: bool) {
        let now = if on { 2 } else { 1 };
        let before = self.proxies.swap(now, Ordering::AcqRel);
        if before != 0 && before != now {
            self.bump_epoch();
        }
    }
    pub(crate) fn plan(&self, project: &Project, seq: ItemId) -> Option<KeyPlan> {
        KeyPlan::new(self.space, self.epoch.load(Ordering::Acquire), project, seq)
    }
    /// Bytes of this workspace's frames held now.
    pub fn bytes(&self) -> usize {
        store().space_bytes.get(&self.space).copied().unwrap_or(0)
    }
    /// This workspace's frames held now.
    pub fn len(&self) -> usize {
        store().map.keys().filter(|k| k.space == self.space).count()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Drop this workspace's frames.
    pub fn clear(&self) {
        let mut s = store();
        let keys: Vec<Key> = s
            .map
            .keys()
            .filter(|k| k.space == self.space)
            .cloned()
            .collect();
        for k in &keys {
            s.remove(k);
        }
        s.space_bytes.remove(&self.space);
        #[cfg(feature = "test-hooks")]
        s.limits.remove(&self.space);
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }
    /// Test hook: a smaller budget for this workspace's frames (the process budget still applies).
    #[cfg(feature = "test-hooks")]
    pub fn set_test_budget(&self, bytes: usize) {
        store().limits.insert(self.space, bytes);
    }
    pub(crate) fn budget(&self) -> usize {
        store().budget(self.space)
    }
    /// Contiguous frame ranges (inclusive) of `seq` whose frames at `max_edge` are cached.
    pub fn ready_ranges(&self, project: &Project, seq: ItemId, max_edge: u32) -> Vec<(i64, i64)> {
        let Some(plan) = self.plan(project, seq) else {
            return Vec::new();
        };
        let s = store();
        let mut out: Vec<(i64, i64)> = Vec::new();
        for f in 0..plan.frames {
            if !s.map.contains_key(&plan.key(f, max_edge)) {
                continue;
            }
            match out.last_mut() {
                Some(last) if last.1 + 1 == f => last.1 = f,
                _ => out.push((f, f)),
            }
        }
        out
    }
}

pub(crate) fn register_owner(id: u64, owner: &Arc<Owner>) {
    let mut s = store();
    s.owners.retain(|_, o| o.strong_count() > 0);
    s.owners.insert(id, Arc::downgrade(owner));
}

/// Which of `keys` are cached.
pub(crate) fn present(keys: &[Key]) -> Vec<bool> {
    let s = store();
    keys.iter().map(|k| s.map.contains_key(k)).collect()
}

pub(crate) fn get(key: &Key) -> Option<Frame> {
    store().map.get(key).map(|e| e.frame.clone())
}

/// Mark a cached frame as used by `owner` at sequence frame `at`. When it is present (and the
/// owner still runs), the cache generation seen under the lock.
pub(crate) fn claim(key: &Key, owner: u64, at: i64) -> Option<u64> {
    let mut s = store();
    let running = s
        .owners
        .get(&owner)
        .and_then(Weak::upgrade)
        .is_some_and(|o| !o.cancel.load(Ordering::Acquire));
    if !running {
        return None;
    }
    s.tick += 1;
    let tick = s.tick;
    let entry = s.map.get_mut(key)?;
    if entry.owner == owner {
        entry.last_frame = entry.last_frame.max(at);
    } else {
        entry.owner = owner;
        entry.last_frame = at;
    }
    entry.used = tick;
    Some(generation())
}

/// What happened to an inserted frame.
pub(crate) struct Inserted {
    /// Keys of `owner` evicted to make room.
    pub evicted: Vec<Key>,
    /// The frame, handed back when nothing could be evicted.
    pub back: Option<Frame>,
    /// Cache generation seen under the lock (a clear after it may have dropped the frame).
    pub generation: u64,
}

/// Store a frame for `owner` at sequence frame `at`, evicting to stay within the budget, in this
/// order: other players' frames behind their clock, this player's frames behind its clock
/// (furthest behind first), then frames of stopped players (least recently used). "Behind" means
/// more than [`KEEP_BEHIND`] frames behind. Frames at or ahead of a running player's clock (and
/// the [`KEEP_BEHIND`] frames before it) are never evicted; when there is no room the frame is handed
/// back. Nothing is stored once `owner` is cancelled.
pub(crate) fn insert(key: Key, frame: Frame, owner: u64, at: i64) -> Inserted {
    let size = frame.data.len();
    let mut s = store();
    let me = s.owners.get(&owner).and_then(Weak::upgrade);
    if me.as_ref().is_none_or(|o| o.cancel.load(Ordering::Acquire)) {
        return Inserted {
            evicted: Vec::new(),
            back: None,
            generation: generation(),
        };
    }
    let space = key.space;
    let budget = s.budget(space);
    if size > budget {
        return Inserted {
            evicted: Vec::new(),
            back: Some(frame),
            generation: generation(),
        };
    }
    s.remove(&key);
    // (running, clock) per player that holds frames.
    let players: HashMap<u64, (bool, i64)> = s
        .owners
        .iter()
        .map(|(&id, o)| {
            let state = o.upgrade().map_or((false, 0), |o| {
                (
                    !o.cancel.load(Ordering::Acquire),
                    o.clock.load(Ordering::Acquire),
                )
            });
            (id, state)
        })
        .collect();
    let mut evicted = Vec::new();
    loop {
        let space_full = s.space_bytes.get(&space).copied().unwrap_or(0) + size > budget;
        if s.bytes + size <= FRAME_BUDGET_BYTES && !space_full {
            break;
        }
        // Lower rank goes first.
        let victim = s
            .map
            .iter()
            .filter(|(k, _)| !space_full || k.space == space)
            .filter_map(|(k, e)| {
                let (running, clock) = players.get(&e.owner).copied().unwrap_or((false, 0));
                // The display shows the frame being heard, which trails the clock by the output
                // latency: keep a few frames behind the clock for it.
                let behind = e.last_frame < clock - KEEP_BEHIND;
                let rank = if e.owner != owner && running && behind {
                    (0, e.used as i64)
                } else if e.owner == owner && behind {
                    (1, e.last_frame)
                } else if !running && e.owner != owner {
                    (2, e.used as i64)
                } else {
                    return None;
                };
                Some((rank, k))
            })
            .min_by_key(|(rank, _)| *rank)
            .map(|(rank, k)| (rank.0, k.clone()));
        let Some((tier, victim)) = victim else {
            return Inserted {
                evicted,
                back: Some(frame),
                generation: generation(),
            };
        };
        s.remove(&victim);
        if tier == 1 {
            evicted.push(victim);
        }
    }
    s.tick += 1;
    let used = s.tick;
    s.bytes += size;
    *s.space_bytes.entry(space).or_default() += size;
    s.map.insert(
        key,
        Entry {
            frame,
            owner,
            last_frame: at,
            used,
        },
    );
    Inserted {
        evicted,
        back: None,
        generation: generation(),
    }
}
