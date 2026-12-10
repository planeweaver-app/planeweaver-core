//! Characters: the people and creatures a campaign is about.
//!
//! A character is one JSON file in the campaign's `characters/` directory. The
//! model here is the shared contract the desktop, the web client, the mobile
//! companion and the tests agree on: it has no filesystem or UI dependency.
//!
//! # Format 3
//!
//! A character is an ordered list of typed blocks. The `common` block holds
//! the name, avatar, description and free attributes every character has,
//! whatever the rules system. A rules system's sheet is a block a first-party
//! extension owns: this build knows no sheet type, so a `dnd5e` block is
//! opaque JSON like any other type it does not know. It is kept exactly as it
//! was read, shown read-only and never dropped.
//!
//! Format 1 (name, avatar, attributes) and format 2 (the 5e sheet) migrate on
//! read. A format newer than this build is refused without rewriting the file.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::map::{AssetRef, Revision};
use crate::token::{Token, TokenSize};
use crate::Point;

/// The format this build writes.
pub const CHARACTER_FORMAT: u16 = 3;

fn default_format() -> u16 {
    1
}

/// The type of an attribute's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttributeType {
    Text,
    Number,
}

/// One value a character attribute can hold.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "lowercase")]
pub enum AttributeValue {
    Text(String),
    Number(f64),
}

impl AttributeValue {
    pub fn attribute_type(&self) -> AttributeType {
        match self {
            Self::Text(_) => AttributeType::Text,
            Self::Number(_) => AttributeType::Number,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(value) => Some(value),
            Self::Number(_) => None,
        }
    }

    pub fn as_number(&self) -> Option<f64> {
        match self {
            Self::Number(value) => Some(*value),
            Self::Text(_) => None,
        }
    }
}

impl From<String> for AttributeValue {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<&str> for AttributeValue {
    fn from(value: &str) -> Self {
        Self::Text(value.to_string())
    }
}

impl From<f64> for AttributeValue {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl From<i64> for AttributeValue {
    fn from(value: i64) -> Self {
        Self::Number(value as f64)
    }
}

/// One named attribute on a character sheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CharacterAttribute {
    pub key: String,
    pub value: AttributeValue,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl CharacterAttribute {
    pub fn text(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: AttributeValue::Text(value.into()),
            extra: BTreeMap::new(),
        }
    }

    pub fn number(key: impl Into<String>, value: impl Into<f64>) -> Self {
        Self {
            key: key.into(),
            value: AttributeValue::Number(value.into()),
            extra: BTreeMap::new(),
        }
    }
}

/// The block type the core ships for what every character has.
pub const COMMON_BLOCK_TYPE: &str = "common";
/// A block that references a campaign note.
pub const NOTES_BLOCK_TYPE: &str = "notes";

/// The data every character has, whatever the rules system.
///
/// The name and avatar live here, not at the top of the file: a character is
/// its blocks, and this is the block the core ships. `attributes` is the
/// format-1 free list, kept for a v1 file and for a campaign's own fields.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CommonBlock {
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    /// Free text or Markdown. The editor does not render it in this pass.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<CharacterAttribute>,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// A block that attaches a campaign note to the character.
///
/// The note is referenced by id; its body stays in the campaign's `notes/`
/// tree, so the note and the character are edited in one place. A missing
/// note is shown as missing, never copied into the character.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NotesBlock {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<Uuid>,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// A block type this build does not know, kept exactly as it was read.
#[derive(Debug, Clone, PartialEq)]
pub struct UnknownBlock {
    pub block_type: String,
    pub data: serde_json::Value,
}

/// One typed block in a character's ordered list.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub id: Uuid,
    /// A display title a person chose; empty means the type's own label.
    pub title: String,
    pub kind: BlockKind,
    /// Unknown block-level keys, preserved across a read and a write.
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// What a block is. Unknown types are not an error: they are data this build
/// can carry and show read-only. That includes a rules system's sheet, such
/// as `dnd5e`, which a first-party extension owns.
#[derive(Debug, Clone, PartialEq)]
pub enum BlockKind {
    Common(CommonBlock),
    Notes(NotesBlock),
    Unknown(UnknownBlock),
}

impl BlockKind {
    pub fn type_name(&self) -> &str {
        match self {
            Self::Common(_) => COMMON_BLOCK_TYPE,
            Self::Notes(_) => NOTES_BLOCK_TYPE,
            Self::Unknown(unknown) => &unknown.block_type,
        }
    }

