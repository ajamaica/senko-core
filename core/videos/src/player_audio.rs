//! Playback audio and the clock, and the `sv_play_*` C ABI.
//!
//! Each player started through action 21 gets a mix thread that renders the sequence mix ahead
//! into a single-producer single-consumer ring (at most one second, in blocks of
//! [`BLOCK_FRAMES`]). The host's audio render callback reads the ring with [`sv_play_audio`] and
//! that is the master clock: while the player is Playing, every frame handed to the host advances
//! it, `clock_frame = start + floor(samples × rateNum / (rateDen × sampleRate))`. A sequence
//! without audio mixes silence and plays at the same speed.
//!
//! Players live in a fixed slot table of their own, never under the registry lock. Lookups are
//! wait-free (a reader count per slot), so the audio and display threads never wait for an engine
//! call or a start/stop; only writers (start, stop, close) wait for readers to leave a slot. Ids
//! are never reused within a process.
//!
//! Threads: the audio render thread may call only [`sv_play_audio`] and [`sv_play_status`], and
//! one audio thread at a time per player; [`sv_play_video`] belongs to the display thread;
//! [`sv_play_stop`] and [`sv_play_clear_cache`] to any thread that is not real-time.
use crate::playback_cache;
use crate::player::{FrameCopy, MixSource, PlayState, Player, PlayerConfig, SvPlayStatus};
use crate::workspace::{Result, Workspace};
use serde_json::{Value, json};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU32, AtomicU64, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// Frames the mix thread renders at a time.
pub const BLOCK_FRAMES: usize = 1024;
/// Players that may run at once in a process.
pub const MAX_LIVE_PLAYERS: usize = 2;
/// Output channels (interleaved stereo).
pub const CHANNELS: usize = 2;
/// How long stopping waits for the mix thread before leaving it to finish its block.
const STOP_WAIT: Duration = Duration::from_millis(150);
/// Slots in the player table: live players plus stopped ones not yet collected.
const SLOTS: usize = 8;
/// `sv_play_video` / `sv_play_status`: `out` is null or too small.
pub const SV_PLAY_BAD_BUFFER: i32 = -2;

/// Single-producer single-consumer ring of interleaved stereo f32 frames. Positions only grow.
struct Ring {
    slots: Box<[AtomicU32]>,
    /// Capacity in frames.
    frames: usize,
    head: AtomicU64,
    tail: AtomicU64,
}

impl Ring {
    fn new(frames: usize) -> Self {
        Self {
            slots: (0..frames * CHANNELS).map(|_| AtomicU32::new(0)).collect(),
            frames,
            head: AtomicU64::new(0),
            tail: AtomicU64::new(0),
        }
    }
    /// Frames the consumer can read.
    fn available(&self) -> usize {
        (self.tail.load(Ordering::Acquire) - self.head.load(Ordering::Relaxed)) as usize
    }
    /// Frames the producer can write.
    fn free(&self) -> usize {
        self.frames
            - (self.tail.load(Ordering::Relaxed) - self.head.load(Ordering::Acquire)) as usize
    }
    /// Producer: append whole frames (the caller checked `free`).
    fn push(&self, samples: &[f32]) {
        let tail = self.tail.load(Ordering::Relaxed);
        let start = (tail % self.frames as u64) as usize * CHANNELS;
        for (i, s) in samples.iter().enumerate() {
            self.slots[(start + i) % self.slots.len()].store(s.to_bits(), Ordering::Relaxed);
        }
        self.tail
            .store(tail + (samples.len() / CHANNELS) as u64, Ordering::Release);
    }
    /// Consumer: read up to `out.len() / CHANNELS` frames; the frames read.
    fn pop(&self, out: &mut [f32]) -> usize {
        let n = self.available().min(out.len() / CHANNELS);
        let head = self.head.load(Ordering::Relaxed);
        let start = (head % self.frames as u64) as usize * CHANNELS;
        for (i, o) in out[..n * CHANNELS].iter_mut().enumerate() {
            *o = f32::from_bits(self.slots[(start + i) % self.slots.len()].load(Ordering::Relaxed));
        }
        self.head.store(head + n as u64, Ordering::Release);
        n
    }
    /// Consumer: drop up to `frames` frames; the frames dropped.
    fn skip(&self, frames: u64) -> u64 {
        let n = (self.available() as u64).min(frames);
        self.head.fetch_add(n, Ordering::Release);
        n
    }
}

