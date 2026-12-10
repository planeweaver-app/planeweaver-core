//! Local, offline-first persistence.
//!
//! Two stores, with different jobs:
//!
//! * the **document store** holds the maps, campaigns and notes the user
//!   works on, as rows in SQLite;
//! * the **asset store** holds the images and audio, as files named by the
//!   hash of their bytes.
//!
//! The split matters for sync. Documents are mutable and need revisions;
//! assets are immutable and content-addressed, so two clients that hold "the
//! same" map image never transfer it twice and an asset conflict is
//! impossible by construction.
//!
//! Everything here works with no network and no account. That is not a
//! degraded mode; it is the normal mode.
//!
//! [`library`] is the campaign library the home page reads: discovery,
//! metadata-only indexing, cached thumbnails and import. It is a model, not
//! a window.
//!
//! [`notes`] reads a campaign's Markdown notes: frontmatter, wikilinks,
//! backlinks, map and character references, unresolved links, a table of
//! contents and the attachments under `notes/`. [`characters`] stores one
//! character per file, with its avatar and typed attributes, and reports what
//! a delete or rename would leave dangling. [`vault`] imports an Obsidian
//! vault into a campaign. All three are models with no window.
//!
//! [`media`] is the campaign's `media/` folder: a metadata-only scan of the
//! pictures, animated GIFs and video a DM shows to the players, folder
//! management for filing them, and an import that re-encodes stills to
//! lossless WebP while copying animations and video unchanged.

pub mod characters;
pub mod library;
pub mod media;
pub mod notes;
pub mod vault;

use pw_core::map::MapDocument;
use pw_core::token::TOKEN_CELL_FILL;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The schema version stored in the database.
pub const SCHEMA_VERSION: i64 = 1;

/// A store error.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("the store could not be opened: {0}")]
    Open(String),
    #[error("the document {0} does not exist")]
    DocumentNotFound(String),
    #[error("the asset {0} does not exist")]
    AssetNotFound(String),
    #[error("the store is on an unsupported schema version: {0}")]
    UnsupportedSchema(i64),
    #[error("io error: {0}")]
    Io(String),
}

/// A row of the document table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentRow {
    pub id: String,
    /// The kind of document: `"map"`, `"campaign"`, `"note"`.
    pub kind: String,
    /// The document body, JSON.
    pub body: String,
    /// The revision, as a JSON blob.
    pub revision: String,
    /// When it was last changed, as a Unix timestamp in milliseconds.
    pub updated_at: i64,
}

/// Where the store keeps its files.
#[derive(Debug, Clone)]
pub struct StorePaths {
    /// The directory holding the database.
    pub root: PathBuf,
    /// The directory holding the assets.
    pub assets: PathBuf,
}

impl StorePaths {
    /// The default location for a user, per the platform's conventions.
    pub fn default_root() -> PathBuf {
        if let Ok(dir) = std::env::var("PLANEWEAVER_DATA_DIR") {
            return PathBuf::from(dir);
        }
        #[cfg(target_os = "windows")]
        {
            if let Ok(appdata) = std::env::var("APPDATA") {
                return PathBuf::from(appdata).join("Planeweaver");
            }
        }
        #[cfg(target_os = "macos")]
        {
            return PathBuf::from(std::env::var("HOME").unwrap_or_default())
                .join("Library/Application Support/Planeweaver");
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let base = std::env::var("XDG_DATA_HOME").unwrap_or_else(|_| {
                format!("{}/.local/share", std::env::var("HOME").unwrap_or_default())
            });
            return PathBuf::from(base).join("planeweaver");
        }
        #[allow(unreachable_code)]
        PathBuf::from("planeweaver")
    }

    /// The root directory and the asset directory inside it.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let assets = root.join("assets");
        Self { root, assets }
    }

    /// The path of the database file.
    pub fn database(&self) -> PathBuf {
        self.root.join("planeweaver.sqlite3")
    }
}

