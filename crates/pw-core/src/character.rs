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
//! whatever the rules system. A system's sheet is another block: the built-in
//! `dnd5e` block carries the format-2 sheet and its computed API unchanged.
//! A block type this build does not know is kept as opaque JSON, shown
//! read-only and never dropped.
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
/// The built-in D&D 5e sheet block.
pub const DND5E_BLOCK_TYPE: &str = "dnd5e";
/// A block that references a campaign note.
pub const NOTES_BLOCK_TYPE: &str = "notes";

/// The data every character has, whatever the rules system.
///
/// The name and avatar live here, not at the top of the file: a character is
/// its blocks, and this is the block the core ships. `attributes` is the
/// format-1 free list, kept for a v1 file and for a campaign's own fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

impl Default for CommonBlock {
    fn default() -> Self {
        Self {
            name: String::new(),
            avatar: None,
            description: String::new(),
            attributes: Vec::new(),
            extra: BTreeMap::new(),
        }
    }
}

/// The built-in D&D 5e block. The sheet and its computed API are unchanged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Dnd5eBlock {
    #[serde(default)]
    pub sheet: Sheet,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for Dnd5eBlock {
    fn default() -> Self {
        Self {
            sheet: Sheet::default(),
            extra: BTreeMap::new(),
        }
    }
}

/// A block that attaches a campaign note to the character.
///
/// The note is referenced by id; its body stays in the campaign's `notes/`
/// tree, so the note and the character are edited in one place. A missing
/// note is shown as missing, never copied into the character.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotesBlock {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<Uuid>,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for NotesBlock {
    fn default() -> Self {
        Self {
            title: String::new(),
            note: None,
            extra: BTreeMap::new(),
        }
    }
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
/// can carry and show read-only.
#[derive(Debug, Clone, PartialEq)]
pub enum BlockKind {
    Common(CommonBlock),
    Dnd5e(Dnd5eBlock),
    Notes(NotesBlock),
    Unknown(UnknownBlock),
}

