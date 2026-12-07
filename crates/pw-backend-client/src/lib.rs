//! The client for the optional Planeweaver backend.
//!
//! # The rule
//!
//! **The desktop client never depends on the backend.** It is not a
//! precondition, it is not a startup check, and no code path in the
//! application is allowed to wait on it. The backend is reached through the
//! [`Backend`] trait, and a client with no backend configured simply has no
//! implementation of it.
//!
//! What that buys, concretely:
//!
//! * the application starts and projects maps with no network, no account and
//!   no server, which is the primary use case;
//! * a backend that is down, slow or misconfigured degrades to "your changes
//!   are queued", not to an error dialog;
//! * the whole sync path is testable against an in-memory fake, which is how
//!   the tests in this crate work.

use pw_api::{DocumentPayload, OpenSession, SessionInfo, Update, UpsertDocument, UpsertResult};
use pw_core::map::MapDocument;
use pw_core::map::Revision;
use pw_core::merge::MergeReport;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::Duration;

/// What went wrong talking to the backend.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("the backend is not configured")]
    NotConfigured,
    #[error("the backend could not be reached: {0}")]
    Unreachable(String),
    #[error("the backend answered with an error: {0}")]
    Server(String),
    #[error("the backend's answer could not be understood: {0}")]
    Malformed(String),
    #[error("authentication failed")]
    Unauthorized,
    #[error("the operation failed: {0}")]
    Failed(String),
}

/// The operations the client needs from a backend.
///
/// Implementations exist for the HTTP backend and for the in-memory fake in
/// this crate's tests. The trait is deliberately transport-shaped rather than
/// resource-shaped, because the client only ever needs documents, assets and
/// sessions.
pub trait Backend: Send + Sync {
    /// Store a document, or learn that the server holds a different one.
    fn upsert(&self, request: UpsertDocument) -> Result<UpsertResult, ClientError>;

    /// Fetch the updates that happened after a revision.
    fn updates_since(
        &self,
        document: &str,
        since: Option<Revision>,
    ) -> Result<Vec<Update>, ClientError>;

    /// Open a play session.
    fn open_session(&self, request: OpenSession) -> Result<SessionInfo, ClientError>;

    /// Whether the backend is reachable right now.
    fn is_reachable(&self) -> bool;
}

/// A local change that has not reached the backend yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingChange {
    /// The id of the document that changed.
    pub id: String,
    /// The revision the change was based on.
    pub base_revision: Option<Revision>,
    /// The document as it is locally.
    pub payload: DocumentPayload,
}

/// What the sync engine did.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SyncOutcome {
    /// Changes that reached the backend.
    pub pushed: usize,
    /// Updates that were pulled in.
    pub pulled: usize,
    /// Documents that had to be merged because both sides changed.
    pub merged: Vec<MergeReport>,
    /// The error that stopped the run, if any.
    pub error: Option<String>,
}

/// The offline-first sync engine.
///
/// It owns a queue of pending changes, pushes them when a backend is
/// available, pulls remote updates, and merges the two when both sides
/// changed the same document. When there is no backend, or the backend is
/// down, the queue grows and nothing else changes.
pub struct SyncEngine {
    /// The configured backend, if any.
    backend: Option<Box<dyn Backend>>,
    /// Changes waiting to be pushed.
    queue: VecDeque<PendingChange>,
    /// The revision the client last saw from the backend, per document.
    seen: std::collections::BTreeMap<String, Revision>,
    /// How many times a push has failed in a row.
    consecutive_failures: u32,
}

/// How long to wait before retrying after a failure.
pub const RETRY_BACKOFF: Duration = Duration::from_secs(30);

impl SyncEngine {
    /// A sync engine with no backend: the application is local-only.
    pub fn offline() -> Self {
        Self {
            backend: None,
            queue: VecDeque::new(),
            seen: std::collections::BTreeMap::new(),
            consecutive_failures: 0,
        }
    }

    /// A sync engine that will try to reach a backend.
    pub fn with_backend(backend: Box<dyn Backend>) -> Self {
        Self {
            backend: Some(backend),
            queue: VecDeque::new(),
            seen: std::collections::BTreeMap::new(),
            consecutive_failures: 0,
        }
    }

    /// Attach or replace the backend at runtime.
    ///
    /// This is how a user signs in, or points the application at a
    /// self-hosted server, without restarting.
    pub fn set_backend(&mut self, backend: Option<Box<dyn Backend>>) {
        self.backend = backend;
        self.consecutive_failures = 0;
    }

    /// Whether a backend is configured at all.
    pub fn has_backend(&self) -> bool {
        self.backend.is_some()
    }

    /// How many changes are waiting to be pushed.
    pub fn pending(&self) -> usize {
        self.queue.len()
    }

    /// Record a local change.
    pub fn record_local_change(
        &mut self,
        document: DocumentPayload,
        base_revision: Option<Revision>,
    ) {
        let id = document.id.clone();
        self.queue.push_back(PendingChange {
            id,
            base_revision,
            payload: document,
        });
    }

