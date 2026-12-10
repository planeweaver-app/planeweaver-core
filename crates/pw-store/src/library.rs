//! The campaign library: discovery, indexing, thumbnails and import.
//!
//! This is the model under the home page. It deliberately has no user
//! interface and no window: a page asks it what campaigns exist, what maps
//! they hold, for a small preview of one map, and to bring images in from
//! another folder. Everything it touches is a directory on disk, so it can
//! be tested without a compositor or a GPU.
//!
//! # What a campaign is
//!
//! A **campaign** is a directory with a `maps/` subdirectory. Its maps are
//! the image files inside `maps/` and inside its immediate subfolders, and
//! nothing else: a file at the campaign's own level is not one of its maps.
//! A subfolder under `maps/` is how a DM organizes maps; the panel moves an
//! image into one and the scan lists it with its folder.
//!
//! The `--maps DIR` flag predates campaigns and points at a plain folder of
//! images. That folder is still a first-class thing: a directory with no
//! `maps/` subdirectory but with images directly in it is a **loose map
//! folder**. It is listed as a campaign of [`CampaignKind::LooseFolder`]
//! whose `maps_dir` is the directory itself, so the home page can show it
//! and open its maps exactly like a campaign.
//!
//! Discovery looks at each configured root and its immediate children:
//!
//! * if the root itself has `maps/`, the root is one campaign and its
//!   children are not scanned separately;
//! * otherwise the root itself is listed as a loose folder when it holds
//!   images, and each immediate child is listed when it is a campaign or a
//!   loose folder.
//!
//! One level is deliberate. A campaign is not a tree of campaigns, and a
//! scan that walked a whole home directory would turn opening the app into
//! a disk crawl. Deeper campaigns are named as their own root in the
//! configuration.
//!
//! # The scan does not decode
//!
//! [`CampaignLibrary::scan`] reads directory entries and file metadata
//! only. A hundred large maps list in milliseconds because no image is
//! opened, and a corrupt image is still listed: it fails when somebody asks
//! for its thumbnail or opens it, which is the moment the failure matters.
//! Thumbnails are a separate, per-map call.
//!
//! # Thumbnails
//!
//! [`CampaignLibrary::thumbnail`] returns a cached PNG with the map's long
//! side at most [`THUMBNAIL_MAX_EDGE`] pixels. The cache key includes the
//! map's path, file size and modification time, so an unchanged file is
//! free and a replaced file is rendered again. The cache lives in its own
//! directory (by default under the platform's cache directory), never
//! inside the campaign: the DM's map folder is theirs, not a cache.
//!
//! # Import
//!
//! [`CampaignLibrary::import`] copies images into a campaign's `maps/`
//! directory. It never moves and never overwrites: when a name is taken it
//! chooses the next free one and the report says which. A non-image is
//! skipped with a reason, and every source file gets its own result. No
//! session, fog or tokens are invented for an imported image.
//!
//! # Managing the campaign
//!
//! The panel can also delete, reorder and file maps. A delete moves the map
//! and its session into `<campaign>/.planeweaver/trash/`, never out of the
//! campaign, and [`CampaignLibrary::restore`] brings it back: the operation
//! is recoverable by construction, not by asking twice. Reordering writes
//! `<campaign>/.planeweaver/order.json`; nothing is encoded in a file name,
//! so the order survives a scan and the home page and the editor agree.
//! Filing a map moves it into a subfolder of `maps/`. Every write is checked
//! to be inside the campaign's own `maps/` directory: the library never
//! touches a copy outside it.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::StorePaths;

/// The longest side of a generated thumbnail, in pixels.
pub const THUMBNAIL_MAX_EDGE: u32 = 320;

/// The environment variable that names the library configuration file.
///
/// Tests point this at a temporary file, so they never read or write the
/// maintainer's real configuration.
pub const CONFIG_ENV: &str = "PLANEWEAVER_LIBRARY_CONFIG";

/// The extensions the library treats as map images.
///
/// The list matches what the desktop client can open. Listing by extension
/// rather than decoding is what keeps a scan cheap; a file that lies about
/// its extension is reported when its thumbnail or map is actually opened.
pub const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff"];

/// The campaign's own metadata directory.
///
/// It holds the order file and the trash, never a map. A directory starting
/// with a dot is not a map folder, so the scan skips it and discovery never
/// lists it as a loose folder.
pub const CAMPAIGN_META_DIR: &str = ".planeweaver";

/// The directory, inside [`CAMPAIGN_META_DIR`], that deleted maps go to.
pub const TRASH_DIR: &str = "trash";

/// The file, inside [`CAMPAIGN_META_DIR`], that records the display order.
pub const ORDER_FILE: &str = "order.json";

/// The file that describes one trash entry.
pub const TRASH_ENTRY_FILE: &str = "entry.json";

/// Directories under `maps/` that are not map folders.
///
/// Token art lives beside the map, so a map in `maps/` reads its images from
/// `maps/tokens/`. Those are tokens, not maps, and must never be listed as
/// one or offered as a folder to file a map in.
pub const RESERVED_MAP_FOLDERS: &[&str] = &["tokens"];

/// A library error: configuration that cannot be read, or a write that
/// failed.
#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error("the library configuration at {path} could not be read: {reason}")]
    Config { path: PathBuf, reason: String },
    #[error("could not write the library configuration at {path}: {reason}")]
    ConfigWrite { path: PathBuf, reason: String },
}

/// A library write that was refused or failed.
///
/// Every management operation checks that its source and destination are
/// inside the campaign's own `maps/` directory before touching anything:
/// the campaign is the only place the library writes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LibraryWriteError {
    #[error("{path} is not inside the campaign at {campaign}")]
    OutsideCampaign { path: PathBuf, campaign: PathBuf },
    #[error("{path} is not a campaign inside one of the configured roots")]
    NotACampaign { path: PathBuf },
    #[error("{name:?} is not a usable folder name: {reason}")]
    InvalidFolder { name: String, reason: String },
    #[error("{path} already exists")]
    Exists { path: PathBuf },
    #[error("there is no trash on this system to move {path} to: {reason}")]
    NoTrash { path: PathBuf, reason: String },
    #[error("could not {action} {path}: {reason}")]
    Io {
        action: &'static str,
        path: PathBuf,
        reason: String,
    },
    #[error("the trash entry at {path} could not be read: {reason}")]
    TrashEntry { path: PathBuf, reason: String },
}

impl LibraryWriteError {
    fn io(action: &'static str, path: impl Into<PathBuf>, error: std::io::Error) -> Self {
        Self::Io {
            action,
            path: path.into(),
            reason: error.to_string(),
        }
    }
}

/// The configuration file's shape.
///
/// The default roots are the library the application manages
/// (`<data>/campaigns`); a user adds the folders where their own campaigns
/// already live. `thumbnails` is the cache directory. Both keys may be
/// omitted, in which case the defaults apply.
///
/// Paths are used as written. Absolute paths are the sane choice for a
/// configuration file; a relative path is resolved from the process's
/// working directory, which is usually not what a person means.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryConfig {
    #[serde(default = "default_roots")]
    pub roots: Vec<PathBuf>,
    #[serde(default = "default_thumbnail_dir")]
    pub thumbnails: PathBuf,
}

impl Default for LibraryConfig {
    fn default() -> Self {
        Self {
            roots: default_roots(),
            thumbnails: default_thumbnail_dir(),
        }
    }
}

impl LibraryConfig {
    /// Read the configuration the environment selects, or the default.
    ///
    /// A missing file is not an error: the defaults are the configuration
    /// for a new install. A file that exists but cannot be parsed is an
    /// error, because silently ignoring a typo in a path would hide the
    /// user's campaigns.
    pub fn load() -> Result<Self, LibraryError> {
        Self::load_from(&library_config_path())
    }

    /// Read one configuration file.
    pub fn load_from(path: &Path) -> Result<Self, LibraryError> {
        match std::fs::read_to_string(path) {
            Ok(body) => serde_json::from_str(&body).map_err(|error| LibraryError::Config {
                path: path.to_path_buf(),
                reason: error.to_string(),
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(LibraryError::Config {
                path: path.to_path_buf(),
                reason: error.to_string(),
            }),
        }
    }

    /// Write the configuration as pretty JSON, creating its directory.
    pub fn save_to(&self, path: &Path) -> Result<(), LibraryError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| LibraryError::ConfigWrite {
                path: path.to_path_buf(),
                reason: error.to_string(),
            })?;
        }
        let body =
            serde_json::to_string_pretty(self).map_err(|error| LibraryError::ConfigWrite {
                path: path.to_path_buf(),
                reason: error.to_string(),
            })?;
        std::fs::write(path, format!("{body}\n")).map_err(|error| LibraryError::ConfigWrite {
            path: path.to_path_buf(),
            reason: error.to_string(),
        })
    }

    /// Write the configuration file if there is not one yet, and return
    /// whether this call created it.
    ///
    /// The home page can call this on first run so the file exists to be
    /// edited, without ever overwriting an edited one.
    pub fn ensure_file(path: &Path) -> Result<bool, LibraryError> {
        if path.exists() {
            return Ok(false);
        }
        Self::default().save_to(path)?;
        Ok(true)
    }
}

/// The configuration file's path: the environment override when set, then
/// the platform's configuration directory.
pub fn library_config_path() -> PathBuf {
    if let Some(path) = std::env::var_os(CONFIG_ENV) {
        return PathBuf::from(path);
    }
    if let Some(directory) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(directory).join("planeweaver/library.json");
    }
    if cfg!(target_os = "windows") {
        if let Some(directory) = std::env::var_os("APPDATA") {
            return PathBuf::from(directory).join("Planeweaver/library.json");
        }
    }
    if cfg!(target_os = "macos") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library/Application Support/Planeweaver/library.json");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".config/planeweaver/library.json");
    }
    PathBuf::from("planeweaver-library.json")
}