impl BlockKind {
    pub fn type_name(&self) -> &str {
        match self {
            Self::Common(_) => COMMON_BLOCK_TYPE,
            Self::Dnd5e(_) => DND5E_BLOCK_TYPE,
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

    pub fn new_dnd5e(sheet: Sheet) -> Self {
        Self::new(
            Uuid::new_v4(),
            BlockKind::Dnd5e(Dnd5eBlock {
                sheet,
                extra: BTreeMap::new(),
            }),
        )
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

    pub fn dnd5e(&self) -> Option<&Dnd5eBlock> {
        match &self.kind {
            BlockKind::Dnd5e(dnd5e) => Some(dnd5e),
            _ => None,
        }
    }

    pub fn dnd5e_mut(&mut self) -> Option<&mut Dnd5eBlock> {
        match &mut self.kind {
            BlockKind::Dnd5e(dnd5e) => Some(dnd5e),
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
            BlockKind::Dnd5e(dnd5e) => serde_json::to_value(dnd5e)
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
            DND5E_BLOCK_TYPE => serde_json::from_value::<Dnd5eBlock>(wire.data.clone())
                .map(BlockKind::Dnd5e)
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
/// The common block holds the name and avatar every character has; the D&D
/// 5e block carries the format-2 sheet unchanged. A block type this build
/// does not know stays in the list as an `UnknownBlock`, read-only in the
/// editor and never dropped.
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
    /// A new character with a common block and an empty D&D block.
    ///
    /// The app's default system is D&D 5e, so a new character starts with
    /// both blocks; the D&D block can be removed without touching the common
    /// one. A v1 file migrates to the common block only.
    pub fn new(id: Uuid, name: impl Into<String>) -> Self {
        Self {
            format: CHARACTER_FORMAT,
            id,
            blocks: vec![
                Block::new_common(CommonBlock {
                    name: name.into(),
                    ..CommonBlock::default()
                }),
                Block::new_dnd5e(Sheet::default()),
            ],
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

    pub fn dnd5e(&self) -> Option<&Dnd5eBlock> {
        self.blocks.iter().find_map(Block::dnd5e)
    }

    pub fn dnd5e_mut(&mut self) -> Option<&mut Dnd5eBlock> {
        self.blocks.iter_mut().find_map(Block::dnd5e_mut)
    }

    /// The built-in 5e sheet, when the character has that block.
    pub fn sheet(&self) -> Option<&Sheet> {
        self.dnd5e().map(|block| &block.sheet)
    }

    pub fn sheet_mut(&mut self) -> Option<&mut Sheet> {
        self.dnd5e_mut().map(|block| &mut block.sheet)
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
        Ok(legacy.into_blocks(format))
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
    #[serde(default)]
    sheet: Sheet,
    #[serde(default)]
    source: Option<CharacterSource>,
    #[serde(default)]
    revision: Revision,
    #[serde(default, flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

impl LegacyCharacter {
    fn into_blocks(self, format: u16) -> Character {
        let mut blocks = vec![Block::new_common(CommonBlock {
            name: self.name,
            avatar: self.avatar,
            description: String::new(),
            attributes: self.attributes,
            extra: BTreeMap::new(),
        })];
        // Format 1 had no sheet; format 2 did. Only a v2 file gets the D&D
        // block, so a v1 character keeps exactly what it had.
        if format >= 2 {
            blocks.push(Block::new_dnd5e(self.sheet));
        }
        Character {
            format: CHARACTER_FORMAT,
            id: self.id,
            blocks,
            source: self.source,
            revision: self.revision,
            extra: self.extra,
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

/// The sheet: every field a 5e character needs at the table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sheet {
    #[serde(default = "default_ruleset")]
    pub ruleset: String,
    #[serde(default)]
    pub encumbrance_variant: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proficiency_bonus_override: Option<i16>,
    #[serde(default)]
    pub profile: Profile,
    #[serde(default)]
    pub classes: Vec<ClassLevel>,
    #[serde(default)]
    pub abilities: Abilities,
    #[serde(default)]
    pub proficiencies: Proficiencies,
    #[serde(default)]
    pub hit_points: HitPoints,
    #[serde(default)]
    pub hit_dice: Vec<HitDicePool>,
    #[serde(default)]
    pub armour: Armour,
    #[serde(default)]
    pub speed: Speed,
    #[serde(default)]
    pub initiative: Initiative,
    #[serde(default)]
    pub attacks: Vec<Attack>,
    #[serde(default)]
    pub spellcasting: Vec<Spellcasting>,
    #[serde(default)]
    pub spell_slots: Vec<SpellSlotLevel>,
    #[serde(default)]
    pub spells: Vec<Spell>,
    #[serde(default)]
    pub inventory: Vec<Item>,
    #[serde(default)]
    pub currency: Currency,
    #[serde(default)]
    pub features: Vec<Feature>,
    #[serde(default)]
    pub resources: Vec<Resource>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concentration: Option<Concentration>,
    #[serde(default)]
    pub sharing: Sharing,
    /// Markdown. Kept as text; the first editor does not render it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

fn default_ruleset() -> String {
    "dnd5e-2014".to_string()
}

impl Default for Sheet {
    fn default() -> Self {
        Self {
            ruleset: default_ruleset(),
            encumbrance_variant: false,
            proficiency_bonus_override: None,
            profile: Profile::default(),
            classes: Vec::new(),
            abilities: Abilities::default(),
            proficiencies: Proficiencies::default(),
            hit_points: HitPoints::default(),
            hit_dice: Vec::new(),
            armour: Armour::default(),
            speed: Speed::default(),
            initiative: Initiative::default(),
            attacks: Vec::new(),
            spellcasting: Vec::new(),
            spell_slots: Vec::new(),
            spells: Vec::new(),
            inventory: Vec::new(),
            currency: Currency::default(),
            features: Vec::new(),
            resources: Vec::new(),
            conditions: Vec::new(),
            concentration: None,
            sharing: Sharing::default(),
            notes: String::new(),
            extra: BTreeMap::new(),
        }
    }
}

impl Sheet {
    /// Total level: the sum of class levels, clamped to 20.
    pub fn level(&self) -> u8 {
        self.classes
            .iter()
            .map(|class| class.level as u32)
            .sum::<u32>()
            .min(20) as u8
    }

    /// The proficiency bonus, or the override for a monster/NPC.
    pub fn proficiency_bonus(&self) -> i16 {
        if let Some(override_bonus) = self.proficiency_bonus_override {
            return override_bonus;
        }
        let level = self.level();
        if level == 0 {
            0
        } else {
            2 + ((level as i16 - 1) / 4)
        }
    }

    pub fn ability_modifier(&self, ability: Ability) -> i16 {
        (self.abilities.score(ability) - 10).div_euclid(2)
    }

    pub fn save_bonus(&self, ability: Ability) -> i16 {
        let entry = self
            .proficiencies
            .saves
            .get(&ability)
            .copied()
            .unwrap_or_default();
        self.ability_modifier(ability) + self.rank_bonus(entry.rank) + entry.bonus
    }

    pub fn skill_bonus(&self, skill: Skill) -> i16 {
        let entry = self
            .proficiencies
            .skills
            .get(&skill)
            .copied()
            .unwrap_or_default();
        self.ability_modifier(skill.ability()) + self.rank_bonus(entry.rank) + entry.bonus
    }

    pub fn passive(&self, skill: Skill) -> i16 {
        10 + self.skill_bonus(skill)
    }

    fn rank_bonus(&self, rank: ProficiencyRank) -> i16 {
        match rank {
            ProficiencyRank::Untrained => 0,
            ProficiencyRank::Half => self.proficiency_bonus() / 2,
            ProficiencyRank::Proficient => self.proficiency_bonus(),
            ProficiencyRank::Expertise => self.proficiency_bonus() * 2,
        }
    }

    pub fn initiative_total(&self) -> i16 {
        self.initiative
            .override_total
            .unwrap_or_else(|| self.ability_modifier(Ability::Dexterity) + self.initiative.bonus)
    }

    pub fn ac_total(&self) -> i16 {
        if let Some(total) = self.armour.override_total {
            return total;
        }
        let dexterity = if self.armour.add_dexterity {
            let modifier = self.ability_modifier(Ability::Dexterity);
            match self.armour.dexterity_cap {
                Some(cap) => modifier.min(cap),
                None => modifier,
            }
        } else {
            0
        };
        self.armour.base + dexterity + self.armour.bonus
    }

    pub fn attack_bonus(&self, attack: &Attack) -> i16 {
        if let Some(total) = attack.manual_total {
            return total;
        }
        self.ability_modifier(attack.ability)
            + if attack.proficient {
                self.proficiency_bonus()
            } else {
                0
            }
            + attack.magic_bonus
    }

    pub fn spell_save_dc(&self, source: &Spellcasting) -> Option<i16> {
        source.ability.map(|ability| {
            8 + self.proficiency_bonus() + self.ability_modifier(ability) + source.save_dc_bonus
        })
    }

    pub fn spell_attack_bonus(&self, source: &Spellcasting) -> Option<i16> {
        source.ability.map(|ability| {
            self.proficiency_bonus() + self.ability_modifier(ability) + source.attack_bonus
        })
    }

    pub fn carry_capacity_lb(&self) -> f64 {
        self.abilities.strength.max(0) as f64 * 15.0
    }

    pub fn total_weight_lb(&self) -> f64 {
        self.inventory
            .iter()
            .map(|item| item.quantity as f64 * item.weight_lb)
            .sum()
    }

    pub fn encumbrance(&self) -> Encumbrance {
        let weight = self.total_weight_lb();
        let strength = self.abilities.strength.max(0) as f64;
        if weight > self.carry_capacity_lb() {
            return Encumbrance::OverCapacity;
        }
        if !self.encumbrance_variant {
            return Encumbrance::Unencumbered;
        }
        if weight > strength * 10.0 {
            Encumbrance::HeavilyEncumbered
        } else if weight > strength * 5.0 {
            Encumbrance::Encumbered
        } else {
            Encumbrance::Unencumbered
        }
    }

    pub fn attuned_count(&self) -> usize {
        self.inventory.iter().filter(|item| item.attuned).count()
    }

    pub fn total_gp(&self) -> f64 {
        self.currency.cp as f64 / 100.0
            + self.currency.sp as f64 / 10.0
            + self.currency.ep as f64 / 2.0
            + self.currency.gp as f64
            + self.currency.pp as f64 * 10.0
    }

    pub fn resource_left(&self, resource: &Resource) -> u32 {
        resource.max.saturating_sub(resource.used)
    }

    /// The number of prepared spells supplied by one spellcasting row.
    pub fn prepared_count(&self, source: &Spellcasting) -> usize {
        self.spells
            .iter()
            .filter(|spell| {
                spell.source == Some(source.id)
                    && spell.prepared
                    && !spell.always_prepared
                    && spell.level > 0
            })
            .count()
    }

    /// A short rest: spend the chosen hit dice, then heal.
    pub fn short_rest(&mut self, spend: &[(Uuid, u8)], healing: i16) -> Result<(), String> {
        for (id, count) in spend {
            let Some(pool) = self.hit_dice.iter_mut().find(|pool| pool.id == *id) else {
                return Err("no such hit die".to_string());
            };
            let left = pool.total.saturating_sub(pool.spent);
            if *count > left {
                return Err("not enough hit dice".to_string());
            }
        }
        for (id, count) in spend {
            if let Some(pool) = self.hit_dice.iter_mut().find(|pool| pool.id == *id) {
                pool.spent = pool.spent.saturating_add(*count);
            }
        }
        self.hit_points.heal(healing);
        for resource in &mut self.resources {
            if resource.reset == "short_rest" {
                resource.used = 0;
            }
        }
        Ok(())
    }

    /// A long rest: restore HP, half the hit dice, slots and long-rest
    /// resources, one exhaustion level, concentration and death saves.
    pub fn long_rest(&mut self) {
        self.hit_points.current = self.hit_points.max;
        self.hit_points.temp = 0;
        self.hit_points.death_saves = DeathSaves::default();
        for pool in &mut self.hit_dice {
            let regain = (pool.total as u32 / 2).max(1) as u8;
            pool.spent = pool.spent.saturating_sub(regain);
        }
        for slot in &mut self.spell_slots {
            slot.used = 0;
        }
        for resource in &mut self.resources {
            if resource.reset == "long_rest" || resource.reset == "dawn" {
                resource.used = 0;
            }
        }
        for condition in &mut self.conditions {
            if condition.name == "exhaustion" {
                if let Some(level) = condition.exhaustion {
                    if level <= 1 {
                        condition.exhaustion = None;
                    } else {
                        condition.exhaustion = Some(level - 1);
                    }
                }
            }
        }
        self.concentration = None;
    }
}

/// One term of a computed value, for the editor's tooltip.
///
/// The key names the term's role, not its sentence: the desktop translates
/// `base`, `dexterity`, `bonus`, `proficiency`, `magic`, `rank`, `override`
/// and `ability` in its own catalogue. A term the formula skipped is absent,
/// so the editor can show exactly the arithmetic that produced the number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Term {
    pub key: &'static str,
    pub value: i16,
}

impl Sheet {
    /// The terms of the armour class total, in the order they are added.
    pub fn ac_terms(&self) -> Vec<Term> {
        if let Some(total) = self.armour.override_total {
            return vec![Term {
                key: "override",
                value: total,
            }];
        }
        let mut terms = vec![Term {
            key: "base",
            value: self.armour.base,
        }];
        if self.armour.add_dexterity {
            let modifier = self.ability_modifier(Ability::Dexterity);
            let value = match self.armour.dexterity_cap {
                Some(cap) => modifier.min(cap),
                None => modifier,
            };
            terms.push(Term {
                key: "dexterity",
                value,
            });
        }
        if self.armour.bonus != 0 {
            terms.push(Term {
                key: "bonus",
                value: self.armour.bonus,
            });
        }
        terms
    }

    /// The terms of an attack's to-hit, in the order they are added.
    pub fn attack_terms(&self, attack: &Attack) -> Vec<Term> {
        if let Some(total) = attack.manual_total {
            return vec![Term {
                key: "override",
                value: total,
            }];
        }
        let mut terms = vec![Term {
            key: "ability",
            value: self.ability_modifier(attack.ability),
        }];
        if attack.proficient {
            terms.push(Term {
                key: "proficiency",
                value: self.proficiency_bonus(),
            });
        }
        if attack.magic_bonus != 0 {
            terms.push(Term {
                key: "magic",
                value: attack.magic_bonus,
            });
        }
        terms
    }

    /// The terms of a save's total.
    pub fn save_terms(&self, ability: Ability) -> Vec<Term> {
        let entry = self
            .proficiencies
            .saves
            .get(&ability)
            .copied()
            .unwrap_or_default();
        let mut terms = vec![Term {
            key: "ability",
            value: self.ability_modifier(ability),
        }];
        let rank = self.rank_bonus(entry.rank);
        if rank != 0 {
            terms.push(Term {
                key: "rank",
                value: rank,
            });
        }
        if entry.bonus != 0 {
            terms.push(Term {
                key: "bonus",
                value: entry.bonus,
            });
        }
        terms
    }

    /// The terms of a skill's total.
    pub fn skill_terms(&self, skill: Skill) -> Vec<Term> {
        let entry = self
            .proficiencies
            .skills
            .get(&skill)
            .copied()
            .unwrap_or_default();
        let mut terms = vec![Term {
            key: "ability",
            value: self.ability_modifier(skill.ability()),
        }];
        let rank = self.rank_bonus(entry.rank);
        if rank != 0 {
            terms.push(Term {
                key: "rank",
                value: rank,
            });
        }
        if entry.bonus != 0 {
            terms.push(Term {
                key: "bonus",
                value: entry.bonus,
            });
        }
        terms
    }

    /// The terms of a spell save DC, when the source has an ability.
    pub fn spell_save_dc_terms(&self, source: &Spellcasting) -> Option<Vec<Term>> {
        let ability = source.ability?;
        let mut terms = vec![
            Term {
                key: "base",
                value: 8,
            },
            Term {
                key: "proficiency",
                value: self.proficiency_bonus(),
            },
            Term {
                key: "ability",
                value: self.ability_modifier(ability),
            },
        ];
        if source.save_dc_bonus != 0 {
            terms.push(Term {
                key: "bonus",
                value: source.save_dc_bonus,
            });
        }
        Some(terms)
    }

    /// The terms of a spell attack bonus, when the source has an ability.
    pub fn spell_attack_terms(&self, source: &Spellcasting) -> Option<Vec<Term>> {
        let ability = source.ability?;
        let mut terms = vec![
            Term {
                key: "proficiency",
                value: self.proficiency_bonus(),
            },
            Term {
                key: "ability",
                value: self.ability_modifier(ability),
            },
        ];
        if source.attack_bonus != 0 {
            terms.push(Term {
                key: "bonus",
                value: source.attack_bonus,
            });
        }
        Some(terms)
    }

    /// The terms of the initiative total.
    pub fn initiative_terms(&self) -> Vec<Term> {
        if let Some(total) = self.initiative.override_total {
            return vec![Term {
                key: "override",
                value: total,
            }];
        }
        let mut terms = vec![Term {
            key: "dexterity",
            value: self.ability_modifier(Ability::Dexterity),
        }];
        if self.initiative.bonus != 0 {
            terms.push(Term {
                key: "bonus",
                value: self.initiative.bonus,
            });
        }
        terms
    }
}

/// A profile's prose and identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    #[serde(default)]
    pub kind: CharacterKind,
    #[serde(default)]
    pub species: String,
    #[serde(default)]
    pub background: String,
    #[serde(default)]
    pub alignment: String,
    #[serde(default)]
    pub gender: String,
    #[serde(default)]
    pub player: String,
    #[serde(default)]
    pub xp: u32,
    #[serde(default)]
    pub age: String,
    #[serde(default)]
    pub height: String,
    #[serde(default)]
    pub weight: String,
    #[serde(default)]
    pub eyes: String,
    #[serde(default)]
    pub hair: String,
    #[serde(default)]
    pub appearance: String,
    #[serde(default)]
    pub personality: String,
    #[serde(default)]
    pub ideals: String,
    #[serde(default)]
    pub bonds: String,
    #[serde(default)]
    pub flaws: String,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            kind: CharacterKind::Pc,
            species: String::new(),
            background: String::new(),
            alignment: String::new(),
            gender: String::new(),
            player: String::new(),
            xp: 0,
            age: String::new(),
            height: String::new(),
            weight: String::new(),
            eyes: String::new(),
            hair: String::new(),
            appearance: String::new(),
            personality: String::new(),
            ideals: String::new(),
            bonds: String::new(),
            flaws: String::new(),
            extra: BTreeMap::new(),
        }
    }
}

/// A class and its level.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassLevel {
    pub id: Uuid,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub subclass: String,
    #[serde(default)]
    pub level: u8,
    #[serde(default)]
    pub hit_die: Die,
    #[serde(default)]
    pub caster: CasterKind,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// The six ability scores.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Abilities {
    #[serde(default = "default_score")]
    pub strength: i16,
    #[serde(default = "default_score")]
    pub dexterity: i16,
    #[serde(default = "default_score")]
    pub constitution: i16,
    #[serde(default = "default_score")]
    pub intelligence: i16,
    #[serde(default = "default_score")]
    pub wisdom: i16,
    #[serde(default = "default_score")]
    pub charisma: i16,
}

fn default_score() -> i16 {
    10
}

impl Default for Abilities {
    fn default() -> Self {
        Self {
            strength: 10,
            dexterity: 10,
            constitution: 10,
            intelligence: 10,
            wisdom: 10,
            charisma: 10,
        }
    }
}

impl Abilities {
    pub fn score(&self, ability: Ability) -> i16 {
        match ability {
            Ability::Strength => self.strength,
            Ability::Dexterity => self.dexterity,
            Ability::Constitution => self.constitution,
            Ability::Intelligence => self.intelligence,
            Ability::Wisdom => self.wisdom,
            Ability::Charisma => self.charisma,
        }
    }

    pub fn score_mut(&mut self, ability: Ability) -> &mut i16 {
        match ability {
            Ability::Strength => &mut self.strength,
            Ability::Dexterity => &mut self.dexterity,
            Ability::Constitution => &mut self.constitution,
            Ability::Intelligence => &mut self.intelligence,
            Ability::Wisdom => &mut self.wisdom,
            Ability::Charisma => &mut self.charisma,
        }
    }
}

/// The six abilities, in the order a sheet lists them.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Ability {
    #[default]
    Strength,
    Dexterity,
    Constitution,
    Intelligence,
    Wisdom,
    Charisma,
}

impl Ability {
    pub const ALL: [Ability; 6] = [
        Ability::Strength,
        Ability::Dexterity,
        Ability::Constitution,
        Ability::Intelligence,
        Ability::Wisdom,
        Ability::Charisma,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Ability::Strength => "strength",
            Ability::Dexterity => "dexterity",
            Ability::Constitution => "constitution",
            Ability::Intelligence => "intelligence",
            Ability::Wisdom => "wisdom",
            Ability::Charisma => "charisma",
        }
    }

    pub const fn short(self) -> &'static str {
        match self {
            Ability::Strength => "STR",
            Ability::Dexterity => "DEX",
            Ability::Constitution => "CON",
            Ability::Intelligence => "INT",
            Ability::Wisdom => "WIS",
            Ability::Charisma => "CHA",
        }
    }
}

/// The eighteen standard 5e skills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Skill {
    Acrobatics,
    AnimalHandling,
    Arcana,
    Athletics,
    Deception,
    History,
    Insight,
    Intimidation,
    Investigation,
    Medicine,
    Nature,
    Perception,
    Performance,
    Persuasion,
    Religion,
    SleightOfHand,
    Stealth,
    Survival,
}

impl Skill {
    pub const ALL: [Skill; 18] = [
        Skill::Acrobatics,
        Skill::AnimalHandling,
        Skill::Arcana,
        Skill::Athletics,
        Skill::Deception,
        Skill::History,
        Skill::Insight,
        Skill::Intimidation,
        Skill::Investigation,
        Skill::Medicine,
        Skill::Nature,
        Skill::Perception,
        Skill::Performance,
        Skill::Persuasion,
        Skill::Religion,
        Skill::SleightOfHand,
        Skill::Stealth,
        Skill::Survival,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Skill::Acrobatics => "acrobatics",
            Skill::AnimalHandling => "animal_handling",
            Skill::Arcana => "arcana",
            Skill::Athletics => "athletics",
            Skill::Deception => "deception",
            Skill::History => "history",
            Skill::Insight => "insight",
            Skill::Intimidation => "intimidation",
            Skill::Investigation => "investigation",
            Skill::Medicine => "medicine",
            Skill::Nature => "nature",
            Skill::Perception => "perception",
            Skill::Performance => "performance",
            Skill::Persuasion => "persuasion",
            Skill::Religion => "religion",
            Skill::SleightOfHand => "sleight_of_hand",
            Skill::Stealth => "stealth",
            Skill::Survival => "survival",
        }
    }

    pub const fn ability(self) -> Ability {
        match self {
            Skill::Acrobatics | Skill::SleightOfHand | Skill::Stealth => Ability::Dexterity,
            Skill::AnimalHandling
            | Skill::Insight
            | Skill::Medicine
            | Skill::Perception
            | Skill::Survival => Ability::Wisdom,
            Skill::Arcana
            | Skill::History
            | Skill::Investigation
            | Skill::Nature
            | Skill::Religion => Ability::Intelligence,
            Skill::Athletics => Ability::Strength,
            Skill::Deception | Skill::Intimidation | Skill::Performance | Skill::Persuasion => {
                Ability::Charisma
            }
        }
    }
}

/// How proficient a save or skill is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProficiencyRank {
    #[default]
    Untrained,
    Half,
    Proficient,
    Expertise,
}

/// Advantage on a roll.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Advantage {
    #[default]
    None,
    Advantage,
    Disadvantage,
}