    pub fn is_known(&self) -> bool {
        !matches!(self, Self::Unknown(_))
    }
}

impl Block {
    pub fn new(id: Uuid, kind: BlockKind) -> Self {
        Self {
            id,
            title: String::new(),
            kind,
            extra: BTreeMap::new(),
        }
    }

    pub fn new_common(common: CommonBlock) -> Self {
        Self::new(Uuid::new_v4(), BlockKind::Common(common))
    }

    pub fn new_notes(notes: NotesBlock) -> Self {
        Self::new(Uuid::new_v4(), BlockKind::Notes(notes))
    }

    pub fn new_unknown(block_type: impl Into<String>, data: serde_json::Value) -> Self {
        Self::new(
            Uuid::new_v4(),
            BlockKind::Unknown(UnknownBlock {
                block_type: block_type.into(),
                data,
            }),
        )
    }

    pub fn type_name(&self) -> &str {
        self.kind.type_name()
    }

    pub fn is_known(&self) -> bool {
        self.kind.is_known()
    }

    pub fn common(&self) -> Option<&CommonBlock> {
        match &self.kind {
            BlockKind::Common(common) => Some(common),
            _ => None,
        }
    }

    pub fn common_mut(&mut self) -> Option<&mut CommonBlock> {
        match &mut self.kind {
            BlockKind::Common(common) => Some(common),
            _ => None,
        }
    }

    pub fn notes(&self) -> Option<&NotesBlock> {
        match &self.kind {
            BlockKind::Notes(notes) => Some(notes),
            _ => None,
        }
    }

