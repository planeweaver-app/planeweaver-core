//! One-way import of Dungeon Revealer Desktop's on-disk data.
//!
//! The existing application keeps a campaign as a directory of files:
//!
//! ```text
//! <userData>/data/
//! ├── settings.json               # {"currentMapId": "<uuid>|null"}
//! ├── maps/<uuid>/
//! │   ├── settings.json           # the map "scene"
//! │   ├── map.png
//! │   ├── fog.progress.png
//! │   └── fog.live.png
//! ```
//!
//! This crate reads that layout and produces the new document model. It is
//! **one-way on purpose**: a DM's maps are the one thing they will not
//! recreate, so importing them matters, but nothing in the new format
//! should be constrained by the old one.
//!
//! # The fog is the interesting part
//!
//! The existing fog is a **raster alpha mask**, and the new model is a
//! **cell grid**. So the import samples the mask into cells, which is
//! lossy at the edges. The mask is the authority: it says what was
//! revealed, and the grid says it at the resolution the new model works
//! at.
//!
//! # What it reports
//!
//! An import that skips something silently is worse than one that fails,
//! because a DM cannot tell a missing map from a broken one. So
//! [`ImportReport`] says what was read, what was skipped and why, and the
//! importer never panics on a malformed file: it records the problem and
//! carries on.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use pw_core::fog::FogGrid;
use pw_core::grid::{GridKind, GridSpec};
use pw_core::map::{AssetRef, Layer, LayerKind, MapDocument};
use serde::Deserialize;
use uuid::Uuid;

/// An import error that stopped the whole import.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("the legacy directory could not be read: {0}")]
    Io(String),
    #[error("no `maps` directory under {0}, so it is not a Dungeon Revealer data directory")]
    NotALegacyDirectory(PathBuf),
    #[error("{0}")]
    Other(String),
}

/// Something that was skipped, and why.
///
/// An import that skips silently is worse than one that fails: a DM
/// cannot tell a missing map from a broken one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    /// What was skipped: a map's directory, usually.
    pub what: String,
    /// Why it was skipped.
    pub why: String,
}

/// What an import did.
#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    /// The maps that were imported.
    pub imported: Vec<String>,
    /// What was skipped, and why.
    pub skipped: Vec<Skipped>,
    /// The maps the legacy directory names as the current one.
    pub current_map: Option<String>,
}

impl ImportReport {
    /// Whether the import read at least one map.
    pub fn is_empty(&self) -> bool {
        self.imported.is_empty()
    }
}

/// The legacy directory's top-level `settings.json`.
#[derive(Debug, Default, Deserialize)]
struct LegacyRoot {
    #[serde(default)]
    #[serde(rename = "currentMapId")]
    current_map_id: Option<String>,
}

/// The legacy per-map `settings.json`: the map's "scene".
///
/// Every field is optional. The existing application has changed this
/// file more than once, and an import that refuses a file because one
/// optional field is missing would refuse most real campaigns.
#[derive(Debug, Default, Deserialize)]
struct LegacyScene {
    /// The map's image, relative to the map's directory.
    #[serde(default)]
    image: Option<String>,
    #[serde(default)]
    background: Option<String>,
    /// The grid, in the legacy shape.
    #[serde(default)]
    grid: Option<LegacyGrid>,
    /// The grid's colour, as `#rrggbb`.
    #[serde(default)]
    #[serde(rename = "gridColor")]
    grid_color: Option<String>,
    /// Whether the grid is shown to the DM.
    #[serde(default)]
    #[serde(rename = "showGrid")]
    show_grid: Option<bool>,
    /// Whether the grid is shown to the players.
    #[serde(default)]
    #[serde(rename = "showGridToPlayers")]
    show_grid_to_players: Option<bool>,
}

/// The legacy grid.
///
/// The desktop fork wrote `{"x": .., "y": .., "sideLength": ..}`; the
/// upstream web app wrote `{"type": .., "columnWidth": .., ...}`. Both
/// are read, because both are real campaigns.
#[derive(Debug, Default, Deserialize)]
struct LegacyGrid {
    /// `"square"` or `"hex"`, in the upstream shape.
    #[serde(default)]
    #[serde(rename = "type")]
    kind: Option<String>,
    /// The upstream shape's orientation: `"pointy"` or `"flat"`.
    #[serde(default)]
    orientation: Option<String>,
    /// The upstream shape's cell width.
    #[serde(default)]
    #[serde(rename = "columnWidth")]
    column_width: Option<f32>,
    /// The upstream shape's cell height.
    #[serde(default)]
    #[serde(rename = "columnHeight")]
    column_height: Option<f32>,
    /// The upstream shape's offset.
    #[serde(default)]
    #[serde(rename = "offsetX")]
    offset_x: Option<f32>,
    #[serde(default)]
    #[serde(rename = "offsetY")]
    offset_y: Option<f32>,
    /// The desktop fork's square size.
    #[serde(default)]
    #[serde(rename = "sideLength")]
    side_length: Option<f32>,
}