/// State shared by the mix thread (producer) and the audio render thread (consumer).
struct Audio {
    ring: Ring,
    stop: AtomicBool,
    /// The mix thread has mixed to the end of the sequence (or given up).
    done: AtomicBool,
    sample_rate: u64,
    rate_num: u128,
    rate_den: u128,
    start_frame: i64,
    /// Frames handed to the host while Playing.
    played: AtomicU64,
    /// Frames the host was given as silence because the ring ran dry; skipped from the ring later
    /// so sound stays on the clock (consumer only).
    debt: AtomicU64,
    /// The clock starts with the first Playing callback that finds audio ready (consumer only).
    started: AtomicBool,
    last_clock: AtomicI64,
}

impl Audio {
    fn clock_for(&self, played: u64) -> i64 {
        let frames = played as u128 * self.rate_num / (self.rate_den * self.sample_rate as u128);
        self.start_frame
            .saturating_add(i64::try_from(frames).unwrap_or(i64::MAX))
    }
}

struct Entry {
    session: u64,
    player: Player,
    audio: Arc<Audio>,
    mixer: Mutex<Option<JoinHandle<()>>>,
    /// Last frame `sv_play_video` copied (-1: none yet) and its size (`w << 32 | h`).
    shown: AtomicI64,
    shown_size: AtomicU64,
}

impl Entry {
    fn live(&self) -> bool {
        !self.player.is_cancelled()
    }
    /// Cancel the player and the mix thread without waiting.
    fn cancel(&self) {
        self.player.cancel();
        self.audio.stop.store(true, Ordering::Release);
    }
}

impl Drop for Entry {
    /// Waits briefly for the mixer, then (dropping the player) for its workers.
    fn drop(&mut self) {
        self.cancel();
        let mixer = self
            .mixer
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(mixer) = mixer {
            let deadline = Instant::now() + STOP_WAIT;
            while !mixer.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            if mixer.is_finished() {
                let _ = mixer.join();
            }
        }
    }
}

/// One player table slot. `id` 0 is free. Readers announce themselves in `readers` before
/// re-checking `id`; a writer clears `id` and waits for `readers` to reach 0 before it frees the
/// entry, so a reader that saw the id holds a live entry (both sides use SeqCst for that pair).
struct Slot {
    id: AtomicU64,
    entry: AtomicPtr<Entry>,
    readers: AtomicU32,
}

impl Slot {
    const fn new() -> Self {
        Self {
            id: AtomicU64::new(0),
            entry: AtomicPtr::new(std::ptr::null_mut()),
            readers: AtomicU32::new(0),
        }
    }
}

static NEXT: AtomicU64 = AtomicU64::new(1);
static TABLE: [Slot; SLOTS] = [const { Slot::new() }; SLOTS];
/// Serializes writers (start, stop, close). Readers never take it.
static WRITER: Mutex<()> = Mutex::new(());

/// Run `f` on player `id`'s entry. Wait-free: a bounded scan and two atomic adds.
fn with_entry<R>(id: u64, f: impl FnOnce(&Entry) -> R) -> Option<R> {
    struct Leave<'a>(&'a AtomicU32);
    impl Drop for Leave<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::Release);
        }
    }
    if id == 0 {
        return None;
    }
    let slot = TABLE.iter().find(|s| s.id.load(Ordering::Acquire) == id)?;
    slot.readers.fetch_add(1, Ordering::SeqCst);
    let _leave = Leave(&slot.readers);
    if slot.id.load(Ordering::SeqCst) != id {
        return None;
    }
    let entry = slot.entry.load(Ordering::Acquire);
    // SAFETY: the slot still holds `id` after this reader announced itself, so the writer that
    // removes it has not passed its wait for readers and has not freed the entry; the pointer was
    // published (Release) before the id.
    (!entry.is_null()).then(|| f(unsafe { &*entry }))
}

