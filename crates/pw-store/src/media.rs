//! A campaign's media library: the pictures, animations and video a DM shows
//! to the players.
//!
//! This is the model under the Media tab and the DM's Media panel. It has no
//! user interface and no window: a page asks it what the campaign's `media/`
//! folder holds, for a small preview of one item, and to bring files in from
//! another folder.
//!
//! # What the library is
//!
//! A campaign's media live in its own `media/` directory. Every regular file
//! in it and in its subfolders is an item; a dot directory (the campaign's
//! own metadata) is never scanned, and a symlink is never followed. What a
//! subfolder is called is the DM's business: it is how they group the
//! pictures for one chapter, and the scan lists it as a folder.
//!
//! # The scan does not decode
//!
//! [`MediaStore::index`] reads directory entries and file metadata only. The
//! kind it reports comes from the extension, which is the only thing the
//! directory knows without opening the file; a corrupt image is still listed
//! and fails later, when somebody asks for its thumbnail or shows it. That is
//! the moment the failure matters.
//!
//! # Import is copy-only
//!
//! [`MediaStore::import`] never moves and never overwrites. A still image is
//! re-encoded losslessly to WebP ([`MediaConversion::LosslessWebp`]); an
//! animated GIF is copied unchanged, because the `image` crate cannot write an
//! animated WebP and flattening the animation would lose the file's point
//! ([`MediaConversion::AnimatedGifKept`]). A video is copied byte for byte.
//! When a conversion fails the original file is copied instead and the report
//! says so; a file is never lost because it would not encode.
//!
//! # Managing the library
//!
//! The folder operations mirror the map and note libraries: a folder name is
//! one ordinary component, a move never overwrites, and deleting a folder
//! moves its contents up one level rather than deleting anything.

use std::ffi::{OsStr, OsString};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::library::{validate_folder_name_with, Campaign, ThumbnailCache};

/// The directory, inside a campaign, that holds its media.
pub const MEDIA_DIR: &str = "media";

/// Extensions stored as still pictures and re-encoded to WebP on import.
///
/// GIF is separate: it may carry an animation, and those are copied rather
/// than flattened.
pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff"];

/// The extension that may carry an animation.
pub const ANIMATION_EXTENSIONS: &[&str] = &["gif"];

/// Extensions copied unchanged as video.
///
/// The list is a claim about the file, not a promise to decode it: the scan
/// reads metadata only, and the players' picture is what decides whether a
/// codec is present.
pub const VIDEO_EXTENSIONS: &[&str] = &["mp4", "webm", "mkv", "mov", "m4v", "avi"];

/// What one media file is, judged by its extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MediaKind {
    /// A still picture: PNG, JPEG, WebP, BMP or TIFF.
    Image,
    /// A GIF, which may animate and keeps its animation.
    Animation,
    /// A video file, copied unchanged.
    Video,
}

impl MediaKind {
    /// The kind of a path, from its extension, or `None` for another file.
    pub fn of_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_string_lossy().to_ascii_lowercase();
        if IMAGE_EXTENSIONS.contains(&extension.as_str()) {
            Some(Self::Image)
        } else if ANIMATION_EXTENSIONS.contains(&extension.as_str()) {
            Some(Self::Animation)
        } else if VIDEO_EXTENSIONS.contains(&extension.as_str()) {
            Some(Self::Video)
        } else {
            None
        }
    }

    /// Whether a file of this kind is copied unchanged on import.
    pub fn is_copied_verbatim(self) -> bool {
        matches!(self, Self::Video)
    }
}

/// Whether a path looks like a media file the library accepts.
pub fn is_media_path(path: &Path) -> bool {
    MediaKind::of_path(path).is_some()
}