/// The library's default roots: the managed `campaigns` directory.
pub fn default_roots() -> Vec<PathBuf> {
    vec![StorePaths::default_root().join("campaigns")]
}

/// The platform's cache directory for Planeweaver, or the override.
pub fn default_cache_root() -> PathBuf {
    if let Some(directory) = std::env::var_os("PLANEWEAVER_CACHE_DIR") {
        return PathBuf::from(directory);
    }
    if let Some(directory) = std::env::var_os("XDG_CACHE_HOME") {
        return PathBuf::from(directory).join("planeweaver");
    }
    if cfg!(target_os = "windows") {
        if let Some(directory) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(directory).join("Planeweaver/cache");
        }
    }
    if cfg!(target_os = "macos") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join("Library/Caches/Planeweaver");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".cache/planeweaver");
    }
    PathBuf::from("planeweaver-cache")
}

/// The default thumbnail cache directory.
pub fn default_thumbnail_dir() -> PathBuf {
    default_cache_root().join("thumbnails")
}

/// Whether a path's extension is one of the image formats the library
/// knows.
pub fn is_image_path(path: &Path) -> bool {
    path.extension()
        .map(|extension| {
            IMAGE_EXTENSIONS
                .iter()
                .any(|known| extension.to_string_lossy().eq_ignore_ascii_case(known))
        })
        .unwrap_or(false)
}

/// Where a map's session is saved: next to the map, named after it.
///
/// This is the desktop client's convention (`map.png` becomes
/// `map.png.planeweaver.json`), repeated here because the library has to
/// report whether a map has one without depending on the desktop crate.
pub fn session_path(map: &Path) -> PathBuf {
    let mut path = map.to_path_buf();
    let name = map
        .file_name()
        .map(|name| format!("{}.planeweaver.json", name.to_string_lossy()))
        .unwrap_or_else(|| "map.planeweaver.json".to_string());
    path.set_file_name(name);
    path
}

/// How a directory is being presented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CampaignKind {
    /// A directory with a `maps/` subdirectory.
    Campaign,
    /// A plain folder of images, as `--maps DIR` sees it.
    LooseFolder,
}

/// One map in a campaign.
///
/// `modified` is the file's modification time when the filesystem can
/// report it; the thumbnail cache uses it to notice a replaced file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapEntry {
    /// The name to show: the file stem, without the extension.
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// A `<map file name>.planeweaver.json` sits beside the map.
    pub has_session: bool,
    /// Fog exists beside the map: the session stores it, or a legacy
    /// `fog.progress.png` / `fog.live.png` mask is next to the image.
    pub has_fog: bool,
    /// The subfolder of `maps/` this map is filed in, when it is in one.
    pub folder: Option<String>,
    /// The map's path relative to the campaign's maps directory.
    pub relative: PathBuf,
}

impl MapEntry {
    /// The map's file name, extension included.
    pub fn file_name(&self) -> &OsStr {
        self.path.file_name().unwrap_or_default()
    }

    /// The modification time as Unix milliseconds, when there is one.
    pub fn modified_millis(&self) -> Option<i64> {
        self.modified
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_millis() as i64)
    }

    /// Whether the map has anything saved beside it, a session or fog.
    pub fn has_saved_state(&self) -> bool {
        self.has_session || self.has_fog
    }
}

/// A campaign, or a loose folder of maps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Campaign {
    /// The name to show: the directory's name.
    pub name: String,
    /// The campaign directory (the loose folder itself for
    /// [`CampaignKind::LooseFolder`]).
    pub path: PathBuf,
    /// The directory the maps are in.
    pub maps_dir: PathBuf,
    pub kind: CampaignKind,
    /// The configured root this campaign was found under.
    pub root: PathBuf,
    /// The subfolders of `maps/` a map can be filed in, sorted. Hidden
    /// directories are never folders: the campaign's own metadata is one.
    pub folders: Vec<String>,
    pub maps: Vec<MapEntry>,
}

impl Campaign {
    /// The campaign's directory and the list of its maps in one call, for a
    /// page that just wants to draw a row.
    pub fn map_count(&self) -> usize {
        self.maps.len()
    }
}

/// A root that could not be read during a scan.
///
/// One missing or unreadable root does not stop the others: a campaign on
/// an unplugged drive must not hide the campaigns that are here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanFailure {
    pub root: PathBuf,
    pub reason: String,
}

/// What one scan found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LibraryIndex {
    /// The roots that were scanned, in configured order.
    pub roots: Vec<PathBuf>,
    /// Campaigns, sorted by display name and then path.
    pub campaigns: Vec<Campaign>,
    /// Roots that could not be read.
    pub errors: Vec<ScanFailure>,
}

impl LibraryIndex {
    /// Find a campaign by its displayed name.
    pub fn campaign(&self, name: &str) -> Option<&Campaign> {
        self.campaigns.iter().find(|campaign| campaign.name == name)
    }

    /// The number of maps across every campaign.
    pub fn map_count(&self) -> usize {
        self.campaigns.iter().map(Campaign::map_count).sum()
    }
}

/// The campaign library: configured roots plus a thumbnail cache.
#[derive(Debug, Clone)]
pub struct CampaignLibrary {
    roots: Vec<PathBuf>,
    thumbnails: ThumbnailCache,
    /// The freedesktop trash to move a deleted campaign to, when a caller
    /// supplies one. `None` is the platform's own trash.
    ///
    /// It is a field rather than an argument so a headless test can delete a
    /// campaign without ever touching the maintainer's real trash.
    trash_home: Option<PathBuf>,
}

impl CampaignLibrary {
    /// A library over `roots`, caching thumbnails in `thumbnail_directory`.
    pub fn new(roots: Vec<PathBuf>, thumbnail_directory: impl Into<PathBuf>) -> Self {
        Self {
            roots,
            thumbnails: ThumbnailCache::new(thumbnail_directory),
            trash_home: None,
        }
    }

    /// Use a specific trash directory for deleted campaigns.
    ///
    /// The freedesktop trash is `<trash_home>/files` and `<trash_home>/info`;
    /// a test points this at a temporary directory, and an embedder can use
    /// its own.
    pub fn with_trash_home(mut self, trash_home: impl Into<PathBuf>) -> Self {
        self.trash_home = Some(trash_home.into());
        self
    }

    /// A library from a loaded configuration.
    pub fn from_config(config: &LibraryConfig) -> Self {
        Self::new(config.roots.clone(), config.thumbnails.clone())
    }

    /// Load the configuration the environment selects and build a library.
    pub fn load() -> Result<Self, LibraryError> {
        Ok(Self::from_config(&LibraryConfig::load()?))
    }

    /// The configured roots, in order.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// The directory thumbnails are cached in.
    pub fn thumbnail_dir(&self) -> &Path {
        self.thumbnails.root()
    }

    /// The thumbnail cache, for a caller that wants to configure its size.
    pub fn thumbnails(&self) -> &ThumbnailCache {
        &self.thumbnails
    }

    /// Scan every root, reading metadata but never decoding an image.
    ///
    /// Campaigns are deduplicated by canonical path, so overlapping roots
    /// list a campaign once, first root wins. A root that does not exist is
    /// skipped rather than reported; one that exists but cannot be read is
    /// named in [`LibraryIndex::errors`].
    pub fn scan(&self) -> LibraryIndex {
        let mut index = LibraryIndex {
            roots: self.roots.clone(),
            ..LibraryIndex::default()
        };
        let mut seen = std::collections::HashSet::new();
        for root in &self.roots {
            match discover_campaigns(root) {
                Ok(campaigns) => {
                    for campaign in campaigns {
                        if seen.insert(campaign.path.clone()) {
                            index.campaigns.push(campaign);
                        }
                    }
                }
                Err(reason) => index.errors.push(ScanFailure {
                    root: root.clone(),
                    reason,
                }),
            }
        }
        index.campaigns.sort_by(|left, right| {
            left.name
                .to_lowercase()
                .cmp(&right.name.to_lowercase())
                .then_with(|| left.path.cmp(&right.path))
        });
        index
    }

    /// The cached preview of one map.
    ///
    /// The first call renders the thumbnail and writes it to the cache; a
    /// later call with the same path, size and modification time returns
    /// the cache path without decoding the map. A decode failure is
    /// reported for this map only; other maps are unaffected.
    pub fn thumbnail(&self, map: &MapEntry) -> Result<Thumbnail, ThumbnailError> {
        self.thumbnails.thumbnail(map)
    }

    /// Copy external images into `campaign`'s maps directory.
    ///
    /// For a loose folder the maps directory is the folder itself. The
    /// images are copied, never moved, and an existing file is never
    /// overwritten. Every source gets one result in the report.
    pub fn import(&self, campaign: &Campaign, sources: &[PathBuf]) -> ImportReport {
        import_into_maps_dir(&campaign.maps_dir, sources)
    }

    /// Create a subfolder of the campaign's `maps/`.
    ///
    /// The folder has to be a single ordinary name: no separator, no dot at
    /// the start (that names the campaign's metadata), and no `.` or `..`.
    /// It is where the panel files maps.
    pub fn create_folder(
        &self,
        campaign: &Campaign,
        name: &str,
    ) -> Result<PathBuf, LibraryWriteError> {
        if campaign.kind != CampaignKind::Campaign {
            return Err(LibraryWriteError::InvalidFolder {
                name: name.to_string(),
                reason: "a loose folder of images has no map folders".to_string(),
            });
        }
        let name = validate_folder_name(name)?;
        let directory = campaign.maps_dir.join(&name);
        if directory.exists() {
            return Err(LibraryWriteError::Exists { path: directory });
        }
        std::fs::create_dir(&directory)
            .map_err(|error| LibraryWriteError::io("create", &directory, error))?;
        Ok(directory)
    }