/// Writer side: the table, locked.
struct Table(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

impl Table {
    fn lock() -> Self {
        Self(WRITER.lock().unwrap_or_else(|e| e.into_inner()))
    }
    /// Entries in use, with their ids.
    fn entries(&self) -> impl Iterator<Item = (usize, &Entry)> {
        TABLE.iter().enumerate().filter_map(|(i, s)| {
            let entry = s.entry.load(Ordering::Acquire);
            // SAFETY: only writers free entries, and this one holds the writer lock.
            (s.id.load(Ordering::Acquire) != 0 && !entry.is_null()).then(|| (i, unsafe { &*entry }))
        })
    }
    fn insert(&self, id: u64, entry: Box<Entry>) -> std::result::Result<(), Box<Entry>> {
        let Some(slot) = TABLE.iter().find(|s| {
            s.id.load(Ordering::Acquire) == 0 && s.entry.load(Ordering::Acquire).is_null()
        }) else {
            return Err(entry);
        };
        slot.entry.store(Box::into_raw(entry), Ordering::Release);
        slot.id.store(id, Ordering::SeqCst);
        Ok(())
    }
    /// Take slot `i`'s entry out once no reader holds it.
    fn take(&self, i: usize) -> Option<Box<Entry>> {
        let slot = &TABLE[i];
        slot.id.store(0, Ordering::SeqCst);
        let mut spins = 0u32;
        while slot.readers.load(Ordering::SeqCst) != 0 {
            spins += 1;
            if spins < 64 {
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
        let entry = slot.entry.swap(std::ptr::null_mut(), Ordering::AcqRel);
        // SAFETY: the pointer came from Box::into_raw in `insert`, the id is cleared and no reader
        // is left, so this is the only owner.
        (!entry.is_null()).then(|| unsafe { Box::from_raw(entry) })
    }
    fn remove_where(&self, mut f: impl FnMut(u64, &Entry) -> bool) -> Vec<Entry> {
        let ids: Vec<usize> = self
            .entries()
            .filter(|(i, e)| f(TABLE[*i].id.load(Ordering::Acquire), e))
            .map(|(i, _)| i)
            .collect();
        ids.into_iter()
            .filter_map(|i| self.take(i))
            .map(|entry| *entry)
            .collect()
    }
}

/// Cancel `entries` now and collect them (mixer and worker waits) on a short-lived thread, so
/// callers under the registry lock never wait for them.
fn reap(entries: Vec<Entry>) {
    if entries.is_empty() {
        return;
    }
    for entry in &entries {
        entry.cancel();
    }
    // If the thread can't start, the closure (and the entries) drop here instead.
    let _ = std::thread::Builder::new()
        .name("senko-play-reap".into())
        .spawn(move || drop(entries));
}

/// Close `session`'s players (the project closed). Called under the registry lock; returns
/// without waiting for them.
pub fn forget_session(session: u64) {
    let removed = Table::lock().remove_where(|_, e| e.session == session);
    reap(removed);
}

/// Action 21: start a player for `session`'s workspace. Stops the session's earlier player.
/// Input `{"frame","maxEdge","gpu"}`; output `{"player","width","height","sampleRate",
/// "channels","rateNum","rateDen","startFrame"}`. A failed start leaves the running player alone.
pub fn start(
    workspace: &mut Workspace,
    session: u64,
    revision: u64,
    input: &Value,
) -> Result<Value> {
    let others = Table::lock()
        .entries()
        .filter(|(_, e)| e.session != session && e.live())
        .count();
    if others >= MAX_LIVE_PLAYERS {
        return Err("Stop playback in another video project first.".into());
    }
    // The mix thread starts first and waits for its work, so a spawn failure leaves the running
    // player untouched.
    type Work = (Arc<Audio>, MixSource, i64, i64);
    let (send, receive) = std::sync::mpsc::channel::<Work>();
    let mixer = std::thread::Builder::new()
        .name("senko-play-audio".into())
        .spawn(move || {
            if let Ok((audio, source, from, to)) = receive.recv() {
                mix(audio, source, from, to);
            }
        })
        .map_err(|e| e.to_string())?;
    let player = workspace.start_player(
        revision,
        PlayerConfig {
            start_frame: input["frame"].as_i64().unwrap_or(0),
            max_edge: input["maxEdge"].as_u64().unwrap_or(640).min(640) as u32,
            gpu: input["gpu"].as_bool().unwrap_or(false),
        },
    )?;
    let status = player.status();
    let source = player.mix_source();
    let rate = source.rate();
    let sample_rate = source.sample_rate();
    let (num, den) = (rate.num.max(1) as u128, rate.den.max(1) as u128);
    let start_frame = player.clock();
    // The first sample at or after the start frame.
    let start_sample = (start_frame.max(0) as u128 * den * sample_rate as u128).div_ceil(num);
    let end_sample = (source.frames().max(0) as u128 * den * sample_rate as u128).div_ceil(num);
    let audio = Arc::new(Audio {
        // One second, and never less than a block.
        ring: Ring::new((sample_rate as usize).max(BLOCK_FRAMES)),
        stop: AtomicBool::new(false),
        done: AtomicBool::new(false),
        sample_rate: sample_rate as u64,
        rate_num: num,
        rate_den: den,
        start_frame,
        played: AtomicU64::new(0),
        debt: AtomicU64::new(0),
        started: AtomicBool::new(false),
        last_clock: AtomicI64::new(start_frame),
    });
    let _ = send.send((
        audio.clone(),
        source,
        i64::try_from(start_sample).unwrap_or(i64::MAX),
        i64::try_from(end_sample).unwrap_or(i64::MAX),
    ));
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let entry = Box::new(Entry {
        session,
        player,
        audio,
        mixer: Mutex::new(Some(mixer)),
        shown: AtomicI64::new(-1),
        shown_size: AtomicU64::new(0),
    });
    let (removed, inserted) = {
        let table = Table::lock();
        let removed = table.remove_where(|_, e| e.session == session || !e.live());
        (removed, table.insert(id, entry))
    };
    // Old players are collected off this thread (it holds the registry lock).
    reap(removed);
    if let Err(entry) = inserted {
        reap(vec![*entry]);
        return Err("Too many players are open. Stop one first.".into());
    }
    Ok(json!({
        "player": id,
        "width": status.width,
        "height": status.height,
        "sampleRate": sample_rate,
        "channels": CHANNELS,
        "rateNum": rate.num,
        "rateDen": rate.den,
        "startFrame": start_frame,
    }))
}

/// The mix thread: keeps up to a second of the sequence mix ahead in the ring, and exits once it
/// has mixed to the end of the sequence.
fn mix(audio: Arc<Audio>, source: MixSource, mut position: i64, end: i64) {
    let mut block = vec![0f32; BLOCK_FRAMES * CHANNELS];
    // Room for a block opens once the host has played one.
    let idle = Duration::from_secs_f64(BLOCK_FRAMES as f64 / audio.sample_rate as f64 / 2.0);
    while !audio.stop.load(Ordering::Acquire) && !source.cancelled() {
        if position >= end {
            break;
        }
        if audio.ring.free() < BLOCK_FRAMES {
            std::thread::sleep(idle);
            continue;
        }
        let Ok(channels) = catch_unwind(AssertUnwindSafe(|| source.mix(position, BLOCK_FRAMES)))
        else {
            // The host plays silence from here on.
            break;
        };
        for (frame, out) in block.chunks_exact_mut(CHANNELS).enumerate() {
            for (channel, sample) in out.iter_mut().enumerate() {
                let value = channels
                    .get(channel)
                    .or_else(|| channels.first())
                    .and_then(|c| c.get(frame))
                    .copied()
                    .unwrap_or(0.0);
                *sample = if value.is_finite() {
                    value.clamp(-1.0, 1.0)
                } else {
                    0.0
                };
            }
        }
        audio.ring.push(&block);
        position += BLOCK_FRAMES as i64;
    }
    audio.done.store(true, Ordering::Release);
}

/// Fill `out` from the ring and move the clock. Never blocks or allocates. One caller at a time
/// per player.
fn pull(entry: &Entry, out: &mut [f32]) -> u32 {
    let frames = out.len() / CHANNELS;
    if !entry.live() {
        out.fill(0.0);
        return 0;
    }
    if entry.player.status().state != PlayState::Playing as u32 {
        out.fill(0.0);
        return frames as u32;
    }
    let audio = &entry.audio;
    let ring = &audio.ring;
    if !audio.started.load(Ordering::Relaxed) {
        if ring.available() < frames.min(ring.frames) && !audio.done.load(Ordering::Acquire) {
            // The first sound isn't mixed yet: hold the clock rather than drift from the picture.
            out.fill(0.0);
            return frames as u32;
        }
        audio.started.store(true, Ordering::Relaxed);
    }
    let debt = audio.debt.load(Ordering::Relaxed);
    let mut debt = debt - ring.skip(debt);
    let got = ring.pop(out);
    out[got * CHANNELS..].fill(0.0);
    debt += (frames - got) as u64;
    audio.debt.store(debt, Ordering::Relaxed);
    let played = audio.played.fetch_add(frames as u64, Ordering::Relaxed) + frames as u64;
    let clock = audio.clock_for(played);
    if audio.last_clock.swap(clock, Ordering::Relaxed) != clock {
        entry.player.advance_clock_to(clock);
    }
    frames as u32
}

/// Copy `frames` interleaved stereo f32 frames of playback audio into `out`. Silence while the
/// player is not Playing. Returns the frames written: `frames` for a live player, 0 (silence) for
/// an unknown or stopped player or one whose project closed (or a null `out`). Never blocks or
/// allocates: call it from the audio render callback, one audio thread at a time per player.
///
/// # Safety
/// `out` must point to `frames × 2` writable floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sv_play_audio(player: u64, out: *mut f32, frames: u32) -> u32 {
    if out.is_null() || frames == 0 {
        return 0;
    }
    // SAFETY: the caller guarantees `frames × 2` writable floats at `out`.
    let out = unsafe { std::slice::from_raw_parts_mut(out, frames as usize * CHANNELS) };
    let result = catch_unwind(AssertUnwindSafe(|| {
        playback_cache::no_block(|| with_entry(player, |entry| pull(entry, out)))
    }));
    match result {
        Ok(Some(written)) => written,
        _ => {
            out.fill(0.0);
            0
        }
    }
}

/// Copy the frame at the playback clock (opaque RGBA8) into `out` and its index into `*frame`:
/// 1 when a new frame was copied, 0 when it is unchanged or not ready yet (keep showing the last
/// one), -1 for an unknown or stopped player, -2 when `out` or `frame` is null or `out` is
/// smaller than the SV_PLAY reply's `width × height × 4` (no frame is ever larger). Display
/// thread only.
///
/// # Safety
/// `out` must point to `cap` writable bytes and `frame` to one writable i64.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sv_play_video(
    player: u64,
    out: *mut u8,
    cap: usize,
    frame: *mut i64,
) -> i32 {
    // SAFETY: forwarded unchanged; the caller upholds `sv_play_video_at`'s contract.
    unsafe { sv_play_video_at(player, -1, out, cap, frame) }
}

/// `sv_play_video` for a frame the host asks for: `at` is the frame the host shows now (its
/// audible clock, smoothed between audio pulls), clamped to the playback clock so a host can
/// never show a frame whose sound has not been handed out. A negative `at` means the clock (the
/// same as `sv_play_video`). Same returns; `*frame` gets the index copied.
///
/// # Safety
/// `out` must point to `cap` writable bytes and `frame` to one writable i64.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sv_play_video_at(
    player: u64,
    at: i64,
    out: *mut u8,
    cap: usize,
    frame: *mut i64,
) -> i32 {
    if out.is_null() || frame.is_null() {
        return SV_PLAY_BAD_BUFFER;
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        with_entry(player, |entry| {
            if !entry.live() {
                return -1;
            }
            let clock = entry.player.clock();
            let target = if at < 0 { clock } else { at.min(clock) };
            if entry.shown.load(Ordering::Relaxed) == target {
                return 0;
            }
            // SAFETY: the caller guarantees `cap` writable bytes at `out`.
            let out = unsafe { std::slice::from_raw_parts_mut(out, cap) };
            match entry.player.copy_frame(target, out) {
                FrameCopy::Copied(w, h) => {
                    entry.shown.store(target, Ordering::Relaxed);
                    entry
                        .shown_size
                        .store((u64::from(w) << 32) | u64::from(h), Ordering::Relaxed);
                    // SAFETY: the caller guarantees one writable i64 at `frame`.
                    unsafe { frame.write(target) };
                    1
                }
                FrameCopy::Missing => 0,
                FrameCopy::TooSmall(..) => SV_PLAY_BAD_BUFFER,
            }
        })
        .unwrap_or(-1)
    }));
    result.unwrap_or(-1)
}