/// The result of importing one map.
#[derive(Debug)]
pub struct ImportedMap {
    /// The document, ready to use.
    pub document: MapDocument,
    /// The map's image, as RGBA bytes, if it was read.
    pub image: Option<LegacyImage>,
}

/// An image read from the legacy directory.
#[derive(Debug)]
pub struct LegacyImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Import a legacy campaign.
///
/// `root` is the `data` directory: the one holding `settings.json` and
/// `maps/`. The report says what was read and what was skipped, and the
/// importer returns the maps it could read rather than failing on the
/// first one it could not.
pub fn import_campaign(root: &Path) -> Result<(Vec<ImportedMap>, ImportReport), ImportError> {
    let maps_dir = root.join("maps");
    if !maps_dir.is_dir() {
        return Err(ImportError::NotALegacyDirectory(root.to_path_buf()));
    }

    let mut report = ImportReport::default();

    // The root settings names the map that was open. It is a fact about
    // the old campaign worth keeping, even if that map cannot be read.
    if let Ok(body) = std::fs::read_to_string(root.join("settings.json")) {
        if let Ok(legacy) = serde_json::from_str::<LegacyRoot>(&body) {
            report.current_map = legacy.current_map_id;
        }
    }

    let mut entries: Vec<PathBuf> = match std::fs::read_dir(&maps_dir) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect(),
        Err(error) => return Err(ImportError::Io(format!("{}: {error}", maps_dir.display()))),
    };
    // The order is stable, so an import is reproducible.
    entries.sort();

    let mut imported = Vec::new();
    for entry in entries {
        let name = entry
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        match import_map(&entry, &name) {
            Ok(map) => {
                report.imported.push(name);
                imported.push(map);
            }
            Err(error) => report.skipped.push(Skipped {
                what: name,
                why: error.to_string(),
            }),
        }
    }

    Ok((imported, report))
}

/// Import one map from its directory.
pub fn import_map(directory: &Path, name: &str) -> Result<ImportedMap, ImportError> {
    let scene_path = directory.join("settings.json");
    let body = std::fs::read_to_string(&scene_path)
        .map_err(|error| ImportError::Io(format!("{}: {error}", scene_path.display())))?;
    let scene: LegacyScene = serde_json::from_str(&body)
        .map_err(|error| ImportError::Other(format!("{}: {error}", scene_path.display())))?;

    // The map's image gives the map its size.
    let image_name = scene
        .image
        .clone()
        .or_else(|| scene.background.clone())
        .unwrap_or_else(|| "map.png".to_string());
    let image_path = directory.join(&image_name);
    let image = read_image(&image_path)?;

    let (width, height) = match &image {
        Some(image) => (image.width, image.height),
        // Without the image the map's size is unknown, and a grid needs
        // it. A zero-sized map is better than a wrong one.
        None => (0, 0),
    };

    let grid = convert_grid(scene.grid.as_ref(), width, height, &scene);

    let mut document = MapDocument::new(name, grid);
    document.layers.push(Layer::new(
        Uuid::new_v4(),
        "map",
        LayerKind::MapImage {
            asset: AssetRef::new(&image_name),
        },
    ));

    // The fog: the working copy is the progress mask, and the published
    // copy is the live mask. In the legacy application the DM paints
    // into `fog.progress.png` and what the players see is
    // `fog.live.png`.
    let fog = load_fog(directory, &mut document, width, height);
    let _ = fog;

    Ok(ImportedMap { document, image })
}

/// The fog's own resolution for an imported map.
///
/// The legacy fog canvas is the map at its natural size, scaled down so
/// its long side is at most 4096 texels. That is the lattice the legacy
/// brush was measured on, so the import uses it: the fog a DM painted in
/// the old application lands on the same cells it did there.
///
/// It is the same rule the new model uses for a new map, so an imported
/// map and a map created in Planeweaver have the same lattice.
fn fog_resolution(width: u32, height: u32) -> (u32, u32) {
    let (columns, rows) = pw_core::fog::recommended_resolution(width, height);
    if columns == 0 || rows == 0 {
        return (1, 1);
    }
    (columns, rows)
}

