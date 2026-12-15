use senko_videos::{
    playback_cache::{FRAME_BUDGET_BYTES, playback_cache_bytes},
    player::{PlayState, Player, PlayerConfig, SvPlayStatus},
    workspace::Workspace,
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::atomic::Ordering,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(std::env::temp_dir().join(format!(
            "senko-player-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )))
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const FPS: i64 = 24;

/// Tests that touch process-wide state (clearing every cached frame, counting players in the C
/// ABI table) take this exclusively; the others share it, so plain parallel `cargo test` works.
static GLOBAL: std::sync::RwLock<()> = std::sync::RwLock::new(());

fn shared() -> std::sync::RwLockReadGuard<'static, ()> {
    GLOBAL.read().unwrap_or_else(|e| e.into_inner())
}

fn exclusive() -> std::sync::RwLockWriteGuard<'static, ()> {
    GLOBAL.write().unwrap_or_else(|e| e.into_inner())
}

fn edit(w: &mut Workspace, id: &str, params: Value) -> Value {
    w.execute(w.revision(), id, params).unwrap()
}

fn matte(w: &mut Workspace, color: &str, seconds: i64, at_frame: i64) -> Value {
    let item = edit(
        w,
        "file.newColorMatte",
        json!({"color":color,"seconds":seconds}),
    )["output"]["item"]
        .clone();
    let time = 254_016_000_000i64 * at_frame / FPS;
    edit(
        w,
        "timeline.place",
        json!({"item":item,"track":"V1","time":time,"audio":false}),
    );
    item
}

fn clip_ids(w: &mut Workspace) -> Vec<Value> {
    w.inspect().unwrap()["sequence"]["video"][0]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["clip"].clone())
        .collect()
}

/// Two 2 s mattes (A at 0, B at 48) with a 12-frame cross dissolve at the cut and a 2 s title
/// over A: segments [0,42) A+title, [42,48) dissolve+title, [48,54) dissolve, [54,96) B.
fn project(folder: &Folder, width: u32, height: u32) -> Workspace {
    let mut w = Workspace::open(
        &folder.0,
        Some(&json!({"name":"Player test","width":width,"height":height,"fps":FPS,"video":2,"audio":1})),
    )
    .unwrap();
    matte(&mut w, "#c03020", 2, 0);
    matte(&mut w, "#2040c0", 2, 48);
    let clips = clip_ids(&mut w);
    edit(
        &mut w,
        "sequence.applyVideoTransition",
        json!({"clip":clips[1],"effect":"cross_dissolve","frames":12,"edge":"in"}),
    );
    edit(&mut w, "playhead.set", json!({"time":0}));
    edit(
        &mut w,
        "graphics.newText",
        json!({"text":"Senko","size":18,"seconds":2,"position":[width/2,height/2]}),
    );
    w
}

fn long_project(folder: &Folder, width: u32, height: u32, seconds: i64) -> Workspace {
    let mut w = Workspace::open(
        &folder.0,
        Some(&json!({"name":"Player long","width":width,"height":height,"fps":FPS,"video":1,"audio":1})),
    )
    .unwrap();
    matte(&mut w, "#30a050", seconds, 0);
    w
}

fn start(w: &mut Workspace, start_frame: i64) -> Player {
    let revision = w.revision();
    w.start_player(
        revision,
        PlayerConfig {
            start_frame,
            max_edge: 640,
            gpu: false,
        },
    )
    .unwrap()
}

fn wait(player: &Player, what: &str, mut done: impl FnMut(&SvPlayStatus) -> bool) -> SvPlayStatus {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let status = player.status();
        if done(&status) {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}: {status:?} {:?}",
            player.error()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn state(s: &SvPlayStatus) -> u32 {
    s.state
}

fn set_delay(player: &Player, ms: u64) {
    player.hooks().delay_ms.store(ms, Ordering::Relaxed);
}

fn until(what: &str, limit: Duration, mut done: impl FnMut() -> bool) -> Duration {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < limit, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
    started.elapsed()
}

fn png(path: &std::path::Path, rgb: [u8; 3]) {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 64, 36);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let pixels: Vec<u8> = (0..64 * 36).flat_map(|_| rgb).collect();
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn starts_preparing_then_playing() {
    let _global = shared();
    let folder = Folder::new();
    let mut w = project(&folder, 320, 180);
    let started = Instant::now();
    let player = start(&mut w, 0);
    let first = player.status();
    assert_eq!(state(&first), PlayState::Preparing as u32);
    assert!(first.progress < 1.0);
    assert_eq!((first.width, first.height, first.max_edge), (320, 180, 640));
    let playing = wait(&player, "Playing", |s| s.state == PlayState::Playing as u32);
    assert_eq!(playing.progress, 1.0);
    assert_eq!(playing.ready_from, 0);
    assert!(playing.ready_to - playing.ready_from + 1 >= FPS);
    assert!(playing.render_rate > 0.0);
    eprintln!(
        "320x180@24 title+dissolve: Playing after {:?}, render rate {:.2}x",
        started.elapsed(),
        playing.render_rate
    );
    player.stop();
}

#[test]
fn start_at_end_restarts_from_zero() {
    let _global = shared();
    let folder = Folder::new();
    let mut w = project(&folder, 320, 180);
    let player = start(&mut w, 95);
    assert_eq!(player.status().clock_frame, 0);
    player.stop();
    let player = start(&mut w, 400);
    assert_eq!(player.status().clock_frame, 0);
    player.stop();
    let player = start(&mut w, 30);
    assert_eq!(player.status().clock_frame, 30);
    player.stop();
}

#[test]
fn frame_at_matches_preview() {
    let _global = shared();
    let folder = Folder::new();
    let mut w = project(&folder, 320, 180);
    let player = start(&mut w, 0);
    // A title frame, the dissolve under the title, the dissolve alone and B.
    let frames = [10, 45, 50, 70];
    wait(&player, "frames ready", |s| s.ready_to >= 70);
    let mut out = vec![0u8; 320 * 180 * 4];
    for n in frames {
        let (width, height) = player.frame_at(n, &mut out).expect("ready frame");
        assert_eq!((width, height), (320, 180));
        let png = w.preview_size(n, 640).unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(png))
            .read_info()
            .unwrap();
        let mut expected = vec![0u8; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut expected).unwrap();
        assert_eq!((info.width, info.height), (320, 180));
        let worst = out
            .iter()
            .zip(&expected)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(worst <= 2, "frame {n} differs by {worst}");
    }
    assert!(player.frame_at(70, &mut [0u8; 16]).is_none());
    player.stop();
}

#[test]
fn stall_when_clock_outruns_render() {
    let _global = shared();
    let folder = Folder::new();
    let mut w = long_project(&folder, 320, 180, 30);
    w.set_test_render_delay(Duration::from_millis(40));
    let player = start(&mut w, 0);
    wait(&player, "Playing", |s| s.state == PlayState::Playing as u32);
    set_delay(&player, 400);
    // Let frames started under the short delay land.
    std::thread::sleep(Duration::from_millis(300));
    let mut target = 0;
    for _ in 0..10 {
        target = player.status().ready_to + 1;
        player.advance_clock_to(target);
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline && player.status().state != PlayState::Stalled as u32 {
            std::thread::sleep(Duration::from_millis(2));
        }
        if player.status().state == PlayState::Stalled as u32 {
            break;
        }
    }
    let stalled = player.status();
    assert_eq!(stalled.state, PlayState::Stalled as u32, "{stalled:?}");
    assert_eq!(stalled.clock_frame, target);
    assert!(stalled.progress < 1.0);
    set_delay(&player, 0);
    let resumed = wait(&player, "Playing again", |s| {
        s.state == PlayState::Playing as u32
    });
    assert_eq!(resumed.ready_from, target);
    assert!(resumed.ready_to - resumed.ready_from + 1 >= FPS);
    player.advance_clock_to(30 * FPS);
    wait(&player, "Ended", |s| s.state == PlayState::Ended as u32);
    player.stop();
}

#[test]
fn reuses_frames_across_edits_with_unchanged_segments() {
    let _global = shared();
    let folder = Folder::new();
    let mut w = project(&folder, 320, 180);
    let player = start(&mut w, 0);
    wait(&player, "whole sequence", |s| s.ready_to >= 95);
    assert!(player.hooks().renders.load(Ordering::Relaxed) > 0);
    player.stop();
    assert_eq!(w.ready_ranges(640), vec![(0, 95)]);
    let clips = clip_ids(&mut w);
    edit(
        &mut w,
        "effects.setParam",
        json!({"clip":clips[1],"effect":"opacity","param":"opacity","value":50}),
    );
    // Only segment A (title over matte A, frames 0..42) is unchanged.
    assert_eq!(w.ready_ranges(640), vec![(0, 41)]);
    // Any render now takes 2 s: segment A can only come ready that fast by reuse.
    w.set_test_render_delay(Duration::from_secs(2));
    let player = start(&mut w, 0);
    let ready = wait(&player, "segment A", |s| s.ready_to >= 41);
    assert_eq!(player.hooks().renders.load(Ordering::Relaxed), 0);
    assert_eq!(ready.state, PlayState::Playing as u32);
    set_delay(&player, 0);
    wait(&player, "whole sequence", |s| s.ready_to >= 95);
    assert!(player.hooks().renders.load(Ordering::Relaxed) >= 54);
    player.stop();
}

#[test]
fn media_going_offline_invalidates_frames() {
    let _global = shared();
    let folder = Folder::new();
    let mut w = Workspace::open(
        &folder.0,
        Some(&json!({"name":"Offline","width":320,"height":180,"fps":FPS,"video":1,"audio":1})),
    )
    .unwrap();
    let file = folder.0.join("assets/red.png");
    png(&file, [220, 20, 20]);
    let item = w.import(w.revision(), "red.png").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"V1","time":0,"audio":false}),
    );
    let player = start(&mut w, 0);
    wait(&player, "Playing", |s| s.state == PlayState::Playing as u32);
    player.stop();
    let ready = w.ready_ranges(640);
    assert!(!ready.is_empty());
    // An offline check that finds nothing new keeps the frames.
    w.host(w.revision(), &json!({"op":"offline"})).unwrap();
    assert_eq!(w.ready_ranges(640), ready);
    // The file goes missing: the project (and its segment hashes) don't change, the media state
    // does, so earlier frames no longer count.
    std::fs::remove_file(&file).unwrap();
    w.host(w.revision(), &json!({"op":"offline"})).unwrap();
    assert!(
        w.ready_ranges(640).is_empty(),
        "frames survived media going offline"
    );
}