/// One save's proficiency and bonus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SaveEntry {
    #[serde(default)]
    pub rank: ProficiencyRank,
    #[serde(default)]
    pub bonus: i16,
    #[serde(default)]
    pub advantage: Advantage,
}

/// One skill's proficiency and bonus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SkillEntry {
    #[serde(default)]
    pub rank: ProficiencyRank,
    #[serde(default)]
    pub bonus: i16,
    #[serde(default)]
    pub advantage: Advantage,
}

/// Saves, skills and the free-text proficiency lists.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Proficiencies {
    #[serde(default)]
    pub saves: BTreeMap<Ability, SaveEntry>,
    #[serde(default)]
    pub skills: BTreeMap<Skill, SkillEntry>,
    #[serde(default)]
    pub custom_skills: Vec<CustomSkill>,
    #[serde(default)]
    pub armour: Vec<String>,
    #[serde(default)]
    pub weapons: Vec<String>,
    #[serde(default)]
    pub tools: Vec<String>,
    #[serde(default)]
    pub languages: Vec<String>,
}

/// A homebrew skill.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomSkill {
    pub id: Uuid,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub ability: Ability,
    #[serde(default)]
    pub rank: ProficiencyRank,
    #[serde(default)]
    pub bonus: i16,
    #[serde(default)]
    pub advantage: Advantage,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Hit points and death saves.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct HitPoints {
    #[serde(default)]
    pub max: i16,
    #[serde(default)]
    pub current: i16,
    #[serde(default)]
    pub temp: i16,
    #[serde(default)]
    pub death_saves: DeathSaves,
}

