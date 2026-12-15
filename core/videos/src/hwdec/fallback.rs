//! [`FallbackDecoder`]: a hardware decoder that turns into FilmCraft's software decoder for the
//! same stream when it fails mid-stream (decode error, session lost to a GPU change, sleep or
//! media-server reset, an in-band parameter-set change it was not set up for), without the caller
//! noticing.
//!
//! Adapted from FilmCraft's `crates/platform/src/hybrid.rs` (`HybridDecoder`), Copyright (c) 2026
//! ArtCraft Team and the FilmCraft contributors, MIT OR Apache-2.0.
//!
//! The decoder keeps the samples fed since the last point decoding can restart from (the run's
//! first sample, then every IDR / IRAP access unit). On a failure it builds the software decoder
//! (`filmcraft_codecs::software_video_decoder`, which skips registered factories), replays those
//! samples through it and carries on, dropping pictures the hardware already returned and keeping
//! the ones it had decoded but not yet returned, so the output is the software decoder's own
//! sequence.
//!
//! The replay log is bounded per decoder and, process-wide, by [`REPLAY_BUDGET`] (phones hold up
//! to 8 live decoders plus private and export ones). Past a bound the log is dropped until the
//! next restart point; a failure meanwhile continues in software from the next sync sample, and
//! the pictures in between are not output (the picture on screen holds briefly).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};

use filmcraft_codecs::hw::{self, StreamInfo};
use filmcraft_codecs::{CodecError, DecodedFrame, Result, VideoDecoder};
use filmcraft_isobmff::SampleEntry;

use super::HwDecoder;

const MOBILE: bool = cfg!(any(target_os = "ios", target_os = "android"));
/// Replay log bounds per decoder: samples and bytes since the last restart point.
const LOG_MAX_SAMPLES: usize = 600;
const LOG_MAX_BYTES: usize = if MOBILE { 32 << 20 } else { 256 << 20 };
/// Bytes all replay logs may hold together.
pub const REPLAY_BUDGET: usize = if MOBILE { 96 << 20 } else { 1 << 30 };
static REPLAY_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Bytes held by every replay log now.
pub fn replay_bytes() -> usize {
    REPLAY_BYTES.load(Ordering::Relaxed)
}
/// Presentation times remembered as returned (older ones are forgotten first).
const EMITTED_MAX: usize = 4096;

/// A hardware decoder with a transparent software fallback.
pub struct FallbackDecoder {
    hw: Option<Box<dyn HwDecoder>>,
    /// The platform decoder runs on the hardware decoder (for the counters).
    hardware: bool,
    /// Software after a failure without a replay log: skip samples until the next sync sample.
    await_sync: bool,
    sw: Option<Box<dyn VideoDecoder>>,
    entry: SampleEntry,
    info: StreamInfo,
    draft: bool,
    /// Samples (and pts) since the last restart point; `None` once the bound was passed.
    log: Option<Vec<(Vec<u8>, i64)>>,
    log_bytes: usize,
    /// Index in the log of the most recent restart point.
    last_irap: usize,
    /// Pictures returned since the last reset (by pts).
    emitted: BTreeSet<i64>,
    /// Pictures the hardware had decoded but not returned when it failed.
    carry: BTreeMap<i64, DecodedFrame>,
    /// Test hook: the hardware "fails" at this 0-based sample.
    #[cfg(feature = "test-hooks")]
    fail_at: u64,
    #[cfg(feature = "test-hooks")]
    fed: u64,
}

impl FallbackDecoder {
    /// Wrap `hw`, a decoder for `entry` (whose stream is described by `info`).
    pub(crate) fn new(
        hw: Box<dyn HwDecoder>,
        entry: SampleEntry,
        info: impl Into<StreamInfo>,
    ) -> Self {
        let hardware = hw.is_hardware();
        super::note_session(hardware);
        Self {
            hw: Some(hw),
            hardware,
            await_sync: false,
            sw: None,
            entry,
            info: info.into(),
            draft: false,
            log: Some(Vec::new()),
            log_bytes: 0,
            last_irap: 0,
            emitted: BTreeSet::new(),
            carry: BTreeMap::new(),
            #[cfg(feature = "test-hooks")]
            fail_at: super::test_hooks::FAIL_AT.load(std::sync::atomic::Ordering::Relaxed),
            #[cfg(feature = "test-hooks")]
            fed: 0,
        }
    }

