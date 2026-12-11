//! Campaign notes: Markdown files under a campaign's `notes/` directory.
//!
//! This is the model under the note editor that comes later. It has no
//! window and no GPU dependency: it reads Markdown, YAML frontmatter and the
//! files a note embeds, and it answers what the editor and the map page will
//! ask — which notes exist, what a note links to, what links back to it, what
//! it attaches to, and which references no longer resolve.
//!
//! # Layout
//!
//! A note is a `.md` file anywhere under `<campaign>/notes/`. Attachments are
//! every other file under that tree; the convention is
//! `<campaign>/notes/attachments/`, but a note may keep its files in its own
//! subdirectory. A note references an attachment either with a normal
//! relative Markdown link (`![](attachments/keep.png)`), resolved from the
//! note's own directory, or with an Obsidian embed (`![[keep.png]]`), which
//! is looked for by name under `notes/` when the relative path does not
//! resolve. Because both the note and its attachments live under `notes/`, a
//! filesystem copy of the campaign carries the whole note graph.
//!
//! # The file
//!
//! ```markdown
//! ---
//! id: 0d9f5c2e-3d6a-5c1e-8b0d-8f5a2c6e9b11
//! title: The Keep
//! maps:
//!   - maps/Keep.png
//! characters:
//!   - Rowan
//! tags: [keep, factions]       # a field this crate does not interpret
//! ---
//!
//! # The Keep
//!
//! The gate is held by [[Rowan|the captain]]. See [[Watchtower#The stair]].
//! The plan is in ![[attachments/keep-plan.png]].
//! ```
//!
//! The body is CommonMark plus GFM (tables, task lists, strikethrough,
//! autolinks). `id` and `title` are the fields this crate writes; `maps` and
//! `characters` attach the note to a map and a character. Every other field
//! is preserved on a round trip, including nested maps and sequences, so a
//! note can carry whatever a vault's plugins wrote.
//!
//! # References
//!
//! * `[[Some note]]` — a note link, optionally `[[Some note|alias]]` and
//!   `[[Some note#Heading]]`.
//! * `![[Some note]]` — an embed of a note; it is a note link with an
//!   embed marker.
//! * `![[picture.png]]` — an attachment embed.
//! * `[[map:maps/Keep.png]]` — a map reference. `maps/Keep.png` is a
//!   campaign-relative path; `[[map:Keep]]` also resolves by map name.
//! * `[[character:Rowan]]` — a character reference, by name or by id.
//!
//! The `map:` and `character:` namespaces are reserved: a note whose title
//! starts with either is not addressable as a note link. That is what makes
//! the reference unambiguous — the parser dispatches on the prefix before it
//! ever looks at a title.
//!
//! # Identity
//!
//! A note's id is the `id` in its frontmatter. When a note has none — an
//! external Markdown file, or a file a person created by hand — the id is
//! derived from the note's path under `notes/`, so it is stable across
//! scans and across a copy of the campaign, but not across a rename. Adding
//! `id:` to the frontmatter pins it. Notes created here and notes imported
//! from a vault always get one.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use markdown::mdast::Node;
use markdown::ParseOptions;
use serde_yaml::{Mapping, Value};
use uuid::Uuid;

use crate::characters::CharacterStore;
use crate::library::{
    is_image_path, read_order_at, validate_folder_name_with, write_order_at, Campaign,
};

/// The directory that holds a campaign's notes.
pub const NOTES_DIR: &str = "notes";

/// The conventional name for the directory that holds a note's files.
pub const ATTACHMENTS_DIR: &str = "attachments";

/// The frontmatter field that holds a note's stable id.
pub const FRONTMATTER_ID: &str = "id";

/// The frontmatter field that holds a note's title.
pub const FRONTMATTER_TITLE: &str = "title";

/// The frontmatter field that attaches a note to one or more maps.
pub const FRONTMATTER_MAPS: &str = "maps";

/// The frontmatter field that attaches a note to one or more characters.
pub const FRONTMATTER_CHARACTERS: &str = "characters";

/// The file, inside the campaign's metadata, that records the notes order.
///
/// The shape is the maps' own `order.json`: a version and a list of keys
/// relative to `notes/`. The scan still reads the folders from disk, so this
/// preference can never hide a note; it only says what to show first.
pub const NOTE_ORDER_FILE: &str = "notes-order.json";

/// Folder names a note may not use, because the store already means them.
///
/// `attachments` is where a note's files conventionally live, so a note folder
/// with that name would make every relative attachment ambiguous.
pub const RESERVED_NOTE_FOLDERS: &[&str] = &[ATTACHMENTS_DIR];

/// The prefix that makes a wikilink a map reference.
pub const MAP_PREFIX: &str = "map:";

/// The prefix that makes a wikilink a character reference.
pub const CHARACTER_PREFIX: &str = "character:";

/// A note error: an unreadable file, malformed frontmatter, or a bad id.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NoteError {
    #[error("could not read {path}: {reason}")]
    Read { path: PathBuf, reason: String },
    #[error("could not write {path}: {reason}")]
    Write { path: PathBuf, reason: String },
    #[error("{path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: NoteParseError,
    },
    #[error("two notes claim the same id {id}: {first} and {second}")]
    DuplicateId {
        id: Uuid,
        first: PathBuf,
        second: PathBuf,
    },
    #[error("{path} changed on disk since it was read")]
    ChangedOnDisk { path: PathBuf },
    #[error("the campaign folder {path} is gone")]
    FolderGone { path: PathBuf },
    #[error("{path} already exists")]
    Exists { path: PathBuf },
    #[error("{name:?} is not a usable note folder: {reason}")]
    InvalidFolder { name: String, reason: String },
    #[error("{path} is not a note folder")]
    NotAFolder { path: PathBuf },
    #[error("{path} could not be moved: {reason}")]
    Move { path: PathBuf, reason: String },
    #[error("{path} still holds {reason}; nothing was deleted")]
    FolderNotEmpty { path: PathBuf, reason: String },
}

/// What a note file looked like when it was read.
///
/// The editor captures this at load and compares it before every write, so a
/// file changed in another editor is not overwritten. The check is not atomic
/// with the rename; that residual race is accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoteStamp {
    pub modified: Option<SystemTime>,
    pub len: u64,
}

/// A note file that could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NoteParseError {
    #[error("the frontmatter is not valid YAML: {0}")]
    Frontmatter(String),
    #[error("the frontmatter must be a YAML mapping")]
    FrontmatterNotMapping,
    #[error("the note id is not a UUID: {0}")]
    InvalidId(String),
    #[error("the Markdown could not be parsed: {0}")]
    Markdown(String),
}

/// The YAML frontmatter of a note.
///
/// The fields are kept as a YAML mapping, not a struct, so a field this
/// crate does not know survives a read and a write. A note read and written
/// without changing a known field is emitted with its original frontmatter
/// block, which also keeps comments and layout; once a known field changes,
/// the mapping is serialised again and comments are lost, but every field —
/// known or unknown — is still there.
#[derive(Debug, Clone, PartialEq)]
pub struct NoteFrontmatter {
    fields: Mapping,
    raw: Option<String>,
    dirty: bool,
}

impl NoteFrontmatter {
    /// Frontmatter with no fields.
    pub fn empty() -> Self {
        Self {
            fields: Mapping::new(),
            raw: None,
            dirty: false,
        }
    }

    /// Every field, in file order.
    pub fn fields(&self) -> &Mapping {
        &self.fields
    }

    /// One field by name.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.fields.get(key)
    }

    /// Set a field. This marks the block as changed, so the next write
    /// serialises the mapping instead of reusing the original text.
    pub fn set(&mut self, key: impl Into<String>, value: Value) {
        self.fields.insert(Value::String(key.into()), value);
        self.dirty = true;
    }

    /// Remove a field, returning its value.
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        let removed = self.fields.remove(key);
        if removed.is_some() {
            self.dirty = true;
        }
        removed
    }

    /// The note id, when the field is present and valid.
    pub fn id(&self) -> Option<Uuid> {
        self.fields
            .get(FRONTMATTER_ID)
            .and_then(Value::as_str)
            .and_then(|value| Uuid::parse_str(value).ok())
    }

    /// The note title, when the field is present and a string.
    pub fn title(&self) -> Option<&str> {
        self.fields.get(FRONTMATTER_TITLE).and_then(Value::as_str)
    }

    /// The map paths this note is attached to.
    ///
    /// Accepts `maps: maps/Keep.png`, `maps: [maps/Keep.png]`, and the older
    /// singular `map:` spelling. Values that are not strings are ignored
    /// here and reported by the index when they cannot resolve.
    pub fn maps(&self) -> Vec<String> {
        self.string_list(&[FRONTMATTER_MAPS, "map"])
    }

    /// The character names or ids this note is attached to.
    ///
    /// Accepts a single string, a list, and the singular `character:`
    /// spelling.
    pub fn characters(&self) -> Vec<String> {
        self.string_list(&[FRONTMATTER_CHARACTERS, "character"])
    }

    /// The note's tags, when it has a `tags` field.
    pub fn tags(&self) -> Vec<String> {
        self.string_list(&["tags"])
    }

    fn string_list(&self, keys: &[&str]) -> Vec<String> {
        let mut values = Vec::new();
        for key in keys {
            let Some(value) = self.fields.get(*key) else {
                continue;
            };
            match value {
                Value::String(text) => values.push(text.clone()),
                Value::Number(number) => values.push(number.to_string()),
                Value::Sequence(sequence) => {
                    for item in sequence {
                        match item {
                            Value::String(text) => values.push(text.clone()),
                            Value::Number(number) => values.push(number.to_string()),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        values
    }

    /// The block as it should be written, or `None` when there is nothing to
    /// write.
    fn render(&self) -> Option<String> {
        if !self.dirty {
            if let Some(raw) = &self.raw {
                return Some(terminated(raw));
            }
        }
        if self.fields.is_empty() {
            return None;
        }
        let body = serde_yaml::to_string(&self.fields).ok()?;
        Some(terminated(&body))
    }
}

fn terminated(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let mut value = value.to_string();
    if !value.ends_with('\n') {
        value.push('\n');
    }
    value
}

/// A note: a stable id, a title, a Markdown body and its frontmatter.
#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    /// The stable id. Read from `id:` or derived from the note's path.
    pub id: Uuid,
    /// The effective title: `title:`, then the first heading, then the file
    /// stem.
    pub title: String,
    /// The Markdown body, without the frontmatter block.
    pub body: String,
    /// The frontmatter, with unknown fields intact.
    pub frontmatter: NoteFrontmatter,
    original_id: Uuid,
    original_title: String,
    original_had_id: bool,
}

impl Note {
    /// A new note with a fresh id, a title and a body.
    pub fn new(title: impl Into<String>, body: impl Into<String>) -> Self {
        let title = title.into();
        let id = Uuid::new_v4();
        let mut frontmatter = NoteFrontmatter::empty();
        frontmatter.set(FRONTMATTER_ID, Value::String(id.to_string()));
        frontmatter.set(FRONTMATTER_TITLE, Value::String(title.clone()));
        // The two fields above are what a new note is made of; the block is
        // not "dirty" in the sense of replacing an existing file.
        frontmatter.dirty = false;
        Self {
            id,
            title: title.clone(),
            body: body.into(),
            frontmatter,
            original_id: id,
            original_title: title,
            original_had_id: true,
        }
    }

    /// Parse a Markdown file.
    ///
    /// `fallback_id` is used when the frontmatter has no id, and
    /// `fallback_title` when neither the frontmatter nor a heading supplies
    /// one. A note read this way is written back with its original
    /// frontmatter unless a known field changed.
    pub fn parse(
        markdown: &str,
        fallback_id: Uuid,
        fallback_title: &str,
    ) -> Result<Self, NoteParseError> {
        let (yaml, body) = split_frontmatter(markdown);
        let mut frontmatter = NoteFrontmatter::empty();
        if let Some(yaml) = yaml {
            let value: Value = serde_yaml::from_str(yaml)
                .map_err(|error| NoteParseError::Frontmatter(error.to_string()))?;
            frontmatter.fields = match value {
                Value::Mapping(mapping) => mapping,
                Value::Null => Mapping::new(),
                _ => return Err(NoteParseError::FrontmatterNotMapping),
            };
            frontmatter.raw = Some(yaml.to_string());
        }

        let id = match frontmatter.get(FRONTMATTER_ID) {
            Some(Value::String(value)) => {
                Uuid::parse_str(value).map_err(|_| NoteParseError::InvalidId(value.clone()))?
            }
            Some(_) => {
                return Err(NoteParseError::InvalidId(
                    frontmatter
                        .get(FRONTMATTER_ID)
                        .map(|value| format!("{value:?}"))
                        .unwrap_or_default(),
                ));
            }
            None => fallback_id,
        };
        let original_had_id = frontmatter.id().is_some();
        let headings = analyze_body(body)?.headings;
        let title = frontmatter
            .title()
            .map(str::to_string)
            .or_else(|| headings.first().map(|heading| heading.text.clone()))
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| fallback_title.to_string());

        Ok(Self {
            id,
            title: title.clone(),
            body: body.to_string(),
            frontmatter,
            original_id: id,
            original_title: title,
            original_had_id,
        })
    }

    /// Give the note a different id.
    ///
    /// This is what the vault importer uses to pin a note whose file has no
    /// id: the next write puts it in the frontmatter.
    pub fn assign_id(&mut self, id: Uuid) {
        self.id = id;
    }

    /// Whether the note's frontmatter had an id when it was read.
    pub fn had_frontmatter_id(&self) -> bool {
        self.original_had_id
    }

    /// The note as a Markdown file: frontmatter, then the body.
    pub fn to_markdown(&self) -> String {
        let mut frontmatter = self.frontmatter.clone();
        if frontmatter.id() != Some(self.id)
            && (self.original_had_id || self.id != self.original_id)
        {
            frontmatter.set(FRONTMATTER_ID, Value::String(self.id.to_string()));
        }
        if frontmatter.title() != Some(self.title.as_str()) && self.title != self.original_title {
            frontmatter.set(FRONTMATTER_TITLE, Value::String(self.title.clone()));
        }
        match frontmatter.render() {
            Some(yaml) => format!("---\n{yaml}---\n{}", self.body),
            None => self.body.clone(),
        }
    }

    /// The headings in the body, in document order.
    pub fn headings(&self) -> Result<Vec<Heading>, NoteParseError> {
        Ok(analyze_body(&self.body)?.headings)
    }
}

/// A heading, and the slug a table of contents links to.
#[derive(Debug, Clone, PartialEq)]
pub struct Heading {
    /// The heading rank, 1 to 6.
    pub depth: u8,
    /// The heading's text without Markdown marks.
    pub text: String,
    /// GitHub-style anchor: lower case, words joined by hyphens.
    pub slug: String,
    /// 1-indexed line in the body, when the parser reports one.
    pub line: Option<usize>,
}

/// What kind of thing a note references.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// A note, by wikilink or a relative `.md` link.
    Note,
    /// A map, through the reserved `map:` namespace.
    Map,
    /// A character, through the reserved `character:` namespace.
    Character,
    /// A file under `notes/` that is not a note.
    Attachment,
    /// An absolute URL or a mailto link. It is not something the campaign
    /// can resolve, and it is not an error.
    External,
}

/// Where a reference was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkOrigin {
    /// The note's body.
    Body,
    /// The note's frontmatter (`maps:` or `characters:`).
    Frontmatter,
}