impl HitPoints {
    /// Damage takes temporary HP first, then current, never below zero.
    pub fn damage(&mut self, amount: i16) {
        let amount = amount.max(0);
        let from_temp = amount.min(self.temp.max(0));
        self.temp -= from_temp;
        self.current = (self.current - (amount - from_temp)).max(0);
    }

    /// Healing caps at the maximum.
    pub fn heal(&mut self, amount: i16) {
        self.current = (self.current + amount.max(0)).min(self.max);
    }

    /// "Unhurt", "Bloodied", "Down" or "Stable", as a word the UI can key.
    pub fn band(&self) -> &'static str {
        if self.current <= 0 {
            if self.death_saves.successes >= 3 {
                "stable"
            } else {
                "down"
            }
        } else if self.max > 0 && self.current * 2 <= self.max {
            "bloodied"
        } else {
            "unhurt"
        }
    }
}

/// Death save successes and failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DeathSaves {
    #[serde(default)]
    pub successes: u8,
    #[serde(default)]
    pub failures: u8,
}

impl DeathSaves {
    pub fn clamp(&mut self) {
        self.successes = self.successes.min(3);
        self.failures = self.failures.min(3);
    }
}

/// One pool of hit dice, by die.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HitDicePool {
    pub id: Uuid,
    #[serde(default)]
    pub die: Die,
    #[serde(default)]
    pub total: u8,
    #[serde(default)]
    pub spent: u8,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// A die.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Die {
    D4,
    D6,
    #[default]
    D8,
    D10,
    D12,
    D20,
    D100,
}

