//! Import an Obsidian vault into a campaign.
//!
//! The importer copies Markdown notes into `<campaign>/notes/`, preserving
//! their folders, and copies only the attachments the notes actually use. It
//! never overwrites: an existing destination is skipped with a reason, and
//! the caller gets one outcome per source file.
//!
//! # What stays working
//!
//! Wikilinks (`[[Note]]`, `[[Note|alias]]`, `[[Note#Heading]]`), embeds
//! (`![[picture.png]]`, `![[Note]]`) and ordinary relative Markdown links
//! keep working because the vault's folder layout is preserved under
//! `notes/`: a relative link resolves from the note's new location exactly
//! as it did in the vault, and an Obsidian embed is resolved by file name
//! under `notes/` when the relative path does not find it.
//!
//! Notes are given an `id:` in their frontmatter when they have none. That
//! is the one deliberate edit: it pins the note's identity so a later
//! `[[link]]` and a token's `note` field do not change when the file moves.
//! Unknown frontmatter fields are kept.
//!
//! # What is deliberately not imported
//!
//! * `.obsidian/` — workspace layout, plugin data, themes and hotkeys.
//! * Obsidian Canvas (`.canvas`) — its JSON format is a different model, not
//!   a Markdown note with a picture.
//! * Plugins and Dataview queries — a `dataview` code block is copied as
//!   text, but it is not executed and its results are not imported.
//! * Files no note references — the vault is not mirrored; the campaign
//!   gets the note graph.
//! * Symbolic links are not followed.
//!
//! Every skipped directory or file is listed in the report, so the gaps are
//! visible instead of silent.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::notes::{attachment_targets, note_id_for_path, Note, NoteStore, NOTES_DIR};

/// A directory the vault importer deliberately does not enter.
const SKIPPED_DIRECTORIES: &[&str] = &[".obsidian", ".git", ".trash"];

/// The vault could not be imported at all.
#[derive(Debug, thiserror::Error)]
pub enum VaultImportError {
    #[error("the vault {path} is not a directory")]
    NotADirectory { path: PathBuf },
}

/// Whether an imported file is a note or an attachment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultFileKind {
    Note,
    Attachment,
}

/// What happened to one vault file.
#[derive(Debug, Clone, PartialEq)]
pub enum VaultImportStatus {
    Copied {
        destination: PathBuf,
        kind: VaultFileKind,
    },
    Skipped {
        reason: String,
    },
}

/// The result for one source file.
#[derive(Debug, Clone, PartialEq)]
pub struct VaultImportOutcome {
    pub source: PathBuf,
    /// The path under the vault root, with `/` separators.
    pub relative_path: String,
    pub status: VaultImportStatus,
}

impl VaultImportOutcome {
    pub fn destination(&self) -> Option<&Path> {
        match &self.status {
            VaultImportStatus::Copied { destination, .. } => Some(destination),
            VaultImportStatus::Skipped { .. } => None,
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match &self.status {
            VaultImportStatus::Skipped { reason } => Some(reason),
            VaultImportStatus::Copied { .. } => None,
        }
    }
}

/// A vault file or directory the importer left out on purpose.
#[derive(Debug, Clone, PartialEq)]
pub struct IgnoredVaultEntry {
    pub source: PathBuf,
    pub reason: String,
}

/// A reference in a vault note that could not be resolved inside the vault.
#[derive(Debug, Clone, PartialEq)]
pub struct VaultUnresolvedReference {
    pub note: PathBuf,
    pub target: String,
    pub reason: String,
}

/// A vault file that could not be read.
#[derive(Debug, Clone, PartialEq)]
pub struct VaultReadError {
    pub source: PathBuf,
    pub reason: String,
}

/// What one import did.
#[derive(Debug, Clone, PartialEq)]
pub struct VaultImportReport {
    pub vault: PathBuf,
    pub campaign: PathBuf,
    pub notes_dir: PathBuf,
    /// One outcome per note and per attachment, in path order.
    pub outcomes: Vec<VaultImportOutcome>,
    /// Directories and files deliberately not imported.
    pub ignored: Vec<IgnoredVaultEntry>,
    /// Attachments a note references that the vault does not contain.
    pub unresolved: Vec<VaultUnresolvedReference>,
    /// Files that could not be read.
    pub errors: Vec<VaultReadError>,
}

impl VaultImportReport {
    pub fn copied_notes(&self) -> impl Iterator<Item = &VaultImportOutcome> {
        self.outcomes.iter().filter(|outcome| {
            matches!(
                outcome.status,
                VaultImportStatus::Copied {
                    kind: VaultFileKind::Note,
                    ..
                }
            )
        })
    }