    /// Push what is queued and pull what is new.
    ///
    /// This is safe to call from a background task and to call again after a
    /// failure; it never panics and it never loses a queued change.
    pub fn sync_once(&mut self) -> SyncOutcome {
        let mut outcome = SyncOutcome::default();
        let Some(backend) = self.backend.as_ref() else {
            outcome.error = Some(ClientError::NotConfigured.to_string());
            return outcome;
        };

        if !backend.is_reachable() {
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
            outcome.error =
                Some(ClientError::Unreachable("backend is not reachable".into()).to_string());
            return outcome;
        }

        // Push, oldest first.
        while let Some(pending) = self.queue.front().cloned() {
            let request = UpsertDocument {
                document: pending.payload.clone(),
                base_revision: pending.base_revision,
            };
            match backend.upsert(request) {
                Ok(result) => {
                    self.queue.pop_front();
                    outcome.pushed += 1;
                    self.consecutive_failures = 0;
                    self.seen.insert(pending.id.clone(), result.revision);

                    if !result.accepted {
                        // The server holds a different version. Merge instead
                        // of overwriting, and queue the merged result.
                        if let (Some(current), Some(local)) = (
                            result.current,
                            MapDocument::try_from(pending.payload.clone()).ok(),
                        ) {
                            if let Ok(remote) = MapDocument::try_from(current.clone()) {
                                let mut merged = local;
                                let report = pw_core::merge::merge_map(&mut merged, &remote);
                                outcome.merged.push(report);
                                self.queue.push_back(PendingChange {
                                    id: pending.id.clone(),
                                    base_revision: Some(result.revision),
                                    payload: DocumentPayload::from(merged),
                                });
                            }
                        }
                    }
                }
                Err(error) => {
                    self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                    outcome.error = Some(error.to_string());
                    break;
                }
            }
        }

        // Pull.
        let since: Vec<(String, Option<Revision>)> = self
            .seen
            .iter()
            .map(|(id, revision)| (id.clone(), Some(*revision)))
            .collect();
        for (document, revision) in since {
            match backend.updates_since(&document, revision) {
                Ok(updates) => {
                    for update in updates {
                        self.seen.insert(update.document.clone(), update.revision);
                        outcome.pulled += 1;
                    }
                }
                Err(error) => {
                    outcome.error = Some(error.to_string());
                    break;
                }
            }
        }

        outcome
    }
}

/// An in-memory backend, used by the tests and by the "demo server" mode.
#[derive(Default)]
pub struct MemoryBackend {
    documents: std::sync::Mutex<std::collections::BTreeMap<String, DocumentPayload>>,
    reachable: std::sync::atomic::AtomicBool,
}

impl MemoryBackend {
    pub fn new() -> Self {
        Self {
            documents: std::sync::Mutex::new(std::collections::BTreeMap::new()),
            reachable: std::sync::atomic::AtomicBool::new(true),
        }
    }

    /// Make the backend unreachable, to exercise the degraded path.
    pub fn set_reachable(&self, reachable: bool) {
        self.reachable
            .store(reachable, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Backend for MemoryBackend {
    fn upsert(&self, request: UpsertDocument) -> Result<UpsertResult, ClientError> {
        if !self.reachable.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ClientError::Unreachable("offline".into()));
        }
        let mut documents = self.documents.lock().expect("memory backend poisoned");
        match documents.get(&request.document.id) {
            Some(stored) if Some(stored.revision) != request.base_revision => Ok(UpsertResult {
                accepted: false,
                revision: stored.revision,
                current: Some(stored.clone()),
            }),
            _ => {
                let revision = request.document.revision;
                documents.insert(request.document.id.clone(), request.document);
                Ok(UpsertResult {
                    accepted: true,
                    revision,
                    current: None,
                })
            }
        }
    }

    fn updates_since(
        &self,
        _document: &str,
        _since: Option<Revision>,
    ) -> Result<Vec<Update>, ClientError> {
        Ok(Vec::new())
    }

    fn open_session(&self, _request: OpenSession) -> Result<SessionInfo, ClientError> {
        Err(ClientError::Failed(
            "no sessions in the memory backend".into(),
        ))
    }

    fn is_reachable(&self) -> bool {
        self.reachable.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pw_core::grid::GridSpec;

    fn payload(name: &str) -> DocumentPayload {
        DocumentPayload::from(MapDocument::new(name, GridSpec::new(70, 700, 700)))
    }

    #[test]
    fn an_offline_engine_keeps_the_queue_and_reports_no_backend() {
        let mut engine = SyncEngine::offline();
        engine.record_local_change(payload("Cave"), None);
        assert_eq!(engine.pending(), 1);

        let outcome = engine.sync_once();
        assert_eq!(outcome.pushed, 0);
        assert_eq!(engine.pending(), 1);
        assert!(outcome.error.is_some());
    }

    #[test]
    fn changes_are_pushed_when_a_backend_is_available() {
        let mut engine = SyncEngine::with_backend(Box::new(MemoryBackend::new()));
        engine.record_local_change(payload("Cave"), None);
        let outcome = engine.sync_once();
        assert_eq!(outcome.pushed, 1);
        assert_eq!(engine.pending(), 0);
    }

    #[test]
    fn an_unreachable_backend_keeps_the_queue_intact() {
        let backend = MemoryBackend::new();
        backend.set_reachable(false);
        let mut engine = SyncEngine::with_backend(Box::new(backend));
        engine.record_local_change(payload("Cave"), None);

        let outcome = engine.sync_once();
        assert_eq!(outcome.pushed, 0);
        assert_eq!(engine.pending(), 1);
        assert!(outcome.error.is_some());
    }

    #[test]
    fn a_backend_attached_at_runtime_starts_pushing_the_backlog() {
        let mut engine = SyncEngine::offline();
        engine.record_local_change(payload("Cave"), None);
        engine.record_local_change(payload("Keep"), None);
        assert_eq!(engine.pending(), 2);

        engine.set_backend(Some(Box::new(MemoryBackend::new())));
        let outcome = engine.sync_once();
        assert_eq!(outcome.pushed, 2);
        assert_eq!(engine.pending(), 0);
    }
}
