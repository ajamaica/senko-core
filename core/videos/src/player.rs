//! Streaming playback: renders composited frames ahead of a clock on worker threads, from a
//! snapshot of the project, outside the registry lock.
//!
//! The player owns no session state: it holds the project `Arc`, a media-pool provider bound to
//! it and the sequence id, so edits made while it runs never reach it (hosts stop it and start a
//! new one). Frames go into the process-wide playback cache, keyed by segment hash, so a new
//! player reuses every frame whose segment did not change.
//!
//! Threads: `status` is lock-free (it reads a snapshot the state rules publish) and
//! `advance_clock_to` only stores an atomic and tries the state lock without waiting, so both may
//! be called from a real-time audio thread. `frame_at` copies a frame out of the cache under a
//! short lock: call it from the display thread only.
use crate::playback_cache::{self, Frame, KeyPlan, Owner, scale_for};
use crate::workspace::{Result, Workspace};
use filmcraft_engine::{
    media_pool::PoolProvider,
    project::{ItemId, Project},
    render::RenderOptions,
    time::Tick,
};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering, fence},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// Seconds of frames ready ahead before playback starts (or resumes after a stall).
pub const START_AHEAD_S: f64 = 1.0;
/// Long edges the player steps down through when it cannot keep up.
pub const SCALE_STEPS: [u32; 3] = [640, 480, 360];
/// Render rate (× real time) below which a waiting player lowers its resolution…
pub const DOWNSCALE_RATE: f32 = 0.9;
/// …once it has stayed below it this long.
pub const DOWNSCALE_AFTER_S: f64 = 2.0;
/// How long `stop` waits for workers before leaving them to finish their frame on their own.
const STOP_WAIT: Duration = Duration::from_millis(150);