/// One item in a campaign's media library.
///
/// `name` is the file stem, which is what a row shows; `relative` is the path
/// under `media/`, which is what a move or a present request is keyed by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaEntry {
    /// The name to show: the file stem, without the extension.
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub kind: MediaKind,
    /// The subfolder of `media/` this item is filed in, when it is in one.
    pub folder: Option<String>,
    /// The item's path relative to the campaign's media directory.
    pub relative: PathBuf,
}

impl MediaEntry {
    /// The item's file name, extension included.
    pub fn file_name(&self) -> &OsStr {
        self.path.file_name().unwrap_or_default()
    }

    /// The item's path under `media/`, with `/` separators.
    pub fn relative_path(&self) -> String {
        path_to_posix(&self.relative)
    }

    /// The modification time as Unix milliseconds, when there is one.
    pub fn modified_millis(&self) -> Option<i64> {
        self.modified
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis() as i64)
    }
}

/// What one scan found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaIndex {
    /// The campaign directory the library belongs to.
    pub campaign: PathBuf,
    /// The campaign's `media/` directory.
    pub media_dir: PathBuf,
    /// Every item, sorted by relative path.
    pub entries: Vec<MediaEntry>,
    /// Every folder under `media/`, relative and `/`-separated, sorted.
    ///
    /// An empty folder is listed: it is a place the DM made and a drop
    /// target, not a mistake.
    pub folders: Vec<String>,
    /// Folders that could not be read. One bad folder does not stop the rest.
    pub errors: Vec<MediaError>,
}

impl MediaIndex {
    /// The items directly inside `folder`, or at the library's root for
    /// `None`. Sorted by name.
    pub fn entries_in(&self, folder: Option<&str>) -> Vec<&MediaEntry> {
        let mut entries: Vec<&MediaEntry> = self
            .entries
            .iter()
            .filter(|entry| entry.folder.as_deref() == folder)
            .collect();
        entries.sort_by(|left, right| {
            left.name
                .to_ascii_lowercase()
                .cmp(&right.name.to_ascii_lowercase())
                .then_with(|| left.name.cmp(&right.name))
        });
        entries
    }

    /// The immediate subfolders of `folder`, or of the library's root.
    pub fn folders_in(&self, folder: Option<&str>) -> Vec<String> {
        let prefix = match folder {
            Some(folder) => format!("{folder}/"),
            None => String::new(),
        };
        let mut names: Vec<String> = self
            .folders
            .iter()
            .filter_map(|path| path.strip_prefix(&prefix))
            .filter(|rest| !rest.is_empty() && !rest.contains('/'))
            .map(str::to_string)
            .collect();
        names.sort_by(|left, right| {
            left.to_ascii_lowercase()
                .cmp(&right.to_ascii_lowercase())
                .then_with(|| left.cmp(right))
        });
        names
    }

    /// How many items of each kind the library holds.
    pub fn kind_count(&self, kind: MediaKind) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.kind == kind)
            .count()
    }

    /// An item by its path under `media/`, with `/` separators.
    pub fn entry(&self, relative: &str) -> Option<&MediaEntry> {
        self.entries
            .iter()
            .find(|entry| entry.relative_path() == relative)
    }
}

/// A media write that was refused or failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MediaError {
    #[error("{path} is not inside the campaign's media folder at {media_dir}")]
    OutsideLibrary { path: PathBuf, media_dir: PathBuf },
    #[error("{name:?} is not a usable folder name: {reason}")]
    InvalidFolder { name: String, reason: String },
    #[error("{path} already exists")]
    Exists { path: PathBuf },
    #[error("{path} is not a folder")]
    NotAFolder { path: PathBuf },
    #[error("could not {action} {path}: {reason}")]
    Io {
        action: &'static str,
        path: PathBuf,
        reason: String,
    },
    #[error("could not read {path}: {reason}")]
    Read { path: PathBuf, reason: String },
}

impl MediaError {
    fn io(action: &'static str, path: impl Into<PathBuf>, error: std::io::Error) -> Self {
        Self::Io {
            action,
            path: path.into(),
            reason: error.to_string(),
        }
    }
}

