//! Characters stored in a campaign.
//!
//! One character is one JSON file under `<campaign>/characters/`, named by
//! the character's id. An avatar is copied to
//! `<campaign>/characters/avatars/<id>.<extension>` and referenced from the
//! JSON by its campaign-relative path, so a filesystem copy of the campaign
//! carries the sheet and its portrait together.
//!
//! Nothing here rewrites a note or a map session. Deleting or renaming a
//! character collects the references that would be left pointing at nothing
//! and returns them in the report; the caller decides whether to show them,
//! fix them, or leave the files alone.

use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::library::{is_image_path, session_path};
use crate::notes::{LinkKind, NoteStore, ResolvedLink};
use pw_core::character::{Character, CharacterParseError};
use pw_core::token::{Token, TokenSize};
use pw_core::Point;

/// The directory that holds a campaign's characters.
pub const CHARACTERS_DIR: &str = "characters";

/// The directory that holds character avatars.
pub const AVATARS_DIR: &str = "avatars";

/// A character error: an unreadable file, malformed JSON, or a missing one.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CharacterError {
    #[error("could not read character {path}: {reason}")]
    Read { path: PathBuf, reason: String },
    #[error("could not parse character {path}: {reason}")]
    Parse { path: PathBuf, reason: String },
    #[error("character {path} was written by a newer Planeweaver (format {found}, this build reads {supported})")]
    NewerFormat {
        path: PathBuf,
        found: u16,
        supported: u16,
    },
    #[error("could not write character {path}: {reason}")]
    Write { path: PathBuf, reason: String },
    #[error("character {0} does not exist")]
    NotFound(Uuid),
    #[error("a character name cannot be empty")]
    InvalidName,
    #[error("could not copy avatar {path}: {reason}")]
    Avatar { path: PathBuf, reason: String },
}

/// One character and the file it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct CharacterEntry {
    pub character: Character,
    pub path: PathBuf,
}

/// What a scan found.
#[derive(Debug, Clone, PartialEq)]
pub struct CharacterIndex {
    pub directory: PathBuf,
    /// Characters sorted by name and then id.
    pub characters: Vec<CharacterEntry>,
    /// Files that could not be read or parsed. One bad file does not stop
    /// the rest.
    pub errors: Vec<CharacterError>,
}

impl CharacterIndex {
    /// A character by id.
    pub fn character(&self, id: Uuid) -> Option<&CharacterEntry> {
        self.characters
            .iter()
            .find(|entry| entry.character.id == id)
    }

    /// Characters whose name matches, case-insensitively.
    pub fn by_name(&self, name: &str) -> Vec<&CharacterEntry> {
        self.characters
            .iter()
            .filter(|entry| entry.character.name().eq_ignore_ascii_case(name))
            .collect()
    }
}

/// A note that refers to a character.
#[derive(Debug, Clone, PartialEq)]
pub struct NoteReference {
    pub note: Uuid,
    pub path: PathBuf,
    pub reason: String,
}

/// A token that refers to a character.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenReference {
    /// The map whose session holds the token.
    pub map: PathBuf,
    pub token: Uuid,
    pub label: String,
    /// Whether the token is in the published snapshot rather than the
    /// working list.
    pub published: bool,
}

/// What deleting or renaming a character left pointing at it.
#[derive(Debug, Clone, PartialEq)]
pub struct CharacterChangeReport {
    pub character: Uuid,
    /// The character file.
    pub path: PathBuf,
    /// The name after a rename, or the name the deleted character had.
    pub name: String,
    /// Notes that name the character and would no longer resolve.
    pub notes: Vec<NoteReference>,
    /// Tokens whose `character` field is this id and, after a delete, no
    /// longer resolves. A rename leaves these valid and does not list them.
    pub tokens: Vec<TokenReference>,
}

impl CharacterChangeReport {
    /// Whether anything was left dangling.
    pub fn has_dangling(&self) -> bool {
        !self.notes.is_empty() || !self.tokens.is_empty()
    }
}

/// A campaign's characters and the operations around them.
#[derive(Debug, Clone)]
pub struct CharacterStore {
    campaign: PathBuf,
    characters_dir: PathBuf,
    maps_dir: PathBuf,
}

impl CharacterStore {
    /// The store for a campaign directory.
    pub fn new(campaign: impl Into<PathBuf>) -> Self {
        let campaign = campaign.into();
        let maps_dir = if campaign.join("maps").is_dir() {
            campaign.join("maps")
        } else {
            campaign.clone()
        };
        Self {
            characters_dir: campaign.join(CHARACTERS_DIR),
            campaign,
            maps_dir,
        }
    }

