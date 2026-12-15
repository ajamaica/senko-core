#ifndef SENKO_VIDEOS_H
#define SENKO_VIDEOS_H
#include <stddef.h>
#include <stdint.h>
typedef struct { uint32_t status, reserved; uint64_t session, revision, buffer; const uint8_t *data; size_t len; } SvResult;
/* All callers are 64-bit. Status: 0 OK, 1 invalid/engine, 2 budget, 3 panic/poison.
 * Input must remain readable and immutable for the call. Copy returned bytes,
 * then release buffer with SV_RELEASE. Error bytes use the same ownership rule.
 * SV_CLOSE and SV_RELEASE take handle as their session/buffer ID respectively. */
enum { SV_CREATE=1, SV_OPEN=2, SV_INSPECT=3, SV_COMMANDS=4, SV_EXECUTE=5,
       SV_PREVIEW=6, SV_IMPORT=7, SV_EXPORT=8, SV_JOBS=9, SV_CLOSE=10,
       SV_RELEASE=11, SV_CANCEL=12, SV_SAVE=13, SV_PACKAGE=14,
       SV_OPEN_BUNDLE=15, SV_AGENT=16, SV_HOST=17, SV_VIDEO_BLOCK=18, SV_AUDIO_BLOCK=19,
       SV_CAMERA_PREVIEW=20, SV_PLAY=21 };
/* VIDEO_BLOCK: little-endian u32 width,height then RGBA8 (or PQ/BT.2020 RGBA16F when hdr).
 * AUDIO_BLOCK: little-endian u32 rate,channels then interleaved signed PCM16.
 * Both take an expected revision. Video replies are <=64 MiB; audio <=16 KiB plus its 8-byte header.
 * Release each reply before requesting the next block. JSON replies <=16 MiB. */
SvResult sv_call(uint32_t action, uint64_t handle, uint64_t revision, const uint8_t *data, size_t len);
/* Transfer controls never acquire the serial engine lock. Release a token only
 * after its worker has finished. Cancellation prevents publishing partial files. */
uint64_t sv_transfer_new(void);
void sv_transfer_cancel(uint64_t token);
uint64_t sv_transfer_done(uint64_t token);
uint64_t sv_transfer_total(uint64_t token);
uint32_t sv_transfer_update(uint64_t token, uint64_t done, uint64_t total);
void sv_transfer_release(uint64_t token);

/* Streaming playback.
 * SV_PLAY (sv_call 21, handle = session, revision checked):
 *   {"frame":N,"maxEdge":640,"gpu":bool} -> JSON {"player":id,"width","height","sampleRate",
 *   "channels":2,"rateNum","rateDen","startFrame"}. Renders ahead from a snapshot on its own
 *   threads; stops the session's earlier player; at most 2 players run per process. Failures
 *   (revision mismatch, empty sequence, too many players) return status 1 with a UTF-8 message
 *   and leave a running player alone.
 *   Allocate the video buffer as width*height*4 from this reply: no frame is ever larger (frames
 *   may get smaller when the player lowers its resolution; see SvPlayStatus.width/height).
 * Player ids are never reused. Starting another player for the session, sv_play_stop, or closing
 *   the project (SV_CLOSE) stops a player: its id then answers -1 / silence. sv_play_stop forgets
 *   the id. -1 only ever means "unknown or stopped": lookups are wait-free and never fail
 *   because another thread is starting or stopping a player.
 * Clock: audio is the master clock. While Playing, every frame sv_play_audio hands out advances
 *   it: clock_frame = startFrame + floor(samples * rateNum / (rateDen * sampleRate)). A sequence
 *   without audio plays silence at the same speed.
 * Threads: the audio render thread may call only sv_play_audio and sv_play_status (neither
 *   blocks nor allocates), and only one audio thread at a time per player (stop the old stream's
 *   callbacks before a new stream pulls). sv_play_video belongs to the display thread.
 *   sv_play_stop and sv_play_clear_cache are for any thread that is not real-time. None takes
 *   the engine lock. */
typedef struct {
    uint32_t state;          /* 0 Preparing, 1 Playing, 2 Stalled, 3 Ended, 4 Failed */
    float progress;          /* 0...1 while Preparing/Stalled */
    int64_t ready_from;      /* first frame of the run ready from the clock (inclusive) */
    int64_t ready_to;        /* last frame of that run; ready_to < ready_from when none is ready */
    int64_t clock_frame;     /* the playback clock: the frame on screen */
    float render_rate;       /* x real time; 0 until the first frame renders */
    uint32_t width, height;  /* size of the last frame sv_play_video copied (before it: render size) */
    uint32_t max_edge;       /* current render long edge (640, 480, 360) */
} SvPlayStatus;              /* 48 bytes, natural alignment, little-endian on every target */
/* Interleaved stereo f32. Silence when not Playing. Returns frames written: `frames` for a live
 * player, 0 (buffer zeroed) for an unknown or stopped one or a null `out`. Never blocks. */
uint32_t sv_play_audio(uint64_t player, float *out, uint32_t frames);
/* Copies the frame at the clock (opaque RGBA8, width*height*4 bytes, at most the SV_PLAY reply
 * size) and stores its index in *frame: 1 = new frame copied, 0 = unchanged or not ready yet
 * (keep the last one), -1 = unknown or stopped player, -2 = out/frame null or cap smaller than
 * the frame. */
int32_t sv_play_video(uint64_t player, uint8_t *out, size_t cap, int64_t *frame);
/* sv_play_video for the frame the host shows now (`at`: its audible clock, smoothed between audio
 * pulls), clamped to the playback clock; at < 0 means the clock. Same returns. Display thread. */
int32_t sv_play_video_at(uint64_t player, int64_t at, uint8_t *out, size_t cap, int64_t *frame);
/* 0 ok, -1 unknown or stopped player, -2 null out. Wait-free. */
int32_t sv_play_status(uint64_t player, SvPlayStatus *out);
/* Waits for audio/display calls on this player to return, then up to ~300 ms for its threads. */
void sv_play_stop(uint64_t player);
/* Memory warnings: drops every cached playback frame and native export runs' open media. */
void sv_play_clear_cache(void);
#endif