/// How one imported file was stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaConversion {
    /// A still picture was re-encoded losslessly to WebP.
    LosslessWebp {
        /// The source's format name, as the extension says it.
        source_format: String,
        /// The source file's size.
        source_bytes: u64,
    },
    /// The source was already a WebP and was copied unchanged.
    AlreadyWebp,
    /// An animated GIF was copied unchanged so its animation survives.
    AnimatedGifKept,
    /// A video was copied unchanged.
    VideoCopied,
    /// The conversion failed and the original file was copied instead.
    Failed {
        reason: String,
        /// The original's extension, kept so the file still opens.
        copied_as: String,
    },
}

/// What happened to one imported file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaImportStatus {
    /// The file is in the library. `renamed` says a free name was chosen.
    Stored {
        destination: PathBuf,
        renamed: bool,
        conversion: MediaConversion,
    },
    /// The file was not imported, and why.
    Skipped { reason: String },
}

/// The result for one source path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaImportOutcome {
    pub source: PathBuf,
    pub status: MediaImportStatus,
}

impl MediaImportOutcome {
    /// Where the file landed, if it was stored.
    pub fn destination(&self) -> Option<&Path> {
        match &self.status {
            MediaImportStatus::Stored { destination, .. } => Some(destination),
            MediaImportStatus::Skipped { .. } => None,
        }
    }

    /// Why the file was skipped, if it was.
    pub fn reason(&self) -> Option<&str> {
        match &self.status {
            MediaImportStatus::Skipped { reason } => Some(reason),
            MediaImportStatus::Stored { .. } => None,
        }
    }

    /// What the store did with the file's bytes, if it stored one.
    pub fn conversion(&self) -> Option<&MediaConversion> {
        match &self.status {
            MediaImportStatus::Stored { conversion, .. } => Some(conversion),
            MediaImportStatus::Skipped { .. } => None,
        }
    }
}

/// What one import did, one outcome per source in the order given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaImportReport {
    /// The directory the files were stored in.
    pub media_dir: PathBuf,
    pub outcomes: Vec<MediaImportOutcome>,
}

impl MediaImportReport {
    /// The files that were stored.
    pub fn stored(&self) -> impl Iterator<Item = &MediaImportOutcome> {
        self.outcomes
            .iter()
            .filter(|outcome| matches!(outcome.status, MediaImportStatus::Stored { .. }))
    }

    /// The files that were skipped, each with its reason.
    pub fn skipped(&self) -> impl Iterator<Item = &MediaImportOutcome> {
        self.outcomes
            .iter()
            .filter(|outcome| matches!(outcome.status, MediaImportStatus::Skipped { .. }))
    }

    /// The files whose conversion failed and were copied instead.
    pub fn conversion_failures(&self) -> impl Iterator<Item = &MediaImportOutcome> {
        self.outcomes.iter().filter(|outcome| {
            matches!(
                outcome.status,
                MediaImportStatus::Stored {
                    conversion: MediaConversion::Failed { .. },
                    ..
                }
            )
        })
    }

    pub fn stored_count(&self) -> usize {
        self.stored().count()
    }
}

/// What deleting a media folder did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFolderDelete {
    /// The folder that was removed, relative to `media/`.
    pub folder: String,
    /// How many files moved up into its parent.
    pub moved: usize,
}

/// A campaign's media library.
#[derive(Debug, Clone)]
pub struct MediaStore {
    campaign: PathBuf,
}

impl MediaStore {
    /// The library for a campaign directory.
    pub fn new(campaign: impl Into<PathBuf>) -> Self {
        Self {
            campaign: campaign.into(),
        }
    }

    /// The library for a scanned campaign.
    pub fn from_campaign(campaign: &Campaign) -> Self {
        Self::new(campaign.path.clone())
    }

    /// The campaign directory.
    pub fn campaign_root(&self) -> &Path {
        &self.campaign
    }