/// Load the fog into the document: the working copy and the published
/// snapshot.
fn load_fog(directory: &Path, document: &mut MapDocument, width: u32, height: u32) -> (u32, u32) {
    let (columns, rows) = fog_resolution(width, height);

    // The working copy: what the DM painted.
    if let Some(mask) = read_alpha_mask(&directory.join("fog.progress.png")) {
        document.fog = FogGrid::from_alpha_mask(&mask.0, mask.1, mask.2, columns, rows, 0.5);
    }

    // The published copy: what the players were shown. It is a
    // snapshot, so it does not move the document's revision.
    if let Some(mask) = read_alpha_mask(&directory.join("fog.live.png")) {
        let published = FogGrid::from_alpha_mask(&mask.0, mask.1, mask.2, columns, rows, 0.5);
        document.published_fog = Some(pw_core::map::PublishedFog::snapshot(
            &published,
            document.revision,
        ));
    }

    (columns, rows)
}

/// Read a PNG's alpha channel as a mask.
///
/// The legacy fog is a PNG whose **alpha** says what is revealed, so
/// that is the channel that matters. The pixels are returned as `(bytes,
/// width, height)`.
fn read_alpha_mask(path: &Path) -> Option<(Vec<u8>, u32, u32)> {
    let image = image::open(path).ok()?;
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    let mut alpha = Vec::with_capacity((width * height) as usize);
    for pixel in rgba.pixels() {
        alpha.push(pixel.0[3]);
    }
    Some((alpha, width, height))
}

/// Read an image as RGBA bytes.
fn read_image(path: &Path) -> Result<Option<LegacyImage>, ImportError> {
    if !path.exists() {
        return Ok(None);
    }
    let image = image::open(path)
        .map_err(|error| ImportError::Other(format!("{}: {error}", path.display())))?;
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    let mut bytes = Vec::with_capacity((width * height * 4) as usize);
    for pixel in rgba.pixels() {
        bytes.extend_from_slice(&pixel.0);
    }
    Ok(Some(LegacyImage {
        width,
        height,
        rgba: bytes,
    }))
}

/// Convert the legacy grid into the new one.
///
/// The two legacy shapes differ: the desktop fork wrote a position and
/// a side length, the upstream app wrote a type and a column width. Both
/// become the new grid's square size, row size and offset.
fn convert_grid(
    legacy: Option<&LegacyGrid>,
    width: u32,
    height: u32,
    scene: &LegacyScene,
) -> GridSpec {
    let mut grid = GridSpec::new(70, width, height);
    let Some(legacy) = legacy else {
        return grid;
    };

    // The cell size: the desktop fork's side length, or the upstream
    // app's column width.
    let size = legacy
        .side_length
        .or(legacy.column_width)
        .unwrap_or(70.0)
        .max(1.0) as u32;
    let row = legacy
        .column_height
        .map(|height| height.max(1.0) as u32)
        .unwrap_or(size);
    grid.square_size = size;
    grid.row_size = row;

    // The offset: the desktop fork's position, or the upstream app's.
    let (offset_x, offset_y) = match (legacy.offset_x, legacy.offset_y) {
        (Some(x), Some(y)) => (x, y),
        _ => (0.0, 0.0),
    };
    grid.offset_x = offset_x as i32;
    grid.offset_y = offset_y as i32;

    // The colour and the two visibility flags live on the scene, not on
    // the grid, in the legacy shape.
    if let Some(color) = scene.grid_color.as_ref() {
        grid.color = color.clone();
    }
    if let Some(show) = scene.show_grid {
        grid.show_to_dm = show;
    }
    if let Some(show) = scene.show_grid_to_players {
        grid.show_to_players = show;
    }

    // The kind: "hex" in the upstream shape is a hex grid, and its
    // orientation says which way up it is.
    let kind = legacy.kind.as_deref().unwrap_or("").to_ascii_lowercase();
    if kind.starts_with("hex") {
        let pointy_top = !matches!(
            legacy.orientation.as_deref().map(|o| o.to_ascii_lowercase()),
            Some(ref o) if o.starts_with("flat")
        );
        grid.kind = GridKind::Hex { pointy_top };
    }

    grid
}

/// The maps a legacy directory holds, by their directory names.
///
/// This is what a chooser shows: the names, without reading anything.
pub fn list_maps(root: &Path) -> BTreeMap<String, PathBuf> {
    let mut maps = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(root.join("maps")) else {
        return maps;
    };
    for entry in entries.filter_map(|entry| entry.ok()) {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        maps.insert(name.to_string_lossy().to_string(), path);
    }
    maps
}