impl Die {
    pub const fn sides(self) -> u8 {
        match self {
            Die::D4 => 4,
            Die::D6 => 6,
            Die::D8 => 8,
            Die::D10 => 10,
            Die::D12 => 12,
            Die::D20 => 20,
            Die::D100 => 100,
        }
    }
}

/// Armour class as base + terms, with an override.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Armour {
    #[serde(default = "default_ac_base")]
    pub base: i16,
    #[serde(default = "default_true")]
    pub add_dexterity: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dexterity_cap: Option<i16>,
    #[serde(default)]
    pub bonus: i16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_total: Option<i16>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

fn default_ac_base() -> i16 {
    10
}

fn default_true() -> bool {
    true
}

impl Default for Armour {
    fn default() -> Self {
        Self {
            base: 10,
            add_dexterity: true,
            dexterity_cap: None,
            bonus: 0,
            override_total: None,
            note: String::new(),
            extra: BTreeMap::new(),
        }
    }
}

/// Walking, flying, swimming, climbing and burrowing speeds, in feet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Speed {
    #[serde(default = "default_walk")]
    pub walk: u16,
    #[serde(default)]
    pub fly: u16,
    #[serde(default)]
    pub swim: u16,
    #[serde(default)]
    pub climb: u16,
    #[serde(default)]
    pub burrow: u16,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

fn default_walk() -> u16 {
    30
}

impl Default for Speed {
    fn default() -> Self {
        Self {
            walk: 30,
            fly: 0,
            swim: 0,
            climb: 0,
            burrow: 0,
            note: String::new(),
        }
    }
}

/// Initiative bonus, advantage and an override.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Initiative {
    #[serde(default)]
    pub bonus: i16,
    #[serde(default)]
    pub advantage: Advantage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_total: Option<i16>,
}

/// One attack.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attack {
    pub id: Uuid,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub ability: Ability,
    #[serde(default = "default_true")]
    pub proficient: bool,
    #[serde(default)]
    pub magic_bonus: i16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_total: Option<i16>,
    #[serde(default)]
    pub damage: String,
    #[serde(default)]
    pub damage_type: String,
    #[serde(default)]
    pub range: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// A spellcasting source (a class, usually).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Spellcasting {
    pub id: Uuid,
    #[serde(default)]
    pub class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ability: Option<Ability>,
    #[serde(default)]
    pub attack_bonus: i16,
    #[serde(default)]
    pub save_dc_bonus: i16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared_max: Option<u8>,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Whether a slot level is a spell slot or pact magic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SlotKind {
    #[default]
    Spell,
    Pact,
}

/// One level of spell slots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpellSlotLevel {
    pub id: Uuid,
    #[serde(default)]
    pub kind: SlotKind,
    #[serde(default)]
    pub level: u8,
    #[serde(default)]
    pub max: u8,
    #[serde(default)]
    pub used: u8,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// One spell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Spell {
    pub id: Uuid,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub level: u8,
    #[serde(default)]
    pub school: String,
    #[serde(default)]
    pub casting_time: String,
    #[serde(default)]
    pub range: String,
    #[serde(default)]
    pub components: Components,
    #[serde(default)]
    pub duration: String,
    #[serde(default)]
    pub concentration: bool,
    #[serde(default)]
    pub ritual: bool,
    #[serde(default)]
    pub prepared: bool,
    #[serde(default)]
    pub always_prepared: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Uuid>,
    #[serde(default)]
    pub attack: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save: Option<Ability>,
    #[serde(default)]
    pub damage: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// A spell's verbal, somatic and material components.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Components {
    #[serde(default)]
    pub verbal: bool,
    #[serde(default)]
    pub somatic: bool,
    #[serde(default)]
    pub material: String,
}