#[test]
fn downscales_when_slow() {
    let _global = shared();
    let folder = Folder::new();
    let mut w = long_project(&folder, 1280, 720, 30);
    w.set_test_render_delay(Duration::from_millis(300));
    let player = start(&mut w, 0);
    let first = player.status();
    assert_eq!((first.width, first.height, first.max_edge), (640, 360, 640));
    let lowered = wait(&player, "a lower long edge", |s| s.max_edge != 640);
    assert_eq!(lowered.max_edge, 480);
    assert_eq!((lowered.width, lowered.height), (480, 270));
    assert_ne!(lowered.state, PlayState::Playing as u32);
    set_delay(&player, 0);
    wait(&player, "Playing", |s| s.state == PlayState::Playing as u32);
    // Frames after the step are smaller, and it never steps back up within a player.
    let later = wait(&player, "later frames", |s| s.ready_to >= 100);
    assert!(later.max_edge <= 480);
    let mut out = vec![0u8; 640 * 360 * 4];
    let size = player.frame_at(later.ready_to, &mut out).unwrap();
    assert!(size.0 <= 480);
    player.stop();
}

#[test]
fn stays_slow_after_downscale_and_still_plays() {
    let _global = shared();
    let folder = Folder::new();
    // Square frames are the largest per long edge: 640x640 is 1.6 MB.
    let mut w = long_project(&folder, 1080, 1080, 60);
    let budget = 64 << 20;
    w.playback_cache().set_test_budget(budget);
    w.set_test_render_delay(Duration::from_millis(250));
    let player = start(&mut w, 0);
    let lowered = wait(&player, "a lower long edge", |s| s.max_edge != 640);
    assert_ne!(lowered.state, PlayState::Playing as u32);
    // Still slower than real time at the lower edge, with 640 frames holding part of the budget.
    let playing = wait(&player, "Playing", |s| s.state == PlayState::Playing as u32);
    assert!(playing.max_edge < 640);
    assert!(
        playing.render_rate > 0.0 && playing.render_rate < 1.0,
        "{playing:?}"
    );
    assert!(playing.ready_to - playing.ready_from + 1 >= FPS);
    assert!(w.playback_cache().bytes() <= budget);
    player.stop();
}