/// What a reference resolved to.
#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedLink {
    Note { id: Uuid },
    Map { path: PathBuf },
    Character { id: Uuid, name: String },
    Attachment { path: PathBuf },
    External,
}

/// One reference written in a note.
#[derive(Debug, Clone, PartialEq)]
pub struct OutgoingLink {
    pub kind: LinkKind,
    /// The target as written, without an alias or heading.
    pub target: String,
    pub alias: Option<String>,
    pub heading: Option<String>,
    /// Whether this is an embed (`![[...]]` or `![](...)`).
    pub embed: bool,
    /// 1-indexed line in the body.
    pub line: Option<usize>,
    /// What it resolved to; `None` when it did not.
    pub resolved: Option<ResolvedLink>,
    /// Why it did not resolve, or a problem with the resolved target (a
    /// heading that no longer exists, for example).
    pub problem: Option<String>,
}

impl OutgoingLink {
    /// Whether the link found its target and has no problem.
    pub fn is_resolved(&self) -> bool {
        self.resolved.is_some() && self.problem.is_none()
    }
}

/// A reference that did not resolve.
#[derive(Debug, Clone, PartialEq)]
pub struct UnresolvedLink {
    /// The note that contains the reference.
    pub note: Uuid,
    pub origin: LinkOrigin,
    pub kind: LinkKind,
    pub target: String,
    pub reason: String,
    pub line: Option<usize>,
}

/// One note in an index.
#[derive(Debug, Clone, PartialEq)]
pub struct NoteEntry {
    pub note: Note,
    /// The absolute path on disk.
    pub path: PathBuf,
    /// The path under `notes/`, with `/` separators.
    pub relative_path: String,
    pub headings: Vec<Heading>,
    pub links: Vec<OutgoingLink>,
    /// Notes that link here, by id, sorted.
    pub backlinks: Vec<Uuid>,
    /// Campaign-relative map paths this note is attached to.
    pub maps: Vec<String>,
    /// Character ids this note is attached to.
    pub characters: Vec<Uuid>,
}

impl NoteEntry {
    /// The note's table of contents: its headings in document order.
    pub fn table_of_contents(&self) -> &[Heading] {
        &self.headings
    }
}

/// The result of reading every note in a campaign.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NoteIndex {
    pub campaign: PathBuf,
    pub notes_dir: PathBuf,
    /// Notes, sorted by path.
    pub notes: Vec<NoteEntry>,
    /// References that did not resolve, including frontmatter attachments.
    pub unresolved: Vec<UnresolvedLink>,
    /// Notes that could not be read or parsed. One bad file does not stop
    /// the rest.
    pub errors: Vec<NoteError>,
    /// Every non-note file under `notes/`, campaign-relative.
    pub attachments: Vec<String>,
    /// Every folder under `notes/`, relative and `/`-separated, sorted.
    ///
    /// The root `attachments` directory is not a note folder and is not
    /// listed; neither is a dot directory or a symlink. An empty folder is
    /// listed: it is a place the DM made and a drop target.
    pub folders: Vec<String>,
}

impl NoteIndex {
    /// A note by id.
    pub fn note(&self, id: Uuid) -> Option<&NoteEntry> {
        self.notes.iter().find(|entry| entry.note.id == id)
    }

    /// Notes whose title matches, case-insensitively.
    pub fn by_title(&self, title: &str) -> Vec<&NoteEntry> {
        self.notes
            .iter()
            .filter(|entry| entry.note.title.eq_ignore_ascii_case(title))
            .collect()
    }

    /// The notes that link to `id`.
    pub fn backlinks_of(&self, id: Uuid) -> Vec<&NoteEntry> {
        let Some(entry) = self.note(id) else {
            return Vec::new();
        };
        entry
            .backlinks
            .iter()
            .filter_map(|source| self.note(*source))
            .collect()
    }

    /// A note's outgoing links.
    pub fn outgoing(&self, id: Uuid) -> Option<&[OutgoingLink]> {
        self.note(id).map(|entry| entry.links.as_slice())
    }

    /// Every note attached to `map`.
    ///
    /// `map` may be a campaign-relative path (`maps/Keep.png`), a file name
    /// (`Keep.png`) or a map name (`Keep`).
    pub fn notes_for_map(&self, map: &str) -> Vec<&NoteEntry> {
        self.notes
            .iter()
            .filter(|entry| {
                entry
                    .maps
                    .iter()
                    .any(|stored| map_query_matches(stored, map))
            })
            .collect()
    }

    /// Every note attached to `character`, by name or by id.
    pub fn notes_for_character(&self, character: &str) -> Vec<&NoteEntry> {
        let wanted_id = Uuid::parse_str(character).ok();
        self.notes
            .iter()
            .filter(|entry| {
                entry.characters.iter().any(|id| Some(*id) == wanted_id)
                    || entry
                        .note
                        .frontmatter
                        .characters()
                        .iter()
                        .any(|raw| raw.eq_ignore_ascii_case(character))
            })
            .collect()
    }

    /// Whether anything in the index did not resolve.
    pub fn has_unresolved(&self) -> bool {
        !self.unresolved.is_empty()
    }
}

/// Derive the reader's render source from a note body.
///
/// The body is stored exactly as written; this view rewrites the campaign's
/// reference grammar into private `pw:` links and leaves everything else,
/// including unresolved references and code, alone. The result is never
/// written back to the file.
pub fn render_source(body: &str, index: &NoteIndex, note: &NoteEntry) -> String {
    let mut out = String::with_capacity(body.len());
    let mut fence: Option<&'static str> = None;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(marker) = fence {
            out.push_str(line);
            if trimmed.starts_with(marker) {
                fence = None;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            fence = Some("```");
            out.push_str(line);
            continue;
        }
        if trimmed.starts_with("~~~") {
            fence = Some("~~~");
            out.push_str(line);
            continue;
        }
        out.push_str(&rewrite_line(line, index, note));
    }
    out
}

fn rewrite_line(line: &str, index: &NoteIndex, note: &NoteEntry) -> String {
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut position = 0;
    while position < bytes.len() {
        // A code span is copied exactly and never rewritten.
        if bytes[position] == b'`' {
            let start = position;
            let mut ticks = 0;
            while position < bytes.len() && bytes[position] == b'`' {
                ticks += 1;
                position += 1;
            }
            let mut end = None;
            let mut probe = position;
            while probe < bytes.len() {
                if bytes[probe] == b'`' {
                    let mut run = 0;
                    let mut cursor = probe;
                    while cursor < bytes.len() && bytes[cursor] == b'`' {
                        run += 1;
                        cursor += 1;
                    }
                    if run == ticks {
                        end = Some(cursor);
                        break;
                    }
                    probe = cursor;
                } else {
                    probe += 1;
                }
            }
            match end {
                Some(end) => {
                    out.push_str(&line[start..end]);
                    position = end;
                }
                None => {
                    out.push_str(&line[start..]);
                    break;
                }
            }
            continue;
        }
        let embed =
            bytes[position] == b'!' && position + 1 < bytes.len() && bytes[position + 1] == b'[';
        let bracket = if embed { position + 1 } else { position };
        if bytes[bracket] == b'[' {
            if position + 1 < bytes.len() && bytes[position + 1] == b'[' {
                if let Some((end, inner)) = wikilink_at(line, position) {
                    if let Some(replacement) = rewrite_wikilink(inner, embed, index, note) {
                        out.push_str(&replacement);
                    } else {
                        out.push_str(&line[position..end]);
                    }
                    position = end;
                    continue;
                }
            } else if let Some((end, text, url)) = markdown_link_at(line, position) {
                if let Some(replacement) = rewrite_markdown_link(text, url, index, note, embed) {
                    out.push_str(&replacement);
                } else {
                    out.push_str(&line[position..end]);
                }
                position = end;
                continue;
            }
        }
        let ch = line[position..].chars().next().expect("a character");
        out.push(ch);
        position += ch.len_utf8();
    }
    out
}

fn wikilink_at(line: &str, position: usize) -> Option<(usize, &str)> {
    let start = if line[position..].starts_with("![[") {
        position + 3
    } else if line[position..].starts_with("[[") {
        position + 2
    } else {
        return None;
    };
    let end = line[start..].find("]]")? + start;
    Some((end + 2, &line[start..end]))
}

fn markdown_link_at(line: &str, position: usize) -> Option<(usize, &str, &str)> {
    let start = if line[position..].starts_with("![") {
        position + 2
    } else if line[position..].starts_with('[') {
        position + 1
    } else {
        return None;
    };
    let close = line[start..].find(']')? + start;
    if !line[close..].starts_with("](") {
        return None;
    }
    let url_start = close + 2;
    let url_end = line[url_start..].find(')')? + url_start;
    Some((url_end + 1, &line[start..close], &line[url_start..url_end]))
}

fn rewrite_wikilink(
    inner: &str,
    embed: bool,
    index: &NoteIndex,
    note: &NoteEntry,
) -> Option<String> {
    let inner = inner.trim();
    if inner.contains(['\n', '[', ']']) {
        return None;
    }
    let (target, alias) = match inner.split_once('|') {
        Some((target, alias)) => (target.trim(), Some(alias.trim())),
        None => (inner, None),
    };
    let (target, heading) = match target.split_once('#') {
        Some((target, heading)) => (target.trim(), Some(heading.trim())),
        None => (target, None),
    };
    let alias = alias.filter(|alias| !alias.is_empty());
    let heading = heading.filter(|heading| !heading.is_empty());
    let (kind, lookup) = if let Some(rest) = target.strip_prefix(MAP_PREFIX) {
        (LinkKind::Map, rest.trim())
    } else if let Some(rest) = target.strip_prefix(CHARACTER_PREFIX) {
        (LinkKind::Character, rest.trim())
    } else {
        (LinkKind::Note, target)
    };
    let link = note.links.iter().find(|link| {
        (kind == LinkKind::Note || link.kind == kind)
            && link.embed == embed
            && link.target == lookup
            && link.alias.as_deref() == alias
            && link.heading.as_deref() == heading
    })?;
    render_resolved(link, lookup, alias, heading, index, false)
}

fn rewrite_markdown_link(
    text: &str,
    url: &str,
    index: &NoteIndex,
    note: &NoteEntry,
    embed: bool,
) -> Option<String> {
    if is_external_url(url) {
        return None;
    }
    let decoded = percent_decode(url);
    let (target, heading) = match decoded.split_once('#') {
        Some((target, heading)) => (target, Some(heading)),
        None => (decoded.as_str(), None),
    };
    let link = note.links.iter().find(|link| {
        link.embed == embed
            && link.target == target
            && link.heading.as_deref() == heading
            && link.kind != LinkKind::External
    })?;
    render_resolved(link, text, None, heading, index, true)
}

fn render_resolved(
    link: &OutgoingLink,
    written: &str,
    alias: Option<&str>,
    heading: Option<&str>,
    index: &NoteIndex,
    _markdown: bool,
) -> Option<String> {
    let resolved = link.resolved.as_ref()?;
    let (display, url) = match resolved {
        ResolvedLink::Note { id } => {
            let title = index
                .note(*id)
                .map(|entry| entry.note.title.clone())
                .unwrap_or_else(|| written.to_string());
            let display = alias
                .map(str::to_string)
                .or_else(|| {
                    heading.map(|heading| {
                        if written.is_empty() {
                            heading.to_string()
                        } else {
                            format!("{written} › {heading}")
                        }
                    })
                })
                .unwrap_or_else(|| {
                    if written.is_empty() {
                        title.clone()
                    } else {
                        written.to_string()
                    }
                });
            let mut url = format!("pw:note/{id}");
            if let Some(heading) = heading {
                url.push('#');
                url.push_str(&slugify(heading));
            }
            (display, url)
        }
        ResolvedLink::Map { path } => {
            let display = written.trim_start_matches(MAP_PREFIX).trim().to_string();
            let relative = path
                .strip_prefix(&index.campaign)
                .map(|path| path.to_path_buf())
                .unwrap_or_else(|_| path.clone());
            (
                display,
                format!(
                    "pw:map/{}",
                    percent_encode_path(&relative.to_string_lossy())
                ),
            )
        }
        ResolvedLink::Character { id, name } => (
            if written.is_empty() {
                name.clone()
            } else {
                written.to_string()
            },
            format!("pw:character/{id}"),
        ),
        ResolvedLink::Attachment { path } => {
            let display = alias
                .map(str::to_string)
                .unwrap_or_else(|| written.to_string());
            let relative = path
                .strip_prefix(&index.campaign)
                .map(|path| path.to_path_buf())
                .unwrap_or_else(|_| path.clone());
            (
                display,
                format!(
                    "pw:attachment/{}",
                    percent_encode_path(&relative.to_string_lossy())
                ),
            )
        }
        ResolvedLink::External => return None,
    };
    if link.embed {
        if matches!(resolved, ResolvedLink::Attachment { .. }) {
            return Some(format!("![{display}]({url})"));
        }
        // A transclusion of a note is a link to it in Phase 1.
        return Some(format!("[{display}]({url})"));
    }
    Some(format!("[{display}]({url})"))
}

fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.as_bytes() {
        let keep =
            byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~' | b'/');
        if keep {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A campaign's notes, and the operations an editor and the vault importer
/// need.
#[derive(Debug, Clone)]
pub struct NoteStore {
    campaign: PathBuf,
    notes_dir: PathBuf,
    maps_dir: PathBuf,
}

impl NoteStore {
    /// The store for a campaign directory.
    ///
    /// Maps are looked for under `maps/` when it exists, and at the
    /// campaign's own level otherwise, so a loose folder of maps works too.
    pub fn new(campaign: impl Into<PathBuf>) -> Self {
        let campaign = campaign.into();
        let maps_dir = if campaign.join("maps").is_dir() {
            campaign.join("maps")
        } else {
            campaign.clone()
        };
        Self {
            notes_dir: campaign.join(NOTES_DIR),
            campaign,
            maps_dir,
        }
    }

    /// The store for a campaign found by the library.
    pub fn from_campaign(campaign: &Campaign) -> Self {
        Self {
            campaign: campaign.path.clone(),
            notes_dir: campaign.path.join(NOTES_DIR),
            maps_dir: campaign.maps_dir.clone(),
        }
    }

    pub fn campaign_root(&self) -> &Path {
        &self.campaign
    }

    pub fn notes_dir(&self) -> &Path {
        &self.notes_dir
    }

    pub fn maps_dir(&self) -> &Path {
        &self.maps_dir
    }

    /// Read and resolve every note.
    pub fn index(&self) -> NoteIndex {
        build_index(&self.campaign, &self.notes_dir, &self.maps_dir)
    }

    /// Read one note by its path under `notes/`.
    pub fn load(&self, relative_path: &str) -> Result<LoadedNote, NoteError> {
        let relative_path = checked_relative(relative_path).map_err(|reason| NoteError::Read {
            path: self.notes_dir.join(relative_path),
            reason,
        })?;
        let path = self.notes_dir.join(&relative_path);
        let source = std::fs::read_to_string(&path).map_err(|error| NoteError::Read {
            path: path.clone(),
            reason: error.to_string(),
        })?;
        let fallback_id = note_id_for_path(&relative_path);
        let fallback_title = title_from_path(&path);
        let note = Note::parse(&source, fallback_id, &fallback_title).map_err(|source| {
            NoteError::Parse {
                path: path.clone(),
                source,
            }
        })?;
        let stamp = stamp_for(&path)?;
        Ok(LoadedNote {
            note,
            path,
            relative_path,
            stamp,
        })
    }

    /// The file's `(mtime, len)`, for the editor's conflict check.
    pub fn stamp(&self, relative_path: &str) -> Result<NoteStamp, NoteError> {
        let relative_path = checked_relative(relative_path).map_err(|reason| NoteError::Read {
            path: self.notes_dir.join(relative_path),
            reason,
        })?;
        stamp_for(&self.notes_dir.join(relative_path))
    }

    /// Write a note only when the file is still the one that was read.
    ///
    /// A file changed in another editor, or removed, returns
    /// [`NoteError::ChangedOnDisk`] and is left alone.
    pub fn save_checked(
        &self,
        relative_path: &str,
        note: &Note,
        expected: NoteStamp,
    ) -> Result<PathBuf, NoteError> {
        let relative_path = checked_relative(relative_path).map_err(|reason| NoteError::Write {
            path: self.notes_dir.join(relative_path),
            reason,
        })?;
        let path = self.notes_dir.join(&relative_path);
        if !self.campaign.is_dir() {
            return Err(NoteError::FolderGone {
                path: self.campaign.clone(),
            });
        }
        match stamp_for(&path) {
            Ok(current) if current == expected => self.save(&relative_path, note),
            _ => Err(NoteError::ChangedOnDisk { path }),
        }
    }

    /// Write a note to `relative_path`, creating the directory if needed.
    ///
    /// The write goes to a temporary file beside the destination and is
    /// renamed into place, so a crash cannot leave a half-written note.
    pub fn save(&self, relative_path: &str, note: &Note) -> Result<PathBuf, NoteError> {
        let relative_path = checked_relative(relative_path).map_err(|reason| NoteError::Write {
            path: self.notes_dir.join(relative_path),
            reason,
        })?;
        let path = self.notes_dir.join(&relative_path);
        if !self.campaign.is_dir() {
            return Err(NoteError::FolderGone {
                path: self.campaign.clone(),
            });
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| NoteError::Write {
                path: path.clone(),
                reason: error.to_string(),
            })?;
        }
        atomic_write(&path, note.to_markdown().as_bytes()).map_err(|error| NoteError::Write {
            path: path.clone(),
            reason: error.to_string(),
        })?;
        Ok(path)
    }

    /// Create a note with a fresh id and a free file name.
    pub fn create(&self, title: &str, body: &str) -> Result<LoadedNote, NoteError> {
        self.create_in(None, title, body)
    }

    /// Create a note in a folder, or at the top of `notes/`.
    ///
    /// The folder has to exist: a note is not a reason to create a directory
    /// behind the DM's back. The file name is free in that folder, and the
    /// note's id is pinned in its frontmatter, so moving it later cannot
    /// change what links point at.
    pub fn create_in(
        &self,
        folder: Option<&str>,
        title: &str,
        body: &str,
    ) -> Result<LoadedNote, NoteError> {
        self.create_in_with_maps(folder, title, body, &[])
    }

    /// Create a note already attached to maps.
    ///
    /// The attachment is written in the one save that creates the file, so a
    /// reader never sees a note that exists without the map it was made for.
    /// `maps` are campaign-relative paths, the spelling the frontmatter has
    /// always used.
    pub fn create_in_with_maps(
        &self,
        folder: Option<&str>,
        title: &str,
        body: &str,
        maps: &[String],
    ) -> Result<LoadedNote, NoteError> {
        let folder = self.existing_folder(folder)?;
        let title = title.trim();
        let title = if title.is_empty() { "Untitled" } else { title };
        let mut note = Note::new(title, body);
        if !maps.is_empty() {
            note.frontmatter.set(
                FRONTMATTER_MAPS,
                Value::Sequence(maps.iter().map(|map| Value::String(map.clone())).collect()),
            );
        }
        let relative_path = self.free_note_path_in(folder.as_deref(), title);
        let path = self.save(&relative_path, &note)?;
        let stamp = stamp_for(&path)?;
        Ok(LoadedNote {
            note,
            path,
            relative_path,
            stamp,
        })
    }

    /// Create the folder a map's notes belong in.
    ///
    /// The name comes from the map's file stem, sanitised for a directory and
    /// kept readable (capitals and spaces stay). A name already on disk is
    /// never reused or written into: the next free ` (2)`, ` (3)` is created
    /// instead, so two maps called `Keep` in different folders keep their
    /// notes apart. The folder is created, never emptied or replaced.
    pub fn create_map_folder(&self, map: &str) -> Result<String, NoteError> {
        if !self.campaign.is_dir() {
            return Err(NoteError::FolderGone {
                path: self.campaign.clone(),
            });
        }
        std::fs::create_dir_all(&self.notes_dir).map_err(|error| NoteError::Write {
            path: self.notes_dir.clone(),
            reason: error.to_string(),
        })?;
        let name = map_note_folder_name(map);
        let free = free_folder_name(&self.notes_dir, &name);
        let directory = self.notes_dir.join(&free);
        std::fs::create_dir(&directory).map_err(|error| NoteError::Write {
            path: directory,
            reason: error.to_string(),
        })?;
        Ok(free)
    }

    /// A free `<slug>.md` name under `notes/`, without creating anything.
    pub fn free_note_path(&self, title: &str) -> String {
        self.free_note_path_in(None, title)
    }

    /// A free `<slug>.md` name inside a folder, relative to `notes/`.
    pub fn free_note_path_in(&self, folder: Option<&str>, title: &str) -> String {
        let folder = folder
            .map(str::trim)
            .map(|folder| folder.trim_matches('/'))
            .filter(|folder| !folder.is_empty());
        let directory = match folder {
            Some(folder) => self.notes_dir.join(folder),
            None => self.notes_dir.clone(),
        };
        let name = free_note_name(&directory, title);
        match folder {
            Some(folder) => format!("{folder}/{name}"),
            None => name,
        }
    }

    /// Every folder under `notes/`, relative and `/`-separated, sorted.
    pub fn folders(&self) -> Vec<String> {
        collect_note_folders(&self.notes_dir)
    }

    /// The order recorded in the campaign's notes preference.
    pub fn order(&self) -> Vec<String> {
        read_order_at(&self.campaign, NOTE_ORDER_FILE)
    }

    /// Replace the notes order.
    ///
    /// Keys are note paths relative to `notes/`; a note the list does not
    /// name keeps its place after the named ones, in the scan's own order.
    pub fn set_order(&self, order: &[String]) -> Result<(), NoteError> {
        write_order_at(&self.campaign, NOTE_ORDER_FILE, order).map_err(|error| NoteError::Write {
            path: self
                .campaign
                .join(crate::library::CAMPAIGN_META_DIR)
                .join(NOTE_ORDER_FILE),
            reason: error.to_string(),
        })
    }

    /// Create a folder under `notes/`, or inside an existing one.
    ///
    /// Every path component is checked with the maps' folder rule, and
    /// `attachments` is reserved because that is where a note's files live.
    /// A folder that already exists is refused rather than reused.
    pub fn create_folder(&self, relative_dir: &str) -> Result<String, NoteError> {
        let relative = validate_note_folder_path(relative_dir)?;
        if relative.as_os_str().is_empty() {
            return Err(NoteError::InvalidFolder {
                name: relative_dir.to_string(),
                reason: "the notes directory itself is not a folder to create".to_string(),
            });
        }
        let directory = self.notes_dir.join(&relative);
        if directory.exists() {
            return Err(NoteError::Exists { path: directory });
        }
        std::fs::create_dir_all(&directory).map_err(|error| NoteError::Write {
            path: directory.clone(),
            reason: error.to_string(),
        })?;
        Ok(path_to_posix(&relative))
    }

    /// Rename a folder, keeping everything it holds where it is.
    ///
    /// The folder keeps its place in the tree and its contents keep their
    /// names and their order under it. Notes are pinned first (a note
    /// without an `id:` would otherwise change its derived id when its path
    /// changes), so a link that names a note keeps resolving. A name already
    /// taken in the parent is refused, never merged into: renaming is not a
    /// way to overwrite another folder, and `attachments` stays reserved.
    ///
    /// Returns the folder's path under `notes/` after the rename.
    pub fn rename_folder(&self, relative_dir: &str, new_name: &str) -> Result<String, NoteError> {
        let relative = validate_note_folder_path(relative_dir)?;
        if relative.as_os_str().is_empty() {
            return Err(NoteError::InvalidFolder {
                name: relative_dir.to_string(),
                reason: "the notes directory itself is not a folder to rename".to_string(),
            });
        }
        let directory = self.notes_dir.join(&relative);
        if !directory.is_dir() {
            return Err(NoteError::NotAFolder { path: directory });
        }
        let name = validate_folder_name_with(
            new_name,
            RESERVED_NOTE_FOLDERS,
            "that folder is reserved for a note's files",
        )
        .map_err(|error| NoteError::InvalidFolder {
            name: new_name.trim().to_string(),
            reason: match error {
                crate::library::LibraryWriteError::InvalidFolder { reason, .. } => reason,
                other => other.to_string(),
            },
        })?;
        let parent_relative = relative
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or(PathBuf::new());
        let parent = self.notes_dir.join(&parent_relative);
        let destination = parent.join(&name);
        if destination == directory {
            return Ok(path_to_posix(&relative));
        }
        if destination.exists() {
            return Err(NoteError::Exists { path: destination });
        }

        // A note's id is its frontmatter's, or the path it sat at. Pin the
        // ones that only had a path before the path changes.
        self.pin_note_ids(&directory)?;

        // A case-only rename on a case-insensitive filesystem addresses the
        // same directory; the standard library moves it either way.
        std::fs::rename(&directory, &destination).map_err(|error| NoteError::Move {
            path: directory.clone(),
            reason: error.to_string(),
        })?;

        let old_prefix = format!("{}/", path_to_posix(&relative));
        let renamed_relative = path_to_posix(&parent_relative.join(&name));
        let new_prefix = format!("{renamed_relative}/");
        let order: Vec<String> = self
            .order()
            .into_iter()
            .map(|key| match key.strip_prefix(&old_prefix) {
                Some(rest) => format!("{new_prefix}{rest}"),
                None => key,
            })
            .collect();
        // A failed order write does not undo the rename: the folder is where
        // the DM put it, and the preference falls back to the scan's order.
        let _ = self.set_order(&order);
        Ok(renamed_relative)
    }

    /// Write an `id:` into every note under `directory` that has none.
    ///
    /// The id is derived from the note's path, so a path change would change
    /// it and every link that names it. Pinning is what makes a move or a
    /// rename keep the note's identity.
    fn pin_note_ids(&self, directory: &Path) -> Result<(), NoteError> {
        let entries = std::fs::read_dir(directory).map_err(|error| NoteError::Read {
            path: directory.to_path_buf(),
            reason: error.to_string(),
        })?;
        let mut children: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        children.sort();
        for child in children {
            let Ok(file_type) =
                std::fs::symlink_metadata(&child).map(|metadata| metadata.file_type())
            else {
                continue;
            };
            if file_type.is_dir() {
                self.pin_note_ids(&child)?;
                continue;
            }
            if !file_type.is_file() || !is_markdown_file(&child) {
                continue;
            }
            let relative = path_to_posix(
                child
                    .strip_prefix(&self.notes_dir)
                    .unwrap_or(child.as_path()),
            );
            let loaded = self.load(&relative)?;
            if !loaded.note.had_frontmatter_id() {
                let mut note = loaded.note.clone();
                note.frontmatter.set(
                    FRONTMATTER_ID,
                    serde_yaml::Value::String(note.id.to_string()),
                );
                self.save(&relative, &note)?;
            }
        }
        Ok(())
    }

    /// Delete a folder by moving everything in it up one level.
    ///
    /// A note is never deleted with its folder. Notes are pinned first (a
    /// note without an `id:` would otherwise change its derived id when its
    /// path changes), then moved; attachments and subfolders move with them,
    /// so a link between two things in the same folder keeps resolving. A
    /// name already taken in the parent gets a free one, `(2)` and up.
    ///
    /// Returns how many notes moved. The folder is removed only when it is
    /// empty afterwards; anything that could not be moved is reported and the
    /// folder stays.
    pub fn delete_folder(&self, relative_dir: &str) -> Result<usize, NoteError> {
        let relative = validate_note_folder_path(relative_dir)?;
        if relative.as_os_str().is_empty() {
            return Err(NoteError::InvalidFolder {
                name: String::new(),
                reason: "the notes directory itself cannot be deleted".to_string(),
            });
        }
        let directory = self.notes_dir.join(&relative);
        if !directory.is_dir() {
            return Err(NoteError::NotAFolder { path: directory });
        }
        let parent_relative = relative
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(PathBuf::new);
        let parent = self.notes_dir.join(&parent_relative);
        let entries = std::fs::read_dir(&directory).map_err(|error| NoteError::Read {
            path: directory.clone(),
            reason: error.to_string(),
        })?;
        let mut children: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        children.sort();

        let mut moved_notes = 0usize;
        let mut note_keys: Vec<(String, String)> = Vec::new();
        let mut folder_keys: Vec<(String, String)> = Vec::new();
        for child in children {
            let name = child
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            let Ok(file_type) =
                std::fs::symlink_metadata(&child).map(|metadata| metadata.file_type())
            else {
                continue;
            };
            let destination = parent.join(free_name_in(&parent, &name));
            if file_type.is_dir() {
                let notes_inside = count_notes_in(&child);
                std::fs::rename(&child, &destination).map_err(|error| NoteError::Move {
                    path: child.clone(),
                    reason: error.to_string(),
                })?;
                moved_notes += notes_inside;
                let old_prefix = format!("{}/", path_to_posix(&relative.join(&name)));
                let new_prefix = format!(
                    "{}/",
                    path_to_posix(
                        &parent_relative.join(destination.file_name().unwrap_or_default())
                    )
                );
                folder_keys.push((old_prefix, new_prefix));
            } else {
                let old_relative = path_to_posix(&relative.join(&name));
                if is_markdown_file(&child) {
                    let loaded = self.load(&old_relative)?;
                    if !loaded.note.had_frontmatter_id() {
                        let mut note = loaded.note.clone();
                        note.frontmatter.set(
                            FRONTMATTER_ID,
                            serde_yaml::Value::String(note.id.to_string()),
                        );
                        self.save(&old_relative, &note)?;
                    }
                    moved_notes += 1;
                    let new_relative = path_to_posix(
                        &parent_relative.join(destination.file_name().unwrap_or_default()),
                    );
                    note_keys.push((old_relative, new_relative));
                }
                std::fs::rename(&child, &destination).map_err(|error| NoteError::Move {
                    path: child.clone(),
                    reason: error.to_string(),
                })?;
            }
        }
        std::fs::remove_dir(&directory).map_err(|error| NoteError::FolderNotEmpty {
            path: directory.clone(),
            reason: error.to_string(),
        })?;

        let mut order = self.order();
        for key in &mut order {
            if let Some((_, new)) = note_keys.iter().find(|(old, _)| old == key) {
                *key = new.clone();
                continue;
            }
            for (old_prefix, new_prefix) in &folder_keys {
                if let Some(rest) = key.strip_prefix(old_prefix) {
                    *key = format!("{new_prefix}{rest}");
                    break;
                }
            }
        }
        let _ = self.set_order(&order);
        Ok(moved_notes)
    }

    /// Move a note into a folder, or back to the top of `notes/`.
    ///
    /// The file keeps its name and the note keeps its id: a note without an
    /// `id:` gets one written before the move, because its derived id is the
    /// old path. The body is never rewritten. A destination that already
    /// holds that name is refused, never overwritten.
    pub fn move_note(
        &self,
        relative_path: &str,
        folder: Option<&str>,
    ) -> Result<LoadedNote, NoteError> {
        let source_relative =
            checked_relative(relative_path).map_err(|reason| NoteError::Move {
                path: self.notes_dir.join(relative_path),
                reason,
            })?;
        let folder = self.existing_folder(folder)?;
        let name = Path::new(&source_relative)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let destination = match folder {
            Some(folder) => format!("{folder}/{name}"),
            None => name,
        };
        self.move_note_to(&source_relative, &destination)
    }

    /// Move a note to a chosen path under `notes/`, renaming the file when
    /// the name changed.
    ///
    /// This is what the internal file picker writes: the whole relative path,
    /// not only the folder. The same rules hold: the destination folder has to
    /// exist, a taken name is refused, and the note's id is pinned before the
    /// path changes so links to it keep resolving.
    ///
    /// A failed order write does not undo the move: the note is where the DM
    /// put it, and the preference falls back to the scan's own order.
    pub fn move_note_to(
        &self,
        relative_path: &str,
        destination_relative: &str,
    ) -> Result<LoadedNote, NoteError> {
        let source_relative =
            checked_relative(relative_path).map_err(|reason| NoteError::Move {
                path: self.notes_dir.join(relative_path),
                reason,
            })?;
        let destination_relative =
            checked_relative(destination_relative).map_err(|reason| NoteError::Move {
                path: self.notes_dir.join(destination_relative),
                reason,
            })?;
        if !is_markdown_file(Path::new(&destination_relative)) {
            return Err(NoteError::Move {
                path: self.notes_dir.join(&destination_relative),
                reason: "a note keeps a Markdown file name".to_string(),
            });
        }
        if source_relative == destination_relative {
            return self.load(&source_relative);
        }
        let source = self.notes_dir.join(&source_relative);
        let destination = self.notes_dir.join(&destination_relative);
        let destination_dir = destination.parent().ok_or_else(|| NoteError::Move {
            path: destination.clone(),
            reason: "the destination has no folder".to_string(),
        })?;
        if !destination_dir.is_dir() {
            return Err(NoteError::NotAFolder {
                path: destination_dir.to_path_buf(),
            });
        }
        if destination.exists() {
            return Err(NoteError::Exists { path: destination });
        }

        let mut loaded = self.load(&source_relative)?;
        if !loaded.note.had_frontmatter_id() {
            loaded.note.frontmatter.set(
                FRONTMATTER_ID,
                serde_yaml::Value::String(loaded.note.id.to_string()),
            );
            self.save(&source_relative, &loaded.note)?;
        }
        std::fs::rename(&source, &destination).map_err(|error| NoteError::Move {
            path: source.clone(),
            reason: error.to_string(),
        })?;

        let mut order = self.order();
        if let Some(slot) = order.iter_mut().find(|key| **key == source_relative) {
            *slot = destination_relative.clone();
        } else {
            order.push(destination_relative.clone());
        }
        let _ = self.set_order(&order);

        loaded.path = destination;
        loaded.relative_path = destination_relative;
        loaded.stamp = stamp_for(&loaded.path)?;
        Ok(loaded)
    }

    /// A folder name under `notes/`, or `None` for the top level.
    ///
    /// An empty string, `/` and `None` all mean the top of `notes/`, which is
    /// what "move out of a folder" asks for.
    fn existing_folder(&self, folder: Option<&str>) -> Result<Option<String>, NoteError> {
        let Some(folder) = folder else {
            return Ok(None);
        };
        let folder = folder.trim().trim_matches('/');
        if folder.is_empty() {
            return Ok(None);
        }
        let relative = validate_note_folder_path(folder)?;
        let directory = self.notes_dir.join(&relative);
        if !directory.is_dir() {
            return Err(NoteError::NotAFolder { path: directory });
        }
        Ok(Some(path_to_posix(&relative)))
    }
}

/// A folder path under `notes/`, checked one component at a time.
fn validate_note_folder_path(relative_dir: &str) -> Result<PathBuf, NoteError> {
    let relative_dir = relative_dir.trim().trim_matches('/');
    if relative_dir.is_empty() {
        return Ok(PathBuf::new());
    }
    let mut path = PathBuf::new();
    for part in relative_dir.split('/') {
        let part = part.trim();
        if part.is_empty() {
            return Err(NoteError::InvalidFolder {
                name: relative_dir.to_string(),
                reason: "a folder path cannot contain an empty part".to_string(),
            });
        }
        let checked = validate_folder_name_with(
            part,
            RESERVED_NOTE_FOLDERS,
            "that folder is reserved for a note's files",
        )
        .map_err(|error| NoteError::InvalidFolder {
            name: part.to_string(),
            reason: error.to_string(),
        })?;
        path.push(checked);
    }
    Ok(path)
}

/// A `<slug>.md` name that is free in `directory`.
fn free_note_name(directory: &Path, title: &str) -> String {
    let slug = slug_for_file_name(title);
    let mut candidate = format!("{slug}.md");
    let mut number = 2_u64;
    while directory.join(&candidate).exists() {
        candidate = format!("{slug} ({number}).md");
        number += 1;
    }
    candidate
}

/// A name that is free in `directory`, keeping the extension readable.
fn free_name_in(directory: &Path, name: &str) -> String {
    if !directory.join(name).exists() {
        return name.to_string();
    }
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem.to_string(), format!(".{extension}")),
        _ => (name.to_string(), String::new()),
    };
    let mut number = 2_u64;
    loop {
        let candidate = format!("{stem} ({number}){extension}");
        if !directory.join(&candidate).exists() {
            return candidate;
        }
        number += 1;
    }
}