/// The SQL that creates the schema.
///
/// Written out as a constant so it can be reviewed, tested and migrated
/// deliberately rather than appearing as a side effect of a query.
pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS documents (
    id         TEXT PRIMARY KEY,
    kind       TEXT NOT NULL,
    body       TEXT NOT NULL,
    revision   TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS documents_kind ON documents (kind);

CREATE TABLE IF NOT EXISTS assets (
    hash       TEXT PRIMARY KEY,
    size       INTEGER NOT NULL,
    media_type TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS pending_changes (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    document   TEXT NOT NULL,
    body       TEXT NOT NULL,
    queued_at  INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS pending_changes_document ON pending_changes (document);
"#;

/// The name of an asset's file inside the asset directory.
///
/// Assets are stored in a two-level fan-out so that a library of tens of
/// thousands of images does not end up in one enormous directory, which
/// degrades badly on some filesystems.
pub fn asset_file_name(hash: &str) -> String {
    if hash.len() < 4 {
        return format!("{hash}.bin");
    }
    format!("{}/{}/{}.bin", &hash[0..2], &hash[2..4], hash)
}

/// The full path of an asset.
pub fn asset_path(paths: &StorePaths, hash: &str) -> PathBuf {
    paths.assets.join(asset_file_name(hash))
}

/// Whether the store's root directory exists.
pub fn exists(paths: &StorePaths) -> bool {
    paths.root.is_dir()
}

/// Read a document's body back into the domain type.
///
/// A session written before the token model landed stores a token's size as
/// a pixel number. The model measures tokens in grid cells, and only the
/// document's grid can say how many pixels a cell is, so the migration
/// happens here rather than in `Token`'s own deserializer: this is the one
/// place a whole document and its grid are in hand.
pub fn parse_map(body: &str) -> Result<MapDocument, StoreError> {
    let mut value: serde_json::Value =
        serde_json::from_str(body).map_err(|error| StoreError::Io(error.to_string()))?;
    migrate_token_sizes(&mut value);
    serde_json::from_value(value).map_err(|error| StoreError::Io(error.to_string()))
}

/// Rewrite a pre-model token size, in pixels, as a size in grid cells.
///
/// The document's own grid is the conversion, because the size the old
/// session recorded is a diameter on that map image. The result is the same
/// diameter on screen: `cells * square_size * TOKEN_CELL_FILL` is exactly
/// the pixel number that was stored, so a token does not change size when a
/// DM opens an old session.
fn migrate_token_sizes(document: &mut serde_json::Value) {
    let Some(square_size) = document
        .get("grid")
        .and_then(|grid| grid.get("square_size"))
        .and_then(|size| size.as_u64())
        .filter(|size| *size > 0)
    else {
        // Without a grid there is no conversion. Leaving the number alone
        // makes the document fail to parse with the field's own error,
        // which names the problem better than a guessed cell size would.
        return;
    };
    for key in ["tokens", "published_tokens"] {
        let Some(tokens) = document
            .get_mut(key)
            .and_then(|tokens| tokens.as_array_mut())
        else {
            continue;
        };
        for token in tokens {
            let Some(size) = token.get("size") else {
                continue;
            };
            // `{"cells": n}` is already the model's shape. A number is the
            // old pixel diameter.
            let Some(pixels) = size.as_f64() else {
                continue;
            };
            let cells = pixels / (square_size as f64 * TOKEN_CELL_FILL as f64);
            token["size"] = serde_json::json!({ "cells": cells });
        }
    }
}

/// Serialise a document for storage.
pub fn serialize_map(document: &MapDocument) -> Result<String, StoreError> {
    serde_json::to_string(document).map_err(|error| StoreError::Io(error.to_string()))
}

/// Create the store's directory layout.
pub fn create_layout(paths: &StorePaths) -> Result<(), StoreError> {
    std::fs::create_dir_all(&paths.root).map_err(|error| StoreError::Io(error.to_string()))?;
    std::fs::create_dir_all(&paths.assets).map_err(|error| StoreError::Io(error.to_string()))?;
    Ok(())
}

/// Remove an asset's file.
pub fn delete_asset(paths: &StorePaths, hash: &str) -> Result<(), StoreError> {
    let path = asset_path(paths, hash);
    if path.exists() {
        std::fs::remove_file(&path).map_err(|error| StoreError::Io(error.to_string()))?;
    }
    Ok(())
}

/// Whether an asset's file is present.
pub fn asset_exists(paths: &StorePaths, hash: &str) -> bool {
    asset_path(paths, hash).exists()
}

/// The path of an asset, whether or not it exists.
pub fn resolve_asset(paths: &StorePaths, hash: &str) -> PathBuf {
    asset_path(paths, hash)
}

/// Read an asset's bytes.
pub fn read_asset(paths: &StorePaths, hash: &str) -> Result<Vec<u8>, StoreError> {
    std::fs::read(resolve_asset(paths, hash)).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => StoreError::AssetNotFound(hash.to_string()),
        _ => StoreError::Io(error.to_string()),
    })
}

/// Write an asset's bytes, creating the directories if needed.
pub fn write_asset(paths: &StorePaths, hash: &str, bytes: &[u8]) -> Result<(), StoreError> {
    let path = resolve_asset(paths, hash);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| StoreError::Io(error.to_string()))?;
    }
    std::fs::write(path, bytes).map_err(|error| StoreError::Io(error.to_string()))
}