    /// Move a map into a subfolder of `maps/`, or back to its top level.
    ///
    /// The map's session moves with it, so the map arrives with its fog.
    /// The destination must be an existing folder; an import creates no
    /// folder behind the DM's back. Nothing is ever overwritten.
    pub fn move_to_folder(
        &self,
        campaign: &Campaign,
        map: &MapEntry,
        folder: Option<&str>,
    ) -> Result<PathBuf, LibraryWriteError> {
        ensure_inside_campaign(campaign, &map.path)?;
        if campaign.kind != CampaignKind::Campaign && folder.is_some() {
            return Err(LibraryWriteError::InvalidFolder {
                name: folder.unwrap_or_default().to_string(),
                reason: "a loose folder of images has no map folders".to_string(),
            });
        }
        let destination_dir = match folder {
            Some(name) => {
                let name = validate_folder_name(name)?;
                let directory = campaign.maps_dir.join(&name);
                if !directory.is_dir() {
                    return Err(LibraryWriteError::Io {
                        action: "find",
                        path: directory,
                        reason: "the folder does not exist".to_string(),
                    });
                }
                directory
            }
            None => campaign.maps_dir.clone(),
        };
        let file_name = map
            .path
            .file_name()
            .ok_or_else(|| LibraryWriteError::OutsideCampaign {
                path: map.path.clone(),
                campaign: campaign.path.clone(),
            })?
            .to_os_string();
        let destination = destination_dir.join(&file_name);
        if same_file(&destination, &map.path) {
            return Ok(map.path.clone());
        }
        if destination.exists() {
            return Err(LibraryWriteError::Exists { path: destination });
        }

        let mut order = campaign_order(campaign);
        std::fs::rename(&map.path, &destination)
            .map_err(|error| LibraryWriteError::io("move", &destination, error))?;
        let old_session = session_path(&map.path);
        if old_session.is_file() {
            let new_session = session_path(&destination);
            if let Err(error) = std::fs::rename(&old_session, &new_session) {
                // The image has already moved; report the session so the DM
                // knows the fog stayed behind rather than losing both.
                return Err(LibraryWriteError::io(
                    "move the session to",
                    &new_session,
                    error,
                ));
            }
        }

        let old_key = relative_key(&map.relative);
        let new_relative = destination
            .strip_prefix(&campaign.maps_dir)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| file_name.into());
        let new_key = relative_key(&new_relative);
        if let Some(slot) = order.iter_mut().find(|key| **key == old_key) {
            *slot = new_key;
        } else {
            order.push(new_key);
        }
        write_order(&campaign.path, &order)?;
        Ok(destination)
    }

    /// Move a map one place earlier or later in the display order.
    ///
    /// The order is the one the scan lists, so the panel's rows and the home
    /// page's cards move together. A map already at the end stays there.
    pub fn move_in_order(
        &self,
        campaign: &Campaign,
        map: &MapEntry,
        delta: isize,
    ) -> Result<bool, LibraryWriteError> {
        ensure_inside_campaign(campaign, &map.path)?;
        let current = campaign
            .maps
            .iter()
            .map(|entry| relative_key(&entry.relative))
            .collect::<Vec<_>>();
        let key = relative_key(&map.relative);
        let index = current
            .iter()
            .position(|candidate| *candidate == key)
            .unwrap_or(0) as isize;
        let target = (index + delta).clamp(0, current.len().saturating_sub(1) as isize);
        if target == index {
            return Ok(false);
        }
        let mut order = current;
        order.swap(index as usize, target as usize);
        write_order(&campaign.path, &order)?;
        Ok(true)
    }

    /// Replace the display order with one the caller has already chosen.
    ///
    /// Keys are map paths relative to `maps/`; a map not named keeps its
    /// place after the named ones, in the scan's own order.
    pub fn set_order(
        &self,
        campaign: &Campaign,
        order: &[PathBuf],
    ) -> Result<(), LibraryWriteError> {
        let keys = order
            .iter()
            .map(|path| relative_key(path))
            .collect::<Vec<_>>();
        write_order(&campaign.path, &keys)
    }

    /// Rename a campaign's directory.
    ///
    /// A campaign's name is its folder's name, so this is one `fs::rename`:
    /// the maps, notes, characters and the campaign's own metadata move with
    /// it and nothing is copied. The name is checked with the same rules a
    /// new campaign uses and a name that is already taken is refused
    /// (case-insensitively, so two headings that read the same cannot exist).
    /// A configured root is not renamed: that would break the configuration
    /// that found it.
    pub fn rename(
        &self,
        campaign: &Campaign,
        new_name: &str,
    ) -> Result<PathBuf, LibraryWriteError> {
        let name = validate_campaign_name(new_name)?;
        if self
            .roots
            .iter()
            .any(|root| same_file(root, &campaign.path))
        {
            return Err(LibraryWriteError::InvalidFolder {
                name: name.clone(),
                reason: "a configured root cannot be renamed".to_string(),
            });
        }
        let parent = campaign
            .path
            .parent()
            .ok_or_else(|| LibraryWriteError::NotACampaign {
                path: campaign.path.clone(),
            })?;
        let destination = parent.join(&name);
        if same_file(&destination, &campaign.path) {
            return Ok(destination);
        }
        if std::fs::symlink_metadata(&destination).is_ok()
            || sibling_name_taken(parent, &name, &campaign.path)
        {
            return Err(LibraryWriteError::Exists { path: destination });
        }
        std::fs::rename(&campaign.path, &destination)
            .map_err(|error| LibraryWriteError::io("rename", &campaign.path, error))?;
        Ok(destination)
    }

    /// Delete a whole campaign by moving its directory to the trash.
    ///
    /// This is the one operation that removes a directory tree the DM owns,
    /// so it is deliberately narrow: only a campaign inside a configured
    /// root, and only when the platform has a real trash to move it to. If
    /// no trash is available the delete is refused rather than unlinked;
    /// the caller says so on screen instead of destroying notes and map art.
    pub fn delete_campaign(
        &self,
        campaign: &Campaign,
    ) -> Result<CampaignDeleteReport, LibraryWriteError> {
        let inside_root = self.roots.iter().any(|root| {
            let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
            let path =
                std::fs::canonicalize(&campaign.path).unwrap_or_else(|_| campaign.path.clone());
            path.starts_with(&root) && path != root
        });
        if campaign.path == campaign.root || !inside_root {
            return Err(LibraryWriteError::NotACampaign {
                path: campaign.path.clone(),
            });
        }
        let trashed = self.move_to_trash_or_recycle(&campaign.path)?;
        Ok(CampaignDeleteReport {
            name: campaign.name.clone(),
            original: campaign.path.clone(),
            trashed,
        })
    }

    /// Move one path to the freedesktop trash, or refuse.
    ///
    /// On Linux this follows the freedesktop.org trash specification: the
    /// file goes to `<trash>/files/<name>` and a `.trashinfo` beside it
    /// records the original path and the time. When the file is on a
    /// different filesystem from the home trash, the mount's own
    /// `.Trash-<uid>` is used. macOS uses `~/.Trash`; a platform with no
    /// trash at all refuses with [`LibraryWriteError::NoTrash`], so a caller
    /// never falls back to deleting for real.
    pub fn move_to_trash_or_recycle(&self, path: &Path) -> Result<PathBuf, LibraryWriteError> {
        let trash_home = self.trash_home.clone().or_else(platform_trash_home);
        let Some(trash_home) = trash_home else {
            return Err(LibraryWriteError::NoTrash {
                path: path.to_path_buf(),
                reason: "the platform has no trash directory".to_string(),
            });
        };
        match move_to_freedesktop_trash(path, &trash_home) {
            Ok(trashed) => Ok(trashed),
            Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {
                // A campaign on another drive cannot be renamed into the
                // home trash. The specification's answer is a trash at the
                // mount's top directory; without one, refuse.
                let Some(fallback) = mount_trash_home(path) else {
                    return Err(LibraryWriteError::NoTrash {
                        path: path.to_path_buf(),
                        reason: format!(
                            "the trash at {} is on another filesystem and this mount has none",
                            trash_home.display()
                        ),
                    });
                };
                move_to_freedesktop_trash(path, &fallback)
                    .map_err(|error| LibraryWriteError::io("move to the trash", path, error))
            }
            Err(error) => Err(LibraryWriteError::io("move to the trash", path, error)),
        }
    }

    /// Move a map and its session into the campaign's trash.
    ///
    /// The map stays inside the campaign: the trash is
    /// `<campaign>/.planeweaver/trash/<id>/`, so a delete is recoverable and
    /// never touches a copy outside the campaign. The original outside the
    /// campaign - the file an import copied - is not involved at all.
    pub fn delete(
        &self,
        campaign: &Campaign,
        map: &MapEntry,
    ) -> Result<DeleteReport, LibraryWriteError> {
        ensure_inside_campaign(campaign, &map.path)?;
        let trash = campaign.path.join(CAMPAIGN_META_DIR).join(TRASH_DIR);
        std::fs::create_dir_all(&trash)
            .map_err(|error| LibraryWriteError::io("create", &trash, error))?;
        let id = unique_trash_id(&trash);
        let entry_dir = trash.join(&id);
        std::fs::create_dir(&entry_dir)
            .map_err(|error| LibraryWriteError::io("create", &entry_dir, error))?;

        let file_name = map
            .path
            .file_name()
            .map(|name| name.to_os_string())
            .ok_or_else(|| LibraryWriteError::OutsideCampaign {
                path: map.path.clone(),
                campaign: campaign.path.clone(),
            })?;
        let trashed = entry_dir.join(&file_name);
        let session = session_path(&map.path);
        let session_name = session
            .is_file()
            .then(|| session.file_name().map(|name| name.to_os_string()))
            .flatten();
        let mut files = vec![file_name.to_string_lossy().into_owned()];
        if let Some(name) = &session_name {
            files.push(name.to_string_lossy().into_owned());
        }
        let deleted_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|duration| duration.as_millis() as i64);
        let record = TrashRecord {
            original: relative_key(&map.relative),
            files,
            deleted_at,
        };
        let record_path = entry_dir.join(TRASH_ENTRY_FILE);
        // The record is written first: an interrupted move then leaves a
        // readable entry instead of a folder nobody can describe.
        write_json(&record_path, &record)?;

        if let Err(error) = std::fs::rename(&map.path, &trashed) {
            let _ = std::fs::remove_dir_all(&entry_dir);
            return Err(LibraryWriteError::io("move to the trash", &trashed, error));
        }
        if let Some(name) = &session_name {
            let source = session.clone();
            let destination = entry_dir.join(name);
            if let Err(error) = std::fs::rename(&source, &destination) {
                // Put the map back so the pair is not split.
                let _ = std::fs::rename(&trashed, &map.path);
                let _ = std::fs::remove_dir_all(&entry_dir);
                return Err(LibraryWriteError::io(
                    "move the session to the trash",
                    &destination,
                    error,
                ));
            }
        }

        let key = relative_key(&map.relative);
        let mut order = campaign_order(campaign);
        order.retain(|candidate| *candidate != key);
        // A missing order file may now order the remaining maps; writing
        // the list that was visible keeps the DM's arrangement.
        let _ = write_order(&campaign.path, &order);

        Ok(DeleteReport {
            original: map.path.clone(),
            trashed: trashed.clone(),
            entry: TrashEntry {
                id,
                path: entry_dir,
                map: trashed,
                original: map.relative.clone(),
                deleted_at,
            },
        })
    }

    /// The campaign's trash, newest first.
    pub fn trash(&self, campaign: &Campaign) -> Vec<TrashEntry> {
        let trash = campaign.path.join(CAMPAIGN_META_DIR).join(TRASH_DIR);
        let Ok(entries) = std::fs::read_dir(&trash) else {
            return Vec::new();
        };
        let mut found = entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| read_trash_entry(&entry.path()))
            .collect::<Vec<_>>();
        found.sort_by_key(|entry| std::cmp::Reverse(entry.deleted_at));
        found
    }

    /// Put a trashed map back where it was.
    ///
    /// A name that has been taken in the meantime is not overwritten: the
    /// map comes back as `name (2).ext`, and the report says so. The session
    /// comes back beside it under the name it now has.
    pub fn restore(
        &self,
        campaign: &Campaign,
        entry: &TrashEntry,
    ) -> Result<RestoreReport, LibraryWriteError> {
        let record = read_trash_record(&entry.path)?;
        let Some(relative) = relative_from_key(&record.original) else {
            return Err(LibraryWriteError::TrashEntry {
                path: entry.path.clone(),
                reason: format!(
                    "{} does not name a map inside the campaign",
                    record.original
                ),
            });
        };
        let wanted = campaign.maps_dir.join(&relative);
        let Some(parent) = wanted.parent() else {
            return Err(LibraryWriteError::TrashEntry {
                path: entry.path.clone(),
                reason: "the recorded path has no parent".to_string(),
            });
        };
        std::fs::create_dir_all(parent)
            .map_err(|error| LibraryWriteError::io("create", parent, error))?;
        let file_name = wanted
            .file_name()
            .map(|name| name.to_os_string())
            .ok_or_else(|| LibraryWriteError::TrashEntry {
                path: entry.path.clone(),
                reason: "the recorded path has no file name".to_string(),
            })?;
        let (destination, renamed) = if wanted.exists() {
            free_destination(parent, &file_name)
        } else {
            (wanted.clone(), false)
        };
        if let Some(value) = entry.map.file_name() {
            let source = entry.path.join(value);
            std::fs::rename(&source, &destination)
                .map_err(|error| LibraryWriteError::io("restore", &destination, error))?;
        }
        // The session's file name follows the map's, so a renamed return
        // still has its fog beside it.
        let old_session = session_path(&entry.map);
        if old_session.is_file() {
            let new_session = session_path(&destination);
            if let Err(error) = std::fs::rename(&old_session, &new_session) {
                return Err(LibraryWriteError::io(
                    "restore the session to",
                    &new_session,
                    error,
                ));
            }
        }

        let _ = std::fs::remove_dir_all(&entry.path);
        let mut order = campaign_order(campaign);
        let new_relative = destination
            .strip_prefix(&campaign.maps_dir)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| relative);
        let new_key = relative_key(&new_relative);
        order.retain(|candidate| *candidate != new_key);
        order.push(new_key);
        let _ = write_order(&campaign.path, &order);

        Ok(RestoreReport {
            restored: destination,
            renamed,
        })
    }
}

