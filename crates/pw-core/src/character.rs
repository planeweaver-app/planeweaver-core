//! Characters: the people and creatures a campaign is about.
//!
//! A character is deliberately small. It has a name, an optional avatar, and
//! a list of attributes the DM defines (`Level: 4`, `Class: Rogue`, ...).
//! Everything else a character needs — its history, its secrets, its
//! relationships — is a Markdown note attached to it, not a field on this
//! struct. That keeps the sheet open to whatever a particular campaign cares
//! about without inventing a schema for it.
//!
//! The model is pure: the avatar is a string that the persistence layer
//! resolves inside the campaign. The desktop client stores the character as
//! one JSON file and the avatar as an image beside the campaign's other
//! character files, so a filesystem copy of the campaign carries both.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::map::AssetRef;
use crate::token::{Token, TokenSize};
use crate::Point;

/// The type of an attribute's value.
///
/// Text and numbers are enough for the sheets the original application
/// supports (level, hit points, armour class, class, race). The enum is the
/// extension point: a boolean or a dice expression is a new variant, not a
/// new field on every character.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttributeType {
    Text,
    Number,
}

/// One value a character attribute can hold.
///
/// Serialised as `{ "type": "number", "value": 4 }`, so a reader that only
/// knows text still sees the field and can report an unknown type instead of
/// mistaking the number for text.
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
}

impl CharacterAttribute {
    pub fn text(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: AttributeValue::Text(value.into()),
        }
    }

    pub fn number(key: impl Into<String>, value: impl Into<f64>) -> Self {
        Self {
            key: key.into(),
            value: AttributeValue::Number(value.into()),
        }
    }
}

/// A character in a campaign.
///
/// `id` is stable across renames and survives a copy of the campaign: it is
/// written in the character's own file, never derived from its name or path.
/// `avatar` is a campaign-relative path (for example
/// `characters/avatars/<id>.png`) or `None` when the character has no
/// portrait yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Character {
    pub id: Uuid,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    #[serde(default)]
    pub attributes: Vec<CharacterAttribute>,
}

impl Character {
    /// A new character with an id, a name and no avatar or attributes.
    pub fn new(id: Uuid, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            avatar: None,
            attributes: Vec::new(),
        }
    }

    /// The attribute with this key, if the sheet has one.
    ///
    /// Keys are matched exactly. A sheet is a DM's own list, so `Level` and
    /// `level` are two attributes, not a spelling mistake to correct.
    pub fn attribute(&self, key: &str) -> Option<&CharacterAttribute> {
        self.attributes
            .iter()
            .find(|attribute| attribute.key == key)
    }

    /// Set an attribute, replacing the value when the key already exists.
    ///
    /// The order of the sheet is preserved: a replacement stays where the
    /// attribute was, and a new one is appended.
    pub fn set_attribute(&mut self, key: impl Into<String>, value: impl Into<AttributeValue>) {
        let key = key.into();
        let value = value.into();
        if let Some(attribute) = self
            .attributes
            .iter_mut()
            .find(|attribute| attribute.key == key)
        {
            attribute.value = value;
        } else {
            self.attributes.push(CharacterAttribute { key, value });
        }
    }

    /// Remove an attribute, returning its value when it was there.
    pub fn remove_attribute(&mut self, key: &str) -> Option<AttributeValue> {
        let index = self
            .attributes
            .iter()
            .position(|attribute| attribute.key == key)?;
        Some(self.attributes.remove(index).value)
    }

    /// The avatar as an asset reference, when the character has one.
    ///
    /// The reference is the campaign-relative path stored on the character.
    /// `AssetRef` is the application's opaque "name of an image the asset
    /// source knows"; for a character avatar that name is a path inside the
    /// campaign, which is what makes the portrait travel with the campaign.
    pub fn avatar_asset(&self) -> Option<AssetRef> {
        self.avatar
            .as_ref()
            .map(|avatar| AssetRef::new(avatar.clone()))
    }

    /// A token for this character at `position`.
    ///
    /// The token carries the character's id, its name as the label, and its
    /// avatar as the image when there is one. Everything else is a new
    /// token's default: the DM still decides visibility, size, colour and
    /// whether it is locked. The character link is what survives a save and
    /// a load; it is not a second copy of the sheet.
    pub fn token_at(&self, token_id: Uuid, position: Point, size: TokenSize) -> Token {
        let mut token = Token::new(token_id, position, size);
        token.label = self.name.clone();
        token.character = Some(self.id);
        token.image = self.avatar_asset();
        token
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn character() -> Character {
        Character::new(Uuid::new_v4(), "Rowan")
    }

    #[test]
    fn a_character_round_trips_through_json() {
        let mut character = character();
        character.avatar = Some("characters/avatars/rowan.png".into());
        character.set_attribute("Level", 4_i64);
        character.set_attribute("Class", "Rogue");
        character.set_attribute("AC", 15_i64);

        let body = serde_json::to_string(&character).expect("the character");
        let parsed: Character = serde_json::from_str(&body).expect("the character back");
        assert_eq!(parsed, character);
        assert_eq!(
            parsed.attribute("Level").unwrap().value.as_number(),
            Some(4.0)
        );
        assert_eq!(
            parsed.attribute("Class").unwrap().value.as_text(),
            Some("Rogue")
        );
    }

    #[test]
    fn setting_an_attribute_replaces_in_place() {
        let mut character = character();
        character.set_attribute("Level", 4_i64);
        character.set_attribute("Class", "Rogue");
        character.set_attribute("Level", 5_i64);
        assert_eq!(character.attributes.len(), 2);
        assert_eq!(character.attributes[0].key, "Level");
        assert_eq!(character.attributes[0].value.as_number(), Some(5.0));
        assert_eq!(
            character.remove_attribute("Level").unwrap().as_number(),
            Some(5.0)
        );
        assert!(character.attribute("Level").is_none());
    }

    #[test]
    fn an_old_character_file_without_new_fields_still_parses() {
        let body = r#"{
            "id": "00000000-0000-0000-0000-000000000001",
            "name": "Old Rowan",
            "attributes": [
                { "key": "Level", "value": { "type": "number", "value": 3 } }
            ]
        }"#;
        let character: Character = serde_json::from_str(body).expect("an old character");
        assert_eq!(character.name, "Old Rowan");
        assert_eq!(character.avatar, None);
        assert_eq!(character.attributes.len(), 1);
    }

    #[test]
    fn a_character_token_carries_the_link_the_label_and_the_avatar() {
        let mut character = character();
        character.avatar = Some("characters/avatars/rowan.png".into());
        let token = character.token_at(Uuid::new_v4(), Point::new(70.0, 70.0), TokenSize::ONE);
        assert_eq!(token.character, Some(character.id));
        assert_eq!(token.label, "Rowan");
        assert_eq!(
            token.image.as_ref().map(AssetRef::as_str),
            Some("characters/avatars/rowan.png")
        );
    }

    #[test]
    fn a_character_without_an_avatar_creates_a_plain_labelled_token() {
        let character = character();
        let token = character.token_at(Uuid::new_v4(), Point::new(0.0, 0.0), TokenSize::ONE);
        assert_eq!(token.character, Some(character.id));
        assert_eq!(token.label, "Rowan");
        assert_eq!(token.image, None);
    }
}