    pub fn notes_mut(&mut self) -> Option<&mut NotesBlock> {
        match &mut self.kind {
            BlockKind::Notes(notes) => Some(notes),
            _ => None,
        }
    }
}

impl Serialize for Block {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        let data = match &self.kind {
            BlockKind::Common(common) => serde_json::to_value(common)
                .map_err(|error| serde::ser::Error::custom(error.to_string()))?,
            BlockKind::Notes(notes) => serde_json::to_value(notes)
                .map_err(|error| serde::ser::Error::custom(error.to_string()))?,
            BlockKind::Unknown(unknown) => unknown.data.clone(),
        };
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("id", &self.id)?;
        map.serialize_entry("type", self.kind.type_name())?;
        if !self.title.is_empty() {
            map.serialize_entry("title", &self.title)?;
        }
        map.serialize_entry("data", &data)?;
        for (key, value) in &self.extra {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

#[derive(Deserialize)]
struct BlockWire {
    id: Uuid,
    #[serde(rename = "type")]
    block_type: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    data: serde_json::Value,
    #[serde(default, flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

impl<'de> Deserialize<'de> for Block {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = BlockWire::deserialize(deserializer)?;
        let unknown = || {
            BlockKind::Unknown(UnknownBlock {
                block_type: wire.block_type.clone(),
                data: wire.data.clone(),
            })
        };
        let kind = match wire.block_type.as_str() {
            COMMON_BLOCK_TYPE => serde_json::from_value::<CommonBlock>(wire.data.clone())
                .map(BlockKind::Common)
                .unwrap_or_else(|_| unknown()),
            NOTES_BLOCK_TYPE => serde_json::from_value::<NotesBlock>(wire.data.clone())
                .map(BlockKind::Notes)
                .unwrap_or_else(|_| unknown()),
            _ => unknown(),
        };
        Ok(Self {
            id: wire.id,
            title: wire.title,
            kind,
            extra: wire.extra,
        })
    }
}

/// A character in a campaign: an ordered list of blocks.
///
/// The common block holds the name and avatar every character has. A block
/// type this build does not know, including a rules system's sheet, stays in
/// the list as an `UnknownBlock`, read-only in the editor and never dropped.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Character {
    /// Missing in the first format; 1 there, 2 for the sheet, 3 for blocks.
    #[serde(default = "default_format")]
    pub format: u16,
    pub id: Uuid,
    #[serde(default)]
    pub blocks: Vec<Block>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<CharacterSource>,
    /// Per-character merge revision. Zero in a file that predates it.
    #[serde(default)]
    pub revision: Revision,
    /// Unknown top-level keys, preserved across a read and a write.
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for Character {
    fn default() -> Self {
        Self {
            format: CHARACTER_FORMAT,
            id: Uuid::nil(),
            blocks: Vec::new(),
            source: None,
            revision: Revision::default(),
            extra: BTreeMap::new(),
        }
    }
}

impl Character {
    /// A new character with a common block and nothing else.
    ///
    /// A rules system's sheet belongs to a first-party extension, so the app
    /// creates no sheet block: an extension adds its own when a person asks
    /// for it. A v1 or v2 file keeps what it had.
    pub fn new(id: Uuid, name: impl Into<String>) -> Self {
        Self {
            format: CHARACTER_FORMAT,
            id,
            blocks: vec![Block::new_common(CommonBlock {
                name: name.into(),
                ..CommonBlock::default()
            })],
            source: None,
            revision: Revision::default(),
            extra: BTreeMap::new(),
        }
    }

    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    pub fn block(&self, index: usize) -> Option<&Block> {
        self.blocks.get(index)
    }

    pub fn block_mut(&mut self, index: usize) -> Option<&mut Block> {
        self.blocks.get_mut(index)
    }

    pub fn add_block(&mut self, block: Block) {
        self.blocks.push(block);
    }

    pub fn remove_block(&mut self, index: usize) -> Option<Block> {
        (index < self.blocks.len()).then(|| self.blocks.remove(index))
    }

    pub fn move_block(&mut self, index: usize, delta: isize) -> bool {
        if index >= self.blocks.len() {
            return false;
        }
        let target = (index as isize + delta).clamp(0, self.blocks.len() as isize - 1) as usize;
        if target == index {
            return false;
        }
        self.blocks.swap(index, target);
        true
    }

    pub fn common(&self) -> Option<&CommonBlock> {
        self.blocks.iter().find_map(Block::common)
    }

    pub fn common_mut(&mut self) -> Option<&mut CommonBlock> {
        self.blocks.iter_mut().find_map(Block::common_mut)
    }

    /// The common block, created if a malformed file had none.
    pub fn ensure_common(&mut self) -> &mut CommonBlock {
        if self.blocks.iter().all(|block| block.common().is_none()) {
            self.blocks
                .insert(0, Block::new_common(CommonBlock::default()));
        }
        self.blocks
            .iter_mut()
            .find_map(Block::common_mut)
            .expect("a common block was just ensured")
    }

    pub fn name(&self) -> &str {
        self.common()
            .map(|common| common.name.as_str())
            .unwrap_or("")
    }

    pub fn set_name(&mut self, name: impl Into<String>) {
        self.ensure_common().name = name.into();
    }

    pub fn avatar(&self) -> Option<&str> {
        self.common().and_then(|common| common.avatar.as_deref())
    }

    pub fn set_avatar(&mut self, avatar: Option<String>) {
        self.ensure_common().avatar = avatar;
    }

    /// The avatar as an asset reference, when the character has one.
    pub fn avatar_asset(&self) -> Option<AssetRef> {
        self.avatar()
            .map(|avatar| AssetRef::new(avatar.to_string()))
    }

    pub fn attributes(&self) -> &[CharacterAttribute] {
        self.common()
            .map(|common| common.attributes.as_slice())
            .unwrap_or(&[])
    }

    pub fn attributes_mut(&mut self) -> &mut Vec<CharacterAttribute> {
        &mut self.ensure_common().attributes
    }

    /// The attribute with this key, if the common block has one.
    pub fn attribute(&self, key: &str) -> Option<&CharacterAttribute> {
        self.attributes()
            .iter()
            .find(|attribute| attribute.key == key)
    }

    /// Set an attribute, replacing the value when the key already exists.
    pub fn set_attribute(&mut self, key: impl Into<String>, value: impl Into<AttributeValue>) {
        let key = key.into();
        let value = value.into();
        let attributes = self.attributes_mut();
        if let Some(attribute) = attributes.iter_mut().find(|attribute| attribute.key == key) {
            attribute.value = value;
        } else {
            attributes.push(CharacterAttribute {
                key,
                value,
                extra: BTreeMap::new(),
            });
        }
    }

    /// Remove an attribute, returning its value when it was there.
    pub fn remove_attribute(&mut self, key: &str) -> Option<AttributeValue> {
        let attributes = self.attributes_mut();
        let index = attributes
            .iter()
            .position(|attribute| attribute.key == key)?;
        Some(attributes.remove(index).value)
    }

    /// A token for this character at `position`.
    pub fn token_at(&self, token_id: Uuid, position: Point, size: TokenSize) -> Token {
        let mut token = Token::new(token_id, position, size);
        token.label = self.name().to_string();
        token.character = Some(self.id);
        token.image = self.avatar_asset();
        token
    }

    /// Read a file body, migrating formats 1 and 2 and refusing a newer one.
    pub fn from_json(body: &str) -> Result<Self, CharacterParseError> {
        let value: serde_json::Value = serde_json::from_str(body)
            .map_err(|error| CharacterParseError::Json(error.to_string()))?;
        let format = value
            .get("format")
            .and_then(|value| value.as_u64())
            .map(|value| value as u16)
            .unwrap_or(1);
        if format > CHARACTER_FORMAT {
            return Err(CharacterParseError::NewerFormat {
                found: format,
                supported: CHARACTER_FORMAT,
            });
        }
        if format >= 3 {
            let mut character: Self = serde_json::from_value(value)
                .map_err(|error| CharacterParseError::Json(error.to_string()))?;
            character.format = CHARACTER_FORMAT;
            return Ok(character);
        }
        let legacy: LegacyCharacter = serde_json::from_value(value)
            .map_err(|error| CharacterParseError::Json(error.to_string()))?;
        Ok(legacy.into_blocks())
    }

    /// The exact bytes written to disk.
    pub fn to_json(&self) -> String {
        let mut character = self.clone();
        character.format = CHARACTER_FORMAT;
        let mut body = serde_json::to_string_pretty(&character).expect("a character serialises");
        body.push('\n');
        body
    }
}

/// A format-1 or format-2 file, before blocks.
#[derive(Debug, Deserialize)]
struct LegacyCharacter {
    id: Uuid,
    #[serde(default)]
    name: String,
    #[serde(default)]
    avatar: Option<String>,
    #[serde(default)]
    attributes: Vec<CharacterAttribute>,
    /// The format-2 sheet, kept as read: this build does not parse it.
    #[serde(default)]
    sheet: Option<serde_json::Value>,
    #[serde(default)]
    source: Option<CharacterSource>,
    #[serde(default)]
    revision: Revision,
    #[serde(default, flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

impl LegacyCharacter {
    fn into_blocks(self) -> Character {
        let mut blocks = vec![Block::new_common(CommonBlock {
            name: self.name,
            avatar: self.avatar,
            description: String::new(),
            attributes: self.attributes,
            extra: BTreeMap::new(),
        })];
        // Format 1 had no sheet; format 2 did. A v2 sheet becomes an opaque
        // `dnd5e` block, byte for byte: this build does not parse it and a
        // first-party extension owns it. A v1 character keeps exactly what it
        // had.
        if let Some(sheet) = self.sheet {
            blocks.push(Block::new_unknown("dnd5e", sheet));
        }
        // The format is a field of the migrated character, not an unknown key.
        let mut extra = self.extra;
        extra.remove("format");
        Character {
            format: CHARACTER_FORMAT,
            id: self.id,
            blocks,
            source: self.source,
            revision: self.revision,
            extra,
        }
    }
}

/// Why a character file could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CharacterParseError {
    #[error("the character is not valid JSON: {0}")]
    Json(String),
    #[error("the character was written by a newer Planeweaver (format {found}, this build reads {supported})")]
    NewerFormat { found: u16, supported: u16 },
}

/// Provenance of an imported character. The extension supplies the provider
/// fields; the host supplies the preserved file and the import time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CharacterSource {
    pub provider: String,
    pub remote_id: String,
    pub url: String,
    pub schema_version: u32,
    pub archive_name: String,
    pub raw: String,
    pub imported_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture_url: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Character {
        let mut character = Character::new(Uuid::new_v4(), "Rowan");
        character.set_attribute("Class", "Rogue");
        character.set_attribute("Level", 5);
        character
    }

    #[test]
    fn a_new_character_has_one_common_block_and_no_sheet() {
        let character = fixture();
        assert_eq!(character.blocks().len(), 1);
        assert_eq!(character.blocks()[0].type_name(), "common");
        assert!(character.blocks()[0].is_known());
        assert!(character
            .blocks()
            .iter()
            .all(|block| block.type_name() != "dnd5e"));
    }

    #[test]
    fn a_v1_file_loads_as_format_three_with_its_attributes() {
        let body = r#"{
            "id": "00000000-0000-0000-0000-000000000001",
            "name": "Old Rowan",
            "attributes": [
                { "key": "Level", "value": { "type": "number", "value": 3 } },
                { "key": "Class", "value": { "type": "text", "value": "Rogue" } }
            ]
        }"#;
        let character = Character::from_json(body).unwrap();
        assert_eq!(character.format, 3);
        assert_eq!(character.name(), "Old Rowan");
        assert_eq!(character.attributes().len(), 2);
        assert_eq!(character.blocks().len(), 1, "v1 had no sheet");
        let round = Character::from_json(&character.to_json()).unwrap();
        assert_eq!(round, character);
        assert!(character.to_json().contains("\"format\": 3"));
        assert!(character.to_json().contains("\"type\": \"common\""));
    }