/// The order file's shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct OrderFile {
    #[serde(default = "order_version")]
    version: u32,
    #[serde(default)]
    order: Vec<String>,
}

fn order_version() -> u32 {
    1
}

/// The trash entry's shape. Kept beside the files it describes so the trash
/// is readable without an index that could drift from it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct TrashRecord {
    /// The map's path when it was deleted, relative to `maps/`.
    original: String,
    /// The file names inside the entry, the map first.
    files: Vec<String>,
    deleted_at: Option<i64>,
}

fn validate_folder_name(name: &str) -> Result<String, LibraryWriteError> {
    validate_folder_name_with(
        name,
        RESERVED_MAP_FOLDERS,
        "that folder is reserved for token art",
    )
}

/// A folder name checked against one directory's reserved names.
///
/// Maps reserve `tokens` for token art and notes reserve `attachments` for a
/// note's files; everything else about a name is the same rule for both, so
/// both go through this one check.
pub(crate) fn validate_folder_name_with(
    name: &str,
    reserved: &[&str],
    reserved_reason: &str,
) -> Result<String, LibraryWriteError> {
    let name = name.trim();
    let invalid = |reason: &str| LibraryWriteError::InvalidFolder {
        name: name.to_string(),
        reason: reason.to_string(),
    };
    if name.is_empty() {
        return Err(invalid("the name is empty"));
    }
    if name == "." || name == ".." {
        return Err(invalid("a folder cannot be . or .."));
    }
    if name.starts_with('.') {
        return Err(invalid("a folder cannot start with a dot"));
    }
    if reserved.contains(&name) {
        return Err(invalid(reserved_reason));
    }
    if name.contains('/') || name.contains('\\') {
        return Err(invalid("a folder name cannot contain a path separator"));
    }
    if name.contains('\0') {
        return Err(invalid("a folder name cannot contain a null character"));
    }
    Ok(name.to_string())
}

/// A campaign name, trimmed, with the same rules `create_campaign` uses.
///
/// The rules are about the directory the name becomes: empty names and path
/// separators would escape it, and `.`/`..` would name its parent. Spaces and
/// Unicode are allowed, because a campaign's name is the DM's own.
pub fn validate_campaign_name(name: &str) -> Result<String, LibraryWriteError> {
    let name = name.trim();
    let invalid = |reason: &str| LibraryWriteError::InvalidFolder {
        name: name.to_string(),
        reason: reason.to_string(),
    };
    if name.is_empty() {
        return Err(invalid("a campaign needs a name"));
    }
    if name.contains('/') || name.contains('\\') {
        return Err(invalid("a campaign name cannot contain a path separator"));
    }
    if name == "." || name == ".." {
        return Err(invalid("a campaign name cannot be . or .."));
    }
    if name.contains('\0') {
        return Err(invalid("a campaign name cannot contain a null character"));
    }
    Ok(name.to_string())
}

/// Whether one of a directory's entries already reads as `name`.
///
/// Case is folded because two campaign rows whose headings read the same are
/// not a useful library, and a case-sensitive filesystem would otherwise
/// allow them.
fn sibling_name_taken(parent: &Path, name: &str, current: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return false;
    };
    entries.filter_map(|entry| entry.ok()).any(|entry| {
        let path = entry.path();
        path != current
            && entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(name)
    })
}

/// The platform's trash directory, when it has one.
fn platform_trash_home() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        return std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".Trash"));
    }
    if cfg!(target_os = "windows") {
        return None;
    }
    if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        if !data.is_empty() {
            return Some(PathBuf::from(data).join("Trash"));
        }
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share/Trash"))
}

/// The trash for the filesystem `path` is on, at that mount's top directory.
///
/// The freedesktop specification puts it at `<topdir>/.Trash/<uid>` when a
/// `.Trash` directory exists, and at `<topdir>/.Trash-<uid>` otherwise.
#[cfg(unix)]
fn mount_trash_home(path: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;

    let mut current = path.parent()?.to_path_buf();
    let device = std::fs::metadata(&current).ok()?.dev();
    while let Some(parent) = current.parent() {
        if std::fs::metadata(parent).ok().map(|meta| meta.dev()) != Some(device) {
            break;
        }
        current = parent.to_path_buf();
    }
    let uid = std::fs::metadata(&current).ok()?.uid();
    let shared = current.join(".Trash");
    if shared.is_dir() {
        return Some(shared.join(uid.to_string()));
    }
    Some(current.join(format!(".Trash-{uid}")))
}

#[cfg(not(unix))]
fn mount_trash_home(_path: &Path) -> Option<PathBuf> {
    None
}

/// Move one path into a freedesktop trash and write its `.trashinfo`.
fn move_to_freedesktop_trash(path: &Path, trash_home: &Path) -> std::io::Result<PathBuf> {
    let files = trash_home.join("files");
    let info = trash_home.join("info");
    std::fs::create_dir_all(&files)?;
    std::fs::create_dir_all(&info)?;
    let file_name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("campaign"));
    let trashed_name = free_trash_name(&files, &file_name);
    let destination = files.join(&trashed_name);
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let record = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        percent_encode_path(&absolute),
        trash_date(SystemTime::now()),
    );
    let info_path = info.join(format!("{}.trashinfo", trashed_name.to_string_lossy()));
    std::fs::write(&info_path, record)?;
    if let Err(error) = std::fs::rename(path, &destination) {
        let _ = std::fs::remove_file(&info_path);
        return Err(error);
    }
    Ok(destination)
}