pub struct PlayerConfig {
    pub start_frame: i64,
    /// Long edge of rendered frames, at most 640.
    pub max_edge: u32,
    pub gpu: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum PlayState {
    Preparing = 0,
    Playing = 1,
    Stalled = 2,
    Ended = 3,
    Failed = 4,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct SvPlayStatus {
    pub state: u32,
    pub progress: f32,
    /// Contiguous ready frames from the clock frame (inclusive); empty when `ready_to < ready_from`.
    pub ready_from: i64,
    pub ready_to: i64,
    pub clock_frame: i64,
    /// Measured render speed in × real time (0 until the first frame is rendered).
    pub render_rate: f32,
    pub width: u32,
    pub height: u32,
    pub max_edge: u32,
}

// The C ABI (`senko_videos.h`, JNI `playStatus`) relies on this layout.
const _: () = {
    assert!(std::mem::size_of::<SvPlayStatus>() == 48);
    assert!(std::mem::align_of::<SvPlayStatus>() == 8);
    assert!(std::mem::offset_of!(SvPlayStatus, ready_from) == 8);
    assert!(std::mem::offset_of!(SvPlayStatus, clock_frame) == 24);
    assert!(std::mem::offset_of!(SvPlayStatus, render_rate) == 32);
    assert!(std::mem::offset_of!(SvPlayStatus, max_edge) == 44);
};

struct State {
    phase: PlayState,
    /// Long edge each frame is ready at (0: not ready).
    ready: Vec<u32>,
    in_flight: Vec<bool>,
    progress: f32,
    /// Smoothed seconds one worker spends rendering a frame.
    render_s: Option<f64>,
    slow_since: Option<Instant>,
    /// The budget is full and nothing can be evicted: what is ready is all that fits.
    budget_full: bool,
    generation: u64,
    error: Option<String>,
}

/// The last published status (a seqlock: odd `seq` while being written).
#[derive(Default)]
struct Published {
    seq: AtomicU64,
    state: AtomicU32,
    progress: AtomicU32,
    ready_from: AtomicI64,
    ready_to: AtomicI64,
    clock: AtomicI64,
    rate: AtomicU32,
    edge: AtomicU32,
}

struct Shared {
    project: Arc<Project>,
    seq: ItemId,
    provider: PoolProvider,
    plan: KeyPlan,
    owner_id: u64,
    owner: Arc<Owner>,
    gpu: bool,
    workers: usize,
    fps: f64,
    first_edge: u32,
    budget: usize,
    max_edge: AtomicU32,
    state: Mutex<State>,
    wake: Condvar,
    published: Published,
    #[cfg(feature = "test-hooks")]
    hooks: Arc<Hooks>,
}

/// Test probes (feature `test-hooks`).
#[cfg(feature = "test-hooks")]
#[derive(Default)]
pub struct Hooks {
    /// Frames rendered (not reused from the cache).
    pub renders: AtomicU64,
    /// Worker threads still running.
    pub live_workers: std::sync::atomic::AtomicUsize,
    /// Milliseconds added to every frame render (a slow device).
    pub delay_ms: AtomicU64,
}

/// A running streaming player. Dropping it stops it.
pub struct Player {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

// Task 2 keeps players in a process-wide map driven from host threads.
const _: fn() = || {
    fn shareable<T: Send + Sync>() {}
    shareable::<Player>();
};

static OWNERS: AtomicU64 = AtomicU64::new(1);

impl Workspace {
    /// Start a player for the active sequence of `revision` from `cfg.start_frame` (a start on or
    /// after the last frame plays from 0). Stops this workspace's earlier players.
    pub fn start_player(&mut self, revision: u64, cfg: PlayerConfig) -> Result<Player> {
        if revision != self.revision() {
            return Err("This project changed. Refresh it before playing.".into());
        }
        let seq = self
            .session
            .state
            .active_sequence
            .ok_or("Create or open a sequence first.")?;
        let project = self.session.project.clone();
        self.playback_cache
            .note_proxies(self.session.media.use_proxies());
        let plan = self
            .playback_cache
            .plan(&project, seq)
            .ok_or("Create or open a sequence first.")?;
        if plan.frames <= 0 {
            return Err("Add a clip to the timeline before playing.".into());
        }
        // Frames exist only at the scale steps: snap to the step at or below the request.
        let max_edge = SCALE_STEPS
            .into_iter()
            .find(|&s| s <= cfg.max_edge)
            .unwrap_or(SCALE_STEPS[SCALE_STEPS.len() - 1]);
        let (w, h) = plan.size(max_edge);
        filmcraft_engine::project::validate_frame_size(w, h)
            .map_err(|e| format!("Cannot play a {w}x{h} picture: {e}"))?;
        let last = plan.frames - 1;
        let start = if cfg.start_frame >= last {
            0
        } else {
            cfg.start_frame.max(0)
        };
        self.stop_players();
        let provider = self
            .session
            .media
            .provider(project.clone(), self.session.services.clone());
        let workers = std::thread::available_parallelism()
            .map(|n| n.get() / 2)
            .unwrap_or(1)
            .clamp(1, 3);
        let frames = plan.frames as usize;
        let fps = plan.rate.as_f64();
        let owner = Arc::new(Owner {
            clock: AtomicI64::new(start),
            cancel: Arc::new(AtomicBool::new(false)),
        });
        let owner_id = OWNERS.fetch_add(1, Ordering::Relaxed);
        playback_cache::register_owner(owner_id, &owner);
        self.players.push(Arc::downgrade(&owner));
        #[cfg(feature = "test-hooks")]
        let hooks = Arc::new(Hooks {
            delay_ms: AtomicU64::new(self.test_render_delay.as_millis() as u64),
            live_workers: workers.into(),
            ..Default::default()
        });
        let shared = Arc::new(Shared {
            project,
            seq,
            provider,
            plan,
            owner_id,
            owner,
            gpu: cfg.gpu,
            workers,
            fps,
            first_edge: max_edge,
            budget: self.playback_cache.budget(),
            max_edge: AtomicU32::new(max_edge),
            state: Mutex::new(State {
                phase: PlayState::Preparing,
                ready: vec![0; frames],
                in_flight: vec![false; frames],
                progress: 0.0,
                render_s: None,
                slow_since: None,
                budget_full: false,
                generation: playback_cache::generation(),
                error: None,
            }),
            wake: Condvar::new(),
            published: Published::default(),
            #[cfg(feature = "test-hooks")]
            hooks,
        });
        {
            let mut st = shared.lock();
            shared.evaluate(&mut st);
        }
        let mut threads = Vec::with_capacity(workers);
        for i in 0..workers {
            let worker = shared.clone();
            let thread = std::thread::Builder::new()
                .name(format!("senko-play-{i}"))
                .spawn(move || worker.work())
                .map_err(|e| e.to_string());
            match thread {
                Ok(t) => threads.push(t),
                Err(e) => {
                    #[cfg(feature = "test-hooks")]
                    shared
                        .hooks
                        .live_workers
                        .fetch_sub(workers - i, Ordering::Relaxed);
                    Player { shared, threads }.stop();
                    return Err(e);
                }
            }
        }
        Ok(Player { shared, threads })
    }
    /// Cancel every player this workspace started (their workers exit after the current frame).
    pub(crate) fn stop_players(&mut self) {
        for owner in self.players.drain(..).filter_map(|o| o.upgrade()) {
            owner.cancel.store(true, Ordering::Release);
        }
    }
    /// Contiguous ranges (inclusive) of the active sequence already rendered at `max_edge`.
    pub fn ready_ranges(&self, max_edge: u32) -> Vec<(i64, i64)> {
        self.playback_cache
            .note_proxies(self.session.media.use_proxies());
        match self.session.state.active_sequence {
            Some(seq) => self
                .playback_cache
                .ready_ranges(&self.session.project, seq, max_edge),
            None => Vec::new(),
        }
    }
    pub fn playback_cache(&self) -> &crate::playback_cache::PlaybackCache {
        &self.playback_cache
    }
    /// Test hook: every player started from now on adds `delay` to each frame render.
    #[cfg(feature = "test-hooks")]
    pub fn set_test_render_delay(&mut self, delay: Duration) {
        self.test_render_delay = delay;
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn last(&self) -> i64 {
        self.plan.frames - 1
    }
    fn clock(&self) -> i64 {
        self.owner.clock.load(Ordering::Acquire)
    }
    fn cancelled(&self) -> bool {
        self.owner.cancel.load(Ordering::Acquire)
    }
    fn rate(&self, st: &State) -> Option<f32> {
        st.render_s
            .map(|s| (self.workers as f64 / (s.max(1e-6) * self.fps)) as f32)
    }
    fn edge_bytes(&self, edge: u32) -> usize {
        self.plan.frame_bytes(edge).max(1)
    }
    /// Budget bytes for frames ahead of the clock, less one current-size frame per worker and the
    /// [`KEEP_BEHIND`](crate::playback_cache::KEEP_BEHIND) frames kept behind the clock (the cache
    /// does not evict them, so claiming their room would only make workers wait for it).
    fn usable(&self) -> usize {
        let held = self.workers + crate::playback_cache::KEEP_BEHIND as usize;
        self.budget
            .saturating_sub(held * self.edge_bytes(self.max_edge.load(Ordering::Relaxed)))
    }
    /// Ready frames in a row from `from`, and the bytes they hold (at whatever edge each is).
    fn ahead(&self, st: &State, from: i64) -> (i64, usize) {
        if from < 0 || from > self.last() {
            return (0, 0);
        }
        let mut bytes = 0;
        let n = st.ready[from as usize..]
            .iter()
            .take_while(|&&e| e != 0)
            .map(|&e| bytes += self.edge_bytes(e))
            .count();
        (n as i64, bytes)
    }
    /// Frames that must be ready ahead of `clock` before playing, given `ahead` ready frames
    /// holding `held` bytes. Capacity counts the bytes of what is held at every edge.
    fn required(&self, st: &State, clock: i64, ahead: i64, held: usize) -> i64 {
        let remaining = (self.last() - clock + 1).max(1);
        let edge = self.edge_bytes(self.max_edge.load(Ordering::Relaxed));
        let capacity = (ahead + (self.usable().saturating_sub(held) / edge) as i64).max(1);
        let mut need = ((START_AHEAD_S * self.fps).ceil() as i64).min(remaining);
        if let Some(rate) = self.rate(st).filter(|&r| r < 1.0) {
            let extra = (remaining as f64 * (1.0 - rate as f64)).ceil() as i64;
            need = need.max(extra.min(capacity));
        }
        let need = need.clamp(1, capacity);
        if st.budget_full && ahead > 0 {
            need.min(ahead)
        } else {
            need
        }
    }
    /// Forget ready marks for frames the cache no longer holds (after a clear).
    fn revalidate(&self, st: &mut State) {
        let generation = playback_cache::generation();
        if generation == st.generation {
            return;
        }
        st.generation = generation;
        let marked: Vec<usize> = (0..st.ready.len()).filter(|&f| st.ready[f] != 0).collect();
        let keys: Vec<_> = marked
            .iter()
            .map(|&f| self.plan.key(f as i64, st.ready[f]))
            .collect();
        for (f, present) in marked.into_iter().zip(playback_cache::present(&keys)) {
            if !present {
                st.ready[f] = 0;
            }
        }
    }
    /// Apply the start, stall, end and downscale rules for the current clock, then publish.
    fn evaluate(&self, st: &mut State) {
        self.revalidate(st);
        self.evaluate_marks(st);
    }
    /// `evaluate` without re-checking ready marks against the cache: never blocks or allocates
    /// (the clock path; workers re-check when woken).
    fn evaluate_marks(&self, st: &mut State) {
        let clock = self.clock();
        if playback_cache::generation() != st.generation {
            // A clear may have dropped frames these marks count. Until a worker re-checks them
            // (they are woken), report nothing ready rather than frames that may be gone.
            self.publish(st, clock, 0);
            return;
        }
        let (ahead, held) = self.ahead(st, clock);
        self.rules(st, clock, ahead, held);
        self.publish(st, clock, ahead);
    }
    fn rules(&self, st: &mut State, clock: i64, ahead: i64, held: usize) {
        if matches!(st.phase, PlayState::Failed | PlayState::Ended) {
            return;
        }
        if clock > self.last() {
            st.phase = PlayState::Ended;
            st.progress = 1.0;
            return;
        }
        if st.phase == PlayState::Playing && ahead == 0 {
            st.phase = PlayState::Stalled;
        }
        if st.phase == PlayState::Playing {
            st.progress = 1.0;
            st.slow_since = None;
            return;
        }
        let need = self.required(st, clock, ahead, held);
        st.progress = (ahead as f32 / need as f32).clamp(0.0, 1.0);
        if ahead >= need {
            st.phase = PlayState::Playing;
            st.progress = 1.0;
            st.slow_since = None;
            return;
        }
        match self.rate(st) {
            Some(rate) if rate < DOWNSCALE_RATE => {
                let since = *st.slow_since.get_or_insert_with(Instant::now);
                if since.elapsed().as_secs_f64() >= DOWNSCALE_AFTER_S {
                    let edge = self.max_edge.load(Ordering::Relaxed);
                    if let Some(&next) = SCALE_STEPS.iter().find(|&&s| s < edge) {
                        // The estimate stays as measured (decode cost often ignores output size);
                        // frames at the new edge blend in as they come.
                        self.max_edge.store(next, Ordering::Relaxed);
                    }
                    st.slow_since = None;
                }
            }
            _ => st.slow_since = None,
        }
    }
    /// Publish the status snapshot. Only called under the state lock (one writer).
    fn publish(&self, st: &State, clock: i64, ahead: i64) {
        let p = &self.published;
        let seq = p.seq.load(Ordering::Relaxed);
        p.seq.store(seq.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        p.state.store(st.phase as u32, Ordering::Relaxed);
        p.progress.store(st.progress.to_bits(), Ordering::Relaxed);
        p.ready_from.store(clock, Ordering::Relaxed);
        p.ready_to.store(clock + ahead - 1, Ordering::Relaxed);
        p.clock.store(clock, Ordering::Relaxed);
        p.rate
            .store(self.rate(st).unwrap_or(0.0).to_bits(), Ordering::Relaxed);
        p.edge
            .store(self.max_edge.load(Ordering::Relaxed), Ordering::Relaxed);
        p.seq.store(seq.wrapping_add(2), Ordering::Release);
    }
    fn read_published(&self) -> SvPlayStatus {
        let p = &self.published;
        let mut out = SvPlayStatus::default();
        for _ in 0..64 {
            let before = p.seq.load(Ordering::Acquire);
            let edge = p.edge.load(Ordering::Relaxed);
            let (width, height) = self.plan.size(edge);
            out = SvPlayStatus {
                state: p.state.load(Ordering::Relaxed),
                progress: f32::from_bits(p.progress.load(Ordering::Relaxed)),
                ready_from: p.ready_from.load(Ordering::Relaxed),
                ready_to: p.ready_to.load(Ordering::Relaxed),
                clock_frame: p.clock.load(Ordering::Relaxed),
                render_rate: f32::from_bits(p.rate.load(Ordering::Relaxed)),
                width,
                height,
                max_edge: edge,
            };
            fence(Ordering::Acquire);
            if before.is_multiple_of(2) && p.seq.load(Ordering::Relaxed) == before {
                break;
            }
            std::hint::spin_loop();
        }
        out
    }
    /// Claim the next frame to render: the first one from the clock that is neither ready nor in
    /// flight, while the frames from the clock up to it fit the budget.
    fn claim(&self, st: &State) -> Option<i64> {
        let clock = self.clock().max(0);
        let usable = self.usable();
        let current = self.edge_bytes(self.max_edge.load(Ordering::Relaxed));
        let mut bytes = 0;
        for f in clock..self.plan.frames {
            let edge = st.ready[f as usize];
            bytes += if edge == 0 {
                current
            } else {
                self.edge_bytes(edge)
            };
            if bytes > usable && f > clock {
                return None;
            }
            if edge == 0 && !st.in_flight[f as usize] {
                return Some(f);
            }
        }
        None
    }
    fn work(self: Arc<Self>) {
        #[cfg(feature = "test-hooks")]
        struct Exit(Arc<Hooks>);
        #[cfg(feature = "test-hooks")]
        impl Drop for Exit {
            fn drop(&mut self) {
                self.0.live_workers.fetch_sub(1, Ordering::Relaxed);
            }
        }
        #[cfg(feature = "test-hooks")]
        let _exit = Exit(self.hooks.clone());
        let mut gpu = None;
        let mut tried_gpu = false;
        while !self.cancelled() {
            let frame = {
                let mut st = self.lock();
                self.evaluate(&mut st);
                if matches!(st.phase, PlayState::Ended | PlayState::Failed) {
                    return;
                }
                match self.claim(&st) {
                    Some(f) => {
                        st.in_flight[f as usize] = true;
                        f
                    }
                    None => {
                        let _ = self
                            .wake
                            .wait_timeout(st, Duration::from_millis(20))
                            .unwrap_or_else(|e| e.into_inner());
                        continue;
                    }
                }
            };
            let edge = self.max_edge.load(Ordering::Relaxed);
            let key = self.plan.key(frame, edge);
            if let Some(generation) = playback_cache::claim(&key, self.owner_id, frame) {
                self.finish(frame, edge, generation, None);
                continue;
            }
            if self.gpu && !tried_gpu {
                tried_gpu = true;
                gpu = filmcraft_gpu::ExportRenderer::new();
            }
            let started = Instant::now();
            let result = catch_unwind(AssertUnwindSafe(|| self.render(frame, edge, &mut gpu)));
            let elapsed = started.elapsed().as_secs_f64();
            if self.cancelled() {
                return;
            }
            let mut image = match result {
                Ok(image) => image,
                Err(panic) => {
                    let message = panic
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "The frame could not be rendered.".into());
                    let mut st = self.lock();
                    st.in_flight[frame as usize] = false;
                    st.phase = PlayState::Failed;
                    st.error = Some(message);
                    self.evaluate(&mut st);
                    self.wake.notify_all();
                    return;
                }
            };
            #[cfg(feature = "test-hooks")]
            self.hooks.renders.fetch_add(1, Ordering::Relaxed);
            let mut evicted = Vec::new();
            let mut generation;
            loop {
                let inserted = playback_cache::insert(key.clone(), image, self.owner_id, frame);
                evicted.extend(inserted.evicted);
                generation = inserted.generation;
                let Some(back) = inserted.back else {
                    break;
                };
                image = back;
                // Nothing evictable: what is ready ahead is all the budget holds.
                let mut st = self.lock();
                if !st.budget_full {
                    st.budget_full = true;
                    self.evaluate(&mut st);
                }
                let _ = self
                    .wake
                    .wait_timeout(st, Duration::from_millis(20))
                    .unwrap_or_else(|e| e.into_inner());
                if self.cancelled() {
                    return;
                }
            }
            if self.cancelled() {
                return;
            }
            let evicted: Vec<(i64, u32)> = evicted
                .iter()
                .flat_map(|k| {
                    self.plan
                        .frames_for(k)
                        .into_iter()
                        .map(move |f| (f, k.edge()))
                })
                .collect();
            self.finish(frame, edge, generation, Some((elapsed, evicted)));
        }
    }
    /// Record a frame stored (or found) in the cache at `generation`.
    fn finish(
        &self,
        frame: i64,
        edge: u32,
        generation: u64,
        rendered: Option<(f64, Vec<(i64, u32)>)>,
    ) {
        let mut st = self.lock();
        st.in_flight[frame as usize] = false;
        // Ready marks are checked against the cache once per generation: a frame stored before a
        // clear this player has already accounted for may be gone, so it is not marked.
        self.revalidate(&mut st);
        if generation == st.generation {
            st.ready[frame as usize] = edge;
        }
        if let Some((seconds, evicted)) = rendered {
            st.budget_full = false;
            for (f, evicted_edge) in evicted {
                if let Some(r) = st.ready.get_mut(f as usize)
                    && *r == evicted_edge
                {
                    *r = 0;
                }
            }
            // Frames rendered at an earlier long edge don't describe the current cost.
            if edge == self.max_edge.load(Ordering::Relaxed) {
                st.render_s = Some(match st.render_s {
                    Some(s) => s * 0.7 + seconds * 0.3,
                    None => seconds,
                });
            }
        }
        self.evaluate(&mut st);
        drop(st);
        self.wake.notify_all();
    }
    fn render(
        &self,
        frame: i64,
        edge: u32,
        gpu: &mut Option<filmcraft_gpu::ExportRenderer>,
    ) -> Frame {
        let rate = self.plan.rate;
        let time = rate.tick_of(frame);
        // Frames before the clock are late: decoders may skip pictures only they need.
        let margin = Tick((time.0 - rate.tick_of(self.clock()).0).max(0));
        let seq = self
            .project
            .sequence(self.seq)
            .expect("the snapshot holds its sequence");
        let opts = RenderOptions {
            scale: scale_for(seq.settings.width, seq.settings.height, edge),
            captions: true,
            ..Default::default()
        };
        let image = filmcraft_media::cancel::with_cancel(&self.owner.cancel, || {
            filmcraft_media::cancel::with_catch_up(Some(margin), || {
                gpu.as_mut()
                    .and_then(|r| r.render(&self.project, self.seq, time, opts, &self.provider))
                    .unwrap_or_else(|| {
                        filmcraft_engine::render::render_sequence(
                            &self.project,
                            self.seq,
                            time,
                            opts,
                            &self.provider,
                        )
                    })
            })
        });
        #[cfg(feature = "test-hooks")]
        {
            let delay = self.hooks.delay_ms.load(Ordering::Relaxed);
            let until = Instant::now() + Duration::from_millis(delay);
            while Instant::now() < until && !self.cancelled() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        Frame {
            width: image.w as u32,
            height: image.h as u32,
            data: image.over_black_rgba8().into(),
        }
    }
}

impl Player {
    /// The last published status. Lock-free; safe on a real-time thread.
    pub fn status(&self) -> SvPlayStatus {
        self.shared.read_published()
    }
    /// Move the playback clock (Task 2's audio output drives it). Never blocks: the state rules
    /// run now when the state lock is free, else on a worker's next pass (they are woken).
    pub fn advance_clock_to(&self, frame: i64) {
        let s = &self.shared;
        s.owner.clock.store(frame.max(0), Ordering::Release);
        playback_cache::no_block(|| {
            if let Ok(mut st) = s.state.try_lock() {
                s.evaluate_marks(&mut st);
            }
        });
        s.wake.notify_all();
    }
    /// Copy frame `frame` (opaque RGBA8) into `out`; its size, or None when it isn't ready (or
    /// `out` is too small). Hosts keep showing the last frame they got. Display thread only.
    pub fn frame_at(&self, frame: i64, out: &mut [u8]) -> Option<(u32, u32)> {
        match self.copy_frame(frame, out) {
            FrameCopy::Copied(w, h) => Some((w, h)),
            _ => None,
        }
    }
    /// `frame_at` that tells a frame that isn't ready from an `out` too small for it.
    pub fn copy_frame(&self, frame: i64, out: &mut [u8]) -> FrameCopy {
        let s = &self.shared;
        if frame < 0 || frame > s.last() {
            return FrameCopy::Missing;
        }
        let current = s.max_edge.load(Ordering::Relaxed);
        let mut tried = [0u32; 5];
        // Never larger than the start edge: hosts size their buffer from the start reply.
        let found = [current, s.first_edge]
            .into_iter()
            .chain(SCALE_STEPS)
            .enumerate()
            .find_map(|(i, edge)| {
                if edge > s.first_edge || tried[..i].contains(&edge) {
                    return None;
                }
                tried[i] = edge;
                playback_cache::get(&s.plan.key(frame, edge))
            });
        let Some(found) = found else {
            return FrameCopy::Missing;
        };
        let bytes = &found.data[..];
        match out.get_mut(..bytes.len()) {
            Some(out) => {
                out.copy_from_slice(bytes);
                FrameCopy::Copied(found.width, found.height)
            }
            None => FrameCopy::TooSmall(found.width, found.height),
        }
    }
    /// The playback clock (the frame on screen while playing).
    pub fn clock(&self) -> i64 {
        self.shared.clock()
    }
    /// Stopped, replaced by a newer player of its workspace, or its workspace closed.
    pub fn is_cancelled(&self) -> bool {
        self.shared.cancelled()
    }
    /// Cancel without waiting for the workers (`stop`/drop still collects them).
    pub(crate) fn cancel(&self) {
        self.shared.owner.cancel.store(true, Ordering::Release);
        self.shared.wake.notify_all();
    }
    /// What the audio mixer needs from the snapshot.
    pub(crate) fn mix_source(&self) -> MixSource {
        MixSource(self.shared.clone())
    }
    /// Why the player failed, when it did.
    pub fn error(&self) -> Option<String> {
        self.shared.lock().error.clone()
    }
    /// Stop rendering. Returns promptly: workers still inside a frame finish it on their own and
    /// discard it.
    pub fn stop(mut self) {
        self.halt();
    }
    fn halt(&mut self) {
        self.shared.owner.cancel.store(true, Ordering::Release);
        self.shared.wake.notify_all();
        let deadline = Instant::now() + STOP_WAIT;
        while self.threads.iter().any(|t| !t.is_finished()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        for thread in self.threads.drain(..) {
            if thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
    /// Test probes: render count, live workers, render delay.
    #[cfg(feature = "test-hooks")]
    pub fn hooks(&self) -> Arc<Hooks> {
        self.shared.hooks.clone()
    }
}

/// Result of [`Player::copy_frame`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FrameCopy {
    Copied(u32, u32),
    /// Not ready (or outside the sequence).
    Missing,
    /// Ready, but needs `w × h × 4` bytes.
    TooSmall(u32, u32),
}

/// The player's snapshot, for the audio mix thread.
pub(crate) struct MixSource(Arc<Shared>);

impl MixSource {
    pub(crate) fn sample_rate(&self) -> u32 {
        self.0
            .project
            .sequence(self.0.seq)
            .map(|s| s.settings.sample_rate)
            .unwrap_or(48_000)
            .max(1)
    }
    pub(crate) fn rate(&self) -> filmcraft_engine::time::FrameRate {
        self.0.plan.rate
    }
    pub(crate) fn frames(&self) -> i64 {
        self.0.plan.frames
    }
    pub(crate) fn cancelled(&self) -> bool {
        self.0.cancelled()
    }
    /// Stereo mix of `frames` samples from sample `start` (sequence rate), one Vec per channel.
    pub(crate) fn mix(&self, start: i64, frames: usize) -> Vec<Vec<f32>> {
        let seq = self
            .0
            .project
            .sequence(self.0.seq)
            .expect("the snapshot holds its sequence");
        filmcraft_engine::render::audio::mix_sequence(
            &self.0.project,
            seq,
            start,
            frames,
            &self.0.provider,
        )
        .channels
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.halt();
    }
}
