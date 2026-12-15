//! The hub's events and their queue. Events coalesce between two `wait`s: one `Diagnostics`
//! per path and one `Outbox` per client, whatever a server sends. When the queue passes
//! `MAX_EVENTS`, the `State` events superseded by a later one for the same client are dropped.
//! `Diagnostics` events are bounded by their own cap: at most `MAX_EVENTS` paths are queued
//! between two waits; a path past that gets no event in that wait (dropped and counted in
//! `dropped`; the host reads the whole store on any `Diagnostics` event, so it still sees the
//! counts). A client that publishes for more than `MAX_EVENTS` new paths between two waits is
//! stopped as a `Flood` by the caller (`publish` answers false). An empty publish for a path the
//! store does not hold, for a file not open on that server, queues nothing (the client decides,
//! `client.rs`). A `Result`, `Failed`, `Outbox` or `Relaunch` is bounded by the clients and
//! their requests in flight. So the queue holds at most `2 * MAX_EVENTS` plus those.

use super::{ClientId, Host, Launch, MAX_EVENTS, ServerState, Ticket, diagnostics::Store};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};

/// JSON: `{"type": "<camelCase variant>", ...fields in camelCase}`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Event {
    /// A client's state changed.
    State {
        client: ClientId,
        server: String,
        host: Host,
        state: ServerState,
    },
    /// A path's diagnostics changed: its counts now (0 and 0 when they were cleared).
    Diagnostics {
        path: String,
        errors: u32,
        warnings: u32,
        /// What changed them since the last wait. `Publish` when a server published for the path
        /// (wins over the others when several happened); `Cleared` when a client stopped or
        /// restarted and its list went; `Edit` when only the engine moved, marked stale or
        /// clamped the stored ones for an edit or an open (no server involved).
        source: DiagnosticsSource,
        /// With `Publish`: the document version the latest publish was for: the server's own
        /// `version` when it gave one, else the last version this client sent that server for
        /// the file (didOpen/didChange already written; a revision the engine holds but hasn't
        /// sent never counts); `None` when the file isn't open on that server (or with
        /// `Edit`/`Cleared`). Versions are the buffer's revisions.
        version: Option<u64>,
    },
    /// The answer to a request (Task 1b), shaped by `results::shape`: `stale` when the buffer
    /// moved past `revision`.
    Result {
        /// The client that answered (peek tokens in it are that client's).
        client: ClientId,
        ticket: Ticket,
        revision: u64,
        stale: bool,
        result: Value,
    },
    /// A request that will get no `Result` (an error answer, a timeout, the client stopped).
    Failed { ticket: Ticket, reason: String },
    /// The client has bytes to read with `LspHub::outbox`.
    Outbox { client: ClientId },
    /// Start the client's process again with `launch`, then drain its outbox (which holds a
    /// fresh `initialize`). Only for clients linked through the outbox (`Link::Outbox`); a
    /// `Transport` is told through `Transport::relaunch`.
    Relaunch { client: ClientId, launch: Launch },
}

/// What changed a path's diagnostics (`Event::Diagnostics::source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagnosticsSource {
    Publish,
    Edit,
    Cleared,
}

#[derive(Debug)]
enum Queued {
    Event(Event),
    /// Filled in from the store when drained.
    Diagnostics(String),
    Outbox(ClientId),
    /// A `Result` about `buffer`: `stale` is set again when drained if the buffer moved since.
    Result {
        buffer: u64,
        event: Event,
    },
}

#[derive(Debug, Default)]
pub(crate) struct Queue {
    items: VecDeque<Queued>,
    /// The paths queued, with what changed them so far (`merge`). At most `MAX_EVENTS`.
    paths: HashMap<String, (DiagnosticsSource, Option<u64>)>,
    /// The new paths each client's publishes queued since the last drain.
    published: HashMap<ClientId, usize>,
    outboxes: HashSet<ClientId>,
    /// `State` events queued.
    states: usize,
    /// Events dropped to stay under `MAX_EVENTS`, since the hub began.
    pub(crate) dropped: u64,
}

impl Queue {
    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    pub(crate) fn push(&mut self, event: Event) {
        match event {
            Event::Diagnostics {
                path,
                source,
                version,
                ..
            } => {
                self.diagnostics(path, source, version);
            }
            Event::Outbox { client } => self.outbox(client),
            event => {
                let state = matches!(event, Event::State { .. });
                self.items.push_back(Queued::Event(event));
                if state {
                    self.states += 1;
                    self.trim();
                }
            }
        }
    }