    /// The directory media are stored in.
    pub fn media_dir(&self) -> PathBuf {
        self.campaign.join(MEDIA_DIR)
    }

    /// Read the library's metadata. Nothing is decoded.
    pub fn index(&self) -> MediaIndex {
        let media_dir = self.media_dir();
        let mut index = MediaIndex {
            campaign: self.campaign.clone(),
            media_dir: media_dir.clone(),
            ..Default::default()
        };
        if !media_dir.is_dir() {
            return index;
        }
        walk(&media_dir, &media_dir, &mut index);
        index.entries.sort_by(|left, right| {
            left.relative
                .as_os_str()
                .as_encoded_bytes()
                .cmp(right.relative.as_os_str().as_encoded_bytes())
        });
        index.folders.sort();
        index.folders.dedup();
        index
    }

    /// Return an item's thumbnail, generating it into `cache` if needed.
    pub fn thumbnail(
        &self,
        entry: &MediaEntry,
        cache: &ThumbnailCache,
    ) -> Result<crate::library::Thumbnail, crate::library::ThumbnailError> {
        cache.thumbnail_for_file(&entry.path, entry.size, entry.modified)
    }

    /// Copy files into the library, converting stills to WebP.
    ///
    /// The folder is created if it does not exist. Every source gets its own
    /// outcome; one bad file never stops the rest. Nothing is ever moved and
    /// nothing is ever overwritten.
    pub fn import(&self, sources: &[PathBuf]) -> MediaImportReport {
        let media_dir = self.media_dir();
        let mut report = MediaImportReport {
            media_dir: media_dir.clone(),
            outcomes: Vec::with_capacity(sources.len()),
        };
        if let Err(error) = std::fs::create_dir_all(&media_dir) {
            let reason = format!("could not create {}: {error}", media_dir.display());
            report
                .outcomes
                .extend(sources.iter().map(|source| MediaImportOutcome {
                    source: source.clone(),
                    status: MediaImportStatus::Skipped {
                        reason: reason.clone(),
                    },
                }));
            return report;
        }
        for source in sources {
            report.outcomes.push(self.import_one(&media_dir, source));
        }
        report
    }

    fn import_one(&self, media_dir: &Path, source: &Path) -> MediaImportOutcome {
        let skipped = |reason: String| MediaImportOutcome {
            source: source.to_path_buf(),
            status: MediaImportStatus::Skipped { reason },
        };

        if !source.is_file() {
            return skipped("not a file".to_string());
        }
        let Some(kind) = MediaKind::of_path(source) else {
            let extension = source
                .extension()
                .map(|extension| extension.to_string_lossy().into_owned())
                .unwrap_or_else(|| "none".to_string());
            return skipped(format!("not an image or video (extension: {extension})"));
        };
        let Some(file_stem) = source.file_stem() else {
            return skipped("the source has no file name".to_string());
        };
        let source_bytes = std::fs::metadata(source).map(|m| m.len()).unwrap_or(0);

        match kind {
            MediaKind::Video => self.copy_verbatim(media_dir, source, MediaConversion::VideoCopied),
            MediaKind::Animation => {
                match gif_frame_count(source) {
                    Ok(frames) if frames > 1 => {
                        self.copy_verbatim(media_dir, source, MediaConversion::AnimatedGifKept)
                    }
                    // A single-frame GIF has nothing to keep, so it is a
                    // still picture and becomes WebP like the rest.
                    _ => self.encode_webp(
                        media_dir,
                        source,
                        file_stem,
                        "gif".to_string(),
                        source_bytes,
                    ),
                }
            }
            MediaKind::Image => {
                if extension_lower(source) == "webp" {
                    self.copy_verbatim(media_dir, source, MediaConversion::AlreadyWebp)
                } else {
                    let format = extension_lower(source);
                    self.encode_webp(media_dir, source, file_stem, format, source_bytes)
                }
            }
        }
    }