/// A folder name that is free in `directory`, with the next ` (2)` suffix.
///
/// The comparison ignores case because the campaign may live on a
/// case-insensitive filesystem: `Keep` and `keep` are one directory there,
/// and a second map must not be told it made its own folder when it wrote
/// into the first map's.
fn free_folder_name(directory: &Path, name: &str) -> String {
    let taken: Vec<String> = std::fs::read_dir(directory)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    let is_free = |candidate: &str| !taken.iter().any(|entry| entry == &candidate.to_lowercase());
    if is_free(name) {
        return name.to_string();
    }
    let mut number = 2_u64;
    loop {
        let candidate = format!("{name} ({number})");
        if is_free(&candidate) {
            return candidate;
        }
        number += 1;
    }
}

/// The folder name a map's notes belong in.
///
/// It is the map's file stem, kept readable: capitals and spaces stay, a path
/// separator or a character a filesystem refuses becomes a dash, and a name
/// that is empty, hidden, `.`/`..` or one of the reserved note folders is
/// given a safe form. The result is one component, never a path; uniqueness
/// on disk is [`NoteStore::create_map_folder`]'s job, not this function's.
pub fn map_note_folder_name(map: &str) -> String {
    let stem = Path::new(map)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| map.to_string());
    let mut name = String::new();
    for character in stem.chars() {
        if character.is_control()
            || matches!(
                character,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
            )
        {
            name.push('-');
        } else {
            name.push(character);
        }
    }
    let name = name.trim().trim_end_matches(['.', ' ']).trim();
    let name = name.trim_start_matches('.').trim();
    let mut name: String = name.chars().take(80).collect();
    if name.is_empty() {
        name = "map".to_string();
    }
    if name == "." || name == ".." || RESERVED_NOTE_FOLDERS.contains(&name.as_str()) {
        name.push_str(" notes");
    }
    name
}

/// How many notes a directory holds, at any depth.
fn count_notes_in(directory: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return 0;
    };
    let mut count = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            count += count_notes_in(&path);
        } else if file_type.is_file() && is_markdown_file(&path) {
            count += 1;
        }
    }
    count
}

/// Every folder under `notes/`, relative and `/`-separated, sorted.
///
/// The root `attachments` directory is the note files' own store, not a place
/// notes are filed; a dot directory is metadata and a symlink could leave the
/// campaign, so neither is a note folder.
fn collect_note_folders(root: &Path) -> Vec<String> {
    fn walk(root: &Path, directory: &Path, folders: &mut Vec<String>, top: bool) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        let mut children: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        children.sort();
        for path in children {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if name.is_empty() || name.starts_with('.') {
                continue;
            }
            if top && name == ATTACHMENTS_DIR {
                continue;
            }
            let Ok(file_type) =
                std::fs::symlink_metadata(&path).map(|metadata| metadata.file_type())
            else {
                continue;
            };
            if file_type.is_symlink() || !file_type.is_dir() {
                continue;
            }
            if let Ok(relative) = path.strip_prefix(root) {
                folders.push(path_to_posix(relative));
            }
            walk(root, &path, folders, false);
        }
    }
    let mut folders = Vec::new();
    walk(root, root, &mut folders, true);
    folders.sort();
    folders
}

/// A note that was read from a known path.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedNote {
    pub note: Note,
    pub path: PathBuf,
    pub relative_path: String,
    /// The file's `(mtime, len)` when it was read.
    pub stamp: NoteStamp,
}

fn stamp_for(path: &Path) -> Result<NoteStamp, NoteError> {
    let metadata = std::fs::metadata(path).map_err(|error| NoteError::Read {
        path: path.to_path_buf(),
        reason: error.to_string(),
    })?;
    Ok(NoteStamp {
        modified: metadata.modified().ok(),
        len: metadata.len(),
    })
}

/// The id a note gets when its frontmatter has none.
///
/// It is a UUIDv5 of the path under `notes/`, so it does not change between
/// scans and survives a copy of the campaign. Rename the file and the
/// derived id changes; pin it with `id:` in the frontmatter when that
/// matters.
pub fn note_id_for_path(relative_path: &str) -> Uuid {
    let namespace = Uuid::new_v5(&Uuid::NAMESPACE_URL, b"planeweaver/note");
    let key = relative_path.replace('\\', "/");
    Uuid::new_v5(&namespace, key.as_bytes())
}

/// The title a note gets when neither frontmatter nor a heading supplies
/// one.
pub fn title_from_path(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Untitled".to_string())
}

/// A GitHub-style heading slug.
pub fn slugify(text: &str) -> String {
    let mut slug = String::new();
    let mut pending_dash = false;
    for character in text.chars() {
        if character.is_alphanumeric() {
            if pending_dash && !slug.is_empty() {
                slug.push('-');
            }
            pending_dash = false;
            slug.extend(character.to_lowercase());
        } else if character.is_whitespace() || character == '-' || character == '_' {
            pending_dash = true;
        }
    }
    slug
}