/// One inventory item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: Uuid,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default = "default_quantity")]
    pub quantity: u32,
    #[serde(default)]
    pub weight_lb: f64,
    #[serde(default)]
    pub value_gp: f64,
    #[serde(default)]
    pub equipped: bool,
    #[serde(default)]
    pub attuned: bool,
    #[serde(default)]
    pub requires_attunement: bool,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

fn default_quantity() -> u32 {
    1
}

/// The five coin counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Currency {
    #[serde(default)]
    pub cp: u64,
    #[serde(default)]
    pub sp: u64,
    #[serde(default)]
    pub ep: u64,
    #[serde(default)]
    pub gp: u64,
    #[serde(default)]
    pub pp: u64,
}

/// A class/species/feat feature.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Feature {
    pub id: Uuid,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<Uuid>,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// A limited-use resource.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Resource {
    pub id: Uuid,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub max: u32,
    #[serde(default)]
    pub used: u32,
    #[serde(default)]
    pub reset: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub die: Option<Die>,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// A condition, standard or homebrew.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Condition {
    pub id: Uuid,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exhaustion: Option<u8>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub duration: String,
    #[serde(default)]
    pub note: String,
    #[serde(default, flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// The one concentration row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Concentration {
    #[serde(default)]
    pub spell: String,
    #[serde(default)]
    pub note: String,
}

/// What a character shares with the players' card (Phase 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HpDisclosure {
    #[default]
    Hidden,
    Band,
    Exact,
}

/// The sharing switches.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sharing {
    #[serde(default)]
    pub shared: bool,
    #[serde(default)]
    pub hp: HpDisclosure,
    #[serde(default)]
    pub ac: bool,
    #[serde(default)]
    pub conditions: bool,
    #[serde(default)]
    pub concentration: bool,
    #[serde(default)]
    pub initiative: bool,
}

impl Default for Sharing {
    fn default() -> Self {
        Self {
            shared: false,
            hp: HpDisclosure::Hidden,
            ac: false,
            conditions: false,
            concentration: false,
            initiative: false,
        }
    }
}

/// The kind of character.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CharacterKind {
    #[default]
    Pc,
    Npc,
    Monster,
}

/// How a class casts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CasterKind {
    #[default]
    None,
    Full,
    Half,
    Third,
    Pact,
}

/// How loaded a character is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Encumbrance {
    Unencumbered,
    Encumbered,
    HeavilyEncumbered,
    OverCapacity,
}

/// One thing the editor should warn about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidationIssue {
    NameEmpty,
    AbilityOutOfRange(Ability, i16),
    ClassLevelOutOfRange(Uuid, u8),
    TotalLevelOverTwenty(u8),
    NegativeHitPoints,
    DeathSavesOutOfRange,
    SpellLevelOutOfRange(Uuid, u8),
    SlotLevelOutOfRange(Uuid, u8),
    SlotUsedOverMax(Uuid),
    PreparedOverLimit(Uuid, usize, usize),
    TooManyAttuned(usize),
    NegativeQuantity(Uuid),
    NegativeWeight(Uuid),
    ExhaustionOutOfRange(Uuid),
    MultipleExhaustion,
    HitDiceMismatch(u8, u8),
}

impl Character {
    /// The editor's warnings. Warnings never refuse a load or a save.
    pub fn validate(&self) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        if self.name().trim().is_empty() {
            issues.push(ValidationIssue::NameEmpty);
        }
        let Some(sheet) = self.sheet() else {
            return issues;
        };
        for ability in Ability::ALL {
            let score = sheet.abilities.score(ability);
            if !(1..=30).contains(&score) {
                issues.push(ValidationIssue::AbilityOutOfRange(ability, score));
            }
        }
        for class in &sheet.classes {
            if class.level > 20 {
                issues.push(ValidationIssue::ClassLevelOutOfRange(class.id, class.level));
            }
        }
        let total: u32 = sheet.classes.iter().map(|class| class.level as u32).sum();
        if total > 20 {
            issues.push(ValidationIssue::TotalLevelOverTwenty(total.min(255) as u8));
        }
        if sheet.hit_points.current < 0 || sheet.hit_points.temp < 0 {
            issues.push(ValidationIssue::NegativeHitPoints);
        }
        if sheet.hit_points.death_saves.successes > 3 || sheet.hit_points.death_saves.failures > 3 {
            issues.push(ValidationIssue::DeathSavesOutOfRange);
        }
        for spell in &sheet.spells {
            if spell.level > 9 {
                issues.push(ValidationIssue::SpellLevelOutOfRange(spell.id, spell.level));
            }
        }
        for slot in &sheet.spell_slots {
            if slot.level == 0 || slot.level > 9 {
                issues.push(ValidationIssue::SlotLevelOutOfRange(slot.id, slot.level));
            }
            if slot.used > slot.max {
                issues.push(ValidationIssue::SlotUsedOverMax(slot.id));
            }
        }
        for source in &sheet.spellcasting {
            if let Some(max) = source.prepared_max {
                let prepared = sheet.prepared_count(source);
                if prepared > max as usize {
                    issues.push(ValidationIssue::PreparedOverLimit(
                        source.id,
                        prepared,
                        max as usize,
                    ));
                }
            }
        }
        if sheet.attuned_count() > 3 {
            issues.push(ValidationIssue::TooManyAttuned(sheet.attuned_count()));
        }
        for item in &sheet.inventory {
            if item.quantity == 0 && item.weight_lb < 0.0 {
                issues.push(ValidationIssue::NegativeQuantity(item.id));
            }
            if item.weight_lb < 0.0 {
                issues.push(ValidationIssue::NegativeWeight(item.id));
            }
        }
        let mut exhaustion = 0;
        for condition in &sheet.conditions {
            if let Some(level) = condition.exhaustion {
                exhaustion += 1;
                if !(1..=6).contains(&level) {
                    issues.push(ValidationIssue::ExhaustionOutOfRange(condition.id));
                }
            }
        }
        if exhaustion > 1 {
            issues.push(ValidationIssue::MultipleExhaustion);
        }
        let dice: u32 = sheet.hit_dice.iter().map(|pool| pool.total as u32).sum();
        if !sheet.hit_dice.is_empty() && dice != total {
            issues.push(ValidationIssue::HitDiceMismatch(
                dice.min(255) as u8,
                total.min(255) as u8,
            ));
        }
        issues
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Character {
        let mut character = Character::new(Uuid::new_v4(), "Rowan");
        character.sheet_mut().unwrap().classes.push(ClassLevel {
            id: Uuid::new_v4(),
            name: "Rogue".to_string(),
            subclass: String::new(),
            level: 5,
            hit_die: Die::D8,
            caster: CasterKind::None,
            extra: BTreeMap::new(),
        });
        character.sheet_mut().unwrap().abilities = Abilities {
            strength: 10,
            dexterity: 16,
            constitution: 14,
            intelligence: 16,
            wisdom: 14,
            charisma: 8,
        };
        character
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
        assert!(character.sheet().is_none(), "v1 had no sheet");
        let round = Character::from_json(&character.to_json()).unwrap();
        assert_eq!(round, character);
        assert!(character.to_json().contains("\"format\": 3"));
        assert!(character.to_json().contains("\"type\": \"common\""));
    }