#[test]
fn stop_cancels_promptly() {
    let _global = shared();
    let folder = Folder::new();
    let mut w = long_project(&folder, 640, 360, 10);
    // Far above stop's 150 ms grace: only a cancel-aware delay lets workers exit in time.
    w.set_test_render_delay(Duration::from_secs(5));
    let player = start(&mut w, 0);
    let hooks = player.hooks();
    std::thread::sleep(Duration::from_millis(200));
    assert!(hooks.live_workers.load(Ordering::Relaxed) > 0);
    let held = w.playback_cache().len();
    let started = Instant::now();
    player.stop();
    let took = started.elapsed();
    assert!(took < Duration::from_millis(200), "stop took {took:?}");
    // Well under the 5 s delay: the workers saw the cancel.
    until("workers to exit", Duration::from_secs(3), || {
        hooks.live_workers.load(Ordering::Relaxed) == 0
    });
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        w.playback_cache().len(),
        held,
        "a stopped player stored frames"
    );
    assert_eq!(hooks.renders.load(Ordering::Relaxed), 0);
}

#[test]
fn a_new_player_or_closing_stops_the_old_ones() {
    let _global = shared();
    let folder = Folder::new();
    let mut w = long_project(&folder, 320, 180, 30);
    w.set_test_render_delay(Duration::from_secs(5));
    let first = start(&mut w, 0);
    let first_hooks = first.hooks();
    let second = start(&mut w, 0);
    let second_hooks = second.hooks();
    until("the first player's workers", Duration::from_secs(3), || {
        first_hooks.live_workers.load(Ordering::Relaxed) == 0
    });
    assert!(second_hooks.live_workers.load(Ordering::Relaxed) > 0);
    drop(w);
    until(
        "the second player's workers",
        Duration::from_secs(1),
        || second_hooks.live_workers.load(Ordering::Relaxed) == 0,
    );
    drop((first, second));
}