/// The raw attachment targets a note body mentions.
///
/// This is what the vault importer uses to decide which non-Markdown files
/// a vault actually needs. It returns targets, not resolved paths: the
/// importer resolves them against the vault it is reading.
pub fn attachment_targets(body: &str) -> Vec<String> {
    let analysis = match analyze_body(body) {
        Ok(analysis) => analysis,
        Err(_) => return Vec::new(),
    };
    let mut targets = Vec::new();
    for reference in analysis.references {
        match reference {
            RawReference::Wiki { target, .. } => {
                if target.is_empty()
                    || target.starts_with(MAP_PREFIX)
                    || target.starts_with(CHARACTER_PREFIX)
                    || is_markdown_target(&target)
                    || !has_attachment_extension(&target)
                {
                    continue;
                }
                targets.push(target);
            }
            RawReference::Link { url, .. } => {
                if is_external_url(&url) || url.starts_with('#') || url.is_empty() {
                    continue;
                }
                let path = url.split('#').next().unwrap_or_default();
                if is_markdown_target(path) || !has_attachment_extension(path) {
                    continue;
                }
                targets.push(percent_decode(path));
            }
        }
    }
    targets.sort();
    targets.dedup();
    targets
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct BodyAnalysis {
    headings: Vec<Heading>,
    references: Vec<RawReference>,
}

#[derive(Debug)]
enum RawReference {
    Wiki {
        target: String,
        alias: Option<String>,
        heading: Option<String>,
        embed: bool,
        line: Option<usize>,
    },
    Link {
        url: String,
        embed: bool,
        line: Option<usize>,
    },
}

fn analyze_body(body: &str) -> Result<BodyAnalysis, NoteParseError> {
    let root = markdown::to_mdast(body, &ParseOptions::gfm())
        .map_err(|error| NoteParseError::Markdown(error.to_string()))?;

    let mut definitions: HashMap<String, String> = HashMap::new();
    walk(&root, &mut |node| {
        if let Node::Definition(definition) = node {
            definitions.insert(definition.identifier.clone(), definition.url.clone());
        }
    });

    let mut headings = Vec::new();
    let mut references = Vec::new();
    walk(&root, &mut |node| match node {
        Node::Heading(heading) => {
            let text: String = heading
                .children
                .iter()
                .map(|child| child.to_string())
                .collect();
            if !text.trim().is_empty() {
                headings.push(Heading {
                    depth: heading.depth,
                    text: text.clone(),
                    slug: slugify(&text),
                    line: heading
                        .position
                        .as_ref()
                        .map(|position| position.start.line),
                });
            }
        }
        Node::Link(link) => references.push(raw_link(
            link.url.clone(),
            false,
            link.position.as_ref().map(|position| position.start.line),
        )),
        Node::Image(image) => references.push(raw_link(
            image.url.clone(),
            true,
            image.position.as_ref().map(|position| position.start.line),
        )),
        Node::LinkReference(link) => {
            if let Some(url) = definitions.get(&link.identifier) {
                references.push(raw_link(
                    url.clone(),
                    false,
                    link.position.as_ref().map(|position| position.start.line),
                ));
            }
        }
        Node::ImageReference(image) => {
            if let Some(url) = definitions.get(&image.identifier) {
                references.push(raw_link(
                    url.clone(),
                    true,
                    image.position.as_ref().map(|position| position.start.line),
                ));
            }
        }
        Node::Text(text) => {
            let line = text.position.as_ref().map(|position| position.start.line);
            for wikilink in scan_wikilinks(&text.value) {
                references.push(RawReference::Wiki {
                    target: wikilink.target,
                    alias: wikilink.alias,
                    heading: wikilink.heading,
                    embed: wikilink.embed,
                    line,
                });
            }
        }
        _ => {}
    });

    Ok(BodyAnalysis {
        headings,
        references,
    })
}

fn raw_link(url: String, embed: bool, line: Option<usize>) -> RawReference {
    RawReference::Link { url, embed, line }
}

fn walk(node: &Node, visit: &mut impl FnMut(&Node)) {
    visit(node);
    if let Some(children) = node.children() {
        for child in children {
            walk(child, visit);
        }
    }
}

#[derive(Debug, PartialEq)]
struct WikiLink {
    target: String,
    alias: Option<String>,
    heading: Option<String>,
    embed: bool,
}

/// Find Obsidian wikilinks in a run of text.
fn scan_wikilinks(text: &str) -> Vec<WikiLink> {
    let bytes = text.as_bytes();
    let mut links = Vec::new();
    let mut index = 0;
    while index + 1 < bytes.len() {
        if bytes[index] != b'[' || bytes[index + 1] != b'[' || is_escaped(bytes, index) {
            index += 1;
            continue;
        }
        let embed = index > 0 && bytes[index - 1] == b'!' && !is_escaped(bytes, index - 1);
        let start = index + 2;
        let Some(relative_end) = text[start..].find("]]") else {
            break;
        };
        let end = start + relative_end;
        let inner = &text[start..end];
        index = end + 2;
        if inner.contains(['\n', '[', ']']) {
            continue;
        }
        let (target, alias) = match inner.split_once('|') {
            Some((target, alias)) => (target.trim(), Some(alias.trim().to_string())),
            None => (inner.trim(), None),
        };
        let (target, heading) = match target.split_once('#') {
            Some((target, heading)) => (target.trim(), Some(heading.trim().to_string())),
            None => (target, None),
        };
        links.push(WikiLink {
            target: target.to_string(),
            alias: alias.filter(|alias| !alias.is_empty()),
            heading: heading.filter(|heading| !heading.is_empty()),
            embed,
        });
    }
    links
}

fn is_escaped(bytes: &[u8], index: usize) -> bool {
    let mut backslashes = 0;
    let mut position = index;
    while position > 0 && bytes[position - 1] == b'\\' {
        backslashes += 1;
        position -= 1;
    }
    backslashes % 2 == 1
}

/// Split a Markdown file into its YAML block and its body.
fn split_frontmatter(markdown: &str) -> (Option<&str>, &str) {
    let source = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    let opening_len = if source.starts_with("---\r\n") {
        5
    } else if source.starts_with("---\n") {
        4
    } else if source == "---" {
        return (Some(""), "");
    } else {
        return (None, source);
    };

    let mut offset = opening_len;
    for line in source[opening_len..].split_inclusive('\n') {
        let text = line.trim_end_matches(['\r', '\n']);
        if text == "---" || text == "..." {
            let yaml = &source[opening_len..offset];
            let body = &source[offset + line.len()..];
            return (Some(yaml), body);
        }
        offset += line.len();
    }
    // An opening fence with no closing one is not frontmatter; treat the
    // whole file as a body so a person's note is not swallowed.
    (None, source)
}

// ---------------------------------------------------------------------------
// Resolution
// ---------------------------------------------------------------------------

struct ParsedNote {
    note: Note,
    path: PathBuf,
    relative_path: String,
    headings: Vec<Heading>,
    references: Vec<RawReference>,
}

#[derive(Debug, Clone)]
struct MapFile {
    relative: String,
    file_name: String,
    stem: String,
}

fn build_index(campaign: &Path, notes_dir: &Path, maps_dir: &Path) -> NoteIndex {
    let mut index = NoteIndex {
        campaign: campaign.to_path_buf(),
        notes_dir: notes_dir.to_path_buf(),
        notes: Vec::new(),
        unresolved: Vec::new(),
        errors: Vec::new(),
        attachments: Vec::new(),
        folders: collect_note_folders(notes_dir),
    };
    let mut note_files = Vec::new();
    let mut attachments = Vec::new();
    collect_files(
        notes_dir,
        notes_dir,
        &mut note_files,
        &mut attachments,
        &mut index.errors,
    );
    note_files.sort();
    attachments.sort();

    let mut parsed = Vec::new();
    let mut seen_ids: HashMap<Uuid, PathBuf> = HashMap::new();
    for (relative_path, path) in note_files {
        let source = match std::fs::read_to_string(&path) {
            Ok(source) => source,
            Err(error) => {
                index.errors.push(NoteError::Read {
                    path: path.clone(),
                    reason: error.to_string(),
                });
                continue;
            }
        };
        let fallback_id = note_id_for_path(&relative_path);
        let fallback_title = title_from_path(&path);
        let note = match Note::parse(&source, fallback_id, &fallback_title) {
            Ok(note) => note,
            Err(source) => {
                index.errors.push(NoteError::Parse {
                    path: path.clone(),
                    source,
                });
                continue;
            }
        };
        if let Some(first) = seen_ids.get(&note.id) {
            index.errors.push(NoteError::DuplicateId {
                id: note.id,
                first: first.clone(),
                second: path.clone(),
            });
            continue;
        }
        seen_ids.insert(note.id, path.clone());
        let analysis = match analyze_body(&note.body) {
            Ok(analysis) => analysis,
            Err(source) => {
                index.errors.push(NoteError::Parse {
                    path: path.clone(),
                    source,
                });
                continue;
            }
        };
        parsed.push(ParsedNote {
            note,
            path,
            relative_path,
            headings: analysis.headings,
            references: analysis.references,
        });
    }

    let mut by_path: HashMap<String, Uuid> = HashMap::new();
    let mut by_title: HashMap<String, Vec<Uuid>> = HashMap::new();
    let mut by_stem: HashMap<String, Vec<Uuid>> = HashMap::new();
    for note in &parsed {
        by_path.insert(note_key(&note.relative_path), note.note.id);
        by_title
            .entry(note.note.title.to_lowercase())
            .or_default()
            .push(note.note.id);
        by_stem
            .entry(
                Path::new(&note.relative_path)
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().to_lowercase())
                    .unwrap_or_default(),
            )
            .or_default()
            .push(note.note.id);
    }

    let maps = read_maps(maps_dir, campaign);
    let characters = CharacterStore::new(campaign).scan();
    let characters = characters.characters;

    let mut entries: Vec<NoteEntry> = Vec::new();
    for parsed_note in &parsed {
        let mut links = Vec::new();
        let mut maps_attached = Vec::new();
        let mut characters_attached = Vec::new();

        for raw in &parsed_note.references {
            let link = resolve_reference(
                raw,
                parsed_note,
                campaign,
                notes_dir,
                &maps,
                &characters,
                &by_path,
                &by_title,
                &by_stem,
                &parsed,
            );
            links.push(link);
        }

        for target in parsed_note.note.frontmatter.maps() {
            match resolve_map(&target, campaign, &maps) {
                Ok(path) => maps_attached.push(path_to_posix(&path)),
                Err(reason) => index.unresolved.push(UnresolvedLink {
                    note: parsed_note.note.id,
                    origin: LinkOrigin::Frontmatter,
                    kind: LinkKind::Map,
                    target,
                    reason,
                    line: None,
                }),
            }
        }
        for target in parsed_note.note.frontmatter.characters() {
            match resolve_character(&target, &characters) {
                Ok(character) => characters_attached.push(character.id),
                Err(reason) => index.unresolved.push(UnresolvedLink {
                    note: parsed_note.note.id,
                    origin: LinkOrigin::Frontmatter,
                    kind: LinkKind::Character,
                    target,
                    reason,
                    line: None,
                }),
            }
        }

        for link in &links {
            if !link.is_resolved() {
                index.unresolved.push(UnresolvedLink {
                    note: parsed_note.note.id,
                    origin: LinkOrigin::Body,
                    kind: link.kind,
                    target: link.target.clone(),
                    reason: link
                        .problem
                        .clone()
                        .unwrap_or_else(|| "does not resolve".to_string()),
                    line: link.line,
                });
            }
        }

        entries.push(NoteEntry {
            note: parsed_note.note.clone(),
            path: parsed_note.path.clone(),
            relative_path: parsed_note.relative_path.clone(),
            headings: parsed_note.headings.clone(),
            links,
            backlinks: Vec::new(),
            maps: maps_attached,
            characters: characters_attached,
        });
    }

    let mut backlinks: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for entry in &entries {
        for link in &entry.links {
            if let Some(ResolvedLink::Note { id }) = &link.resolved {
                let sources = backlinks.entry(*id).or_default();
                if !sources.contains(&entry.note.id) {
                    sources.push(entry.note.id);
                }
            }
        }
    }
    for entry in &mut entries {
        entry.backlinks = backlinks.remove(&entry.note.id).unwrap_or_default();
        entry.backlinks.sort();
    }

    // The preference names the notes it knows about; a note it does not name
    // keeps the scan's order after them, exactly as the maps' order file
    // behaves. Nothing is hidden by a missing or damaged preference.
    let order = read_order_at(campaign, NOTE_ORDER_FILE);
    entries.sort_by(|left, right| {
        let place = |entry: &NoteEntry| order.iter().position(|key| *key == entry.relative_path);
        match (place(left), place(right)) {
            (Some(left), Some(right)) => left.cmp(&right),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
        .then_with(|| left.relative_path.cmp(&right.relative_path))
    });
    index.notes = entries;
    index.attachments = attachments
        .iter()
        .map(|(relative, _)| format!("{NOTES_DIR}/{relative}"))
        .collect();
    index
}

#[allow(clippy::too_many_arguments)]
fn resolve_reference(
    raw: &RawReference,
    current: &ParsedNote,
    campaign: &Path,
    notes_dir: &Path,
    maps: &[MapFile],
    characters: &[crate::characters::CharacterEntry],
    by_path: &HashMap<String, Uuid>,
    by_title: &HashMap<String, Vec<Uuid>>,
    by_stem: &HashMap<String, Vec<Uuid>>,
    parsed: &[ParsedNote],
) -> OutgoingLink {
    match raw {
        RawReference::Wiki {
            target,
            alias,
            heading,
            embed,
            line,
        } => {
            let mut link = OutgoingLink {
                kind: LinkKind::Note,
                target: target.clone(),
                alias: alias.clone(),
                heading: heading.clone(),
                embed: *embed,
                line: *line,
                resolved: None,
                problem: None,
            };
            if let Some(rest) = target.strip_prefix(MAP_PREFIX) {
                link.kind = LinkKind::Map;
                link.target = rest.trim().to_string();
                match resolve_map(rest.trim(), campaign, maps) {
                    Ok(path) => link.resolved = Some(ResolvedLink::Map { path }),
                    Err(reason) => link.problem = Some(reason),
                }
                return link;
            }
            if let Some(rest) = target.strip_prefix(CHARACTER_PREFIX) {
                link.kind = LinkKind::Character;
                link.target = rest.trim().to_string();
                match resolve_character(rest.trim(), characters) {
                    Ok(character) => {
                        link.resolved = Some(ResolvedLink::Character {
                            id: character.id,
                            name: character.name().to_string(),
                        })
                    }
                    Err(reason) => link.problem = Some(reason),
                }
                return link;
            }

            if target.is_empty() {
                if heading.is_some() {
                    link.resolved = Some(ResolvedLink::Note {
                        id: current.note.id,
                    });
                } else {
                    link.problem = Some("the link has no target".to_string());
                }
            } else {
                match resolve_wiki_note(target, by_path, by_title, by_stem) {
                    Some(id) => {
                        link.resolved = Some(ResolvedLink::Note { id });
                        if let Some(heading) = heading {
                            if let Some(problem) = heading_problem(id, heading, parsed) {
                                link.problem = Some(problem);
                            }
                        }
                    }
                    None => match resolve_attachment(
                        target,
                        Some(&current.relative_path),
                        campaign,
                        notes_dir,
                    ) {
                        Ok(path) => {
                            link.kind = LinkKind::Attachment;
                            link.resolved = Some(ResolvedLink::Attachment { path });
                        }
                        Err(reason) => {
                            link.problem =
                                Some(format!("no note or attachment `{target}`: {reason}"));
                        }
                    },
                }
            }
            link
        }
        RawReference::Link { url, embed, line } => {
            let mut link = OutgoingLink {
                kind: LinkKind::External,
                target: url.clone(),
                alias: None,
                heading: None,
                embed: *embed,
                line: *line,
                resolved: None,
                problem: None,
            };
            if url.is_empty() {
                link.problem = Some("the link has no target".to_string());
                return link;
            }
            if let Some(heading) = url.strip_prefix('#') {
                link.kind = LinkKind::Note;
                link.target = String::new();
                link.heading = Some(heading.to_string());
                link.resolved = Some(ResolvedLink::Note {
                    id: current.note.id,
                });
                if let Some(heading) = &link.heading {
                    if let Some(problem) = heading_problem(current.note.id, heading, parsed) {
                        link.problem = Some(problem);
                    }
                }
                return link;
            }
            if is_external_url(url) {
                link.resolved = Some(ResolvedLink::External);
                return link;
            }

            let decoded = percent_decode(url);
            let (path, heading) = match decoded.split_once('#') {
                Some((path, heading)) => (path, Some(percent_decode(heading))),
                None => (decoded.as_str(), None),
            };
            link.target = path.to_string();
            link.heading = heading;
            if is_markdown_target(path) {
                link.kind = LinkKind::Note;
                match resolve_markdown_note(path, &current.relative_path, by_path) {
                    Some(id) => {
                        link.resolved = Some(ResolvedLink::Note { id });
                        if let Some(heading) = &link.heading {
                            if let Some(problem) = heading_problem(id, heading, parsed) {
                                link.problem = Some(problem);
                            }
                        }
                    }
                    None => {
                        link.problem =
                            Some(format!("no note at `{path}` under the notes directory"));
                    }
                }
            } else if let Some(id) = resolve_markdown_note(path, &current.relative_path, by_path) {
                link.kind = LinkKind::Note;
                link.resolved = Some(ResolvedLink::Note { id });
                if let Some(heading) = &link.heading {
                    if let Some(problem) = heading_problem(id, heading, parsed) {
                        link.problem = Some(problem);
                    }
                }
            } else {
                link.kind = LinkKind::Attachment;
                match resolve_attachment(path, Some(&current.relative_path), campaign, notes_dir) {
                    Ok(path) => link.resolved = Some(ResolvedLink::Attachment { path }),
                    Err(reason) => link.problem = Some(reason),
                }
            }
            link
        }
    }
}

fn heading_problem(target: Uuid, heading: &str, parsed: &[ParsedNote]) -> Option<String> {
    let Some(note) = parsed.iter().find(|note| note.note.id == target) else {
        return Some(format!("no note with id {target}"));
    };
    let wanted = heading.trim();
    let wanted_slug = slugify(wanted);
    if note.headings.iter().any(|candidate| {
        candidate.text.eq_ignore_ascii_case(wanted) || candidate.slug == wanted_slug
    }) {
        return None;
    }
    Some(format!("no heading `{wanted}` in `{}`", note.relative_path))
}

fn resolve_wiki_note(
    target: &str,
    by_path: &HashMap<String, Uuid>,
    by_title: &HashMap<String, Vec<Uuid>>,
    by_stem: &HashMap<String, Vec<Uuid>>,
) -> Option<Uuid> {
    let target = target.trim();
    let path_key = note_key(target);
    if let Some(id) = by_path.get(&path_key) {
        return Some(*id);
    }
    if let Some(ids) = by_title.get(&target.to_lowercase()) {
        if ids.len() == 1 {
            return Some(ids[0]);
        }
    }
    if !target.contains('/') {
        if let Some(ids) = by_stem.get(&target.to_lowercase()) {
            if ids.len() == 1 {
                return Some(ids[0]);
            }
        }
    }
    None
}

fn resolve_markdown_note(
    target: &str,
    current_relative: &str,
    by_path: &HashMap<String, Uuid>,
) -> Option<Uuid> {
    let relative = join_relative(current_relative, target)?;
    by_path.get(&note_key(&relative)).copied()
}

fn resolve_attachment(
    target: &str,
    current_relative: Option<&str>,
    campaign: &Path,
    notes_dir: &Path,
) -> Result<PathBuf, String> {
    let target = target.trim();
    if target.is_empty() {
        return Err("the attachment has no name".to_string());
    }
    let target = target.replace('\\', "/");
    let relative = if let Some(rest) = target.strip_prefix('/') {
        normalize_relative(rest)
    } else {
        match current_relative {
            Some(current) => join_relative(current, &target),
            None => normalize_relative(&target),
        }
    }
    .ok_or_else(|| format!("`{target}` points outside the notes directory"))?;

    let path = notes_dir.join(&relative);
    if path.is_file() {
        return Ok(campaign_relative(campaign, &path));
    }

    // A note moved into a folder keeps the conventional `attachments/…`
    // reference working: when the note-relative path misses, the same target
    // is looked up from the notes root. The note-relative answer wins, so a
    // sibling file is never shadowed by a root file of the same name.
    if current_relative.is_some() && !target.starts_with('/') {
        if let Some(from_root) = normalize_relative(&target) {
            if from_root != relative {
                let candidate = notes_dir.join(&from_root);
                if candidate.is_file() {
                    return Ok(campaign_relative(campaign, &candidate));
                }
            }
        }
    }

    // An Obsidian embed often names only the file, not its folder. Look for
    // a unique file with that name anywhere under notes/.
    if !target.contains('/') {
        let wanted = target.to_lowercase();
        let mut matches = Vec::new();
        collect_attachment_matches(notes_dir, &wanted, &mut matches);
        matches.sort();
        matches.dedup();
        match matches.len() {
            1 => return Ok(campaign_relative(campaign, &matches[0])),
            0 => {}
            _ => {
                return Err(format!(
                    "`{target}` is ambiguous: {} files have that name",
                    matches.len()
                ))
            }
        }
    }
    Err(format!(
        "no attachment at `{target}` under the notes directory"
    ))
}

fn collect_attachment_matches(directory: &Path, wanted: &str, matches: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            collect_attachment_matches(&path, wanted, matches);
        } else if file_type.is_file()
            && !is_markdown_file(&path)
            && path
                .file_name()
                .map(|name| name.to_string_lossy().to_lowercase() == wanted)
                .unwrap_or(false)
        {
            matches.push(path);
        }
    }
}

