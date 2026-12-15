//! Bridge jobs: long operations (fetch, push, credentialed clone, sync, runs) that run on a
//! thread of their own and are followed with `SE_JOB_WAIT` and stopped with `SE_JOB_CANCEL`
//! (`include/senko_code.h`).
//!
//! A job writes output into a ring of at most `MAX_JOB_OUTPUT_BYTES`; older bytes are dropped
//! and counted. `seq` is a byte offset into the job's output: a wait after `afterSeq` returns the
//! bytes from there (or from the oldest kept byte, with `dropped` saying how many were lost),
//! at most `MAX_JOB_WAIT_BYTES` at a time. Waits hold neither the registry nor the job lock
//! while they sleep, so they never hold up other calls.
//!
//! A run (`SE_RUN_REMOTE`) also takes typed input (`SE_JOB_INPUT`) and size changes
//! (`SE_JOB_RESIZE`): they go to the run's own queue without waiting (`RunInput`), so neither
//! call ever blocks on the machine; any other job refuses them as `badRequest`.
//!
//! A job's end is reported in its last update: `result` is the work's value, or
//! `{"failure":code,"message":s,"detail"?:v}` with `status` the status the failure would have as
//! a call; a job never fails the `se_call` that waits for it.
//!
//! The registry keeps `MAX_JOBS` jobs, running or ended. A job is forgotten as soon as an update
//! with its end has reached the host; starting one more than `MAX_JOBS` forgets the oldest
//! ended job nobody read, so only running jobs can make a start `SE_LIMIT`. Closing a project
//! cancels its jobs and forgets them: the ended ones at once, the others when they end. Lock
//! order: the registry, then a job.

use crate::{
    Failure, HANDLE, INVALID, LIMIT, MAX_BUFFERS, OK, PANIC, Registry, SeResult, parse_clone,
    registry, to_bytes,
};
use base64::Engine as _;
use senko_code_engine::progress::{CancelToken, Progress};
use senko_code_engine::remote::{MAX_RUN_INPUT_BYTES, RunInput};
use senko_code_engine::workspace::{Code, Error};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// Jobs the registry keeps, running or ended.
pub const MAX_JOBS: usize = 16;
/// Output a job keeps for its waiters; older output is dropped (and counted in `dropped`).
pub const MAX_JOB_OUTPUT_BYTES: usize = 4 << 20;
/// Output bytes one `SE_JOB_WAIT` returns at most.
pub const MAX_JOB_WAIT_BYTES: usize = 1 << 20;
/// Longest wait.
pub const MAX_JOB_WAIT_MS: u64 = 1000;
/// Output room held for a wait's answer while it waits: its output in base64, plus room for
/// the other fields and a result.
const WAIT_OUTPUT_BYTES: usize = MAX_JOB_WAIT_BYTES / 3 * 4 + 4 + (64 << 10);
/// Room for a start's answer, `{"job":n}`: at most 28 bytes.
const START_OUTPUT_BYTES: usize = 32;

/// One job: its stop flag and what it has produced so far.
pub(crate) struct Job {
    project: u64,
    cancel: CancelToken,
    /// A run's typed input and size changes; `None` for every other job.
    input: Option<RunInput>,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// Output not yet dropped; `start` is the offset of its first byte.
    ring: VecDeque<u8>,
    start: u64,
    progress: Option<Progress>,
    /// Counts progress reports, so a report wakes a waiter even with no new output.
    progress_version: u64,
    progress_reported: u64,
    /// The end: the status the failure would have (0 for success) and the result.
    end: Option<(u32, Value)>,
    /// Its project was closed: the job is forgotten when it ends, unread.
    orphaned: bool,
}

impl State {
    fn end_offset(&self) -> u64 {
        self.start + self.ring.len() as u64
    }
}

impl Job {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn cancel(&self) {
        self.cancel.cancel();
    }

    pub(crate) fn project(&self) -> u64 {
        self.project
    }

    fn ended(&self) -> bool {
        self.state().end.is_some()
    }

    /// Records the end; `true` when the job's project was closed meanwhile (so the caller
    /// forgets the job).
    fn finish(&self, status: u32, result: Value) -> bool {
        let orphaned = {
            let mut state = self.state();
            state.end = Some((status, result));
            state.orphaned
        };
        self.changed.notify_all();
        orphaned
    }

    /// Marks the job's project closed; `true` when it has already ended (forget it now).
    fn orphan(&self) -> bool {
        let mut state = self.state();
        state.orphaned = true;
        state.end.is_some()
    }