#[test]
fn budget_evicts_behind_clock() {
    let _global = exclusive();
    let folder = Folder::new();
    // 640x360 RGBA frames; a 32 MiB workspace budget holds about 36 of the 288.
    let mut w = long_project(&folder, 1920, 1080, 12);
    let budget = 32 << 20;
    w.playback_cache().set_test_budget(budget);
    let frame_bytes = 640 * 360 * 4;
    // Less the frames kept behind the clock (and one per worker, up to 3).
    let keep = senko_videos::playback_cache::KEEP_BEHIND;
    let capacity = (budget / frame_bytes) as i64 - keep;
    let player = start(&mut w, 0);
    wait(&player, "Playing", |s| s.state == PlayState::Playing as u32);
    let filled = wait(&player, "a full budget", |s| s.ready_to + 1 >= capacity - 3);
    assert!(
        filled.ready_to < 287,
        "rendered past the budget: {filled:?}"
    );
    assert!(w.playback_cache().bytes() <= budget);
    let mut clock = 0;
    while clock < 287 {
        let status = player.status();
        assert!(w.playback_cache().bytes() <= budget);
        assert!(playback_cache_bytes() <= FRAME_BUDGET_BYTES);
        if status.ready_to > clock {
            clock += 1;
            player.advance_clock_to(clock);
        } else {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    let end = wait(&player, "the last frame", |s| s.ready_to >= 287);
    assert_eq!(end.clock_frame, 287);
    assert!(w.playback_cache().bytes() <= budget);
    let mut out = vec![0u8; frame_bytes];
    assert!(player.frame_at(287, &mut out).is_some());
    // The frames just behind the clock stay for the display, which shows the one being heard.
    for frame in 287 - keep..287 {
        assert!(
            player.frame_at(frame, &mut out).is_some(),
            "frame {frame} behind the clock"
        );
    }
    // The oldest frames, far behind the clock, went first.
    assert!(player.frame_at(0, &mut out).is_none());
    player.stop();
    senko_videos::playback_cache::playback_cache_clear_all();
    assert_eq!(w.playback_cache().bytes(), 0);
}

#[test]
fn ready_marks_follow_a_clear_without_blocking_the_clock() {
    let _global = shared();
    let folder = Folder::new();
    let mut w = long_project(&folder, 320, 180, 10);
    let player = start(&mut w, 0);
    let playing = wait(&player, "Playing", |s| s.state == PlayState::Playing as u32);
    // Frames behind the clock and some ahead of it go away.
    w.playback_cache().clear();
    // The clock path must not take the cache lock to re-check marks (a debug assertion fires on
    // this thread if it does); the woken workers do it.
    for frame in 1..=4 {
        player.advance_clock_to(playing.ready_from + frame);
    }
    let clock = playing.ready_from + 4;
    let hooks = player.hooks();
    // Frames rendered again after the clear, so the published span comes from re-checked marks.
    let ready = wait(&player, "a span the cache really holds", |s| {
        s.state == PlayState::Playing as u32
            && s.ready_from == clock
            && s.ready_to - s.ready_from + 1 >= FPS
            && hooks.renders.load(Ordering::Relaxed) > playing.ready_to as u64
    });
    assert_eq!(ready.ready_from, clock);
    let mut out = vec![0u8; 320 * 180 * 4];
    for f in ready.ready_from..=ready.ready_to {
        assert!(
            player.frame_at(f, &mut out).is_some(),
            "frame {f} marked ready but not cached"
        );
    }
    assert!(player.hooks().renders.load(Ordering::Relaxed) > playing.ready_to as u64);
    player.stop();
}

// ---- Audio, clock and the C ABI (player_audio) ----

use senko_videos::player_audio::{
    self, SV_PLAY_BAD_BUFFER, buffered_frames, played_frames, set_render_delay, sv_play_audio,
    sv_play_clear_cache, sv_play_status, sv_play_stop, sv_play_video, sv_play_video_at,
};

static SESSIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 40);

fn session() -> u64 {
    SESSIONS.fetch_add(1, Ordering::Relaxed)
}

fn play(w: &mut Workspace, session: u64, frame: i64) -> (u64, Value) {
    play_at(w, session, frame, 640)
}

fn play_at(w: &mut Workspace, session: u64, frame: i64, edge: u32) -> (u64, Value) {
    let revision = w.revision();
    let reply = player_audio::start(
        w,
        session,
        revision,
        &json!({"frame":frame,"maxEdge":edge,"gpu":false}),
    )
    .unwrap();
    (reply["player"].as_u64().unwrap(), reply)
}

fn c_status(id: u64) -> Option<SvPlayStatus> {
    let mut status = SvPlayStatus::default();
    (unsafe { sv_play_status(id, &mut status) } == 0).then_some(status)
}

fn c_wait(id: u64, what: &str, mut done: impl FnMut(&SvPlayStatus) -> bool) -> SvPlayStatus {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let status = c_status(id).unwrap_or_else(|| panic!("player {id} is gone ({what})"));
        if done(&status) {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}: {status:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn pull(id: u64, frames: usize) -> (u32, Vec<f32>) {
    let mut out = vec![f32::NAN; frames * 2];
    let written = unsafe { sv_play_audio(id, out.as_mut_ptr(), frames as u32) };
    (written, out)
}

fn playing(s: &SvPlayStatus) -> bool {
    s.state == PlayState::Playing as u32
}

fn tone() -> Vec<u8> {
    tone_seconds(1)
}

/// A 440 Hz mono WAV at 8 kHz.
fn tone_seconds(seconds: u32) -> Vec<u8> {
    let samples = 8000 * seconds;
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + samples * 2).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&8000u32.to_le_bytes());
    b.extend_from_slice(&16000u32.to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(samples * 2).to_le_bytes());
    for i in 0..samples {
        let sample = (16000.0 * (i as f64 * 440.0 / 8000.0 * std::f64::consts::TAU).sin()) as i16;
        b.extend_from_slice(&sample.to_le_bytes());
    }
    b
}

#[test]
fn plays_video_only_sequence_at_real_speed() {
    let _global = exclusive();
    let folder = Folder::new();
    let mut w = long_project(&folder, 320, 180, 10);
    let (id, reply) = play(&mut w, session(), 12);
    assert_eq!(reply["channels"], 2);
    assert_eq!(reply["rateNum"], FPS);
    assert_eq!(reply["rateDen"], 1);
    assert_eq!(reply["startFrame"], 12);
    let rate = reply["sampleRate"].as_u64().unwrap() as usize;
    assert_eq!(rate, 48_000);
    c_wait(id, "Playing", playing);
    until("the first mixed block", Duration::from_secs(10), || {
        buffered_frames(id) >= 1024
    });
    let mut remaining = rate;
    while remaining > 0 {
        c_wait(id, "Playing", playing);
        let n = remaining.min(1024);
        let (written, out) = pull(id, n);
        assert_eq!(written as usize, n);
        assert!(out.iter().all(|&s| s == 0.0), "a video-only mix is silent");
        remaining -= n;
    }
    let status = c_status(id).unwrap();
    let advanced = status.clock_frame - 12;
    assert!(
        (FPS - 1..=FPS + 1).contains(&advanced),
        "one second of audio moved the clock {advanced} frames"
    );
    sv_play_stop(id);
}

#[test]
fn audio_matches_mix_sequence() {
    let _global = exclusive();
    let folder = Folder::new();
    let mut w = Workspace::open(
        &folder.0,
        Some(
            &json!({"name":"Player audio","width":320,"height":180,"fps":FPS,"video":1,"audio":1}),
        ),
    )
    .unwrap();
    matte(&mut w, "#30a050", 4, 0);
    std::fs::write(folder.0.join("assets/tone.wav"), tone()).unwrap();
    let item = w.import(w.revision(), "tone.wav").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"A1","time":0,"video":false}),
    );
    let (id, reply) = play(&mut w, session(), 5);
    let rate = reply["sampleRate"].as_i64().unwrap();
    let start_sample = 5 * rate / FPS;
    c_wait(id, "Playing", playing);
    until("the first mixed block", Duration::from_secs(10), || {
        buffered_frames(id) >= 1024
    });
    let (written, out) = pull(id, 1024);
    assert_eq!(written, 1024);
    let expected = w.test_mix(start_sample, 1024);
    assert_eq!(expected.len(), 2);
    let mut peak = 0f32;
    for frame in 0..1024 {
        for channel in 0..2 {
            let (got, want) = (out[frame * 2 + channel], expected[channel][frame]);
            assert!(
                (got - want).abs() <= 1e-4,
                "frame {frame} channel {channel}: {got} vs {want}"
            );
            peak = peak.max(got.abs());
        }
    }
    assert!(peak > 0.1, "the tone is audible (peak {peak})");
    sv_play_stop(id);
}