fn resolve_map(target: &str, campaign: &Path, maps: &[MapFile]) -> Result<PathBuf, String> {
    let target = target.trim().replace('\\', "/");
    if target.is_empty() {
        return Err("the map reference has no target".to_string());
    }
    let normalized = normalize_relative(&target)
        .ok_or_else(|| format!("`{target}` points outside the campaign"))?;
    let lower = normalized.to_lowercase();
    if let Some(map) = maps.iter().find(|map| map.relative.to_lowercase() == lower) {
        return Ok(PathBuf::from(&map.relative));
    }
    if let Some(map) = maps
        .iter()
        .find(|map| map.file_name.eq_ignore_ascii_case(&target))
    {
        return Ok(PathBuf::from(&map.relative));
    }
    let matches: Vec<&MapFile> = maps
        .iter()
        .filter(|map| map.stem.eq_ignore_ascii_case(&target))
        .collect();
    match matches.len() {
        1 => Ok(PathBuf::from(&matches[0].relative)),
        0 => Err(format!(
            "no map `{target}` in {}",
            campaign.join("maps").display()
        )),
        _ => Err(format!(
            "`{target}` is ambiguous: {} maps have that name",
            matches.len()
        )),
    }
}

fn resolve_character<'a>(
    target: &str,
    characters: &'a [crate::characters::CharacterEntry],
) -> Result<&'a pw_core::character::Character, String> {
    let target = target.trim();
    if target.is_empty() {
        return Err("the character reference has no target".to_string());
    }
    if let Ok(id) = Uuid::parse_str(target) {
        return characters
            .iter()
            .find(|entry| entry.character.id == id)
            .map(|entry| &entry.character)
            .ok_or_else(|| format!("no character with id {id}"));
    }
    let matches: Vec<_> = characters
        .iter()
        .filter(|entry| entry.character.name().eq_ignore_ascii_case(target))
        .collect();
    match matches.len() {
        1 => Ok(&matches[0].character),
        0 => Err(format!("no character named `{target}`")),
        _ => Err(format!(
            "`{target}` is ambiguous: {} characters have that name",
            matches.len()
        )),
    }
}

// ---------------------------------------------------------------------------
// Filesystem
// ---------------------------------------------------------------------------

fn collect_files(
    root: &Path,
    directory: &Path,
    notes: &mut Vec<(String, PathBuf)>,
    attachments: &mut Vec<(String, PathBuf)>,
    errors: &mut Vec<NoteError>,
) {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            errors.push(NoteError::Read {
                path: directory.to_path_buf(),
                reason: error.to_string(),
            });
            return;
        }
    };
    let mut children: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .collect();
    children.sort();
    for path in children {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name.starts_with('.') {
            continue;
        }
        let Ok(file_type) = std::fs::symlink_metadata(&path).map(|metadata| metadata.file_type())
        else {
            continue;
        };
        if file_type.is_symlink() {
            // A symlink can leave the campaign or form a loop; the note
            // graph is the files the user actually has.
            continue;
        }
        if file_type.is_dir() {
            collect_files(root, &path, notes, attachments, errors);
        } else if file_type.is_file() {
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            let relative = path_to_posix(relative);
            if is_markdown_file(&path) {
                notes.push((relative, path));
            } else {
                attachments.push((relative, path));
            }
        }
    }
}

fn read_maps(maps_dir: &Path, campaign: &Path) -> Vec<MapFile> {
    let Ok(entries) = std::fs::read_dir(maps_dir) else {
        return Vec::new();
    };
    let mut maps: Vec<MapFile> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_image_path(path) && !is_legacy_fog_mask(path))
        .filter_map(|path| {
            let relative = campaign_relative(campaign, &path);
            Some(MapFile {
                relative: path_to_posix(&relative),
                file_name: path.file_name()?.to_string_lossy().into_owned(),
                stem: path.file_stem()?.to_string_lossy().into_owned(),
            })
        })
        .collect();
    maps.sort_by(|left, right| left.relative.cmp(&right.relative));
    maps
}

fn is_legacy_fog_mask(path: &Path) -> bool {
    path.file_name()
        .map(|name| name == "fog.progress.png" || name == "fog.live.png")
        .unwrap_or(false)
}

fn is_markdown_file(path: &Path) -> bool {
    path.extension()
        .map(|extension| {
            extension.eq_ignore_ascii_case("md") || extension.eq_ignore_ascii_case("markdown")
        })
        .unwrap_or(false)
}

fn is_markdown_target(target: &str) -> bool {
    let path = target.split('#').next().unwrap_or(target).to_lowercase();
    path.ends_with(".md") || path.ends_with(".markdown")
}

/// Whether a reference target names a file with an extension, which is how a
/// wiki target is told apart from a note title in the vault importer.
fn has_attachment_extension(target: &str) -> bool {
    Path::new(target)
        .extension()
        .map(|extension| !extension.is_empty())
        .unwrap_or(false)
}

fn is_external_url(url: &str) -> bool {
    let lower = url.to_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
        || lower.starts_with("data:")
        || lower.starts_with("ftp://")
        || lower.starts_with("//")
}

fn note_key(relative_path: &str) -> String {
    let mut key = relative_path.replace('\\', "/").to_lowercase();
    if let Some(stripped) = key.strip_suffix(".md") {
        key = stripped.to_string();
    } else if let Some(stripped) = key.strip_suffix(".markdown") {
        key = stripped.to_string();
    }
    key
}

fn join_relative(current_relative: &str, target: &str) -> Option<String> {
    let parent = current_relative
        .rsplit_once('/')
        .map(|(parent, _)| parent)
        .unwrap_or("");
    let joined = if parent.is_empty() {
        target.to_string()
    } else {
        format!("{parent}/{target}")
    };
    normalize_relative(&joined)
}

fn normalize_relative(path: &str) -> Option<String> {
    let path = path.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

fn checked_relative(path: &str) -> Result<String, String> {
    let path = normalize_relative(path)
        .ok_or_else(|| "the path leaves the notes directory".to_string())?;
    if path.is_empty() {
        return Err("the path is empty".to_string());
    }
    if Path::new(&path).components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err("the path is not relative to the notes directory".to_string());
    }
    Ok(path)
}