    /// Copy a file unchanged under a free name.
    fn copy_verbatim(
        &self,
        media_dir: &Path,
        source: &Path,
        conversion: MediaConversion,
    ) -> MediaImportOutcome {
        let Some(file_name) = source.file_name() else {
            return MediaImportOutcome {
                source: source.to_path_buf(),
                status: MediaImportStatus::Skipped {
                    reason: "the source has no file name".to_string(),
                },
            };
        };
        let (destination, renamed) = free_destination(media_dir, file_name);
        match std::fs::copy(source, &destination) {
            Ok(_) => MediaImportOutcome {
                source: source.to_path_buf(),
                status: MediaImportStatus::Stored {
                    destination,
                    renamed,
                    conversion,
                },
            },
            Err(error) => {
                let _ = std::fs::remove_file(&destination);
                MediaImportOutcome {
                    source: source.to_path_buf(),
                    status: MediaImportStatus::Skipped {
                        reason: format!("copy failed: {error}"),
                    },
                }
            }
        }
    }

    /// Decode a still picture and write it losslessly as WebP.
    ///
    /// On any failure the original file is copied under its own extension and
    /// the report carries the reason, so a file that will not encode is still
    /// in the library.
    fn encode_webp(
        &self,
        media_dir: &Path,
        source: &Path,
        stem: &OsStr,
        source_format: String,
        source_bytes: u64,
    ) -> MediaImportOutcome {
        let temporary = temporary_path(media_dir, stem);
        let result = write_lossless_webp(source, &temporary);
        match result {
            Ok(()) => {
                let (destination, renamed) = free_destination(media_dir, &webp_file_name(stem));
                match std::fs::rename(&temporary, &destination) {
                    Ok(()) => MediaImportOutcome {
                        source: source.to_path_buf(),
                        status: MediaImportStatus::Stored {
                            destination,
                            renamed,
                            conversion: MediaConversion::LosslessWebp {
                                source_format,
                                source_bytes,
                            },
                        },
                    },
                    Err(error) => {
                        let _ = std::fs::remove_file(&temporary);
                        self.copy_failed_conversion(
                            media_dir,
                            source,
                            source_format,
                            format!("could not store the WebP: {error}"),
                        )
                    }
                }
            }
            Err(reason) => {
                let _ = std::fs::remove_file(&temporary);
                self.copy_failed_conversion(media_dir, source, source_format, reason)
            }
        }
    }

    fn copy_failed_conversion(
        &self,
        media_dir: &Path,
        source: &Path,
        source_format: String,
        reason: String,
    ) -> MediaImportOutcome {
        let Some(file_name) = source.file_name() else {
            return MediaImportOutcome {
                source: source.to_path_buf(),
                status: MediaImportStatus::Skipped {
                    reason: "the source has no file name".to_string(),
                },
            };
        };
        let (destination, renamed) = free_destination(media_dir, file_name);
        match std::fs::copy(source, &destination) {
            Ok(_) => MediaImportOutcome {
                source: source.to_path_buf(),
                status: MediaImportStatus::Stored {
                    destination,
                    renamed,
                    conversion: MediaConversion::Failed {
                        reason,
                        copied_as: source_format,
                    },
                },
            },
            Err(error) => {
                let _ = std::fs::remove_file(&destination);
                MediaImportOutcome {
                    source: source.to_path_buf(),
                    status: MediaImportStatus::Skipped {
                        reason: format!(
                            "the conversion failed ({reason}) and copying the original failed: {error}"
                        ),
                    },
                }
            }
        }
    }