    /// `path`'s diagnostics changed (`source`, `version`: see `Event::Diagnostics`). One event per
    /// path between two waits: a publish wins (the latest publish's version), then a clear, then
    /// an edit. A new path past `MAX_EVENTS` queued paths is dropped and counted; answers whether
    /// the path is queued.
    pub(crate) fn diagnostics(
        &mut self,
        path: String,
        source: DiagnosticsSource,
        version: Option<u64>,
    ) -> bool {
        use DiagnosticsSource::*;
        match self.paths.get_mut(&path) {
            Some(seen) => {
                *seen = match (seen.0, source) {
                    (_, Publish) => (Publish, version),
                    (Publish, _) => *seen,
                    (_, Cleared) => (Cleared, None),
                    _ => *seen,
                };
            }
            None => {
                if self.paths.len() >= MAX_EVENTS {
                    self.dropped += 1;
                    return false;
                }
                let version = if source == Publish { version } else { None };
                self.paths.insert(path.clone(), (source, version));
                self.items.push_back(Queued::Diagnostics(path));
            }
        }
        true
    }

    /// `client` published for `path` (`version` as `Event::Diagnostics`). False when this client
    /// has already queued `MAX_EVENTS` new paths since the last wait: nothing is queued (dropped
    /// and counted) and the caller stops the client as a `Flood`.
    pub(crate) fn publish(&mut self, client: ClientId, path: String, version: Option<u64>) -> bool {
        if self.paths.contains_key(&path) {
            return self.diagnostics(path, DiagnosticsSource::Publish, version);
        }
        let queued = self.published.entry(client).or_default();
        if *queued >= MAX_EVENTS {
            self.dropped += 1;
            return false;
        }
        if self.diagnostics(path, DiagnosticsSource::Publish, version)
            && let Some(n) = self.published.get_mut(&client)
        {
            *n += 1;
        }
        true
    }

    /// About how many bytes the queued diagnostics paths hold (tests).
    pub(crate) fn path_bytes(&self) -> usize {
        self.paths.keys().map(|p| p.len() * 2 + 48).sum()
    }

    pub(crate) fn result(&mut self, buffer: u64, event: Event) {
        self.items.push_back(Queued::Result { buffer, event });
    }

    pub(crate) fn outbox(&mut self, client: ClientId) {
        if self.outboxes.insert(client) {
            self.items.push_back(Queued::Outbox(client));
        }
    }

    /// Forgets a client's queued `Outbox` (its bytes were thrown away).
    pub(crate) fn forget_outbox(&mut self, client: ClientId) {
        if self.outboxes.remove(&client) {
            self.items
                .retain(|q| !matches!(q, Queued::Outbox(c) if *c == client));
        }
    }

    /// Past `MAX_EVENTS` queued `State` events, drops every one that a later one for the same
    /// client supersedes, in one pass (at most `MAX_CLIENTS` are left, so a flood of state
    /// changes costs O(1) per event on average).
    fn trim(&mut self) {
        if self.states <= MAX_EVENTS {
            return;
        }
        let mut later = HashSet::new();
        let mut keep: Vec<bool> = self
            .items
            .iter()
            .rev()
            .map(|q| match q {
                Queued::Event(Event::State { client, .. }) => later.insert(*client),
                _ => true,
            })
            .collect();
        keep.reverse();
        let before = self.items.len();
        let mut flags = keep.into_iter();
        self.items.retain(|_| flags.next().unwrap_or(true));
        let gone = before - self.items.len();
        self.states -= gone;
        self.dropped += gone as u64;
    }

    /// Everything queued; `version` is each buffer's revision now (a `Result` for a buffer
    /// that moved past its revision, or closed, is `stale`).
    pub(crate) fn drain(
        &mut self,
        store: &Store,
        version: impl Fn(u64) -> Option<u64>,
    ) -> Vec<Event> {
        let paths = std::mem::take(&mut self.paths);
        self.published.clear();
        self.outboxes.clear();
        self.states = 0;
        self.items
            .drain(..)
            .map(|q| match q {
                Queued::Event(event) => event,
                Queued::Outbox(client) => Event::Outbox { client },
                Queued::Result { buffer, mut event } => {
                    if let Event::Result {
                        revision, stale, ..
                    } = &mut event
                    {
                        *stale |= version(buffer) != Some(*revision);
                    }
                    event
                }
                Queued::Diagnostics(path) => {
                    let (errors, warnings) = store.counts(&path);
                    let (source, version) = paths
                        .get(&path)
                        .copied()
                        .unwrap_or((DiagnosticsSource::Edit, None));
                    Event::Diagnostics {
                        path,
                        errors,
                        warnings,
                        source,
                        version,
                    }
                }
            })
            .collect()
    }
}