fn path_to_posix(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            Component::CurDir => None,
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn campaign_relative(campaign: &Path, path: &Path) -> PathBuf {
    path.strip_prefix(campaign)
        .map(PathBuf::from)
        .unwrap_or_else(|_| path.to_path_buf())
}

fn map_query_matches(stored: &str, query: &str) -> bool {
    let stored = stored.replace('\\', "/").to_lowercase();
    let query = query.replace('\\', "/").to_lowercase();
    if stored == query {
        return true;
    }
    if stored.ends_with(&format!("/{query}")) {
        return true;
    }
    let stored_name = Path::new(&stored)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let query_name = Path::new(&query)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if stored_name == query_name {
        return true;
    }
    let stored_stem = Path::new(&stored)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    stored_stem == query
}

fn slug_for_file_name(title: &str) -> String {
    let mut slug = String::new();
    for character in title.chars() {
        if character.is_alphanumeric() {
            slug.extend(character.to_lowercase());
        } else if (character.is_whitespace() || matches!(character, '-' | '_' | '.'))
            && !slug.ends_with('-')
            && !slug.is_empty()
        {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        "note".to_string()
    } else {
        slug.chars().take(80).collect()
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let temporary = path.with_extension(format!(
        "{}.tmp-{}-{}",
        path.extension()
            .map(|extension| extension.to_string_lossy().into_owned())
            .unwrap_or_else(|| "tmp".to_string()),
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

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                decoded.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wikilinks_carry_their_alias_and_heading() {
        let links =
            scan_wikilinks("See [[The Keep|the gate]] and [[Watch#Stair]] and ![[pic.png]].");
        assert_eq!(links.len(), 3);
        assert_eq!(links[0].target, "The Keep");
        assert_eq!(links[0].alias.as_deref(), Some("the gate"));
        assert_eq!(links[1].target, "Watch");
        assert_eq!(links[1].heading.as_deref(), Some("Stair"));
        assert!(links[2].embed);
        assert_eq!(links[2].target, "pic.png");
    }

    #[test]
    fn an_escaped_wikilink_is_text() {
        let links = scan_wikilinks(r"\[[not a link]]");
        assert!(links.is_empty());
    }

    #[test]
    fn frontmatter_is_split_without_touching_the_body() {
        let source = "---\nid: x\ntitle: T\n---\n\n# Heading\n\nText\n";
        let (yaml, body) = split_frontmatter(source);
        assert_eq!(yaml, Some("id: x\ntitle: T\n"));
        assert_eq!(body, "\n# Heading\n\nText\n");
    }

    #[test]
    fn a_file_without_frontmatter_is_all_body() {
        let (yaml, body) = split_frontmatter("# Heading\n");
        assert_eq!(yaml, None);
        assert_eq!(body, "# Heading\n");
    }

    #[test]
    fn unknown_frontmatter_fields_survive_a_round_trip() {
        let source = "---\nid: 0d9f5c2e-3d6a-5c1e-8b0d-8f5a2c6e9b11\ntitle: Keep\nowner:\n  name: Rowan\n  level: 4\ntags: [a, b]\n---\n\n# Keep\n";
        let note = Note::parse(source, Uuid::nil(), "fallback").expect("a note");
        let written = note.to_markdown();
        assert!(written.contains("owner:"));
        assert!(written.contains("name: Rowan"));
        let parsed = Note::parse(&written, Uuid::nil(), "fallback").expect("the note back");
        assert_eq!(
            parsed
                .frontmatter
                .get("owner")
                .and_then(|owner| owner.get("level"))
                .and_then(Value::as_i64),
            Some(4)
        );
        assert_eq!(parsed.frontmatter.tags(), vec!["a", "b"]);
    }

    #[test]
    fn an_untouched_note_keeps_its_frontmatter_block_exactly() {
        let source = "---\n# this comment belongs to the DM\nid: 0d9f5c2e-3d6a-5c1e-8b0d-8f5a2c6e9b11\ntitle: Keep\n---\n\n# Keep\n";
        let note = Note::parse(source, Uuid::nil(), "fallback").expect("a note");
        assert_eq!(note.to_markdown(), source);
    }

    #[test]
    fn a_title_falls_back_to_the_first_heading_then_the_file_stem() {
        let note = Note::parse("# The Gate\n", Uuid::nil(), "gate").unwrap();
        assert_eq!(note.title, "The Gate");
        let note = Note::parse("Just text.\n", Uuid::nil(), "gate").unwrap();
        assert_eq!(note.title, "gate");
    }

    #[test]
    fn headings_make_a_table_of_contents() {
        let analysis =
            analyze_body("# One\n\n## Two Words\n\n```\n# not a heading\n```\n\nThree\n---\n")
                .unwrap();
        let texts: Vec<&str> = analysis
            .headings
            .iter()
            .map(|heading| heading.text.as_str())
            .collect();
        assert_eq!(texts, vec!["One", "Two Words", "Three"]);
        assert_eq!(analysis.headings[1].slug, "two-words");
    }

    fn note_campaign(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "planeweaver-notes-{}-{name}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(directory.join("notes/attachments")).unwrap();
        std::fs::create_dir_all(directory.join("maps")).unwrap();
        std::fs::create_dir_all(directory.join("characters")).unwrap();
        std::fs::write(directory.join("maps/Keep.png"), b"map").unwrap();
        std::fs::write(directory.join("notes/attachments/keep-plan.png"), b"png").unwrap();
        let character = pw_core::character::Character::new(Uuid::new_v4(), "Rowan");
        std::fs::write(
            directory
                .join("characters")
                .join(format!("{}.json", character.id)),
            character.to_json(),
        )
        .unwrap();
        directory
    }

    #[test]
    fn the_reader_rewrites_the_reference_grammar_and_leaves_code_alone() {
        let directory = note_campaign("render");
        std::fs::write(
            directory.join("notes/The Keep.md"),
            "---\nid: 0d9f5c2e-3d6a-5c1e-8b0d-8f5a2c6e9b11\ntitle: The Keep\n---\n\n# The Keep\n\n## The stair\n",
        )
        .unwrap();
        let source = "[[The Keep]] [[The Keep|the gate]] [[The Keep#The stair]]\n![[The Keep]]\n![[keep-plan.png]] ![](attachments/keep-plan.png)\n[[map:Keep]] [[character:Rowan]]\n[text](../The%20Keep.md#The%20stair)\n[web](https://example.com)\n[[Missing]]\n`[[The Keep]]`\n```\n[[The Keep]]\n```\n";
        std::fs::write(directory.join("notes/Hall.md"), source).unwrap();
        let store = NoteStore::new(&directory);
        let index = store.index();
        let hall = index
            .notes
            .iter()
            .find(|entry| entry.note.title == "Hall")
            .expect("Hall");
        let rendered = render_source(&hall.note.body, &index, hall);

        assert!(rendered.contains("pw:note/0d9f5c2e-3d6a-5c1e-8b0d-8f5a2c6e9b11"));
        assert!(rendered.contains("[the gate](pw:note/"));
        assert!(rendered.contains("[The Keep › The stair](pw:note/"));
        assert!(rendered.contains("pw:map/maps/Keep.png"));
        assert!(rendered.contains("pw:character/"));
        assert!(rendered.contains("pw:attachment/notes/attachments/keep-plan.png"));
        assert!(rendered.contains("![keep-plan.png](pw:attachment/"));
        assert!(rendered.contains("[web](https://example.com)"));
        assert!(rendered.contains("[[Missing]]"), "unresolved stays literal");
        assert!(rendered.contains("`[[The Keep]]`"), "inline code stays");
        assert!(rendered.contains("```\n[[The Keep]]\n```"), "a fence stays");
        assert!(!rendered.contains("pw:note/`"));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_checked_save_refuses_a_file_changed_on_disk() {
        let directory = note_campaign("conflict");
        let store = NoteStore::new(&directory);
        let loaded = store.create("Keep", "old\n").unwrap();
        let mut note = loaded.note.clone();
        note.body = "new\n".to_string();
        std::fs::write(&loaded.path, "changed elsewhere\n").unwrap();
        let error = store
            .save_checked(&loaded.relative_path, &note, loaded.stamp)
            .unwrap_err();
        assert!(matches!(error, NoteError::ChangedOnDisk { .. }));
        assert_eq!(
            std::fs::read_to_string(&loaded.path).unwrap(),
            "changed elsewhere\n"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_read_only_notes_directory_reports_write_and_keeps_the_file() {
        use std::os::unix::fs::PermissionsExt;
        let directory = note_campaign("readonly");
        let store = NoteStore::new(&directory);
        let loaded = store.create("Keep", "old\n").unwrap();
        let notes = directory.join("notes");
        let mut permissions = std::fs::metadata(&notes).unwrap().permissions();
        permissions.set_mode(0o555);
        std::fs::set_permissions(&notes, permissions).unwrap();
        let mut note = loaded.note.clone();
        note.body = "new\n".to_string();
        let error = store
            .save_checked(&loaded.relative_path, &note, loaded.stamp)
            .unwrap_err();
        assert!(matches!(error, NoteError::Write { .. }));
        assert!(std::fs::read_to_string(&loaded.path)
            .unwrap()
            .contains("old\n"));
        let mut permissions = std::fs::metadata(&notes).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&notes, permissions).unwrap();
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_hundred_kilobyte_body_and_nested_frontmatter_round_trip() {
        let directory = note_campaign("large");
        let store = NoteStore::new(&directory);
        let mut note = Note::new("Large", "x".repeat(100_000));
        note.frontmatter.set(
            "owner",
            Value::Mapping({
                let mut map = serde_yaml::Mapping::new();
                map.insert(
                    Value::String("name".to_string()),
                    Value::String("Rowan".to_string()),
                );
                map.insert(Value::String("level".to_string()), Value::Number(4.into()));
                map
            }),
        );
        let path = store.save("Large.md", &note).unwrap();
        let loaded = store.load("Large.md").unwrap();
        assert_eq!(loaded.note.body.len(), 100_000);
        assert_eq!(
            loaded
                .note
                .frontmatter
                .get("owner")
                .and_then(|owner| owner.get("level"))
                .and_then(Value::as_i64),
            Some(4)
        );
        assert!(path.is_file());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn folders_are_listed_and_attachments_is_not_a_note_folder() {
        let directory = note_campaign("folders");
        std::fs::create_dir_all(directory.join("notes/lore/old")).unwrap();
        std::fs::create_dir_all(directory.join("notes/empty")).unwrap();
        let store = NoteStore::new(&directory);
        assert_eq!(
            store.folders(),
            vec![
                "empty".to_string(),
                "lore".to_string(),
                "lore/old".to_string()
            ],
            "the root attachments store is not a note folder"
        );
        let index = store.index();
        assert_eq!(index.folders, store.folders());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_folder_can_be_created_and_cannot_escape_or_reuse_a_name() {
        let directory = note_campaign("create-folder");
        let store = NoteStore::new(&directory);
        assert_eq!(store.create_folder("lore/old").unwrap(), "lore/old");
        assert!(directory.join("notes/lore/old").is_dir());
        assert!(matches!(
            store.create_folder("lore/old"),
            Err(NoteError::Exists { .. })
        ));
        for bad in ["../escape", "lore/../escape", "attachments", ".hidden", "/"] {
            assert!(
                matches!(
                    store.create_folder(bad),
                    Err(NoteError::InvalidFolder { .. })
                ),
                "{bad:?} was accepted"
            );
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn creating_a_note_in_a_folder_uses_that_folder() {
        let directory = note_campaign("create-in");
        let store = NoteStore::new(&directory);
        store.create_folder("lore").unwrap();
        let created = store.create_in(Some("lore"), "The Gate", "").unwrap();
        assert_eq!(created.relative_path, "lore/the-gate.md");
        assert!(created.path.is_file());
        assert!(store
            .index()
            .notes
            .iter()
            .any(|entry| entry.note.id == created.note.id));
        assert!(
            matches!(
                store.create_in(Some("nowhere"), "X", ""),
                Err(NoteError::NotAFolder { .. })
            ),
            "a note is not a reason to create a folder"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_map_folder_is_named_after_the_map_and_sanitised() {
        assert_eq!(map_note_folder_name("maps/The Keep.png"), "The Keep");
        assert_eq!(
            map_note_folder_name("maps/Crypt: Level 2.png"),
            "Crypt- Level 2"
        );
        assert_eq!(map_note_folder_name("maps/a/b.png"), "b");
        assert_eq!(map_note_folder_name("maps/.hidden.png"), "hidden");
        assert_eq!(map_note_folder_name("maps/...png"), "map");
        assert_eq!(map_note_folder_name(""), "map");
        assert_eq!(
            map_note_folder_name("maps/attachments.png"),
            "attachments notes",
            "the store's own attachment directory is not a map folder"
        );
        assert!(
            !map_note_folder_name("maps/a\u{0}b.png").contains('\u{0}'),
            "a control character cannot reach a directory name"
        );
        let long = map_note_folder_name(&format!("maps/{}.png", "x".repeat(200)));
        assert_eq!(long.chars().count(), 80);
    }

    #[test]
    fn a_map_folder_never_overwrites_an_existing_folder() {
        let directory = note_campaign("map-folder-collision");
        let store = NoteStore::new(&directory);
        let first = directory.join("notes/The Keep");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::write(first.join("mine.md"), "# Mine\n").unwrap();

        let created = store.create_map_folder("maps/The Keep.png").unwrap();
        assert_eq!(created, "The Keep (2)");
        assert!(directory.join("notes/The Keep (2)").is_dir());
        assert!(
            first.join("mine.md").is_file(),
            "the folder that was already there is untouched"
        );

        let again = store.create_map_folder("maps/The Keep.png").unwrap();
        assert_eq!(again, "The Keep (3)");

        // A case-only difference is a collision on the filesystems macOS and
        // Windows use, so the store must not rely on the host's comparison.
        let case = store.create_map_folder("maps/the keep.png").unwrap();
        assert_eq!(case, "the keep (4)");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_note_created_for_a_map_keeps_its_association() {
        let directory = note_campaign("map-association");
        std::fs::write(directory.join("maps/The Keep.png"), b"map").unwrap();
        let store = NoteStore::new(&directory);
        let folder = store.create_map_folder("maps/The Keep.png").unwrap();
        let created = store
            .create_in_with_maps(
                Some(&folder),
                "Session two",
                "# Session two\n",
                &["maps/The Keep.png".to_string()],
            )
            .unwrap();
        assert_eq!(created.relative_path, "The Keep/session-two.md");
        assert_eq!(
            created.note.frontmatter.maps(),
            vec!["maps/The Keep.png".to_string()]
        );

        let index = store.index();
        let matches = index.notes_for_map("maps/The Keep.png");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].note.id, created.note.id);
        assert!(index.notes_for_map("The Keep.png").len() == 1);
        assert_eq!(
            store
                .load(&created.relative_path)
                .unwrap()
                .note
                .frontmatter
                .maps(),
            vec!["maps/The Keep.png".to_string()],
            "the association survives a reload"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn moving_a_note_keeps_its_id_its_title_and_its_links() {
        let directory = note_campaign("move-note");
        let store = NoteStore::new(&directory);
        store.create_folder("lore").unwrap();
        let keep = store.create("Keep", "# Keep\n").unwrap();
        let other = store.create("Other", "See [[Keep]].\n").unwrap();
        let id = keep.note.id;

        let moved = store.move_note(&keep.relative_path, Some("lore")).unwrap();
        assert_eq!(moved.relative_path, "lore/keep.md");
        assert_eq!(moved.note.id, id);
        assert_eq!(moved.note.title, "Keep");
        assert!(!keep.path.exists());

        let index = store.index();
        assert_eq!(index.notes.len(), 2, "nothing was lost");
        let moved_entry = index.note(id).expect("the note is still indexed");
        assert_eq!(moved_entry.relative_path, "lore/keep.md");
        let other_entry = index
            .note(other.note.id)
            .expect("the other note is indexed");
        assert!(
            other_entry.links.iter().all(|link| link.is_resolved()),
            "[[Keep]] still resolves after the move"
        );
        assert_eq!(
            index.backlinks_of(id).len(),
            1,
            "the backlink follows the note"
        );
        assert_eq!(
            store.order(),
            vec!["lore/keep.md".to_string()],
            "the preference follows the moved file"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn moving_a_note_without_an_id_pins_the_id_it_had() {
        let directory = note_campaign("pin-on-move");
        let store = NoteStore::new(&directory);
        store.create_folder("lore").unwrap();
        std::fs::write(directory.join("notes/Loose.md"), "# Loose\n\nText.\n").unwrap();
        let before = store.index();
        let loose = before
            .notes
            .iter()
            .find(|entry| entry.relative_path == "Loose.md")
            .unwrap();
        let id = loose.note.id;
        assert!(!loose.note.had_frontmatter_id());

        let moved = store.move_note("Loose.md", Some("lore")).unwrap();
        assert_eq!(moved.note.id, id, "the derived id is preserved");
        let written = std::fs::read_to_string(&moved.path).unwrap();
        assert!(
            written.contains(&format!("id: {id}")),
            "the id is written before the path changes: {written}"
        );
        let after = store.index();
        assert!(
            after.notes.iter().any(|entry| entry.note.id == id),
            "the pinned id is the one the index sees"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn moving_a_note_keeps_a_conventional_attachments_link_working() {
        let directory = note_campaign("attachment-link");
        let store = NoteStore::new(&directory);
        store.create_folder("lore").unwrap();
        let note = store
            .create("Plan", "The plan is ![](attachments/keep-plan.png).\n")
            .unwrap();
        assert!(
            store.index().unresolved.is_empty(),
            "the link resolves from the root"
        );
        let moved = store.move_note(&note.relative_path, Some("lore")).unwrap();
        assert!(
            store.index().unresolved.is_empty(),
            "the root fallback keeps it resolving: {:?}",
            store.index().unresolved
        );
        assert_eq!(moved.relative_path, "lore/plan.md");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn renaming_a_folder_keeps_its_notes_subfolders_order_and_ids() {
        let directory = note_campaign("rename-folder");
        let store = NoteStore::new(&directory);
        store.create_folder("lore/old").unwrap();
        let hall = store.create_in(Some("lore"), "Hall", "# Hall\n").unwrap();
        let deep = store
            .create_in(Some("lore/old"), "Deep", "# Deep\n")
            .unwrap();
        std::fs::write(directory.join("notes/lore/pic.png"), b"png").unwrap();
        store
            .set_order(&["lore/hall.md".to_string(), "lore/old/deep.md".to_string()])
            .unwrap();

        let renamed = store.rename_folder("lore", "legend").unwrap();
        assert_eq!(renamed, "legend");
        assert!(!directory.join("notes/lore").exists());
        assert!(directory.join("notes/legend/hall.md").is_file());
        assert!(directory.join("notes/legend/old/deep.md").is_file());
        assert!(
            directory.join("notes/legend/pic.png").is_file(),
            "a file that is not a note moves with its folder"
        );

        let index = store.index();
        assert!(index.folders.contains(&"legend".to_string()));
        assert!(index.folders.contains(&"legend/old".to_string()));
        assert_eq!(
            index.note(hall.note.id).unwrap().relative_path,
            "legend/hall.md",
            "the note keeps its id through the rename"
        );
        assert_eq!(
            index.note(deep.note.id).unwrap().relative_path,
            "legend/old/deep.md"
        );
        assert_eq!(
            store.order(),
            vec![
                "legend/hall.md".to_string(),
                "legend/old/deep.md".to_string()
            ],
            "the preference follows the folder"
        );

        // A nested folder renames in place, under its own parent.
        let deep_renamed = store.rename_folder("legend/old", "ancient").unwrap();
        assert_eq!(deep_renamed, "legend/ancient");
        assert!(directory.join("notes/legend/ancient/deep.md").is_file());
        assert_eq!(
            store.order(),
            vec![
                "legend/hall.md".to_string(),
                "legend/ancient/deep.md".to_string()
            ]
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn renaming_a_folder_refuses_a_taken_or_reserved_name() {
        let directory = note_campaign("rename-refused");
        let store = NoteStore::new(&directory);
        store.create_folder("lore").unwrap();
        store.create_folder("keep").unwrap();
        store.create_in(Some("lore"), "Hall", "# Hall\n").unwrap();

        let taken = store.rename_folder("lore", "keep").unwrap_err();
        assert!(
            matches!(taken, NoteError::Exists { .. }),
            "a rename never merges into another folder: {taken:?}"
        );
        assert!(directory.join("notes/lore/hall.md").is_file());
        assert!(directory.join("notes/keep").is_dir());

        let reserved = store.rename_folder("lore", "attachments").unwrap_err();
        assert!(matches!(reserved, NoteError::InvalidFolder { .. }));
        let path = store.rename_folder("lore", "a/b").unwrap_err();
        assert!(matches!(path, NoteError::InvalidFolder { .. }));
        assert!(directory.join("notes/lore/hall.md").is_file());

        let missing = store.rename_folder("nowhere", "elsewhere").unwrap_err();
        assert!(matches!(missing, NoteError::NotAFolder { .. }));
        let root = store.rename_folder("", "top").unwrap_err();
        assert!(matches!(root, NoteError::InvalidFolder { .. }));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn renaming_a_folders_same_name_is_a_no_op() {
        let directory = note_campaign("rename-same");
        let store = NoteStore::new(&directory);
        store.create_folder("lore").unwrap();
        let note = store.create_in(Some("lore"), "Hall", "# Hall\n").unwrap();
        assert_eq!(store.rename_folder("lore", "lore").unwrap(), "lore");
        assert!(directory.join("notes/lore/hall.md").is_file());
        assert!(store.index().note(note.note.id).is_some());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn moving_a_note_to_a_chosen_path_renames_the_file_and_keeps_the_note() {
        let directory = note_campaign("move-path");
        let store = NoteStore::new(&directory);
        store.create_folder("lore").unwrap();
        let note = store.create("The Gate", "See [[Other]].\n").unwrap();
        let other = store.create("Other", "Back to [[The Gate]].\n").unwrap();
        let id = note.note.id;

        let moved = store
            .move_note_to(&note.relative_path, "lore/the-gate.md")
            .unwrap();
        assert_eq!(moved.relative_path, "lore/the-gate.md");
        assert_eq!(moved.note.id, id);
        assert_eq!(
            moved.note.title, "The Gate",
            "the title is not the file name"
        );
        let index = store.index();
        assert!(index
            .note(other.note.id)
            .unwrap()
            .links
            .iter()
            .all(|link| link.is_resolved()));
        assert!(
            matches!(
                store.move_note_to("lore/the-gate.md", "lore/the-gate.txt"),
                Err(NoteError::Move { .. })
            ),
            "a note keeps a Markdown file name"
        );
        assert!(
            matches!(
                store.move_note_to("lore/the-gate.md", "nowhere/the-gate.md"),
                Err(NoteError::NotAFolder { .. })
            ),
            "the destination folder has to exist"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_move_refuses_a_name_that_is_already_taken() {
        let directory = note_campaign("move-collision");
        let store = NoteStore::new(&directory);
        store.create_folder("lore").unwrap();
        store
            .create_in(Some("lore"), "Keep", "in the folder\n")
            .unwrap();
        let root = store.create("Keep", "at the top\n").unwrap();
        let error = store
            .move_note(&root.relative_path, Some("lore"))
            .unwrap_err();
        assert!(matches!(error, NoteError::Exists { .. }));
        assert!(root.path.is_file(), "the note stays where it was");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn deleting_a_folder_moves_its_notes_subfolders_and_files_up() {
        let directory = note_campaign("delete-folder");
        let store = NoteStore::new(&directory);
        store.create_folder("lore/old").unwrap();
        let hall = store.create_in(Some("lore"), "Hall", "# Hall\n").unwrap();
        let deep = store
            .create_in(Some("lore/old"), "Deep", "# Deep\n")
            .unwrap();
        std::fs::write(directory.join("notes/lore/pic.png"), b"png").unwrap();
        let top = store.create("Top", "# Top\n").unwrap();
        store
            .set_order(&[
                "lore/hall.md".to_string(),
                "lore/old/deep.md".to_string(),
                top.relative_path.clone(),
            ])
            .unwrap();

        let moved = store.delete_folder("lore").unwrap();
        assert_eq!(moved, 2, "both notes were moved, not deleted");
        assert!(!directory.join("notes/lore").exists());
        assert!(directory.join("notes/hall.md").is_file());
        assert!(directory.join("notes/old/deep.md").is_file());
        assert!(directory.join("notes/pic.png").is_file());

        let index = store.index();
        assert_eq!(index.notes.len(), 3, "no note was lost");
        assert!(index.folders.contains(&"old".to_string()));
        assert_eq!(index.note(hall.note.id).unwrap().relative_path, "hall.md");
        assert_eq!(
            index.note(deep.note.id).unwrap().relative_path,
            "old/deep.md"
        );
        assert!(index.note(top.note.id).is_some());
        let order = store.order();
        assert_eq!(
            order,
            vec![
                "hall.md".to_string(),
                "old/deep.md".to_string(),
                top.relative_path.clone()
            ],
            "the preference is rewritten for both the note and the subtree"
        );
        assert!(!order.iter().any(|key| key.starts_with("lore/")));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn deleting_a_folder_renames_a_collision_instead_of_overwriting() {
        let directory = note_campaign("delete-collision");
        let store = NoteStore::new(&directory);
        store.create_folder("lore").unwrap();
        let root = store.create("Hall", "at the top\n").unwrap();
        let inner = store
            .create_in(Some("lore"), "Hall", "in the folder\n")
            .unwrap();
        store.delete_folder("lore").unwrap();
        let index = store.index();
        assert_eq!(index.notes.len(), 2);
        assert_eq!(
            index.note(root.note.id).unwrap().relative_path,
            "hall.md",
            "the note already at the top keeps its file"
        );
        assert_eq!(
            index.note(inner.note.id).unwrap().relative_path,
            "hall (2).md"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn the_order_preference_survives_a_scan_and_new_notes_join_the_end() {
        let directory = note_campaign("note-order");
        let store = NoteStore::new(&directory);
        store.create("Alpha", "").unwrap();
        store.create("Beta", "").unwrap();
        store
            .set_order(&["beta.md".to_string(), "alpha.md".to_string()])
            .unwrap();
        let names = |index: &NoteIndex| {
            index
                .notes
                .iter()
                .map(|entry| entry.relative_path.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&store.index()), vec!["beta.md", "alpha.md"]);
        store.create("Gamma", "").unwrap();
        assert_eq!(
            names(&store.index()),
            vec!["beta.md", "alpha.md", "gamma.md"],
            "a note the preference does not name keeps the scan's order after it"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_link_outside_the_notes_tree_is_reported() {
        let directory = std::env::temp_dir().join(format!(
            "planeweaver-notes-outside-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let notes = directory.join("notes");
        std::fs::create_dir_all(&notes).unwrap();
        let path = notes.join("Note.md");
        std::fs::write(&path, "[](../../secret.png)\n").unwrap();
        let store = NoteStore::new(&directory);
        let index = store.index();
        assert_eq!(index.notes.len(), 1);
        assert!(index
            .unresolved
            .iter()
            .any(|link| link.reason.contains("outside")));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn two_readers_of_one_note_and_the_second_write_is_told() {
        let directory = note_campaign("two-writers");
        let store = NoteStore::new(&directory);
        store
            .save(
                "Keep.md",
                &Note::new(
                    "Keep",
                    "---\nid: 0d9f5c2e-3d6a-5c1e-8b0d-8f5a2c6e9b11\ntitle: Keep\n---\n\noriginal\n",
                ),
            )
            .unwrap();
        let first = store.load("Keep.md").unwrap();
        let second = store.load("Keep.md").unwrap();
        assert_eq!(first.stamp, second.stamp, "both read the same file");

        let mut a = first.note.clone();
        a.body = "written by the first window\n".to_string();
        store
            .save_checked(&first.relative_path, &a, first.stamp)
            .unwrap();

        let mut b = second.note.clone();
        b.body = "written by the second window\n".to_string();
        let error = store
            .save_checked(&second.relative_path, &b, second.stamp)
            .unwrap_err();
        assert!(matches!(error, NoteError::ChangedOnDisk { .. }));
        let on_disk = std::fs::read_to_string(directory.join("notes/Keep.md")).unwrap();
        assert!(on_disk.contains("written by the first window"));
        assert!(
            !on_disk.contains("second window"),
            "nothing was overwritten"
        );
        assert_eq!(
            b.body, "written by the second window\n",
            "the loser keeps its buffer"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_folder_delete_refuses_the_notes_root() {
        let directory = note_campaign("delete-root");
        let store = NoteStore::new(&directory);
        assert!(matches!(
            store.delete_folder(""),
            Err(NoteError::InvalidFolder { .. })
        ));
        let _ = std::fs::remove_dir_all(&directory);
    }
}