/// The player's status: 0, -1 for an unknown or stopped player or one whose project closed, -2
/// for a null `out`. `width`/`height` are the size of the last frame `sv_play_video` copied
/// (before the first, the size frames render at); `max_edge` is the current render long edge.
/// Wait-free; safe on the audio render thread.
///
/// # Safety
/// `out` must point to one writable `SvPlayStatus`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sv_play_status(player: u64, out: *mut SvPlayStatus) -> i32 {
    if out.is_null() {
        return SV_PLAY_BAD_BUFFER;
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        with_entry(player, |entry| {
            if !entry.live() {
                return None;
            }
            let mut status = entry.player.status();
            let size = entry.shown_size.load(Ordering::Relaxed);
            if size != 0 {
                status.width = (size >> 32) as u32;
                status.height = size as u32;
            }
            Some(status)
        })
        .flatten()
    }));
    match result {
        Ok(Some(status)) => {
            // SAFETY: the caller guarantees one writable SvPlayStatus at `out`.
            unsafe { out.write(status) };
            0
        }
        _ => -1,
    }
}

/// Stop a player and forget its id. Waits for the audio and display threads to leave the call
/// they are in, then up to ~300 ms for its threads; not from a real-time thread.
#[unsafe(no_mangle)]
pub extern "C" fn sv_play_stop(player: u64) {
    let _ = catch_unwind(|| {
        if player == 0 {
            return;
        }
        let removed = Table::lock().remove_where(|id, _| id == player);
        // Dropped here, outside the table lock.
        drop(removed);
    });
}