    #[test]
    fn a_v2_file_becomes_a_common_and_a_dnd5e_block() {
        let body = r#"{
            "format": 2,
            "id": "00000000-0000-0000-0000-000000000001",
            "name": "Rowan",
            "avatar": "characters/avatars/rowan.png",
            "attributes": [
                { "key": "Level", "value": { "type": "number", "value": 3 } }
            ],
            "sheet": { "abilities": { "dexterity": 16 } }
        }"#;
        let character = Character::from_json(body).unwrap();
        assert_eq!(character.format, 3);
        assert_eq!(character.name(), "Rowan");
        assert_eq!(character.avatar(), Some("characters/avatars/rowan.png"));
        assert_eq!(character.attributes().len(), 1);
        let sheet = character.sheet().expect("the v2 sheet becomes a block");
        assert_eq!(sheet.abilities.dexterity, 16);
        assert_eq!(character.blocks().len(), 2);
        assert_eq!(character.blocks()[0].type_name(), "common");
        assert_eq!(character.blocks()[1].type_name(), "dnd5e");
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
    fn a_v2_file_round_trips_and_keeps_unknown_fields() {
        let mut character = fixture();
        character
            .extra
            .insert("plugin".to_string(), serde_json::json!({"kept": true}));
        character
            .sheet_mut()
            .unwrap()
            .extra
            .insert("homebrew".to_string(), serde_json::json!(7));
        let mut item = Item {
            id: Uuid::new_v4(),
            name: "Rope".to_string(),
            kind: "gear".to_string(),
            quantity: 1,
            weight_lb: 10.0,
            value_gp: 1.0,
            equipped: false,
            attuned: false,
            requires_attunement: false,
            location: String::new(),
            notes: String::new(),
            extra: BTreeMap::new(),
        };
        item.extra
            .insert("source".to_string(), serde_json::json!("SRD"));
        character.sheet_mut().unwrap().inventory.push(item);
        let round = Character::from_json(&character.to_json()).unwrap();
        assert_eq!(round, character);
        assert_eq!(round.extra["plugin"]["kept"], true);
        assert_eq!(round.sheet().unwrap().inventory[0].extra["source"], "SRD");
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
        assert!(character.sheet().is_none(), "v1 had no sheet");
    }

    #[test]
    fn the_computed_values_match_the_document() {
        let mut character = fixture();
        let sheet = character.sheet_mut().unwrap();
        assert_eq!(sheet.level(), 5);
        assert_eq!(sheet.proficiency_bonus(), 3);
        assert_eq!(sheet.ability_modifier(Ability::Dexterity), 3);
        assert_eq!(sheet.ability_modifier(Ability::Wisdom), 2);
        assert_eq!(sheet.ability_modifier(Ability::Strength), 0);

        sheet.proficiencies.skills.insert(
            Skill::Perception,
            SkillEntry {
                rank: ProficiencyRank::Proficient,
                ..Default::default()
            },
        );
        sheet.proficiencies.skills.insert(
            Skill::Stealth,
            SkillEntry {
                rank: ProficiencyRank::Expertise,
                ..Default::default()
            },
        );
        sheet.proficiencies.saves.insert(
            Ability::Dexterity,
            SaveEntry {
                rank: ProficiencyRank::Proficient,
                ..Default::default()
            },
        );
        assert_eq!(sheet.skill_bonus(Skill::Perception), 5);
        assert_eq!(sheet.passive(Skill::Perception), 15);
        assert_eq!(sheet.skill_bonus(Skill::Stealth), 9);
        assert_eq!(sheet.passive(Skill::Stealth), 19);
        assert_eq!(sheet.save_bonus(Ability::Dexterity), 6);
        assert_eq!(sheet.save_bonus(Ability::Wisdom), 2);

        sheet.armour = Armour {
            base: 12,
            add_dexterity: true,
            bonus: 2,
            ..Default::default()
        };
        assert_eq!(sheet.ac_total(), 17);
        sheet.armour.dexterity_cap = Some(2);
        sheet.abilities.dexterity = 18;
        assert_eq!(sheet.ac_total(), 16);
        sheet.armour.override_total = Some(20);
        assert_eq!(sheet.ac_total(), 20);
        sheet.abilities.dexterity = 16;

        let attack = Attack {
            id: Uuid::new_v4(),
            name: "Rapier".to_string(),
            ability: Ability::Dexterity,
            proficient: true,
            magic_bonus: 1,
            manual_total: None,
            damage: "1d8 + 3".to_string(),
            damage_type: "piercing".to_string(),
            range: "5 ft".to_string(),
            notes: String::new(),
            extra: BTreeMap::new(),
        };
        assert_eq!(sheet.attack_bonus(&attack), 7);

        let source = Spellcasting {
            id: Uuid::new_v4(),
            class: "Wizard".to_string(),
            ability: Some(Ability::Intelligence),
            attack_bonus: 0,
            save_dc_bonus: 0,
            prepared_max: None,
            extra: BTreeMap::new(),
        };
        assert_eq!(sheet.spell_save_dc(&source), Some(14));
        assert_eq!(sheet.spell_attack_bonus(&source), Some(6));
        assert_eq!(
            sheet.spell_save_dc(&Spellcasting {
                ability: None,
                ..source.clone()
            }),
            None
        );

        sheet.initiative.bonus = 1;
        assert_eq!(sheet.initiative_total(), 4);
        assert_eq!(sheet.carry_capacity_lb(), 150.0);
        sheet.currency = Currency {
            cp: 5,
            sp: 10,
            gp: 3,
            ..Default::default()
        };
        assert_eq!(sheet.total_gp(), 4.05);
        let resource = Resource {
            id: Uuid::new_v4(),
            name: "Ki".to_string(),
            max: 5,
            used: 2,
            reset: "short_rest".to_string(),
            die: None,
            extra: BTreeMap::new(),
        };
        assert_eq!(sheet.resource_left(&resource), 3);
    }