/// A file name that is free in the trash, keeping the extension readable.
fn free_trash_name(files: &Path, file_name: &std::ffi::OsStr) -> std::ffi::OsString {
    let name = file_name.to_string_lossy().into_owned();
    if !files.join(&name).exists() {
        return file_name.to_os_string();
    }
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem.to_string(), format!(".{extension}")),
        _ => (name, String::new()),
    };
    let mut number = 2_u64;
    loop {
        let candidate = format!("{stem}.{number}{extension}");
        if !files.join(&candidate).exists() {
            return candidate.into();
        }
        number += 1;
    }
}

/// Percent-encode an absolute path the way a `.trashinfo` expects.
fn percent_encode_path(path: &Path) -> String {
    let bytes = path.to_string_lossy();
    let mut out = String::with_capacity(bytes.len());
    for byte in bytes.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// A `.trashinfo` deletion date in the specification's local-time shape.
///
/// The clock is read in UTC; a minute's difference from local time changes
/// nothing a file manager's "deleted" column shows. The conversion is the
/// civil-from-days inverse, so this needs no date library.
fn trash_date(now: SystemTime) -> String {
    let seconds = now
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    let (hour, minute, second) = (rest / 3600, (rest % 3600) / 60, rest % 60);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}")
}

pub(crate) fn relative_key(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// The inverse of [`relative_key`], refusing a path that would escape.
fn relative_from_key(key: &str) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    for part in key.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        path.push(part);
    }
    (!path.as_os_str().is_empty()).then_some(path)
}

/// The order recorded in a named preference file inside the campaign's
/// metadata directory.
///
/// Maps keep theirs in `order.json`; notes keep theirs in `notes-order.json`.
/// The shape, the location and the rule are the same for both: the scan reads
/// what is on disk, and this file only says in which order to show it, so a
/// missing or damaged preference falls back to the scan's own order instead of
/// hiding anything.
pub(crate) fn read_order_at(campaign_dir: &Path, file: &str) -> Vec<String> {
    let path = campaign_dir.join(CAMPAIGN_META_DIR).join(file);
    let Ok(body) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    match serde_json::from_str::<OrderFile>(&body) {
        Ok(file) => file.order,
        Err(error) => {
            tracing::warn!("ignoring {}: {error}", path.display());
            Vec::new()
        }
    }
}

pub(crate) fn write_order_at(
    campaign_dir: &Path,
    file: &str,
    order: &[String],
) -> Result<(), LibraryWriteError> {
    write_json(
        &campaign_dir.join(CAMPAIGN_META_DIR).join(file),
        &OrderFile {
            version: 1,
            order: order.to_vec(),
        },
    )
}

fn read_order(campaign_dir: &Path) -> Vec<String> {
    read_order_at(campaign_dir, ORDER_FILE)
}

fn write_order(campaign_dir: &Path, order: &[String]) -> Result<(), LibraryWriteError> {
    write_order_at(campaign_dir, ORDER_FILE, order)
}

/// The order the campaign currently shows, as keys. Used before a structural
/// change so the new order is the old one with one entry replaced.
fn campaign_order(campaign: &Campaign) -> Vec<String> {
    campaign
        .maps
        .iter()
        .map(|map| relative_key(&map.relative))
        .collect()
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), LibraryWriteError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| LibraryWriteError::io("create", parent, error))?;
    }
    let body = serde_json::to_string_pretty(value).map_err(|error| LibraryWriteError::Io {
        action: "serialise",
        path: path.to_path_buf(),
        reason: error.to_string(),
    })?;
    static TEMPORARY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temporary = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        TEMPORARY.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::write(&temporary, format!("{body}\n"))
        .map_err(|error| LibraryWriteError::io("write", &temporary, error))?;
    std::fs::rename(&temporary, path).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        LibraryWriteError::io("write", path, error)
    })
}

fn unique_trash_id(trash: &Path) -> String {
    loop {
        let id = uuid::Uuid::new_v4().simple().to_string();
        if !trash.join(&id).exists() {
            return id;
        }
    }
}

fn read_trash_record(entry: &Path) -> Result<TrashRecord, LibraryWriteError> {
    let path = entry.join(TRASH_ENTRY_FILE);
    let body = std::fs::read_to_string(&path)
        .map_err(|error| LibraryWriteError::io("read", &path, error))?;
    serde_json::from_str(&body).map_err(|error| LibraryWriteError::TrashEntry {
        path,
        reason: error.to_string(),
    })
}

fn read_trash_entry(entry: &Path) -> Option<TrashEntry> {
    let record = read_trash_record(entry).ok()?;
    let id = entry.file_name()?.to_string_lossy().into_owned();
    let original = relative_from_key(&record.original)?;
    let map_name = match record.files.first() {
        Some(name) => PathBuf::from(name),
        None => PathBuf::from(original.file_name()?),
    };
    Some(TrashEntry {
        id,
        path: entry.to_path_buf(),
        map: entry.join(map_name),
        original,
        deleted_at: record.deleted_at,
    })
}

fn ensure_inside_campaign(campaign: &Campaign, path: &Path) -> Result<(), LibraryWriteError> {
    let maps_dir =
        std::fs::canonicalize(&campaign.maps_dir).unwrap_or_else(|_| campaign.maps_dir.clone());
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if path.starts_with(&maps_dir) && path != maps_dir {
        Ok(())
    } else {
        Err(LibraryWriteError::OutsideCampaign {
            path: path.clone(),
            campaign: campaign.path.clone(),
        })
    }
}

fn same_file(left: &Path, right: &Path) -> bool {
    let left = std::fs::canonicalize(left).unwrap_or_else(|_| left.to_path_buf());
    let right = std::fs::canonicalize(right).unwrap_or_else(|_| right.to_path_buf());
    left == right
}

/// Discover the campaigns under one configured root.
///
/// The rule is described in the module documentation. A missing root is an
/// empty scan; a root that exists but cannot be read is an error.
pub fn discover_campaigns(root: &Path) -> Result<Vec<Campaign>, String> {
    let root = absolute(root);
    let maps = root.join("maps");
    if maps.is_dir() {
        return Ok(vec![campaign_at(&root, &root, CampaignKind::Campaign)]);
    }

    let mut campaigns = Vec::new();
    if has_direct_images(&root) {
        campaigns.push(campaign_at(&root, &root, CampaignKind::LooseFolder));
    }

    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(campaigns),
        Err(error) => return Err(error.to_string()),
    };
    let mut children: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    children.sort();

    for child in children {
        if child.join("maps").is_dir() {
            campaigns.push(campaign_at(&child, &root, CampaignKind::Campaign));
        } else if has_direct_images(&child) {
            campaigns.push(campaign_at(&child, &root, CampaignKind::LooseFolder));
        }
    }
    Ok(campaigns)
}

fn campaign_at(directory: &Path, root: &Path, kind: CampaignKind) -> Campaign {
    let maps_dir = match kind {
        CampaignKind::Campaign => directory.join("maps"),
        CampaignKind::LooseFolder => directory.to_path_buf(),
    };
    Campaign {
        name: display_name(directory),
        path: directory.to_path_buf(),
        maps_dir: maps_dir.clone(),
        kind,
        root: root.to_path_buf(),
        folders: if kind == CampaignKind::Campaign {
            folder_names(&maps_dir)
        } else {
            Vec::new()
        },
        maps: read_maps(directory, &maps_dir, kind),
    }
}

/// The subfolders of a maps directory a map may be filed in.
///
/// One level, sorted, and never a hidden directory: the campaign's own
/// metadata starts with a dot and is not a place for maps.
fn folder_names(maps_dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(maps_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| {
            entry
                .file_name()
                .to_str()
                .filter(|name| !name.starts_with('.'))
                .filter(|name| !RESERVED_MAP_FOLDERS.contains(name))
                .map(str::to_string)
        })
        .collect();
    names.sort();
    names
}

fn read_maps(campaign_dir: &Path, maps_dir: &Path, kind: CampaignKind) -> Vec<MapEntry> {
    let order = read_order(campaign_dir);
    let mut maps = Vec::new();
    collect_level_maps(maps_dir, maps_dir, None, &mut maps);
    // A loose folder is a plain folder of images, and its subdirectories can
    // be token art or anything else; only a campaign's `maps/` has folders.
    if kind == CampaignKind::Campaign {
        for folder in folder_names(maps_dir) {
            collect_level_maps(
                &maps_dir.join(&folder),
                maps_dir,
                Some(folder.as_str()),
                &mut maps,
            );
        }
    }
    maps.sort_by(|left, right| {
        let place = |map: &MapEntry| {
            order
                .iter()
                .position(|key| *key == relative_key(&map.relative))
        };
        match (place(left), place(right)) {
            (Some(left), Some(right)) => left.cmp(&right),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
        .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        .then_with(|| left.path.cmp(&right.path))
    });
    maps
}

/// Collect the images directly inside one directory: the top of `maps/`, or
/// one of its folders.
fn collect_level_maps(
    directory: &Path,
    maps_dir: &Path,
    folder: Option<&str>,
    maps: &mut Vec<MapEntry>,
) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_image_path(path) && !is_legacy_fog_mask(path))
        .collect();
    paths.sort();
    // The legacy layout has one map image per directory and two fog masks
    // beside it, with names that do not say which map they belong to. With
    // exactly one image that is unambiguous; with several, the masks are
    // not claimed by any of them.
    let masks_beside = paths.len() == 1 && has_legacy_fog_mask(directory);
    for path in paths {
        let metadata = match std::fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                tracing::warn!("skipping {}: {error}", path.display());
                continue;
            }
        };
        let session = session_path(&path);
        let has_session = session.is_file();
        let relative = path
            .strip_prefix(maps_dir)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| path.clone());
        maps.push(MapEntry {
            name: display_name(&path),
            path,
            size: metadata.len(),
            modified: metadata.modified().ok(),
            has_session,
            has_fog: has_session || masks_beside,
            folder: folder.map(str::to_string),
            relative,
        });
    }
}