    pub fn copied_attachments(&self) -> impl Iterator<Item = &VaultImportOutcome> {
        self.outcomes.iter().filter(|outcome| {
            matches!(
                outcome.status,
                VaultImportStatus::Copied {
                    kind: VaultFileKind::Attachment,
                    ..
                }
            )
        })
    }

    pub fn skipped(&self) -> impl Iterator<Item = &VaultImportOutcome> {
        self.outcomes
            .iter()
            .filter(|outcome| matches!(outcome.status, VaultImportStatus::Skipped { .. }))
    }

    pub fn copied_note_count(&self) -> usize {
        self.copied_notes().count()
    }

    pub fn copied_attachment_count(&self) -> usize {
        self.copied_attachments().count()
    }

    /// Whether the import left anything behind that the caller should see.
    pub fn has_problems(&self) -> bool {
        !self.unresolved.is_empty() || !self.errors.is_empty() || !self.ignored.is_empty()
    }
}

/// Copy an Obsidian vault into a campaign.
///
/// Notes go to `<campaign>/notes/`, attachments to the same relative place
/// under `notes/`. The campaign may already exist; existing files are never
/// overwritten.
pub fn import_vault(vault: &Path, campaign: &Path) -> Result<VaultImportReport, VaultImportError> {
    if !vault.is_dir() {
        return Err(VaultImportError::NotADirectory {
            path: vault.to_path_buf(),
        });
    }
    let notes_dir = campaign.join(NOTES_DIR);
    let mut report = VaultImportReport {
        vault: vault.to_path_buf(),
        campaign: campaign.to_path_buf(),
        notes_dir: notes_dir.clone(),
        outcomes: Vec::new(),
        ignored: Vec::new(),
        unresolved: Vec::new(),
        errors: Vec::new(),
    };

    let mut files = Vec::new();
    collect_vault_files(vault, vault, &mut files, &mut report);
    files.sort_by(|left, right| left.relative.cmp(&right.relative));

    let mut by_file_name: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for file in &files {
        if file.markdown {
            continue;
        }
        if let Some(name) = file.absolute.file_name() {
            by_file_name
                .entry(name.to_string_lossy().to_lowercase())
                .or_default()
                .push(file.absolute.clone());
        }
    }

    let existing = NoteStore::new(campaign).index();
    let mut used_ids: HashSet<Uuid> = existing.notes.iter().map(|entry| entry.note.id).collect();
    let mut used_attachments: HashSet<PathBuf> = HashSet::new();

    for file in &files {
        if file.markdown {
            import_note(
                file,
                vault,
                &notes_dir,
                &mut used_ids,
                &mut used_attachments,
                &by_file_name,
                &mut report,
            );
        }
    }

    let mut attachments: Vec<&VaultFile> = files.iter().filter(|file| !file.markdown).collect();
    attachments.sort_by(|left, right| left.relative.cmp(&right.relative));
    for file in attachments {
        if !used_attachments.contains(&file.absolute) {
            report.ignored.push(IgnoredVaultEntry {
                source: file.absolute.clone(),
                reason: "not referenced by any imported note".to_string(),
            });
            continue;
        }
        let destination = notes_dir.join(&file.relative);
        match copy_new(&file.absolute, &destination) {
            Ok(true) => report.outcomes.push(VaultImportOutcome {
                source: file.absolute.clone(),
                relative_path: file.relative.clone(),
                status: VaultImportStatus::Copied {
                    destination,
                    kind: VaultFileKind::Attachment,
                },
            }),
            Ok(false) => report.outcomes.push(VaultImportOutcome {
                source: file.absolute.clone(),
                relative_path: file.relative.clone(),
                status: VaultImportStatus::Skipped {
                    reason: format!("{} already exists; not overwritten", destination.display()),
                },
            }),
            Err(error) => report.errors.push(VaultReadError {
                source: file.absolute.clone(),
                reason: error.to_string(),
            }),
        }
    }

    report.outcomes.sort_by(|left, right| {
        left.relative_path
            .cmp(&right.relative_path)
            .then_with(|| kind_order(&left.status).cmp(&kind_order(&right.status)))
    });
    report
        .ignored
        .sort_by(|left, right| left.source.cmp(&right.source));
    report.unresolved.sort_by(|left, right| {
        left.note
            .cmp(&right.note)
            .then_with(|| left.target.cmp(&right.target))
    });
    report
        .errors
        .sort_by(|left, right| left.source.cmp(&right.source));
    Ok(report)
}

fn kind_order(status: &VaultImportStatus) -> u8 {
    match status {
        VaultImportStatus::Copied {
            kind: VaultFileKind::Note,
            ..
        } => 0,
        VaultImportStatus::Copied {
            kind: VaultFileKind::Attachment,
            ..
        } => 1,
        VaultImportStatus::Skipped { .. } => 2,
    }
}

fn import_note(
    file: &VaultFile,
    vault: &Path,
    notes_dir: &Path,
    used_ids: &mut HashSet<Uuid>,
    used_attachments: &mut HashSet<PathBuf>,
    by_file_name: &HashMap<String, Vec<PathBuf>>,
    report: &mut VaultImportReport,
) {
    let destination = notes_dir.join(&file.relative);

    let source = match std::fs::read_to_string(&file.absolute) {
        Ok(source) => source,
        Err(error) => {
            report.errors.push(VaultReadError {
                source: file.absolute.clone(),
                reason: error.to_string(),
            });
            return;
        }
    };
    let fallback_id = note_id_for_path(&file.relative);
    let fallback_title = file
        .absolute
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Untitled".to_string());
    let mut note = match Note::parse(&source, fallback_id, &fallback_title) {
        Ok(note) => note,
        Err(error) => {
            report.outcomes.push(VaultImportOutcome {
                source: file.absolute.clone(),
                relative_path: file.relative.clone(),
                status: VaultImportStatus::Skipped {
                    reason: format!("the note could not be parsed: {error}"),
                },
            });
            return;
        }
    };

    // Collect the attachments even when the note itself is already there:
    // a previous import may have stopped between the note and its files, and
    // the files can then be copied without touching the note.
    for target in attachment_targets(&note.body) {
        match resolve_vault_attachment(&file.absolute, &target, vault, by_file_name) {
            Ok(path) => {
                used_attachments.insert(path);
            }
            Err(reason) => report.unresolved.push(VaultUnresolvedReference {
                note: file.absolute.clone(),
                target,
                reason,
            }),
        }
    }

    if destination.exists() {
        report.outcomes.push(VaultImportOutcome {
            source: file.absolute.clone(),
            relative_path: file.relative.clone(),
            status: VaultImportStatus::Skipped {
                reason: format!("{} already exists; not overwritten", destination.display()),
            },
        });
        return;
    }

    if !note.had_frontmatter_id() || used_ids.contains(&note.id) {
        let mut id = Uuid::new_v4();
        while used_ids.contains(&id) {
            id = Uuid::new_v4();
        }
        note.assign_id(id);
    }
    used_ids.insert(note.id);

    match write_new_string(&destination, &note.to_markdown()) {
        Ok(true) => report.outcomes.push(VaultImportOutcome {
            source: file.absolute.clone(),
            relative_path: file.relative.clone(),
            status: VaultImportStatus::Copied {
                destination,
                kind: VaultFileKind::Note,
            },
        }),
        Ok(false) => report.outcomes.push(VaultImportOutcome {
            source: file.absolute.clone(),
            relative_path: file.relative.clone(),
            status: VaultImportStatus::Skipped {
                reason: format!("{} already exists; not overwritten", destination.display()),
            },
        }),
        Err(error) => report.errors.push(VaultReadError {
            source: file.absolute.clone(),
            reason: error.to_string(),
        }),
    }
}

fn resolve_vault_attachment(
    note: &Path,
    target: &str,
    vault: &Path,
    by_file_name: &HashMap<String, Vec<PathBuf>>,
) -> Result<PathBuf, String> {
    let target = target.trim().replace('\\', "/");
    if target.is_empty() {
        return Err("the attachment has no name".to_string());
    }
    let relative = if let Some(rest) = target.strip_prefix('/') {
        normalize(rest)
    } else {
        let parent = note.parent().unwrap_or(vault);
        normalize(&format!(
            "{}/{}",
            parent
                .strip_prefix(vault)
                .unwrap_or(Path::new(""))
                .display(),
            target
        ))
    }
    .ok_or_else(|| format!("`{target}` points outside the vault"))?;
    let candidate = vault.join(&relative);
    if candidate.is_file() && !is_markdown(&candidate) {
        return Ok(candidate);
    }
    if !target.contains('/') {
        if let Some(matches) = by_file_name.get(&target.to_lowercase()) {
            if matches.len() == 1 {
                return Ok(matches[0].clone());
            }
            if matches.len() > 1 {
                return Err(format!(
                    "`{target}` is ambiguous: {} files have that name",
                    matches.len()
                ));
            }
        }
    }
    Err(format!("no attachment at `{target}` in the vault"))
}

struct VaultFile {
    absolute: PathBuf,
    relative: String,
    markdown: bool,
}

fn collect_vault_files(
    root: &Path,
    directory: &Path,
    files: &mut Vec<VaultFile>,
    report: &mut VaultImportReport,
) {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            report.errors.push(VaultReadError {
                source: directory.to_path_buf(),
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
        let Ok(file_type) = std::fs::symlink_metadata(&path).map(|metadata| metadata.file_type())
        else {
            continue;
        };
        if file_type.is_symlink() {
            report.ignored.push(IgnoredVaultEntry {
                source: path,
                reason: "symbolic links are not followed".to_string(),
            });
            continue;
        }
        if file_type.is_dir() {
            if SKIPPED_DIRECTORIES.contains(&name.as_str()) {
                report.ignored.push(IgnoredVaultEntry {
                    source: path,
                    reason: format!("`{name}/` is Obsidian or repository state, not notes"),
                });
                continue;
            }
            collect_vault_files(root, &path, files, report);
        } else if file_type.is_file() {
            if name.to_lowercase().ends_with(".canvas") {
                report.ignored.push(IgnoredVaultEntry {
                    source: path,
                    reason: "Obsidian Canvas is not supported".to_string(),
                });
                continue;
            }
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            files.push(VaultFile {
                absolute: path.clone(),
                relative: to_posix(relative),
                markdown: is_markdown(&path),
            });
        }
    }
}

fn normalize(path: &str) -> Option<String> {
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

fn to_posix(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn is_markdown(path: &Path) -> bool {
    path.extension()
        .map(|extension| {
            extension.eq_ignore_ascii_case("md") || extension.eq_ignore_ascii_case("markdown")
        })
        .unwrap_or(false)
}

fn write_new_string(path: &Path, body: &str) -> std::io::Result<bool> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut file) => {
            file.write_all(body.as_bytes())?;
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

fn copy_new(source: &Path, destination: &Path) -> std::io::Result<bool> {
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut output = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(error) => return Err(error),
    };
    let mut input = std::fs::File::open(source)?;
    std::io::copy(&mut input, &mut output)?;
    Ok(true)
}