    #[test]
    fn damage_healing_and_rests_follow_the_document() {
        let mut character = fixture();
        character.sheet_mut().unwrap().hit_points = HitPoints {
            max: 24,
            current: 17,
            temp: 5,
            ..Default::default()
        };
        character.sheet_mut().unwrap().hit_points.damage(8);
        assert_eq!(character.sheet_mut().unwrap().hit_points.temp, 0);
        assert_eq!(character.sheet_mut().unwrap().hit_points.current, 14);
        character.sheet_mut().unwrap().hit_points.heal(100);
        assert_eq!(character.sheet_mut().unwrap().hit_points.current, 24);
        character.sheet_mut().unwrap().hit_points.damage(100);
        assert_eq!(character.sheet_mut().unwrap().hit_points.current, 0);
        assert_eq!(character.sheet_mut().unwrap().hit_points.band(), "down");

        character
            .sheet_mut()
            .unwrap()
            .hit_points
            .death_saves
            .successes = 4;
        character
            .sheet_mut()
            .unwrap()
            .hit_points
            .death_saves
            .clamp();
        assert_eq!(
            character
                .sheet_mut()
                .unwrap()
                .hit_points
                .death_saves
                .successes,
            3
        );
        character.sheet_mut().unwrap().hit_points.current = 24;
        character.sheet_mut().unwrap().hit_dice.push(HitDicePool {
            id: Uuid::new_v4(),
            die: Die::D8,
            total: 5,
            spent: 4,
            extra: BTreeMap::new(),
        });
        character
            .sheet_mut()
            .unwrap()
            .spell_slots
            .push(SpellSlotLevel {
                id: Uuid::new_v4(),
                kind: SlotKind::Spell,
                level: 1,
                max: 4,
                used: 3,
                extra: BTreeMap::new(),
            });
        character.sheet_mut().unwrap().resources.push(Resource {
            id: Uuid::new_v4(),
            name: "Ki".to_string(),
            max: 5,
            used: 5,
            reset: "long_rest".to_string(),
            die: None,
            extra: BTreeMap::new(),
        });
        character.sheet_mut().unwrap().concentration = Some(Concentration {
            spell: "Bless".to_string(),
            note: String::new(),
        });
        character.sheet_mut().unwrap().long_rest();
        assert_eq!(character.sheet_mut().unwrap().hit_points.current, 24);
        assert_eq!(character.sheet_mut().unwrap().hit_points.temp, 0);
        assert_eq!(character.sheet_mut().unwrap().hit_dice[0].spent, 2);
        assert_eq!(character.sheet_mut().unwrap().spell_slots[0].used, 0);
        assert_eq!(character.sheet_mut().unwrap().resources[0].used, 0);
        assert!(character.sheet_mut().unwrap().concentration.is_none());
        assert_eq!(
            character
                .sheet_mut()
                .unwrap()
                .hit_points
                .death_saves
                .successes,
            0
        );
    }

    #[test]
    fn a_short_rest_refuses_more_dice_than_are_available() {
        let mut character = fixture();
        let pool = Uuid::new_v4();
        character.sheet_mut().unwrap().hit_dice.push(HitDicePool {
            id: pool,
            die: Die::D8,
            total: 2,
            spent: 1,
            extra: BTreeMap::new(),
        });
        assert!(character
            .sheet_mut()
            .unwrap()
            .short_rest(&[(pool, 2)], 0)
            .is_err());
        character.sheet_mut().unwrap().hit_points.max = 10;
        character.sheet_mut().unwrap().hit_points.current = 4;
        character
            .sheet_mut()
            .unwrap()
            .short_rest(&[(pool, 1)], 5)
            .unwrap();
        assert_eq!(character.sheet_mut().unwrap().hit_dice[0].spent, 2);
        assert_eq!(character.sheet_mut().unwrap().hit_points.current, 9);
    }

    #[test]
    fn the_explanations_name_the_terms_that_make_the_number() {
        let character = fixture();
        let sheet = character.sheet().unwrap();
        assert_eq!(
            sheet.ac_terms(),
            vec![
                Term {
                    key: "base",
                    value: 10
                },
                Term {
                    key: "dexterity",
                    value: 3
                }
            ]
        );
        assert_eq!(
            sheet.initiative_terms(),
            vec![Term {
                key: "dexterity",
                value: 3
            }]
        );
        let attack = Attack {
            id: Uuid::new_v4(),
            name: "Rapier".to_string(),
            ability: Ability::Dexterity,
            proficient: true,
            magic_bonus: 1,
            manual_total: None,
            damage: String::new(),
            damage_type: String::new(),
            range: String::new(),
            notes: String::new(),
            extra: BTreeMap::new(),
        };
        assert_eq!(
            sheet.attack_terms(&attack),
            vec![
                Term {
                    key: "ability",
                    value: 3
                },
                Term {
                    key: "proficiency",
                    value: 3
                },
                Term {
                    key: "magic",
                    value: 1
                }
            ]
        );
        let source = Spellcasting {
            id: Uuid::new_v4(),
            class: "Wizard".to_string(),
            ability: Some(Ability::Intelligence),
            attack_bonus: 0,
            save_dc_bonus: 0,
            prepared_max: None,
            extra: BTreeMap::new(),
        };
        assert_eq!(
            sheet.spell_save_dc_terms(&source),
            Some(vec![
                Term {
                    key: "base",
                    value: 8
                },
                Term {
                    key: "proficiency",
                    value: 3
                },
                Term {
                    key: "ability",
                    value: 3
                }
            ])
        );
        assert_eq!(
            sheet.spell_save_dc_terms(&Spellcasting {
                ability: None,
                ..source
            }),
            None
        );
    }

    #[test]
    fn validation_reports_the_documented_rules() {
        let mut character = fixture();
        character.set_name(String::new());
        character.sheet_mut().unwrap().abilities.strength = 42;
        character.sheet_mut().unwrap().hit_points.current = -1;
        character
            .sheet_mut()
            .unwrap()
            .hit_points
            .death_saves
            .failures = 4;
        character.sheet_mut().unwrap().attacks.clear();
        character.sheet_mut().unwrap().inventory = vec![Item {
            id: Uuid::new_v4(),
            name: "Rope".to_string(),
            kind: "gear".to_string(),
            quantity: 1,
            weight_lb: -1.0,
            value_gp: 0.0,
            equipped: false,
            attuned: false,
            requires_attunement: false,
            location: String::new(),
            notes: String::new(),
            extra: BTreeMap::new(),
        }];
        let issues = character.validate();
        assert!(issues.contains(&ValidationIssue::NameEmpty));
        assert!(issues.iter().any(|issue| matches!(
            issue,
            ValidationIssue::AbilityOutOfRange(Ability::Strength, 42)
        )));
        assert!(issues.contains(&ValidationIssue::NegativeHitPoints));
        assert!(issues.contains(&ValidationIssue::DeathSavesOutOfRange));
        assert!(issues
            .iter()
            .any(|issue| matches!(issue, ValidationIssue::NegativeWeight(_))));
    }
}