#[test]
fn audio_never_blocks() {
    let _global = exclusive();
    // Wall-clock bounds that a loaded CI host can still meet (one preemption is not a block): a
    // pull that waited on a frame render would take 100 ms or more.
    let check = |what: &str, mut took: Vec<Duration>| {
        took.sort();
        let p99 = took[(took.len() * 99 / 100).min(took.len() - 1)];
        let max = took[took.len() - 1];
        assert!(
            p99 <= Duration::from_millis(5),
            "{what} pulls: p99 {p99:?} (max {max:?})"
        );
        assert!(
            max <= Duration::from_millis(25),
            "a {what} pull took {max:?}"
        );
    };
    // Preparing: silence at once.
    let fa = Folder::new();
    let mut a = long_project(&fa, 320, 180, 10);
    a.set_test_render_delay(Duration::from_secs(5));
    let (id, _) = play(&mut a, session(), 0);
    let mut took = Vec::new();
    for _ in 0..200 {
        let started = Instant::now();
        let (written, out) = pull(id, 1024);
        took.push(started.elapsed());
        assert_eq!(written, 1024);
        assert!(out.iter().all(|&s| s == 0.0));
    }
    check("Preparing", took);
    let status = c_status(id).unwrap();
    assert_eq!(status.state, PlayState::Preparing as u32);
    assert_eq!(status.clock_frame, 0);
    sv_play_stop(id);

    // Playing, while another thread keeps starting and stopping players: every pull and status
    // call answers at once, and the player never reads as stopped.
    let fb = Folder::new();
    let mut b = long_project(&fb, 320, 180, 30);
    let (id, _) = play(&mut b, session(), 0);
    c_wait(id, "Playing", playing);
    let fc = Folder::new();
    let mut c = long_project(&fc, 320, 180, 10);
    c.set_test_render_delay(Duration::from_secs(5));
    let churning = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let churn = {
        let churning = churning.clone();
        std::thread::spawn(move || {
            let other = session();
            let mut rounds = 0;
            while churning.load(Ordering::Relaxed) {
                let (other_id, _) = play(&mut c, other, 0);
                sv_play_stop(other_id);
                rounds += 1;
            }
            rounds
        })
    };
    let mut took = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let started = Instant::now();
        let (written, _) = pull(id, 512);
        assert!(c_status(id).is_some(), "a running player read as stopped");
        took.push(started.elapsed());
        assert_eq!(written, 512);
        std::thread::sleep(Duration::from_millis(1));
    }
    churning.store(false, Ordering::Relaxed);
    let rounds = churn.join().unwrap();
    let pulls = took.len();
    assert!(rounds > 0 && pulls > 100, "rounds {rounds}, pulls {pulls}");
    check("Playing", took);
    sv_play_stop(id);
}