    /// The next update after `after`, and whether it is the end: at once when there is output
    /// past `after`, a progress report not yet handed out, or the end; otherwise when one comes
    /// or `timeout` passes.
    fn wait(&self, after: u64, timeout: Duration) -> Result<(Value, bool), Failure> {
        let deadline = Instant::now() + timeout;
        let mut state = self.state();
        if after > state.end_offset() {
            return Err(
                Failure::new(INVALID, "invalid: afterSeq is past the job's output")
                    .with(Code::BadRequest),
            );
        }
        loop {
            let ready = state.end_offset() > after
                || state.end.is_some()
                || state.progress_version > state.progress_reported;
            let now = Instant::now();
            if ready || now >= deadline {
                break;
            }
            state = self
                .changed
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        let from = after.max(state.start);
        let skip = (from - state.start) as usize;
        let take = (state.ring.len() - skip).min(MAX_JOB_WAIT_BYTES);
        let out: Vec<u8> = state.ring.range(skip..skip + take).copied().collect();
        let seq = from + take as u64;
        state.progress_reported = state.progress_version;
        // The end is reported only with the last of the output.
        let end = state.end.as_ref().filter(|_| seq == state.end_offset());
        let (status, result) = match end {
            Some((status, result)) => (json!(status), result.clone()),
            None => (Value::Null, Value::Null),
        };
        let update = json!({
            "state": if end.is_some() { "done" } else { "running" },
            "seq": seq,
            "out": base64::engine::general_purpose::STANDARD.encode(&out),
            "dropped": from - after,
            "progress": state.progress,
            "status": status,
            "result": result,
        });
        Ok((update, end.is_some()))
    }
}

/// What a job's work gets: where its output and progress go, and its stop flag.
pub struct JobContext {
    job: Arc<Job>,
}

impl JobContext {
    /// Adds output; past `MAX_JOB_OUTPUT_BYTES` kept, the oldest bytes are dropped.
    pub fn output(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        {
            let mut state = self.job.state();
            let end = state.end_offset() + bytes.len() as u64;
            let tail = &bytes[bytes.len().saturating_sub(MAX_JOB_OUTPUT_BYTES)..];
            if tail.len() < bytes.len() {
                state.ring.clear();
            }
            state.ring.extend(tail);
            let over = state.ring.len().saturating_sub(MAX_JOB_OUTPUT_BYTES);
            state.ring.drain(..over);
            state.start = end - state.ring.len() as u64;
        }
        self.job.changed.notify_all();
    }

    pub fn progress(&self, progress: Progress) {
        {
            let mut state = self.job.state();
            state.progress = Some(progress);
            state.progress_version += 1;
        }
        self.job.changed.notify_all();
    }

    pub fn cancelled(&self) -> bool {
        self.job.cancel.is_cancelled()
    }