    /// Create a folder under `media/`, or inside an existing one.
    ///
    /// Every component is checked with the map and note folder rule, so a
    /// name cannot escape the library. A folder that already exists is
    /// refused rather than reused.
    pub fn create_folder(&self, parent: Option<&str>, name: &str) -> Result<String, MediaError> {
        let name = folder_name(name)?;
        let parent = self.existing_folder(parent)?;
        let relative = match &parent {
            Some(parent) => format!("{parent}/{name}"),
            None => name,
        };
        let directory = self.media_dir().join(&relative);
        if directory.exists() {
            return Err(MediaError::Exists { path: directory });
        }
        std::fs::create_dir_all(&directory)
            .map_err(|error| MediaError::io("create", &directory, error))?;
        Ok(relative)
    }

    /// Delete a folder by moving everything in it up one level.
    ///
    /// A file is never deleted with its folder. A name already taken in the
    /// parent gets a free one, `(2)` and up. The folder is removed only when
    /// it is empty afterwards; anything that cannot be moved is reported and
    /// the folder stays.
    pub fn delete_folder(&self, folder: &str) -> Result<MediaFolderDelete, MediaError> {
        let relative = checked_folder_path(folder)?;
        if relative.as_os_str().is_empty() {
            return Err(MediaError::InvalidFolder {
                name: String::new(),
                reason: "the media directory itself cannot be deleted".to_string(),
            });
        }
        let directory = self.media_dir().join(&relative);
        if !directory.is_dir() {
            return Err(MediaError::NotAFolder { path: directory });
        }
        let parent_relative = relative.parent().map(Path::to_path_buf).unwrap_or_default();
        let parent = self.media_dir().join(&parent_relative);
        let entries = std::fs::read_dir(&directory)
            .map_err(|error| MediaError::io("read", &directory, error))?;
        let mut children: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect();
        children.sort();
        let mut moved = 0usize;
        for child in children {
            let Some(name) = child.file_name().map(OsStr::to_os_string) else {
                continue;
            };
            let destination = parent.join(free_name_in(&parent, &name));
            std::fs::rename(&child, &destination)
                .map_err(|error| MediaError::io("move", &child, error))?;
            moved += 1;
        }
        std::fs::remove_dir(&directory)
            .map_err(|error| MediaError::io("remove", &directory, error))?;
        Ok(MediaFolderDelete {
            folder: path_to_posix(&relative),
            moved,
        })
    }

    /// Move an item into a folder, or back to the library's root.
    ///
    /// The file keeps its name. A destination that already holds that name is
    /// refused, never overwritten.
    pub fn move_to_folder(
        &self,
        relative_path: &str,
        folder: Option<&str>,
    ) -> Result<PathBuf, MediaError> {
        let media_dir = self.media_dir();
        let source_relative = checked_relative(relative_path)?;
        let source = media_dir.join(&source_relative);
        ensure_inside(&media_dir, &source)?;
        if !source.is_file() {
            return Err(MediaError::Read {
                path: source,
                reason: "the media item is not a file".to_string(),
            });
        }
        let folder = self.existing_folder(folder)?;
        let destination_dir = match &folder {
            Some(folder) => media_dir.join(folder),
            None => media_dir.clone(),
        };
        let file_name =
            source
                .file_name()
                .map(OsStr::to_os_string)
                .ok_or_else(|| MediaError::Read {
                    path: source.clone(),
                    reason: "the item has no file name".to_string(),
                })?;
        let destination = destination_dir.join(file_name);
        if same_file(&destination, &source) {
            return Ok(source);
        }
        if destination.exists() {
            return Err(MediaError::Exists { path: destination });
        }
        std::fs::rename(&source, &destination)
            .map_err(|error| MediaError::io("move", &destination, error))?;
        Ok(destination)
    }

    /// One folder under `media/`, checked and relative, if it exists.
    fn existing_folder(&self, folder: Option<&str>) -> Result<Option<String>, MediaError> {
        let Some(folder) = folder else {
            return Ok(None);
        };
        let relative = checked_folder_path(folder)?;
        if relative.as_os_str().is_empty() {
            return Ok(None);
        }
        let directory = self.media_dir().join(&relative);
        if !directory.is_dir() {
            return Err(MediaError::NotAFolder { path: directory });
        }
        Ok(Some(path_to_posix(&relative)))
    }
}