#[test]
fn status_and_stop_via_c_abi() {
    let _global = exclusive();
    let folder = Folder::new();
    let mut w = project(&folder, 320, 180);
    let (id, reply) = play(&mut w, session(), 0);
    assert_eq!(reply["width"], 320);
    assert_eq!(reply["height"], 180);
    let first = c_status(id).unwrap();
    assert_eq!((first.width, first.height, first.max_edge), (320, 180, 640));
    c_wait(id, "Playing", playing);
    let mut frame = -1i64;
    let mut small = [0u8; 16];
    assert_eq!(
        unsafe { sv_play_video(id, small.as_mut_ptr(), small.len(), &mut frame) },
        SV_PLAY_BAD_BUFFER,
        "too small"
    );
    assert_eq!(
        unsafe { sv_play_video(id, std::ptr::null_mut(), 0, &mut frame) },
        SV_PLAY_BAD_BUFFER
    );
    let mut picture = vec![0u8; 320 * 180 * 4];
    assert_eq!(
        unsafe { sv_play_video(id, picture.as_mut_ptr(), picture.len(), &mut frame) },
        1
    );
    assert_eq!(frame, 0);
    // Matte A (#c03020) under the title: a corner pixel is red.
    assert!(picture[0] > 150 && picture[1] < 90 && picture[3] == 255);
    assert_eq!(
        unsafe { sv_play_video(id, picture.as_mut_ptr(), picture.len(), &mut frame) },
        0,
        "unchanged"
    );
    sv_play_clear_cache();
    assert_eq!(playback_cache_bytes(), 0);

    sv_play_stop(id);
    assert!(c_status(id).is_none());
    let (written, out) = pull(id, 256);
    assert_eq!(written, 0);
    assert!(out.iter().all(|&s| s == 0.0));
    assert_eq!(
        unsafe { sv_play_video(id, picture.as_mut_ptr(), picture.len(), &mut frame) },
        -1
    );
    assert!(c_status(u64::MAX).is_none());
    assert_eq!(
        unsafe { sv_play_status(id, std::ptr::null_mut()) },
        SV_PLAY_BAD_BUFFER
    );
    sv_play_stop(id);
}

#[test]
fn video_at_copies_the_asked_frame_up_to_the_clock() {
    let _global = exclusive();
    let folder = Folder::new();
    let mut w = long_project(&folder, 320, 180, 4);
    let (id, _) = play(&mut w, session(), 0);
    c_wait(id, "Playing", playing);
    // Hand out half a second: the clock moves to frame 12.
    pull(id, 24_000);
    let clock = c_status(id).unwrap().clock_frame;
    assert_eq!(clock, FPS / 2);
    let mut picture = vec![0u8; 320 * 180 * 4];
    let mut frame = -1i64;
    let mut at = |asked: i64, frame: &mut i64| unsafe {
        sv_play_video_at(id, asked, picture.as_mut_ptr(), picture.len(), frame)
    };
    // A frame the host shows between audio pulls (behind the clock).
    assert_eq!(at(5, &mut frame), 1);
    assert_eq!(frame, 5);
    assert_eq!(at(5, &mut frame), 0, "unchanged");
    assert_eq!(at(6, &mut frame), 1);
    assert_eq!(frame, 6);
    // Never past the clock: the sound for later frames was not handed out yet.
    assert_eq!(at(clock + 40, &mut frame), 1);
    assert_eq!(frame, clock);
    // Negative asks for the clock, like sv_play_video.
    assert_eq!(at(-1, &mut frame), 0, "the clock frame is already shown");
    assert_eq!(
        unsafe { sv_play_video_at(id, 3, std::ptr::null_mut(), 0, &mut frame) },
        SV_PLAY_BAD_BUFFER
    );
    sv_play_stop(id);
    assert_eq!(at(3, &mut frame), -1);
}