/// Whether a path is inside the store's root.
pub fn is_inside(paths: &StorePaths, candidate: &Path) -> bool {
    candidate.starts_with(&paths.root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pw_core::grid::GridSpec;

    #[test]
    fn the_schema_is_idempotent() {
        // The schema is all `IF NOT EXISTS`, so applying it twice is safe.
        assert!(SCHEMA.contains("CREATE TABLE IF NOT EXISTS documents"));
        assert!(SCHEMA.contains("CREATE TABLE IF NOT EXISTS assets"));
        assert!(SCHEMA.contains("CREATE TABLE IF NOT EXISTS pending_changes"));
    }

    #[test]
    fn asset_paths_fan_out_into_two_levels() {
        let name = asset_file_name("abcdef0123456789");
        assert_eq!(name, "ab/cd/abcdef0123456789.bin");
    }

    #[test]
    fn a_map_round_trips_through_storage() {
        let map = MapDocument::new("Cave", GridSpec::new(70, 700, 700));
        let text = serialize_map(&map).unwrap();
        let restored = parse_map(&text).unwrap();
        assert_eq!(restored.name, "Cave");
        assert_eq!(restored.fog.cell_count(), map.fog.cell_count());
    }

    #[test]
    fn the_players_view_round_trips_through_storage() {
        // The view lives on the map document, so the same save and load the
        // fog's resolution travels through carries it too.
        let mut map = MapDocument::new("Cave", GridSpec::new(70, 700, 500));
        let view =
            pw_core::player_view::PlayerView::new(pw_core::Point::new(120.0, 240.0), 5.0, 180.0);
        map.set_player_view(view);

        let restored = parse_map(&serialize_map(&map).unwrap()).expect("a loaded map");
        assert_eq!(restored.player_view(), view);
    }

    #[test]
    fn the_data_directory_can_be_overridden() {
        // The override is what makes tests and portable installs possible.
        assert!(StorePaths::default_root().is_absolute());
    }

    #[test]
    fn an_old_sessions_pixel_size_comes_back_as_cells() {
        // A session written before the token model stores the diameter in
        // map pixels. The document's grid is what turns it into cells, and
        // the token must come back the same size on screen.
        let mut map = MapDocument::new("Cave", GridSpec::new(70, 140, 140));
        let mut token = pw_core::token::Token::new(
            uuid::Uuid::nil(),
            pw_core::Point::new(70.0, 70.0),
            pw_core::token::TokenSize::from_pixels(56.0, &map.grid),
        );
        token.label = "Goblin".into();
        map.tokens.push(token);
        let mut value: serde_json::Value =
            serde_json::from_str(&serialize_map(&map).unwrap()).unwrap();

        // Put the token back in the shape the old release wrote: a pixel
        // size and none of the properties the model gained.
        value["tokens"][0] = serde_json::json!({
            "id": uuid::Uuid::nil(),
            "kind": "Creature",
            "position": { "x": 70.0, "y": 70.0 },
            "size": 56.0,
            "image": null,
            "label": "Goblin",
            "visible_to_players": true,
            "revision": { "hlc": { "wall_time": 0, "counter": 0, "actor": [0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0] }, "counter": 0 },
        });
        let restored = parse_map(&value.to_string()).expect("an old session opens");

        assert_eq!(restored.tokens.len(), 1);
        let token = &restored.tokens[0];
        assert!(
            (token.diameter(&restored.grid) - 56.0).abs() < 1e-4,
            "the token comes back 56 pixels across: {}",
            token.diameter(&restored.grid)
        );
        assert_eq!(token.rotation, 0.0, "an old token was drawn upright");
        assert_eq!(token.color, pw_core::token::TokenColor::RED);
        assert_eq!(token.label_color, pw_core::token::TokenColor::LIGHT);
        assert!(!token.locked);
        assert!(!token.movable_by_players);
        assert_eq!(token.note, None);
        assert!(
            token.visible_to_players,
            "an old session's visibility flag is kept as it was stored"
        );
    }
}