/// Walk one directory, collecting metadata and not following symlinks.
fn walk(root: &Path, directory: &Path, index: &mut MediaIndex) {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            index.errors.push(MediaError::Read {
                path: directory.to_path_buf(),
                reason: error.to_string(),
            });
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            index.errors.push(MediaError::Read {
                path: path.clone(),
                reason: "the entry's metadata could not be read".to_string(),
            });
            continue;
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            let relative = path.strip_prefix(root).unwrap_or(&path);
            let folder = path_to_posix(relative);
            if !folder.is_empty() {
                index.folders.push(folder);
            }
            walk(root, &path, index);
            continue;
        }
        if !metadata.is_file() {
            continue;
        }
        let Some(kind) = MediaKind::of_path(&path) else {
            continue;
        };
        let relative = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
        let folder = relative
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(path_to_posix);
        index.entries.push(MediaEntry {
            name: path
                .file_stem()
                .or_else(|| path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string()),
            path,
            size: metadata.len(),
            modified: metadata.modified().ok(),
            kind,
            folder,
            relative,
        });
    }
}

/// Decode `source` and write it as a lossless WebP at `destination`.
///
/// `image`'s WebP encoder writes VP8L only, so this is lossless by
/// construction: every decoded pixel of the source is in the file. A JPEG's
/// own loss arrived before this point and is not repeated.
fn write_lossless_webp(source: &Path, destination: &Path) -> Result<(), String> {
    use image::{ExtendedColorType, ImageEncoder};

    let reader = image::ImageReader::open(source)
        .map_err(|error| format!("could not read the image: {error}"))?
        .with_guessed_format()
        .map_err(|error| format!("could not identify the image: {error}"))?;
    let image = reader
        .decode()
        .map_err(|error| format!("could not decode the image: {error}"))?;
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return Err("the image has no pixels".to_string());
    }
    let has_alpha = image.color().has_alpha();
    let (bytes, color_type) = if has_alpha {
        (image.to_rgba8().into_raw(), ExtendedColorType::Rgba8)
    } else {
        (image.to_rgb8().into_raw(), ExtendedColorType::Rgb8)
    };
    let file = std::fs::File::create(destination)
        .map_err(|error| format!("could not create the WebP: {error}"))?;
    image::codecs::webp::WebPEncoder::new_lossless(std::io::BufWriter::new(file))
        .write_image(&bytes, width, height, color_type)
        .map_err(|error| format!("could not encode the WebP: {error}"))
}

/// How many frames a GIF holds, or why it could not be read.
///
/// A GIF is the one format whose extension cannot say whether it animates,
/// so import counts its frames. A file that will not decode is left for the
/// still-image path, which copies the original when it fails.
fn gif_frame_count(path: &Path) -> Result<usize, String> {
    let file = std::fs::File::open(path).map_err(|error| error.to_string())?;
    let decoder = image::codecs::gif::GifDecoder::new(BufReader::new(file))
        .map_err(|error| error.to_string())?;
    let mut frames = 0usize;
    for frame in image::AnimationDecoder::into_frames(decoder) {
        if frame.is_err() {
            break;
        }
        frames += 1;
    }
    Ok(frames)
}