    /// Whether the hardware decoder is still in use (false after a fallback).
    pub fn is_hardware(&self) -> bool {
        self.hw.is_some()
    }

    fn remember(&mut self, sample: &[u8], pts: i64) {
        if self.info.is_irap(sample) {
            // An HEVC CRA keeps the previous restart point: replaying from the CRA itself would
            // treat it as a first picture and drop its RASL pictures, which the hardware decodes.
            let cra = self.info.keeps_previous_restart(sample);
            let kept = match self.log.as_mut() {
                Some(log) if cra => {
                    log.drain(..self.last_irap.min(log.len()));
                    log.iter().map(|s| s.0.len()).sum()
                }
                _ => {
                    self.log = Some(Vec::new());
                    0
                }
            };
            self.set_log_bytes(kept);
            self.last_irap = self.log.as_ref().map_or(0, Vec::len);
        }
        let Some(len) = self.log.as_ref().map(Vec::len) else {
            return;
        };
        let bytes = self.log_bytes.saturating_add(sample.len());
        let over_budget = replay_bytes().saturating_add(sample.len()) > REPLAY_BUDGET;
        if len >= LOG_MAX_SAMPLES || bytes > LOG_MAX_BYTES || over_budget {
            self.drop_log();
            return;
        }
        self.set_log_bytes(bytes);
        if let Some(log) = self.log.as_mut() {
            log.push((sample.to_vec(), pts));
        }
    }

    /// Account the log's size in the process-wide budget.
    fn set_log_bytes(&mut self, bytes: usize) {
        if bytes >= self.log_bytes {
            REPLAY_BYTES.fetch_add(bytes - self.log_bytes, Ordering::Relaxed);
        } else {
            REPLAY_BYTES.fetch_sub(self.log_bytes - bytes, Ordering::Relaxed);
        }
        self.log_bytes = bytes;
    }

    /// Forget the log until the next restart point.
    fn drop_log(&mut self) {
        self.log = None;
        self.set_log_bytes(0);
    }

    /// An empty log (a new run).
    fn clear_log(&mut self) {
        self.log = Some(Vec::new());
        self.set_log_bytes(0);
        self.last_irap = 0;
    }

    fn note_emitted(&mut self, out: &[DecodedFrame]) {
        for f in out {
            self.emitted.insert(f.pts);
        }
        while self.emitted.len() > EMITTED_MAX {
            self.emitted.pop_first();
        }
    }

    /// Software output after a fallback: pictures already returned are dropped, carried hardware
    /// pictures are merged in presentation order (a software picture replaces the carried one
    /// with the same pts).
    fn merge(&mut self, frames: Vec<DecodedFrame>) -> Vec<DecodedFrame> {
        let mut out = Vec::with_capacity(frames.len());
        for f in frames {
            if self.emitted.contains(&f.pts) {
                self.carry.remove(&f.pts);
                continue;
            }
            while let Some(e) = self.carry.first_entry() {
                if *e.key() >= f.pts {
                    break;
                }
                out.push(e.remove());
            }
            self.carry.remove(&f.pts);
            out.push(f);
        }
        self.note_emitted(&out);
        out
    }

