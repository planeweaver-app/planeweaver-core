//! Wire types shared by the Planeweaver backend and its clients.
//!
//! These are a *projection* of the domain types in `pw-core`, not a fork of
//! them. The conversion is explicit so that a change to the domain cannot
//! silently change the protocol: [`From`] and [`TryFrom`] implementations
//! live next to the types they convert.
//!
//! The protocol is deliberately small and boring:
//!
//! * `POST /v1/documents/:id` — upsert a document, with its revision.
//! * `GET /v1/documents/:id?since=<revision>` — fetch what changed.
//! * `GET /v1/documents/:id/updates?since=<revision>` — a long-poll feed of
//!   updates, one JSON document per message.
//! * `POST /v1/assets` — upload a content-addressed asset, returned by hash.
//! * `GET /v1/assets/:hash` — download an asset.
//! * `POST /v1/sessions` — open a play session.
//! * `GET /v1/sessions/:id/events` — the session event feed.
//!
//! Everything is JSON over HTTPS, with WebSocket as an upgrade on the
//! updates endpoint when the client wants lower latency.

use pw_core::hlc::Hlc;
use pw_core::map::MapDocument;
use pw_core::map::Revision;
use pw_core::token::Token;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The version of this wire protocol.
pub const PROTOCOL_VERSION: &str = "1";

/// A document as it travels over the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentPayload {
    pub id: String,
    /// The kind of document, e.g. `"map"`.
    pub kind: String,
    /// The document's own revision.
    pub revision: Revision,
    /// The body, already shaped for this protocol version.
    pub body: serde_json::Value,
}

/// A request to upsert a document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpsertDocument {
    pub document: DocumentPayload,
    /// The revision the client believed was current when it made the change.
    ///
    /// The server compares this with the stored revision and, if they differ,
    /// answers with the stored document instead of overwriting, so the client
    /// can merge instead of losing work.
    pub base_revision: Option<Revision>,
}

/// The answer to an upsert.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpsertResult {
    /// Whether the client's version was stored as-is.
    pub accepted: bool,
    /// The revision now stored.
    pub revision: Revision,
    /// The stored document, present when the client's version was not
    /// accepted and it needs to merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<DocumentPayload>,
}

/// A change feed entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Update {
    pub document: String,
    pub revision: Revision,
    pub body: serde_json::Value,
    /// Which member of the session produced this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

/// A request to open a play session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenSession {
    pub campaign: String,
    /// A human-readable name for the session.
    pub name: String,
}

/// An open session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub campaign: String,
    pub name: String,
    /// The members, by id.
    pub members: BTreeMap<String, SessionMember>,
    /// The current map, if the session has one open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_document: Option<String>,
}

/// A member of a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionMember {
    pub id: String,
    pub name: String,
    /// What the member may do.
    pub role: SessionRole,
}

/// What a session member may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRole {
    /// Full control.
    Gamemaster,
    /// May see and move their own tokens.
    Player,
    /// May only watch.
    Observer,
}

/// An event in a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionEvent {
    pub session: String,
    pub at: Hlc,
    pub kind: SessionEventKind,
}

/// The kinds of session event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEventKind {
    /// A member joined.
    MemberJoined { member: String },
    /// A member left.
    MemberLeft { member: String },
    /// A document was opened by the session.
    DocumentOpened { document: String },
    /// A token moved.
    TokenMoved {
        document: String,
        token: String,
        to: [f32; 2],
    },
    /// Fog changed.
    FogChanged { document: String, cells: u32 },
}

/// An error the server returns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiError {
    /// A stable, machine-readable code.
    pub code: String,
    /// A human-readable message.
    pub message: String,
    /// The revision the server holds, when the error is a revision conflict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_revision: Option<Revision>,
}

impl From<MapDocument> for DocumentPayload {
    fn from(document: MapDocument) -> Self {
        let body = serde_json::to_value(&document).unwrap_or(serde_json::Value::Null);
        Self {
            id: document.id.to_string(),
            kind: "map".into(),
            revision: document.revision,
            body,
        }
    }
}

impl TryFrom<DocumentPayload> for MapDocument {
    type Error = serde_json::Error;

    fn try_from(payload: DocumentPayload) -> Result<Self, Self::Error> {
        serde_json::from_value(payload.body)
    }
}

/// A token, flattened for the wire.
pub fn token_payload(token: &Token) -> serde_json::Value {
    serde_json::to_value(token).unwrap_or(serde_json::Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pw_core::grid::GridSpec;

    #[test]
    fn a_map_document_round_trips_through_the_wire_type() {
        let map = MapDocument::new("Cave", GridSpec::new(70, 700, 700));
        let payload = DocumentPayload::from(map.clone());
        let restored = MapDocument::try_from(payload).unwrap();
        assert_eq!(restored.name, "Cave");
        assert_eq!(restored.fog.cell_count(), map.fog.cell_count());
    }
}