fn extension_lower(path: &Path) -> String {
    path.extension()
        .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn webp_file_name(stem: &OsStr) -> OsString {
    let mut name = stem.to_os_string();
    name.push(".webp");
    name
}

fn temporary_path(media_dir: &Path, stem: &OsStr) -> PathBuf {
    static TEMPORARY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut name = OsString::from(".");
    name.push(stem);
    name.push(format!(
        ".webp.tmp-{}-{}",
        std::process::id(),
        TEMPORARY.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    media_dir.join(name)
}

/// Choose a free name in `directory`, keeping the original when possible.
fn free_destination(directory: &Path, file_name: &OsStr) -> (PathBuf, bool) {
    let original = directory.join(file_name);
    if std::fs::symlink_metadata(&original).is_err() {
        return (original, false);
    }
    let stem = Path::new(file_name)
        .file_stem()
        .unwrap_or(file_name)
        .to_string_lossy();
    let extension = Path::new(file_name)
        .extension()
        .map(|extension| extension.to_string_lossy().into_owned());
    let mut number = 2_u64;
    loop {
        let name = match extension.as_deref() {
            Some(extension) => format!("{stem} ({number}).{extension}"),
            None => format!("{stem} ({number})"),
        };
        let candidate = directory.join(name);
        if std::fs::symlink_metadata(&candidate).is_err() {
            return (candidate, true);
        }
        number += 1;
    }
}

/// A free name for a child moved out of a deleted folder.
fn free_name_in(directory: &Path, name: &OsStr) -> OsString {
    free_destination(directory, name)
        .0
        .file_name()
        .map(OsStr::to_os_string)
        .unwrap_or_else(|| name.to_os_string())
}

/// A path under `media/`, checked, with `/` separators, as a `PathBuf`.
fn checked_relative(path: &str) -> Result<PathBuf, MediaError> {
    let path = Path::new(path);
    if path.is_absolute() {
        return Err(MediaError::InvalidFolder {
            name: path.to_string_lossy().into_owned(),
            reason: "a media path is relative to the campaign's media folder".to_string(),
        });
    }
    let mut relative = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::Normal(name) => relative.push(name),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                return Err(MediaError::InvalidFolder {
                    name: path.to_string_lossy().into_owned(),
                    reason: "a media path cannot leave the library".to_string(),
                })
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                return Err(MediaError::InvalidFolder {
                    name: path.to_string_lossy().into_owned(),
                    reason: "a media path is relative to the campaign's media folder".to_string(),
                })
            }
        }
    }
    if relative.as_os_str().is_empty() {
        return Err(MediaError::InvalidFolder {
            name: String::new(),
            reason: "the path is empty".to_string(),
        });
    }
    Ok(relative)
}

/// A folder path under `media/`, checked one component at a time.
fn checked_folder_path(path: &str) -> Result<PathBuf, MediaError> {
    if path.is_empty() {
        return Ok(PathBuf::new());
    }
    let mut relative = PathBuf::new();
    for part in path.split('/') {
        if part.is_empty() {
            return Err(MediaError::InvalidFolder {
                name: path.to_string(),
                reason: "a folder path cannot contain an empty component".to_string(),
            });
        }
        let name = folder_name(part)?;
        relative.push(name);
    }
    Ok(relative)
}

/// One folder name, checked with the rule the map and note libraries share.
fn folder_name(name: &str) -> Result<String, MediaError> {
    validate_folder_name_with(name, &[], "").map_err(|error| match error {
        crate::library::LibraryWriteError::InvalidFolder { name, reason } => {
            MediaError::InvalidFolder { name, reason }
        }
        other => MediaError::InvalidFolder {
            name: name.to_string(),
            reason: other.to_string(),
        },
    })
}

fn ensure_inside(media_dir: &Path, path: &Path) -> Result<(), MediaError> {
    let root = std::fs::canonicalize(media_dir).unwrap_or_else(|_| media_dir.to_path_buf());
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if path.starts_with(&root) && path != root {
        Ok(())
    } else {
        Err(MediaError::OutsideLibrary {
            path: path.clone(),
            media_dir: root,
        })
    }
}

fn same_file(left: &Path, right: &Path) -> bool {
    let left = std::fs::canonicalize(left).unwrap_or_else(|_| left.to_path_buf());
    let right = std::fs::canonicalize(right).unwrap_or_else(|_| right.to_path_buf());
    left == right
}

fn path_to_posix(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}