    /// The store for a campaign found by the library.
    pub fn from_campaign(campaign: &crate::library::Campaign) -> Self {
        Self {
            campaign: campaign.path.clone(),
            characters_dir: campaign.path.join(CHARACTERS_DIR),
            maps_dir: campaign.maps_dir.clone(),
        }
    }

    pub fn campaign_root(&self) -> &Path {
        &self.campaign
    }

    pub fn characters_dir(&self) -> &Path {
        &self.characters_dir
    }

    /// Read every character file.
    pub fn scan(&self) -> CharacterIndex {
        let mut index = CharacterIndex {
            directory: self.characters_dir.clone(),
            characters: Vec::new(),
            errors: Vec::new(),
        };
        let entries = match std::fs::read_dir(&self.characters_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return index,
            Err(error) => {
                index.errors.push(CharacterError::Read {
                    path: self.characters_dir.clone(),
                    reason: error.to_string(),
                });
                return index;
            }
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| {
                path.is_file()
                    && path
                        .extension()
                        .map(|extension| extension.eq_ignore_ascii_case("json"))
                        .unwrap_or(false)
            })
            .collect();
        paths.sort();
        for path in paths {
            match load_character_file(&path) {
                Ok(character) => index.characters.push(CharacterEntry { character, path }),
                Err(error) => index.errors.push(error),
            }
        }
        index.characters.sort_by(|left, right| {
            left.character
                .name()
                .to_lowercase()
                .cmp(&right.character.name().to_lowercase())
                .then_with(|| left.character.id.cmp(&right.character.id))
        });
        index
    }

    /// The path a character's file would have.
    pub fn path_for(&self, id: Uuid) -> PathBuf {
        self.characters_dir.join(format!("{id}.json"))
    }

    /// Read one character.
    pub fn load(&self, id: Uuid) -> Result<Character, CharacterError> {
        let path = self.path_for(id);
        if !path.is_file() {
            return Err(CharacterError::NotFound(id));
        }
        load_character_file(&path)
    }

    /// Write one character, creating the directory if needed.
    pub fn save(&self, character: &Character) -> Result<PathBuf, CharacterError> {
        let path = self.path_for(character.id);
        std::fs::create_dir_all(&self.characters_dir).map_err(|error| CharacterError::Write {
            path: path.clone(),
            reason: error.to_string(),
        })?;
        let body = character.to_json();
        atomic_write(&path, body.as_bytes()).map_err(|error| CharacterError::Write {
            path: path.clone(),
            reason: error.to_string(),
        })?;
        Ok(path)
    }

