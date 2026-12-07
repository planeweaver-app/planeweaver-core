//! Data events.
//!
//! Everything the application does to a document is described by an
//! `AppEvent`. The extension API in `pw-extension-api` exposes this type so
//! extensions can observe and react to what happens without the core binary
//! knowing they exist.
//!
//! The type lives in `pw-core` (not in the UI crate) so that the web client
//! and the backend can use the same vocabulary.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::grid::Cell;
use crate::hlc::Hlc;
use crate::map::AssetRef;
use crate::projection::Projection;
use crate::Point;

/// What happened.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AppEvent {
    /// A map was opened.
    DocumentOpened { document: Uuid },
    /// A map was closed.
    DocumentClosed { document: Uuid },
    /// The grid geometry changed; the fog grid was resized to match.
    GridChanged { document: Uuid },
    /// One or more fog cells changed visibility.
    FogChanged {
        document: Uuid,
        /// The cells that changed.
        cells: Vec<Cell>,
    },
    /// A token was moved.
    TokenMoved {
        document: Uuid,
        token: Uuid,
        from: Point,
        to: Point,
    },
    /// A token was added.
    TokenAdded { document: Uuid, token: Uuid },
    /// A token was removed.
    TokenRemoved { document: Uuid, token: Uuid },
    /// A layer's properties changed.
    LayerChanged { document: Uuid, layer: Uuid },
    /// A light source changed.
    LightChanged { document: Uuid, light: Uuid },
    /// The camera or viewport changed.
    ViewportChanged {
        document: Uuid,
        projection: Projection,
    },
    /// A new asset was imported into the library.
    AssetImported { asset: AssetRef },
    /// The sync state changed.
    SyncStateChanged { state: SyncState },
}

/// Where the client stands relative to the optional backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncState {
    /// No backend configured: the app is local-only and always offline.
    LocalOnly,
    /// A backend is configured and reachable.
    Online,
    /// A backend is configured but unreachable; the app keeps working.
    Offline,
    /// Sync is paused by the user.
    Paused,
}

impl SyncState {
    /// Whether the app can keep working without the backend.
    ///
    /// It always can; this exists so the UI can say so out loud.
    pub fn is_degraded(&self) -> bool {
        matches!(self, SyncState::Offline | SyncState::LocalOnly)
    }
}

/// An event together with the timestamp at which it happened.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimedEvent {
    pub hlc: Hlc,
    pub event: AppEvent,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_only_is_reported_as_degraded() {
        assert!(SyncState::LocalOnly.is_degraded());
        assert!(SyncState::Offline.is_degraded());
        assert!(!SyncState::Online.is_degraded());
    }
}