fn has_direct_images(directory: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return false;
    };
    entries.filter_map(|entry| entry.ok()).any(|entry| {
        let path = entry.path();
        path.is_file() && is_image_path(&path) && !is_legacy_fog_mask(&path)
    })
}

fn is_legacy_fog_mask(path: &Path) -> bool {
    path.file_name()
        .map(|name| name == "fog.progress.png" || name == "fog.live.png")
        .unwrap_or(false)
}

/// The legacy importer's fog masks, which sit next to the map image.
fn has_legacy_fog_mask(directory: &Path) -> bool {
    ["fog.progress.png", "fog.live.png"]
        .iter()
        .any(|name| directory.join(name).is_file())
}

fn display_name(path: &Path) -> String {
    path.file_stem()
        .or_else(|| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn absolute(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|current| current.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    })
}

/// A generated preview file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thumbnail {
    /// The PNG in the cache. A caller decodes this, not the full map.
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    /// Whether the file was already there (and was reused).
    pub cached: bool,
}

/// A thumbnail that could not be produced.
#[derive(Debug, thiserror::Error)]
pub enum ThumbnailError {
    #[error("could not read map image {path}: {reason}")]
    Read { path: PathBuf, reason: String },
    #[error("could not decode map image {path}: {source}")]
    Decode {
        path: PathBuf,
        #[source]
        source: image::ImageError,
    },
    #[error("could not write thumbnail {path}: {reason}")]
    Write { path: PathBuf, reason: String },
}

/// The thumbnail cache.
///
/// The key is a hash of the map's path, size, modification time and the
/// maximum edge, so a map replaced on disk re-renders and a map that has
/// not changed is returned from the cache without opening it.
#[derive(Debug, Clone)]
pub struct ThumbnailCache {
    root: PathBuf,
    max_edge: u32,
}

impl ThumbnailCache {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            max_edge: THUMBNAIL_MAX_EDGE,
        }
    }

    /// A cache with a different longest edge, for a host with a different
    /// idea of "small".
    pub fn with_max_edge(root: impl Into<PathBuf>, max_edge: u32) -> Self {
        Self {
            root: root.into(),
            max_edge: max_edge.max(1),
        }
    }

    /// The cache directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The longest side of a generated thumbnail.
    pub fn max_edge(&self) -> u32 {
        self.max_edge
    }

    /// Where this map's thumbnail would be cached, whether or not it is
    /// there yet.
    pub fn path_for(&self, map: &MapEntry) -> PathBuf {
        self.path_for_file(&map.path, map.size, map.modified)
    }

    /// Where a file's thumbnail would be cached.
    pub fn path_for_file(&self, path: &Path, size: u64, modified: Option<SystemTime>) -> PathBuf {
        self.root
            .join(format!("{}.png", self.key(path, size, modified)))
    }

    /// Return the map's thumbnail, generating and caching it if needed.
    pub fn thumbnail(&self, map: &MapEntry) -> Result<Thumbnail, ThumbnailError> {
        self.thumbnail_for_file(&map.path, map.size, map.modified)
    }

    /// Return a file's thumbnail, generating and caching it if needed.
    ///
    /// A campaign's media items use the same cache and the same key as its
    /// maps: the key names the file, its size and its modification time, so
    /// nothing that lives in a different folder can collide with it, and a
    /// replaced file is rendered again wherever it is asked for.
    pub fn thumbnail_for_file(
        &self,
        path: &Path,
        size: u64,
        modified: Option<SystemTime>,
    ) -> Result<Thumbnail, ThumbnailError> {
        let destination = self.path_for_file(path, size, modified);
        if destination.is_file() {
            if let Ok((width, height)) = image::image_dimensions(&destination) {
                return Ok(Thumbnail {
                    path: destination,
                    width,
                    height,
                    cached: true,
                });
            }
            // A truncated cache file is not a cache hit; rebuild it.
            let _ = std::fs::remove_file(&destination);
        }

        let reader = image::ImageReader::open(path).map_err(|error| ThumbnailError::Read {
            path: path.to_path_buf(),
            reason: error.to_string(),
        })?;
        let reader = reader
            .with_guessed_format()
            .map_err(|error| ThumbnailError::Read {
                path: path.to_path_buf(),
                reason: error.to_string(),
            })?;
        let image = reader.decode().map_err(|error| ThumbnailError::Decode {
            path: path.to_path_buf(),
            source: error,
        })?;
        let (width, height) = fit(image.width(), image.height(), self.max_edge);
        let preview = image.resize(width, height, image::imageops::FilterType::Triangle);

        let parent = destination.parent().unwrap_or(&self.root);
        std::fs::create_dir_all(parent).map_err(|error| ThumbnailError::Write {
            path: destination.clone(),
            reason: error.to_string(),
        })?;
        static TEMPORARY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let temporary = destination.with_extension(format!(
            "png.tmp-{}-{}",
            std::process::id(),
            TEMPORARY.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        preview
            .save_with_format(&temporary, image::ImageFormat::Png)
            .map_err(|error| ThumbnailError::Write {
                path: destination.clone(),
                reason: error.to_string(),
            })?;
        if let Err(error) = std::fs::rename(&temporary, &destination) {
            // Another caller may have written the same key first; its file
            // is as good as ours.
            let _ = std::fs::remove_file(&temporary);
            if !destination.is_file() {
                return Err(ThumbnailError::Write {
                    path: destination,
                    reason: error.to_string(),
                });
            }
        }

        Ok(Thumbnail {
            path: destination,
            width,
            height,
            cached: false,
        })
    }

    fn key(&self, path: &Path, size: u64, modified: Option<SystemTime>) -> String {
        let mut hash = Fnv64::new();
        hash.write(b"planeweaver-thumbnail-v1");
        hash.write(path.as_os_str().as_encoded_bytes());
        hash.write(&size.to_le_bytes());
        let modified = modified
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        hash.write(&modified.to_le_bytes());
        hash.write(&self.max_edge.to_le_bytes());
        format!("{:016x}", hash.finish())
    }
}

fn fit(width: u32, height: u32, max_edge: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= max_edge {
        return (width.max(1), height.max(1));
    }
    let scale = max_edge as f64 / longest as f64;
    (
        ((width as f64 * scale).round() as u32).max(1),
        ((height as f64 * scale).round() as u32).max(1),
    )
}

/// A small, deterministic FNV-1a hash. The cache key is not a security
/// boundary; it only has to change when the file does.
struct Fnv64(u64);

impl Fnv64 {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// What happened to one imported file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportStatus {
    /// The file was copied. `destination` is the name actually chosen;
    /// `renamed` says the original name was already taken.
    Copied { destination: PathBuf, renamed: bool },
    /// The file was not copied, and why.
    Skipped { reason: String },
}

/// The result for one source path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportOutcome {
    pub source: PathBuf,
    pub status: ImportStatus,
}

impl ImportOutcome {
    /// Where the file landed, if it was copied.
    pub fn destination(&self) -> Option<&Path> {
        match &self.status {
            ImportStatus::Copied { destination, .. } => Some(destination),
            ImportStatus::Skipped { .. } => None,
        }
    }

    /// Why the file was skipped, if it was.
    pub fn reason(&self) -> Option<&str> {
        match &self.status {
            ImportStatus::Skipped { reason } => Some(reason),
            ImportStatus::Copied { .. } => None,
        }
    }
}

/// What one import did, one outcome per source in the order given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReport {
    /// The directory the images were copied into.
    pub maps_dir: PathBuf,
    pub outcomes: Vec<ImportOutcome>,
}

impl ImportReport {
    /// The files that were copied.
    pub fn copied(&self) -> impl Iterator<Item = &ImportOutcome> {
        self.outcomes
            .iter()
            .filter(|outcome| matches!(outcome.status, ImportStatus::Copied { .. }))
    }

    /// The files that were skipped, each with its reason.
    pub fn skipped(&self) -> impl Iterator<Item = &ImportOutcome> {
        self.outcomes
            .iter()
            .filter(|outcome| matches!(outcome.status, ImportStatus::Skipped { .. }))
    }

    /// The number of files copied.
    pub fn copied_count(&self) -> usize {
        self.copied().count()
    }
}

/// One deleted map waiting in a campaign's trash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashEntry {
    /// The entry's directory inside `<campaign>/.planeweaver/trash/`.
    pub id: String,
    /// Where the entry is.
    pub path: PathBuf,
    /// The file the map had, now inside the entry.
    pub map: PathBuf,
    /// The map's path relative to the campaign's `maps/` directory, as it
    /// was when it was deleted.
    pub original: PathBuf,
    /// When it was deleted, as Unix milliseconds.
    pub deleted_at: Option<i64>,
}

impl TrashEntry {
    /// The deleted map's file stem, for a row label.
    pub fn name(&self) -> String {
        display_name(&self.original)
    }
}

/// What a delete did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteReport {
    /// The map's path before the delete.
    pub original: PathBuf,
    /// Where the map file went: inside the campaign's trash.
    pub trashed: PathBuf,
    /// The entry a restore takes.
    pub entry: TrashEntry,
}

/// What a restore did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    /// The map's path after the restore.
    pub restored: PathBuf,
    /// Whether the original name was taken and a free one was chosen.
    pub renamed: bool,
}

/// What deleting a whole campaign did.
///
/// The campaign is not in the app's own trash: it was moved to the
/// platform's trash, and the report names where, so the screen can say what
/// actually happened. A system with no trash refuses the delete instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CampaignDeleteReport {
    /// The campaign's displayed name.
    pub name: String,
    /// The campaign's directory before the delete.
    pub original: PathBuf,
    /// Where the directory went: inside the platform's (or the caller's)
    /// trash.
    pub trashed: PathBuf,
}

/// Create a campaign directory's `maps/` if needed and copy images into it.
///
/// This is the entry point for "import into a campaign that does not exist
/// yet"; a page with a [`Campaign`] in hand should call
/// [`CampaignLibrary::import`], which respects a loose folder's own
/// directory instead of creating a `maps/` beside it.
pub fn import_into_campaign(directory: &Path, sources: &[PathBuf]) -> ImportReport {
    import_into_maps_dir(&directory.join("maps"), sources)
}