    /// The stop flag, for engine work that takes one.
    pub fn cancel_token(&self) -> CancelToken {
        self.job.cancel.clone()
    }
}

/// A job's end as its last update reports it.
fn end_of(result: Result<Value, Error>) -> (u32, Value) {
    match result {
        Ok(value) => (OK, value),
        Err(error) => {
            let failure = Failure::from(error);
            let mut body = json!({"failure": failure.code, "message": failure.message});
            if let Some(detail) = failure.detail {
                body["detail"] = detail;
            }
            (failure.status, body)
        }
    }
}

/// Starts `work` on a thread of its own as a job of `project` (0 for none) and answers
/// `{"job":n}`. An unknown project is `SE_HANDLE`; no room for another job or for the answer is
/// `SE_LIMIT`, with nothing started.
pub(crate) fn start(
    project: u64,
    work: impl FnOnce(&JobContext) -> Result<Value, Error> + Send + 'static,
) -> SeResult {
    start_with(project, None, work)
}

/// `start` for a run: `input` is where `SE_JOB_INPUT` and `SE_JOB_RESIZE` send to.
pub(crate) fn start_run(
    project: u64,
    input: RunInput,
    work: impl FnOnce(&JobContext) -> Result<Value, Error> + Send + 'static,
) -> SeResult {
    start_with(project, Some(input), work)
}

fn start_with(
    project: u64,
    input: Option<RunInput>,
    work: impl FnOnce(&JobContext) -> Result<Value, Error> + Send + 'static,
) -> SeResult {
    let Some(mut registry) = registry(false) else {
        return SeResult::status(PANIC);
    };
    if project != 0 && !registry.projects.contains_key(&project) {
        return SeResult::status(HANDLE);
    }
    if registry.buffers.len() + registry.reserved >= MAX_BUFFERS
        || !registry.has_room(START_OUTPUT_BYTES)
        || !make_room(&mut registry)
    {
        return SeResult::status(LIMIT);
    }
    let id = match registry.id() {
        Ok(id) => id,
        Err(code) => return SeResult::status(code),
    };
    let job = Arc::new(Job {
        project,
        cancel: CancelToken::new(),
        input,
        state: Mutex::new(State::default()),
        changed: Condvar::new(),
    });
    let context = JobContext { job: job.clone() };
    let spawned = std::thread::Builder::new()
        .name("senko-code-job".into())
        .spawn(move || {
            let result =
                catch_unwind(AssertUnwindSafe(|| work(&context))).unwrap_or(Err(Error::Panic));
            let (status, value) = end_of(result);
            if context.job.finish(status, value)
                && let Some(mut registry) = crate::registry(false)
            {
                registry.jobs.remove(&id);
            }
        });
    if spawned.is_err() {
        return SeResult::status(LIMIT);
    }
    let bytes = match to_bytes(json!({ "job": id })) {
        Ok(bytes) => bytes,
        Err(_) => {
            job.cancel();
            return SeResult::status(PANIC);
        }
    };
    registry.jobs.insert(id, job.clone());
    let r = registry.buffer(bytes, SeResult::status(OK));
    if r.status != OK {
        // Room was checked above; should the answer still not fit, no job runs on unknown.
        job.cancel();
        registry.jobs.remove(&id);
    }
    r
}

/// Room for one more job: when all slots are taken, forgets the oldest ended job (its end was
/// never read: read ones are already gone); `false` when every job is still running.
fn make_room(registry: &mut Registry) -> bool {
    if registry.jobs.len() < MAX_JOBS {
        return true;
    }
    let oldest = registry
        .jobs
        .iter()
        .find(|(_, job)| job.ended())
        .map(|(id, _)| *id);
    match oldest {
        Some(id) => {
            registry.jobs.remove(&id);
            true
        }
        None => false,
    }
}

/// Starts a job of `project` that runs `work`, through the same path as the network actions;
/// the answer is `{"job":n}`. Tests only: no action reaches it.
#[doc(hidden)]
pub fn __start_test_job(
    project: u64,
    work: impl FnOnce(&JobContext) -> Result<Value, Error> + Send + 'static,
) -> SeResult {
    start(project, work)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct WaitRequest {
    job: u64,
    #[serde(default)]
    after_seq: u64,
    #[serde(default)]
    timeout_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelRequest {
    job: u64,
}

fn no_job(id: u64) -> Failure {
    Failure::new(HANDLE, format!("no job {id}")).with(Code::NoJob)
}

/// `SE_JOB_WAIT`. A slot and room for the answer are held while it waits, so an update it
/// takes from the job always gets back to the host; the job lock is not held meanwhile.
pub(crate) fn wait_call(input: &[u8]) -> SeResult {
    let request = match parse_clone::<WaitRequest>(
        input,
        r#"{"job":n,"afterSeq":n,"timeoutMs":0 to 1000}"#,
    ) {
        Ok(request) if request.timeout_ms <= MAX_JOB_WAIT_MS => Ok(request),
        Ok(_) => Err(
            Failure::new(INVALID, "invalid: timeoutMs must be 0 to 1000").with(Code::BadRequest),
        ),
        Err(failure) => Err(failure),
    };
    let job = {
        let Some(mut registry) = registry(false) else {
            return SeResult::status(PANIC);
        };
        let request = match request {
            Ok(request) => request,
            Err(failure) => return registry.finish(Err(failure), SeResult::status(OK)),
        };
        if registry.buffers.len() + registry.reserved >= MAX_BUFFERS
            || !registry.has_room(WAIT_OUTPUT_BYTES)
        {
            return SeResult::status(LIMIT);
        }
        let Some(job) = registry.jobs.get(&request.job).cloned() else {
            return registry.finish(Err(no_job(request.job)), SeResult::status(OK));
        };
        registry.reserved += 1;
        registry.reserved_bytes += WAIT_OUTPUT_BYTES;
        (job, request)
    };
    let (job, request) = job;
    let update = catch_unwind(AssertUnwindSafe(|| {
        job.wait(request.after_seq, Duration::from_millis(request.timeout_ms))
    }))
    .unwrap_or_else(|_| Err(Failure::from(Error::Panic)));
    let Some(mut registry) = registry(false) else {
        return SeResult::status(PANIC);
    };
    registry.reserved -= 1;
    registry.reserved_bytes -= WAIT_OUTPUT_BYTES;
    let (bytes, end) = match update.and_then(|(value, end)| Ok((to_bytes(value)?, end))) {
        Ok((bytes, end)) => (Ok(bytes), end),
        Err(failure) => (Err(failure), false),
    };
    let r = registry.finish(bytes, SeResult::status(OK));
    // A job is forgotten once its end has reached the host (not when the answer did not fit).
    if end && r.status == OK && r.buffer != 0 {
        registry.jobs.remove(&request.job);
    }
    r
}

/// `SE_JOB_CANCEL`: idempotent, also after the end; needs no output slot.
pub(crate) fn cancel_call(input: &[u8]) -> SeResult {
    let Some(mut registry) = registry(false) else {
        return SeResult::status(PANIC);
    };
    let request = parse_clone::<CancelRequest>(input, r#"{"job":n}"#);
    let result = request.and_then(|request| match registry.jobs.get(&request.job) {
        Some(job) => {
            job.cancel();
            Ok(Vec::new())
        }
        None => Err(no_job(request.job)),
    });
    registry.finish(result, SeResult::status(OK))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputRequest {
    job: u64,
    data: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResizeRequest {
    job: u64,
    cols: u16,
    rows: u16,
}

/// A run's input, for `SE_JOB_INPUT`/`SE_JOB_RESIZE`: `noJob` for an unknown job,
/// `badRequest` for a job that is not a run.
fn run_input(registry: &Registry, job: u64) -> Result<RunInput, Failure> {
    let job = registry.jobs.get(&job).ok_or_else(|| no_job(job))?;
    job.input.clone().ok_or_else(|| {
        Failure::new(INVALID, "invalid: this job takes no input").with(Code::BadRequest)
    })
}

/// `SE_JOB_INPUT`: typed bytes for a run, queued without waiting (`limit` while the command is
/// not taking them). After the run's command ended they go nowhere.
pub(crate) fn input_call(input: &[u8]) -> SeResult {
    let Some(mut registry) = registry(false) else {
        return SeResult::status(PANIC);
    };
    let request = parse_clone::<InputRequest>(input, r#"{"job":n,"data":base64}"#);
    let result = request.and_then(|request| {
        let run = run_input(&registry, request.job)?;
        // Base64 of at most MAX_RUN_INPUT_BYTES, checked before it is decoded.
        if request.data.len() > MAX_RUN_INPUT_BYTES.div_ceil(3) * 4 {
            return Err(Failure::from(Error::refused(
                Code::BadRequest,
                "at most 64 KiB of input at a time",
            )));
        }
        let data = base64::engine::general_purpose::STANDARD
            .decode(request.data.as_bytes())
            .map_err(|_| {
                Failure::new(INVALID, "invalid: data is not base64").with(Code::BadRequest)
            })?;
        run.send(&data).map_err(Failure::from)?;
        Ok(Vec::new())
    });
    registry.finish(result, SeResult::status(OK))
}

/// `SE_JOB_RESIZE`: a run's terminal size, 1 to 500 columns and 1 to 300 rows.
pub(crate) fn resize_call(input: &[u8]) -> SeResult {
    let Some(mut registry) = registry(false) else {
        return SeResult::status(PANIC);
    };
    let request =
        parse_clone::<ResizeRequest>(input, r#"{"job":n,"cols":1 to 500,"rows":1 to 300}"#);
    let result = request.and_then(|request| {
        let run = run_input(&registry, request.job)?;
        run.resize(request.cols, request.rows)
            .map_err(Failure::from)?;
        Ok(Vec::new())
    });
    registry.finish(result, SeResult::status(OK))
}

/// Closing `project`: cancels its jobs and forgets them, the ended ones now and the others when
/// they end.
pub(crate) fn cancel_project(registry: &mut Registry, project: u64) {
    registry.jobs.retain(|_, job| {
        if job.project() != project {
            return true;
        }
        job.cancel();
        !job.orphan()
    });
}

/// The registry's job and budget counts, for tests: `(jobs kept, jobs ended, output slots
/// reserved, output bytes reserved, output bytes held)`.
#[doc(hidden)]
pub fn __job_counts() -> (usize, usize, usize, usize, usize) {
    let Some(registry) = registry(true) else {
        return (0, 0, 0, 0, 0);
    };
    let ended = registry
        .jobs
        .values()
        .filter(|job| job.state().end.is_some())
        .count();
    (
        registry.jobs.len(),
        ended,
        registry.reserved,
        registry.reserved_bytes,
        registry.bytes,
    )
}