    #[test]
    fn a_v2_sheet_becomes_an_opaque_dnd5e_block_with_its_data_unchanged() {
        let body = r#"{
            "format": 2,
            "id": "00000000-0000-0000-0000-000000000001",
            "name": "Rowan",
            "avatar": "characters/avatars/rowan.png",
            "attributes": [
                { "key": "Level", "value": { "type": "number", "value": 3 } }
            ],
            "sheet": { "ruleset": "dnd5e-2014", "abilities": { "dexterity": 16 } }
        }"#;
        let character = Character::from_json(body).unwrap();
        assert_eq!(character.format, 3);
        assert_eq!(character.name(), "Rowan");
        assert_eq!(character.avatar(), Some("characters/avatars/rowan.png"));
        assert_eq!(character.attributes().len(), 1);
        assert_eq!(character.blocks().len(), 2);
        assert_eq!(character.blocks()[0].type_name(), "common");
        assert_eq!(character.blocks()[1].type_name(), "dnd5e");
        assert!(!character.blocks()[1].is_known(), "the sheet is opaque");
        let BlockKind::Unknown(unknown) = &character.blocks()[1].kind else {
            panic!("the sheet is not a known block");
        };
        assert_eq!(
            unknown.data,
            serde_json::json!({
                "ruleset": "dnd5e-2014",
                "abilities": { "dexterity": 16 }
            })
        );
        let written = character.to_json();
        let parsed: serde_json::Value = serde_json::from_str(&written).unwrap();
        assert!(parsed.get("sheet").is_none(), "the v2 key is gone");
        assert_eq!(parsed["format"], 3, "the format is written once");
        assert_eq!(parsed["blocks"][1]["type"], "dnd5e");
        assert_eq!(parsed["blocks"][1]["data"]["abilities"]["dexterity"], 16);
        let round = Character::from_json(&written).unwrap();
        assert_eq!(round, character);
    }