    /// Switch to the software decoder after `err`, replaying the log (which ends with the sample
    /// that failed). The replay goes on past samples the software decoder rejects, as decoding in
    /// software from the restart point would; if the failed sample itself is rejected its error is
    /// this call's, while the pictures replayed before it are kept for the next output.
    fn fall_back(&mut self, err: CodecError) -> Result<Vec<DecodedFrame>> {
        let Some(mut hw) = self.hw.take() else {
            return Err(err);
        };
        hw::note_hw_fallback();
        let _ = hw.take_error();
        for f in hw.flush() {
            if !self.emitted.contains(&f.pts) {
                self.carry.insert(f.pts, f);
            }
        }
        drop(hw);
        let mut sw = filmcraft_codecs::software_video_decoder(&self.entry)
            .map_err(|e| CodecError::Decode(format!("{err}; no software decoder: {e}")))?;
        sw.set_draft(self.draft);
        self.sw = Some(sw);
        let Some(log) = self.log.take() else {
            // Too far from a restart point to replay: continue in software from the next sync
            // sample (the pictures until then are not output).
            self.set_log_bytes(0);
            self.await_sync = true;
            let carried = std::mem::take(&mut self.carry)
                .into_values()
                .collect::<Vec<_>>();
            self.note_emitted(&carried);
            return Ok(carried);
        };
        let mut frames = Vec::new();
        let mut rejected = None;
        let last = log.len().saturating_sub(1);
        for (i, (s, p)) in log.iter().enumerate() {
            let Some(sw) = self.sw.as_mut() else { break };
            match sw.decode(s, *p) {
                Ok(out) => frames.extend(out),
                Err(e) if i == last => rejected = Some(e),
                // A sample before the failed one: the hardware had decoded it long ago.
                Err(_) => {}
            }
        }
        // Software from here on: the log is not needed again until a reset.
        drop(log);
        self.clear_log();
        match rejected {
            None => Ok(self.merge(frames)),
            Some(e) => {
                for f in frames {
                    if !self.emitted.contains(&f.pts) {
                        self.carry.insert(f.pts, f);
                    }
                }
                Err(e)
            }
        }
    }
}

impl VideoDecoder for FallbackDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        if self.await_sync {
            if !self.info.is_irap(sample) {
                return Ok(Vec::new());
            }
            self.await_sync = false;
            if let Some(sw) = self.sw.as_mut() {
                sw.reset();
            }
        }
        if let Some(sw) = self.sw.as_mut() {
            let frames = sw.decode(sample, pts)?;
            return Ok(self.merge(frames));
        }
        self.remember(sample, pts);
        if self.info.parameters_changed(sample) {
            return self.fall_back(CodecError::Decode(
                "in-band parameter sets differ from the sample entry".into(),
            ));
        }
        #[cfg(feature = "test-hooks")]
        {
            self.fed += 1;
            if self.fed > self.fail_at {
                return self.fall_back(CodecError::Decode(
                    "hardware session failed (test hook)".into(),
                ));
            }
        }
        let Some(hw) = self.hw.as_mut() else {
            return Err(CodecError::Decode("no decoder".into()));
        };
        match hw.decode(sample, pts) {
            Ok(out) => {
                super::note_frames(self.hardware, out.len());
                self.note_emitted(&out);
                Ok(out)
            }
            Err(e) => self.fall_back(e),
        }
    }

    fn flush(&mut self) -> Vec<DecodedFrame> {
        let mut replayed = Vec::new();
        if let Some(hw) = self.hw.as_mut() {
            let out = hw.flush();
            let Some(err) = hw.take_error() else {
                super::note_frames(self.hardware, out.len());
                self.note_emitted(&out);
                return out;
            };
            // A picture failed while flushing: replay the run in software as `decode` does,
            // keeping the hardware's good pictures unless software decodes them too.
            for f in out {
                if !self.emitted.contains(&f.pts) {
                    self.carry.insert(f.pts, f);
                }
            }
            replayed = self.fall_back(CodecError::Decode(err)).unwrap_or_default();
        }
        let frames = self.sw.as_mut().map(|d| d.flush()).unwrap_or_default();
        replayed.extend(self.merge(frames));
        replayed.extend(std::mem::take(&mut self.carry).into_values());
        replayed
    }

    fn reset(&mut self) {
        if let Some(hw) = self.hw.as_mut() {
            hw.reset();
        }
        if let Some(sw) = self.sw.as_mut() {
            sw.reset();
        }
        self.clear_log();
        self.await_sync = false;
        self.emitted.clear();
        self.carry.clear();
    }

    fn name(&self) -> &str {
        match (&self.hw, &self.sw) {
            (Some(hw), _) => hw.name(),
            (None, Some(sw)) => sw.name(),
            (None, None) => "hardware decoder",
        }
    }

    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        self.info.is_random_access(sample)
    }

    fn is_disposable(&self, sample: &[u8]) -> bool {
        self.info.is_disposable(sample)
    }

    fn set_draft(&mut self, on: bool) {
        self.draft = on;
        if let Some(sw) = self.sw.as_mut() {
            sw.set_draft(on);
        }
    }
}

impl Drop for FallbackDecoder {
    fn drop(&mut self) {
        self.set_log_bytes(0);
    }
}