/// Memory warnings: drop every cached playback frame, the media native export runs hold open
/// (`crate::export_media`) and the filmstrip tiles with their media (`crate::filmstrip`). Not
/// from a real-time thread.
#[unsafe(no_mangle)]
pub extern "C" fn sv_play_clear_cache() {
    let _ = catch_unwind(|| {
        playback_cache::playback_cache_clear_all();
        crate::export_media::clear_native_pools();
        crate::filmstrip::clear_all();
    });
}

/// Test probe: frames mixed ahead in a player's ring.
#[cfg(feature = "test-hooks")]
pub fn buffered_frames(player: u64) -> usize {
    with_entry(player, |e| e.audio.ring.available()).unwrap_or(0)
}

/// Test probe: frames a player has handed out while Playing.
#[cfg(feature = "test-hooks")]
pub fn played_frames(player: u64) -> u64 {
    with_entry(player, |e| e.audio.played.load(Ordering::Relaxed)).unwrap_or(0)
}

/// Test hook: milliseconds added to each of a player's frame renders from now on.
#[cfg(feature = "test-hooks")]
pub fn set_render_delay(player: u64, ms: u64) {
    with_entry(player, |e| {
        e.player.hooks().delay_ms.store(ms, Ordering::Relaxed);
    });
}

#[cfg(feature = "test-hooks")]
impl Workspace {
    /// Test probe: the active sequence's stereo mix, one Vec per channel.
    pub fn test_mix(&self, start: i64, frames: usize) -> Vec<Vec<f32>> {
        let seq = self.session.active_sequence().expect("a sequence");
        let provider = self
            .session
            .media
            .provider(self.session.project.clone(), self.session.services.clone());
        filmcraft_engine::render::audio::mix_sequence(
            &self.session.project,
            seq,
            start,
            frames,
            &provider,
        )
        .channels
    }
}