    #[test]
    fn a_v2_file_without_a_sheet_gets_only_the_common_block() {
        let body = r#"{
            "format": 2,
            "id": "00000000-0000-0000-0000-000000000001",
            "name": "Rowan"
        }"#;
        let character = Character::from_json(body).unwrap();
        assert_eq!(character.blocks().len(), 1);
        assert_eq!(character.blocks()[0].type_name(), "common");
    }

    #[test]
    fn a_dnd5e_block_is_opaque_and_an_edit_keeps_the_file_byte_for_byte() {
        // Deliberately unsorted keys: the block is not this build's data, so
        // its order must survive a read and a write untouched.
        let body = r#"{
            "format": 3,
            "id": "00000000-0000-0000-0000-000000000001",
            "blocks": [
                { "id": "00000000-0000-0000-0000-000000000002", "type": "common", "data": { "name": "Rowan" } },
                {
                    "id": "00000000-0000-0000-0000-000000000003",
                    "type": "dnd5e",
                    "title": "D&D 5e",
                    "data": {
                        "zeta": { "nested": [1, 2, 3], "alpha": "first" },
                        "abilities": { "dexterity": 16, "charisma": 8 },
                        "ruleset": "dnd5e-2014"
                    }
                }
            ]
        }"#;
        let opened = Character::from_json(body).unwrap();
        assert_eq!(opened.blocks().len(), 2);
        assert_eq!(opened.blocks()[1].type_name(), "dnd5e");
        assert_eq!(opened.blocks()[1].title, "D&D 5e");
        assert!(!opened.blocks()[1].is_known());

        let before = opened.to_json();
        // The key order of the opaque data is the file's, not this build's.
        let zeta = before.find("\"zeta\"").unwrap();
        let alpha = before.find("\"alpha\"").unwrap();
        assert!(zeta < alpha, "the opaque data keeps its key order");

        let mut edited = Character::from_json(&before).unwrap();
        edited.set_name("Rowan the Quick");
        let after = edited.to_json();

        // Everything except the common block's name is byte for byte what it
        // was, the dnd5e block included.
        let expected = before.replace("\"name\": \"Rowan\"", "\"name\": \"Rowan the Quick\"");
        assert_eq!(after, expected);
    }

    #[test]
    fn an_unknown_block_is_kept_as_opaque_json_and_survives_a_round_trip() {
        let body = r#"{
            "format": 3,
            "id": "00000000-0000-0000-0000-000000000001",
            "blocks": [
                { "id": "00000000-0000-0000-0000-000000000002", "type": "common", "data": { "name": "Rowan" } },
                { "id": "00000000-0000-0000-0000-000000000003", "type": "acme/widget", "title": "Widget", "data": { "size": 3, "tags": ["a", "b"] } }
            ]
        }"#;
        let character = Character::from_json(body).unwrap();
        assert_eq!(character.blocks().len(), 2);
        assert_eq!(character.blocks()[1].type_name(), "acme/widget");
        assert!(!character.blocks()[1].is_known());
        let round = Character::from_json(&character.to_json()).unwrap();
        assert_eq!(round, character);
        assert!(round.to_json().contains("\"acme/widget\""));
        assert!(round.to_json().contains("\"size\": 3"));
    }

    #[test]
    fn a_v3_file_round_trips_and_keeps_unknown_fields() {
        let mut character = fixture();
        character
            .extra
            .insert("plugin".to_string(), serde_json::json!({"kept": true}));
        character.add_block(Block::new_unknown(
            "acme/widget",
            serde_json::json!({"source": "SRD"}),
        ));
        let round = Character::from_json(&character.to_json()).unwrap();
        assert_eq!(round, character);
        assert_eq!(round.extra["plugin"]["kept"], true);
        let BlockKind::Unknown(unknown) = &round.blocks()[1].kind else {
            panic!("the widget stays opaque");
        };
        assert_eq!(unknown.data["source"], "SRD");
    }

    #[test]
    fn a_newer_format_is_refused_and_the_file_is_left_alone() {
        let error = Character::from_json(
            r#"{"format": 99, "id": "00000000-0000-0000-0000-000000000001", "name": "X"}"#,
        )
        .unwrap_err();
        assert_eq!(
            error,
            CharacterParseError::NewerFormat {
                found: 99,
                supported: CHARACTER_FORMAT
            }
        );
    }

    #[test]
    fn a_missing_format_is_one_and_a_missing_sheet_is_empty() {
        let character =
            Character::from_json(r#"{"id": "00000000-0000-0000-0000-000000000001", "name": "X"}"#)
                .unwrap();
        assert_eq!(character.format, 3);
        assert!(character
            .blocks()
            .iter()
            .all(|block| block.type_name() != "dnd5e"));
    }

    #[test]
    fn the_common_block_edits_its_attributes_and_the_block_list_moves() {
        let mut character = fixture();
        assert_eq!(
            character.attribute("Level").map(|entry| &entry.value),
            Some(&AttributeValue::Number(5.0))
        );
        character.set_attribute("Level", 6);
        assert_eq!(
            character.attribute("Level").map(|entry| &entry.value),
            Some(&AttributeValue::Number(6.0))
        );
        assert_eq!(
            character.remove_attribute("Class"),
            Some(AttributeValue::Text("Rogue".to_string()))
        );
        assert!(character.attribute("Class").is_none());

        character.add_block(Block::new_notes(NotesBlock::default()));
        assert_eq!(character.blocks().len(), 2);
        assert!(character.move_block(1, -1));
        assert_eq!(character.blocks()[0].type_name(), "notes");
        let removed = character.remove_block(0).expect("a block was there");
        assert_eq!(removed.type_name(), "notes");
        assert!(!character.move_block(4, 1));

        let mut malformed = Character::default();
        malformed.blocks.clear();
        assert_eq!(malformed.ensure_common().name, "");
        assert_eq!(malformed.blocks().len(), 1);
    }
}