    /// Create and save a character with a fresh id.
    pub fn create(&self, name: &str) -> Result<Character, CharacterError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(CharacterError::InvalidName);
        }
        let character = Character::new(Uuid::new_v4(), name);
        self.save(&character)?;
        Ok(character)
    }

    /// Copy an image into the campaign and point the character at it.
    ///
    /// The avatar is stored under `characters/avatars/<id>.<extension>`.
    /// Replacing an avatar overwrites this app-managed file; nothing else is
    /// touched. The character is not saved automatically.
    pub fn set_avatar(
        &self,
        character: &mut Character,
        source: &Path,
    ) -> Result<PathBuf, CharacterError> {
        if !is_image_path(source) {
            return Err(CharacterError::Avatar {
                path: source.to_path_buf(),
                reason: "not an image".to_string(),
            });
        }
        if !source.is_file() {
            return Err(CharacterError::Avatar {
                path: source.to_path_buf(),
                reason: "not a file".to_string(),
            });
        }
        let extension = source
            .extension()
            .map(|extension| extension.to_string_lossy().to_lowercase())
            .unwrap_or_else(|| "png".to_string());
        let directory = self.characters_dir.join(AVATARS_DIR);
        std::fs::create_dir_all(&directory).map_err(|error| CharacterError::Avatar {
            path: source.to_path_buf(),
            reason: error.to_string(),
        })?;
        let file_name = format!("{}.{extension}", character.id);
        let destination = directory.join(&file_name);
        std::fs::copy(source, &destination).map_err(|error| CharacterError::Avatar {
            path: source.to_path_buf(),
            reason: error.to_string(),
        })?;
        character.set_avatar(Some(format!("{CHARACTERS_DIR}/{AVATARS_DIR}/{file_name}")));
        Ok(destination)
    }

    /// Build a token for a character.
    ///
    /// The token carries the character id, the character's name as its
    /// label, and its avatar when it has one.
    pub fn token_for(
        &self,
        character: Uuid,
        token_id: Uuid,
        position: Point,
        size: TokenSize,
    ) -> Result<Token, CharacterError> {
        Ok(self.load(character)?.token_at(token_id, position, size))
    }

    /// Delete a character, reporting what now points at nothing.
    ///
    /// The character file is removed. Avatars are left in place because a
    /// token may still be drawing one; notes and sessions are never
    /// rewritten.
    pub fn delete(&self, id: Uuid) -> Result<CharacterChangeReport, CharacterError> {
        let character = self.load(id)?;
        let path = self.path_for(id);
        let notes = collect_note_references(&self.campaign, &character, ReferenceMode::Delete);
        let tokens = collect_token_references(&self.maps_dir, id);
        std::fs::remove_file(&path).map_err(|error| CharacterError::Write {
            path: path.clone(),
            reason: error.to_string(),
        })?;
        Ok(CharacterChangeReport {
            character: id,
            path,
            name: character.name().to_string(),
            notes,
            tokens,
        })
    }

    /// Rename a character, reporting the notes that still use its old name.
    ///
    /// Tokens are linked by id, so they remain attached; a token whose
    /// label was the old name is the caller's business, not a dangling
    /// reference.
    pub fn rename(
        &self,
        id: Uuid,
        new_name: &str,
    ) -> Result<CharacterChangeReport, CharacterError> {
        let new_name = new_name.trim();
        if new_name.is_empty() {
            return Err(CharacterError::InvalidName);
        }
        let mut character = self.load(id)?;
        let notes = collect_note_references(&self.campaign, &character, ReferenceMode::Rename);
        character.set_name(new_name);
        let path = self.save(&character)?;
        Ok(CharacterChangeReport {
            character: id,
            path,
            name: character.name().to_string(),
            notes,
            tokens: Vec::new(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReferenceMode {
    Delete,
    Rename,
}

fn collect_note_references(
    campaign: &Path,
    character: &Character,
    mode: ReferenceMode,
) -> Vec<NoteReference> {
    let index = NoteStore::new(campaign).index();
    let id = character.id.to_string();
    let mut references: Vec<NoteReference> = Vec::new();
    for entry in &index.notes {
        let mut reason = None;
        for raw in entry.note.frontmatter.characters() {
            let by_name = raw.eq_ignore_ascii_case(character.name());
            let by_id = raw == id;
            let dangling = match mode {
                ReferenceMode::Delete => by_name || by_id,
                ReferenceMode::Rename => by_name,
            };
            if dangling {
                reason = Some(format!("frontmatter attaches the note to `{raw}`"));
                break;
            }
        }
        if reason.is_none() {
            for link in &entry.links {
                if link.kind != LinkKind::Character {
                    continue;
                }
                let by_name = link.target.eq_ignore_ascii_case(character.name());
                let by_id = link.target == id;
                let dangling = match mode {
                    ReferenceMode::Delete => by_name || by_id,
                    ReferenceMode::Rename => by_name,
                };
                if dangling {
                    reason = Some(format!("links to [[character:{}]]", link.target));
                    break;
                }
            }
        }
        if reason.is_none() {
            let points_here = entry.links.iter().any(|link| {
                matches!(
                    &link.resolved,
                    Some(ResolvedLink::Character { id, .. }) if *id == character.id
                )
            });
            if points_here && mode == ReferenceMode::Delete {
                reason = Some("links to this character".to_string());
            }
        }
        if let Some(reason) = reason {
            if !references
                .iter()
                .any(|existing| existing.note == entry.note.id)
            {
                references.push(NoteReference {
                    note: entry.note.id,
                    path: entry.path.clone(),
                    reason,
                });
            }
        }
    }
    references.sort_by(|left, right| left.path.cmp(&right.path));
    references
}

fn collect_token_references(maps_dir: &Path, id: Uuid) -> Vec<TokenReference> {
    let wanted = id.to_string();
    let mut references = Vec::new();
    let Ok(entries) = std::fs::read_dir(maps_dir) else {
        return references;
    };
    let mut maps: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_image_path(path))
        .collect();
    maps.sort();
    for map in maps {
        let session = session_path(&map);
        let Ok(body) = std::fs::read_to_string(&session) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&body) else {
            tracing::warn!(
                "could not read {} while looking for character references",
                session.display()
            );
            continue;
        };
        for (key, published) in [("tokens", false), ("published_tokens", true)] {
            let Some(tokens) = value.get(key).and_then(|tokens| tokens.as_array()) else {
                continue;
            };
            for token in tokens {
                if token.get("character").and_then(|value| value.as_str()) != Some(wanted.as_str())
                {
                    continue;
                }
                let token_id = token
                    .get("id")
                    .and_then(|value| value.as_str())
                    .and_then(|value| Uuid::parse_str(value).ok());
                let Some(token_id) = token_id else {
                    continue;
                };
                references.push(TokenReference {
                    map: map.clone(),
                    token: token_id,
                    label: token
                        .get("label")
                        .and_then(|value| value.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    published,
                });
            }
        }
    }
    references.sort_by(|left, right| {
        left.map
            .cmp(&right.map)
            .then_with(|| left.published.cmp(&right.published))
            .then_with(|| left.token.cmp(&right.token))
    });
    references
}

fn load_character_file(path: &Path) -> Result<Character, CharacterError> {
    let body = std::fs::read_to_string(path).map_err(|error| CharacterError::Read {
        path: path.to_path_buf(),
        reason: error.to_string(),
    })?;
    Character::from_json(&body).map_err(|error| match error {
        CharacterParseError::NewerFormat { found, supported } => CharacterError::NewerFormat {
            path: path.to_path_buf(),
            found,
            supported,
        },
        CharacterParseError::Json(reason) => CharacterError::Parse {
            path: path.to_path_buf(),
            reason,
        },
    })
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let temporary = path.with_extension(format!(
        "json.tmp-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&temporary, bytes)?;
    match std::fs::rename(&temporary, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(&temporary);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "planeweaver-characters-{}-{name}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(path.join("maps")).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_character_file_is_named_by_id() {
        let store = CharacterStore::new("/tmp/campaign");
        assert_eq!(
            store.path_for(Uuid::nil()),
            PathBuf::from("/tmp/campaign/characters/00000000-0000-0000-0000-000000000000.json")
        );
    }

    #[test]
    fn a_v1_file_loads_and_is_saved_as_format_two() {
        let temp = TempDir::new("v1");
        let store = CharacterStore::new(&temp.0);
        let id = Uuid::new_v4();
        let path = store.path_for(id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!(
                r#"{{"id":"{id}","name":"Old Rowan","attributes":[{{"key":"Level","value":{{"type":"number","value":3}}}}]}}"#
            ),
        )
        .unwrap();

        let character = store.load(id).unwrap();
        assert_eq!(character.name(), "Old Rowan");
        assert_eq!(character.format, 3);
        assert_eq!(character.attributes().len(), 1);
        let saved = store.save(&character).unwrap();
        let body = std::fs::read_to_string(saved).unwrap();
        assert!(body.contains("\"format\": 3"));
        assert!(body.contains("Old Rowan"));
    }

    #[test]
    fn a_newer_format_is_reported_and_not_rewritten() {
        let temp = TempDir::new("newer");
        let store = CharacterStore::new(&temp.0);
        let id = Uuid::new_v4();
        let path = store.path_for(id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let body = format!(r#"{{"format":99,"id":"{id}","name":"Future"}}"#);
        std::fs::write(&path, &body).unwrap();
        let error = store.load(id).unwrap_err();
        assert!(matches!(
            error,
            CharacterError::NewerFormat { found: 99, .. }
        ));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
        let index = store.scan();
        assert!(index.characters.is_empty());
        assert_eq!(index.errors.len(), 1);
    }

    #[test]
    fn unknown_fields_survive_a_load_edit_and_save() {
        let temp = TempDir::new("unknown");
        let store = CharacterStore::new(&temp.0);
        let id = Uuid::new_v4();
        let path = store.path_for(id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            format!(r#"{{"id":"{id}","name":"Rowan","plugin":{{"kept":true}}}}"#),
        )
        .unwrap();
        let mut character = store.load(id).unwrap();
        character.set_name("Rowan the Second");
        store.save(&character).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("Rowan the Second"));
        assert!(body.contains("\"plugin\""));
        assert!(body.contains("kept"));
    }

    #[test]
    fn a_character_name_cannot_be_empty_and_rename_keeps_the_id() {
        let temp = TempDir::new("rename");
        let store = CharacterStore::new(&temp.0);
        assert!(store.create("   ").is_err());
        let character = store.create("Rowan").unwrap();
        let path = store.path_for(character.id);
        assert!(path.is_file());
        let report = store.rename(character.id, "Captain Rowan").unwrap();
        assert_eq!(report.character, character.id);
        assert_eq!(report.name, "Captain Rowan");
        assert_eq!(store.load(character.id).unwrap().name(), "Captain Rowan");
        assert_eq!(store.path_for(character.id), path);
    }

    #[test]
    fn a_token_carries_the_link_the_name_and_the_avatar() {
        let temp = TempDir::new("token");
        let store = CharacterStore::new(&temp.0);
        let mut character = store.create("Rowan").unwrap();
        let source = temp.0.join("rowan.png");
        image::RgbaImage::from_raw(2, 2, vec![10; 16])
            .unwrap()
            .save(&source)
            .unwrap();
        store.set_avatar(&mut character, &source).unwrap();
        store.save(&character).unwrap();
        let token = store
            .token_for(
                character.id,
                Uuid::new_v4(),
                Point::new(70.0, 70.0),
                TokenSize::ONE,
            )
            .unwrap();
        assert_eq!(token.character, Some(character.id));
        assert_eq!(token.label, "Rowan");
        assert!(token.image.is_some());
    }
}