#[test]
fn ready_ranges_after_pause() {
    let _global = exclusive();
    let folder = Folder::new();
    let mut w = long_project(&folder, 320, 180, 10);
    let (id, _) = play(&mut w, session(), 0);
    let filled = c_wait(id, "two seconds ready", |s| s.ready_to >= 2 * FPS - 1);
    sv_play_stop(id);
    let revision = w.revision();
    let reply = w
        .host(revision, &json!({"op":"readyRanges","maxEdge":640}))
        .unwrap();
    let ranges = reply["ranges"].as_array().unwrap();
    assert!(!ranges.is_empty(), "{reply}");
    assert_eq!(ranges[0][0], 0);
    assert!(
        ranges[0][1].as_i64().unwrap() >= filled.ready_to,
        "{reply} vs {filled:?}"
    );
    // Another edge has nothing rendered.
    let other = w
        .host(revision, &json!({"op":"readyRanges","maxEdge":360}))
        .unwrap();
    assert_eq!(other["ranges"], json!([]));
    // Edges snap to the scale step at or below the request.
    let above = w
        .host(revision, &json!({"op":"readyRanges","maxEdge":2000}))
        .unwrap();
    assert_eq!(above, reply);
    let between = w
        .host(revision, &json!({"op":"readyRanges","maxEdge":500}))
        .unwrap();
    assert_eq!(between["ranges"], json!([]), "500 reads the 480 frames");
}

#[test]
fn new_player_stops_old() {
    let _global = exclusive();
    let (fa, fb, fc) = (Folder::new(), Folder::new(), Folder::new());
    let mut a = long_project(&fa, 320, 180, 10);
    let mut b = long_project(&fb, 320, 180, 10);
    let mut c = long_project(&fc, 320, 180, 10);
    for w in [&mut a, &mut b, &mut c] {
        w.set_test_render_delay(Duration::from_secs(5));
    }
    let (sa, sb, sc) = (session(), session(), session());
    let (first, _) = play(&mut a, sa, 0);
    let (second, _) = play(&mut a, sa, 0);
    assert_ne!(first, second, "ids are not reused");
    assert!(
        c_status(first).is_none(),
        "the session's earlier player stopped"
    );
    assert!(c_status(second).is_some());
    let (other, _) = play(&mut b, sb, 0);
    // Two players run at most.
    let revision = c.revision();
    let refused = player_audio::start(&mut c, sc, revision, &json!({})).unwrap_err();
    assert!(refused.contains("another"), "{refused}");
    // A closed project's player answers like a stopped one.
    drop(a);
    assert!(c_status(second).is_none());
    let (written, _) = pull(second, 128);
    assert_eq!(written, 0);
    let mut picture = vec![0u8; 320 * 180 * 4];
    let mut frame = 0i64;
    assert_eq!(
        unsafe { sv_play_video(second, picture.as_mut_ptr(), picture.len(), &mut frame) },
        -1
    );
    let (third, _) = play(&mut c, sc, 0);
    assert!(c_status(third).is_some());
    // A failed start reports why.
    let stale_revision = b.revision() + 1;
    let stale = player_audio::start(&mut b, sb, stale_revision, &json!({})).unwrap_err();
    assert!(stale.contains("changed"), "{stale}");
    assert!(
        c_status(other).is_some(),
        "a failed start keeps the running player"
    );
    for id in [second, other, third] {
        sv_play_stop(id);
    }
}

/// Play a project with a long tone at `fps` from `start_frame`; checks the first block against
/// the mix at the expected start sample, then that `samples` frames of audio move the clock by
/// `frames`.
fn check_clock(
    fps: f64,
    num: i64,
    den: i64,
    start_frame: i64,
    start_sample: i64,
    samples: usize,
    frames: i64,
) {
    let folder = Folder::new();
    let mut w = Workspace::open(
        &folder.0,
        Some(
            &json!({"name":"Player clock","width":320,"height":180,"fps":fps,"video":1,"audio":1}),
        ),
    )
    .unwrap();
    matte(&mut w, "#30a050", 6, 0);
    std::fs::write(folder.0.join("assets/tone.wav"), tone_seconds(5)).unwrap();
    let item = w.import(w.revision(), "tone.wav").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"A1","time":0,"video":false}),
    );
    let (id, reply) = play(&mut w, session(), start_frame);
    assert_eq!(
        (reply["rateNum"].as_i64(), reply["rateDen"].as_i64()),
        (Some(num), Some(den))
    );
    assert_eq!(reply["sampleRate"], 48_000);
    c_wait(id, "Playing", playing);
    until("the first mixed block", Duration::from_secs(10), || {
        buffered_frames(id) >= 1024
    });
    let expected = w.test_mix(start_sample, 1024);
    let (_, first) = pull(id, 1024);
    for frame in 0..1024 {
        assert!(
            (first[frame * 2] - expected[0][frame]).abs() <= 1e-4,
            "{fps} fps: the first block starts at sample {start_sample} (frame {frame})"
        );
    }
    let mut remaining = samples - 1024;
    while remaining > 0 {
        c_wait(id, "Playing", playing);
        let n = remaining.min(1024);
        assert_eq!(pull(id, n).0 as usize, n);
        remaining -= n;
    }
    assert_eq!(played_frames(id), samples as u64);
    assert_eq!(c_status(id).unwrap().clock_frame, start_frame + frames);
    sv_play_stop(id);
}