fn import_into_maps_dir(maps_dir: &Path, sources: &[PathBuf]) -> ImportReport {
    let mut report = ImportReport {
        maps_dir: maps_dir.to_path_buf(),
        outcomes: Vec::with_capacity(sources.len()),
    };
    if let Err(error) = std::fs::create_dir_all(maps_dir) {
        let reason = format!("could not create {}: {error}", maps_dir.display());
        report
            .outcomes
            .extend(sources.iter().map(|source| ImportOutcome {
                source: source.clone(),
                status: ImportStatus::Skipped {
                    reason: reason.clone(),
                },
            }));
        return report;
    }

    for source in sources {
        report.outcomes.push(import_one(maps_dir, source));
    }
    report
}

fn import_one(maps_dir: &Path, source: &Path) -> ImportOutcome {
    let skipped = |reason: String| ImportOutcome {
        source: source.to_path_buf(),
        status: ImportStatus::Skipped { reason },
    };

    if !source.is_file() {
        return skipped("not a file".to_string());
    }
    if !is_image_path(source) {
        let extension = source
            .extension()
            .map(|extension| extension.to_string_lossy().into_owned())
            .unwrap_or_else(|| "none".to_string());
        return skipped(format!("not an image (extension: {extension})"));
    }
    let Some(file_name) = source.file_name() else {
        return skipped("the source has no file name".to_string());
    };
    let (destination, renamed) = free_destination(maps_dir, file_name);
    match std::fs::copy(source, &destination) {
        Ok(_) => ImportOutcome {
            source: source.to_path_buf(),
            status: ImportStatus::Copied {
                destination,
                renamed,
            },
        },
        Err(error) => {
            // Do not leave a half-written file where the next import would
            // treat it as a name that is taken.
            let _ = std::fs::remove_file(&destination);
            skipped(format!("copy failed: {error}"))
        }
    }
}