#[test]
fn clock_at_29_97() {
    let _global = exclusive();
    // Frame 1 starts at sample ceil(48000 × 1001 / 30000) = 1602; 48048 samples are 30 frames.
    check_clock(29.97, 30000, 1001, 1, 1602, 48_048, 30);
}

#[test]
fn clock_at_23_976() {
    let _global = exclusive();
    // Frame 1 starts at sample ceil(48000 × 1001 / 24000) = 2002; 48048 samples are 24 frames.
    check_clock(23.976, 24000, 1001, 1, 2002, 48_048, 24);
}

#[test]
fn audio_continues_across_a_stall() {
    let _global = exclusive();
    let folder = Folder::new();
    let mut w = Workspace::open(
        &folder.0,
        Some(
            &json!({"name":"Player stall","width":320,"height":180,"fps":FPS,"video":1,"audio":1}),
        ),
    )
    .unwrap();
    matte(&mut w, "#30a050", 8, 0);
    std::fs::write(folder.0.join("assets/tone.wav"), tone_seconds(8)).unwrap();
    let item = w.import(w.revision(), "tone.wav").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"A1","time":0,"video":false}),
    );
    let (id, _) = play(&mut w, session(), 0);
    c_wait(id, "Playing", playing);
    // Rendering slows to well under real time, so pulling at full speed stalls.
    set_render_delay(id, 400);
    let (mut stalled, mut resumed_blocks) = (false, 0);
    let deadline = Instant::now() + Duration::from_secs(60);
    while resumed_blocks < 8 {
        assert!(
            Instant::now() < deadline,
            "no stall and resume: {:?}",
            c_status(id)
        );
        // Pull only what is mixed, so every played block comes from the ring.
        if buffered_frames(id) < 1024 {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        }
        let before = played_frames(id);
        let (written, out) = pull(id, 1024);
        assert_eq!(written, 1024);
        if played_frames(id) == before {
            // Not Playing: silence, nothing consumed.
            assert!(out.iter().all(|&s| s == 0.0));
            if !stalled && c_status(id).unwrap().state == PlayState::Stalled as u32 {
                stalled = true;
                set_render_delay(id, 0);
            }
            std::thread::sleep(Duration::from_millis(2));
            continue;
        }
        let expected = w.test_mix(before as i64, 1024);
        for frame in 0..1024 {
            assert!(
                (out[frame * 2] - expected[0][frame]).abs() <= 1e-4,
                "sample {} after {before} played (stalled: {stalled})",
                before as usize + frame
            );
        }
        if stalled {
            resumed_blocks += 1;
        }
    }
    sv_play_stop(id);
}

#[test]
fn video_never_exceeds_the_start_edge() {
    let _global = exclusive();
    let folder = Folder::new();
    let mut w = long_project(&folder, 1280, 720, 3);
    let s = session();
    let (big, _) = play(&mut w, s, 0);
    c_wait(big, "640 frames", |st| st.ready_to >= FPS);
    sv_play_stop(big);
    let (id, reply) = play_at(&mut w, s, 0, 480);
    // The 640 frames are cached, but a host sized for the 480 reply must never get one.
    assert_eq!(
        (reply["width"].as_u64(), reply["height"].as_u64()),
        (Some(480), Some(270))
    );
    let mut picture = vec![0u8; 480 * 270 * 4];
    let mut frame = -1;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let result = unsafe { sv_play_video(id, picture.as_mut_ptr(), picture.len(), &mut frame) };
        assert_ne!(
            result, SV_PLAY_BAD_BUFFER,
            "a frame larger than the start edge"
        );
        assert_ne!(result, -1);
        if result == 1 {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(frame, 0);
    let status = c_status(id).unwrap();
    assert_eq!((status.width, status.height), (480, 270));
    sv_play_stop(id);
}

#[test]
fn max_edge_snaps_to_a_scale_step() {
    let _global = exclusive();
    let folder = Folder::new();
    let mut w = long_project(&folder, 1280, 720, 1);
    let s = session();
    for (asked, edge) in [(500, 480), (640, 640), (100, 360), (2000, 640)] {
        let (id, reply) = play_at(&mut w, s, 0, asked);
        assert_eq!(reply["width"].as_u64(), Some(edge), "maxEdge {asked}");
        assert_eq!(
            c_status(id).unwrap().max_edge,
            edge as u32,
            "maxEdge {asked}"
        );
        sv_play_stop(id);
    }
}