/// Choose a free name in `directory`, keeping the original when possible.
///
/// `map.png` becomes `map (2).png`, then `map (3).png`, and so on. The
/// returned flag says whether a different name had to be chosen.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_extensions_are_case_insensitive() {
        assert!(is_image_path(Path::new("a.PNG")));
        assert!(is_image_path(Path::new("a.jpeg")));
        assert!(!is_image_path(Path::new("a.txt")));
        assert!(!is_image_path(Path::new("a")));
    }

    #[test]
    fn a_session_sits_beside_the_map_with_the_whole_file_name() {
        assert_eq!(
            session_path(Path::new("/maps/crypt.png")),
            PathBuf::from("/maps/crypt.png.planeweaver.json")
        );
    }

    #[test]
    fn fit_never_upscales_and_keeps_the_aspect_ratio() {
        assert_eq!(fit(100, 50, 320), (100, 50));
        assert_eq!(fit(640, 480, 320), (320, 240));
        assert_eq!(fit(1000, 100, 320), (320, 32));
    }

    #[test]
    fn free_destinations_grow_without_overwriting() {
        let directory = std::env::temp_dir().join(format!(
            "planeweaver-free-name-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("map.png"), b"first").unwrap();

        let (path, renamed) = free_destination(&directory, OsStr::new("map.png"));
        assert!(renamed);
        assert_eq!(path.file_name().unwrap(), "map (2).png");

        std::fs::write(&path, b"second").unwrap();
        let (path, renamed) = free_destination(&directory, OsStr::new("map.png"));
        assert!(renamed);
        assert_eq!(path.file_name().unwrap(), "map (3).png");

        let (path, renamed) = free_destination(&directory, OsStr::new("new.png"));
        assert!(!renamed);
        assert_eq!(path.file_name().unwrap(), "new.png");

        let _ = std::fs::remove_dir_all(&directory);
    }

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "planeweaver-library-write-{}-{name}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|duration| duration.as_nanos())
                    .unwrap_or(0)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_image(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        image::RgbaImage::from_raw(2, 2, vec![90; 16])
            .unwrap()
            .save(path)
            .unwrap();
    }

    /// A campaign under a temporary root, and a library that scans it.
    fn campaign(name: &str) -> (Temp, CampaignLibrary, Campaign) {
        let temp = Temp::new(name);
        let root = temp.path().join("campaigns");
        std::fs::create_dir_all(root.join("Tomb/maps")).unwrap();
        let library = CampaignLibrary::new(vec![root], temp.path().join("thumbs"));
        let campaign = library
            .scan()
            .campaign("Tomb")
            .cloned()
            .expect("the campaign is found");
        (temp, library, campaign)
    }

    fn rescan(library: &CampaignLibrary) -> Campaign {
        library
            .scan()
            .campaign("Tomb")
            .cloned()
            .expect("the campaign is found")
    }

    fn names(campaign: &Campaign) -> Vec<String> {
        campaign.maps.iter().map(|map| map.name.clone()).collect()
    }

    #[test]
    fn renaming_a_campaign_keeps_its_contents_and_refuses_a_taken_name() {
        let (_temp, library, campaign) = campaign("rename");
        write_image(&campaign.maps_dir.join("crypt.png"));
        std::fs::create_dir_all(campaign.path.join("notes")).unwrap();
        std::fs::write(campaign.path.join("notes/session.md"), b"# Session 1").unwrap();
        std::fs::create_dir_all(campaign.path.join("characters")).unwrap();
        std::fs::write(campaign.path.join("characters/rowan.json"), b"{}").unwrap();

        let renamed = library.rename(&campaign, "  The Hollow Crown  ").unwrap();
        assert_eq!(
            renamed,
            campaign.path.parent().unwrap().join("The Hollow Crown")
        );
        assert!(!campaign.path.exists(), "the old directory is gone");
        assert!(renamed.join("maps/crypt.png").is_file());
        assert!(renamed.join("notes/session.md").is_file());
        assert!(renamed.join("characters/rowan.json").is_file());
        let found = library.scan();
        assert!(
            found
                .campaigns
                .iter()
                .any(|found| found.name == "The Hollow Crown"),
            "the next scan finds the new name"
        );

        // A name that is already there is refused, in either case, and
        // nothing moves.
        std::fs::create_dir_all(renamed.parent().unwrap().join("Tomb/maps")).unwrap();
        let campaign = found
            .campaign("The Hollow Crown")
            .cloned()
            .expect("the renamed campaign");
        for taken in ["Tomb", "tomb"] {
            let error = library.rename(&campaign, taken).unwrap_err();
            assert!(matches!(error, LibraryWriteError::Exists { .. }), "{error}");
            assert!(renamed.is_dir(), "the campaign stayed where it was");
        }

        // The same rules as creating one: no separators, no dot names.
        for bad in ["a/b", "a\\b", "", ".."] {
            assert!(
                library.rename(&campaign, bad).is_err(),
                "{bad:?} was accepted"
            );
        }
        assert!(renamed.is_dir());
    }

    #[test]
    fn deleting_a_campaign_moves_the_whole_tree_to_the_trash() {
        let temp = Temp::new("delete-campaign");
        let root = temp.path().join("campaigns");
        let directory = root.join("The Hollow Crown");
        std::fs::create_dir_all(directory.join("maps")).unwrap();
        std::fs::create_dir_all(directory.join("notes")).unwrap();
        std::fs::create_dir_all(directory.join("characters")).unwrap();
        write_image(&directory.join("maps/crypt.png"));
        std::fs::write(directory.join("notes/session.md"), b"# Session 1").unwrap();
        std::fs::write(directory.join("characters/rowan.json"), b"{}").unwrap();
        let trash_home = temp.path().join("trash");
        let library = CampaignLibrary::new(vec![root.clone()], temp.path().join("thumbs"))
            .with_trash_home(&trash_home);
        let campaign = library
            .scan()
            .campaign("The Hollow Crown")
            .cloned()
            .expect("the campaign is found");

        let report = library.delete_campaign(&campaign).unwrap();

        assert_eq!(report.name, "The Hollow Crown");
        assert!(!directory.exists(), "the campaign directory is gone");
        assert_eq!(report.trashed, trash_home.join("files/The Hollow Crown"));
        assert!(report.trashed.join("maps/crypt.png").is_file());
        assert!(report.trashed.join("notes/session.md").is_file());
        assert!(report.trashed.join("characters/rowan.json").is_file());
        let info = trash_home.join("info/The Hollow Crown.trashinfo");
        let record = std::fs::read_to_string(&info).unwrap();
        assert!(record.starts_with("[Trash Info]"), "{record}");
        assert!(
            record.contains("Path=") && record.contains("DeletionDate="),
            "{record}"
        );
        assert!(library.scan().campaigns.is_empty());
    }

    #[test]
    fn a_campaign_outside_the_roots_or_a_root_itself_is_not_deleted() {
        let temp = Temp::new("delete-outside");
        let root = temp.path().join("campaigns");
        let outside = temp.path().join("elsewhere/Tomb");
        std::fs::create_dir_all(root.join("Here/maps")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        write_image(&outside.join("crypt.png"));

        let library = CampaignLibrary::new(vec![root.clone()], temp.path().join("thumbs"))
            .with_trash_home(temp.path().join("trash"));
        let campaign = library.scan().campaign("Here").cloned().unwrap();
        let mut impostor = campaign.clone();
        impostor.path = outside.clone();
        impostor.name = "Tomb".to_string();
        let error = library.delete_campaign(&impostor).unwrap_err();
        assert!(
            matches!(error, LibraryWriteError::NotACampaign { .. }),
            "{error}"
        );
        assert!(
            outside.is_dir(),
            "a directory outside the roots is not touched"
        );

        // The configured root itself is not a campaign to delete.
        std::fs::create_dir_all(root.join("maps")).unwrap();
        let root_campaign = library.scan().campaigns.into_iter().next().unwrap();
        assert_eq!(root_campaign.path, root);
        let error = library.delete_campaign(&root_campaign).unwrap_err();
        assert!(
            matches!(error, LibraryWriteError::NotACampaign { .. }),
            "{error}"
        );
        assert!(root.is_dir());
    }

    #[test]
    fn a_delete_is_refused_when_the_trash_cannot_be_written() {
        let temp = Temp::new("delete-no-trash");
        let root = temp.path().join("campaigns");
        let directory = root.join("Tomb");
        std::fs::create_dir_all(directory.join("maps")).unwrap();
        write_image(&directory.join("maps/crypt.png"));
        // A file where the trash directory must be: the move cannot happen.
        let not_a_trash = temp.path().join("not-a-trash");
        std::fs::write(&not_a_trash, b"in the way").unwrap();
        let library = CampaignLibrary::new(vec![root], temp.path().join("thumbs"))
            .with_trash_home(&not_a_trash);
        let campaign = library.scan().campaign("Tomb").cloned().unwrap();

        let error = library.delete_campaign(&campaign).unwrap_err();
        assert!(matches!(error, LibraryWriteError::Io { .. }), "{error}");
        assert!(directory.is_dir(), "the campaign is still there");
        assert!(directory.join("maps/crypt.png").is_file());
    }

    #[test]
    fn a_trash_date_is_the_specification_shape() {
        assert_eq!(trash_date(UNIX_EPOCH), "1970-01-01T00:00:00");
        assert_eq!(
            trash_date(UNIX_EPOCH + std::time::Duration::from_secs(1_135_000_000)),
            "2005-12-19T13:46:40"
        );
        assert_eq!(
            trash_date(UNIX_EPOCH + std::time::Duration::from_secs(86_399)),
            "1970-01-01T23:59:59"
        );
    }

    #[test]
    fn import_copies_and_never_moves_or_overwrites_the_source() {
        let (temp, library, campaign) = campaign("import-copies");
        write_image(&campaign.maps_dir.join("cave.png"));
        let source = temp.path().join("outside");
        write_image(&source.join("cave.png"));
        write_image(&source.join("lake.png"));
        std::fs::write(source.join("notes.txt"), b"not a map").unwrap();

        let report = library.import(
            &campaign,
            &[
                source.join("cave.png"),
                source.join("lake.png"),
                source.join("notes.txt"),
            ],
        );

        assert_eq!(report.copied_count(), 2);
        assert_eq!(report.skipped().count(), 1, "the text file is skipped");
        assert!(
            campaign.maps_dir.join("cave (2).png").is_file(),
            "the taken name gets the next free one"
        );
        assert!(campaign.maps_dir.join("lake.png").is_file());
        assert!(
            source.join("cave.png").is_file() && source.join("lake.png").is_file(),
            "the sources are copied, never moved"
        );
        assert_eq!(
            names(&rescan(&library)),
            vec!["cave", "cave (2)", "lake"],
            "the imported maps appear in the next scan"
        );
    }

    #[test]
    fn a_delete_goes_to_the_campaign_trash_and_restores_with_its_fog() {
        let (temp, library, campaign) = campaign("delete-restore");
        let map = campaign.maps_dir.join("crypt.png");
        write_image(&map);
        let campaign = rescan(&library);
        let session = session_path(&map);
        std::fs::write(&session, b"{\"fog\":\"saved\"}").unwrap();
        let source = temp.path().join("outside/crypt.png");
        write_image(&source);

        let deleted = library.delete(&campaign, &campaign.maps[0]).unwrap();

        assert!(!map.exists(), "the map left the maps folder");
        assert!(deleted.trashed.is_file(), "it is in the trash");
        assert!(
            deleted.trashed.starts_with(&campaign.path),
            "the trash is inside the campaign"
        );
        assert!(!session.exists(), "the session went with it");
        assert!(
            source.is_file(),
            "the copy outside the campaign is untouched"
        );

        let trash = library.trash(&campaign);
        assert_eq!(trash.len(), 1);
        assert_eq!(trash[0].name(), "crypt");
        assert_eq!(trash[0].original, PathBuf::from("crypt.png"));

        let restored = library.restore(&campaign, &trash[0]).unwrap();
        assert_eq!(restored.restored, map);
        assert!(!restored.renamed);
        assert!(map.is_file(), "the map is back where it was");
        assert_eq!(
            std::fs::read(&session).unwrap(),
            b"{\"fog\":\"saved\"}",
            "its session came back with it"
        );
        assert!(library.trash(&campaign).is_empty(), "the entry is consumed");
        assert_eq!(names(&rescan(&library)), vec!["crypt"]);
    }

    #[test]
    fn a_restore_never_overwrites_a_map_that_took_the_name() {
        let (_temp, library, campaign) = campaign("restore-collision");
        write_image(&campaign.maps_dir.join("crypt.png"));
        let campaign = rescan(&library);
        let deleted = library.delete(&campaign, &campaign.maps[0]).unwrap();
        write_image(&campaign.maps_dir.join("crypt.png"));

        let restored = library.restore(&campaign, &deleted.entry).unwrap();

        assert!(restored.renamed);
        assert_eq!(
            restored.restored.file_name().unwrap(),
            "crypt (2).png",
            "the new map is untouched and the deleted one comes back beside it"
        );
    }

    #[test]
    fn reorder_survives_a_scan_and_moves_one_step() {
        let (_temp, library, _) = campaign("reorder");
        let tomb = library.scan().campaign("Tomb").cloned().unwrap();
        for name in ["a", "b", "c"] {
            write_image(&tomb.maps_dir.join(format!("{name}.png")));
        }
        let tomb = rescan(&library);
        assert_eq!(names(&tomb), vec!["a", "b", "c"]);

        let c = tomb.maps.iter().find(|map| map.name == "c").unwrap();
        assert!(library.move_in_order(&tomb, c, -1).unwrap());

        let tomb = rescan(&library);
        assert_eq!(names(&tomb), vec!["a", "c", "b"], "the order is on disk");
        let a = tomb.maps.iter().find(|map| map.name == "a").unwrap();
        assert!(
            !library.move_in_order(&tomb, a, -1).unwrap(),
            "the first map stays first"
        );
        assert_eq!(names(&rescan(&library)), vec!["a", "c", "b"]);
    }

    #[test]
    fn folders_hold_maps_and_a_folder_name_cannot_escape_the_campaign() {
        let (_temp, library, _) = campaign("folders");
        let maps_dir = library.scan().campaign("Tomb").unwrap().maps_dir.clone();
        write_image(&maps_dir.join("a.png"));
        write_image(&maps_dir.join("b.png"));
        let tomb = rescan(&library);

        library.create_folder(&tomb, "Ruins").unwrap();
        let b = tomb.maps.iter().find(|map| map.name == "b").unwrap();
        let moved = library.move_to_folder(&tomb, b, Some("Ruins")).unwrap();
        assert_eq!(moved, tomb.maps_dir.join("Ruins/b.png"));

        let tomb = rescan(&library);
        assert_eq!(tomb.folders, vec!["Ruins"]);
        let b = tomb.maps.iter().find(|map| map.name == "b").unwrap();
        assert_eq!(b.folder.as_deref(), Some("Ruins"));
        assert_eq!(b.relative, PathBuf::from("Ruins/b.png"));
        assert!(tomb.maps_dir.join("a.png").is_file());
        assert!(!tomb.maps_dir.join("b.png").exists());

        let b = tomb.maps.iter().find(|map| map.name == "b").unwrap();
        let back = library.move_to_folder(&tomb, b, None).unwrap();
        assert_eq!(back, tomb.maps_dir.join("b.png"));
        assert_eq!(
            rescan(&library)
                .maps
                .iter()
                .find(|map| map.name == "b")
                .unwrap()
                .folder,
            None
        );

        for bad in ["", "..", ".hidden", "a/b", "a\\b"] {
            assert!(
                library.create_folder(&tomb, bad).is_err(),
                "{bad:?} was accepted"
            );
        }
    }

    #[test]
    fn token_art_is_never_listed_as_a_map_or_offered_as_a_folder() {
        let (_temp, library, tomb) = campaign("token-art");
        write_image(&tomb.maps_dir.join("crypt.png"));
        write_image(&tomb.maps_dir.join("tokens/goblin.png"));
        let tomb = rescan(&library);

        assert_eq!(names(&tomb), vec!["crypt"]);
        assert!(tomb.folders.is_empty(), "tokens is not a map folder");
        assert!(
            library.create_folder(&tomb, "tokens").is_err(),
            "the reserved name is refused"
        );

        // A loose folder is a plain folder of images: only its top level is
        // read, so a tokens/ directory beside the maps is not a map folder.
        let (temp, _, _) = campaign("loose-token-art");
        let loose = temp.path().join("shared");
        write_image(&loose.join("one.png"));
        write_image(&loose.join("tokens/orc.png"));
        let library = CampaignLibrary::new(vec![loose.clone()], temp.path().join("thumbs"));
        let index = library.scan();
        let loose = index.campaign("shared").expect("the loose folder");
        assert_eq!(names(loose), vec!["one"]);
        assert!(loose.folders.is_empty());
        assert!(
            library.create_folder(loose, "Ruins").is_err(),
            "a loose folder is not a campaign with map folders"
        );
    }

    #[test]
    fn a_map_outside_the_campaign_is_never_the_one_that_moves() {
        let (temp, library, campaign) = campaign("outside");
        let outside = temp.path().join("outside.png");
        write_image(&outside);
        let mut map = campaign.maps.first().cloned().unwrap_or_else(|| MapEntry {
            name: "outside".to_string(),
            path: outside.clone(),
            size: 0,
            modified: None,
            has_session: false,
            has_fog: false,
            folder: None,
            relative: PathBuf::from("outside.png"),
        });
        map.path = outside.clone();

        assert!(matches!(
            library.delete(&campaign, &map),
            Err(LibraryWriteError::OutsideCampaign { .. })
        ));
        assert!(outside.is_file(), "the file outside the campaign is intact");
    }
}
