//! The importer against a legacy directory that looks like the real one.
//!
//! The fixture is built the way the legacy application builds it: a
//! `data/` directory, `settings.json` naming the current map, and a
//! `maps/<uuid>/` directory holding the scene, the map image and the two
//! fog masks.

use std::path::{Path, PathBuf};

use pw_core::grid::Cell;
use pw_legacy::{import_campaign, import_map, list_maps};

/// A directory that cleans itself up.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("planeweaver-legacy-{name}"));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("a temporary directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Write a PNG whose alpha says what is revealed.
fn write_mask(path: &Path, width: u32, height: u32, revealed: impl Fn(u32, u32) -> bool) {
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let alpha = if revealed(x, y) { 0 } else { 255 };
            rgba.extend_from_slice(&[255, 255, 255, alpha]);
        }
    }
    image::RgbaImage::from_raw(width, height, rgba)
        .expect("a mask image")
        .save(path)
        .expect("the mask file");
}

/// A legacy campaign with one map.
fn legacy_campaign(name: &str) -> (TempDir, PathBuf) {
    let directory = TempDir::new(name);
    let data = directory.path().join("data");
    let maps = data.join("maps");
    std::fs::create_dir_all(&maps).expect("the maps directory");

    std::fs::write(data.join("settings.json"), r#"{"currentMapId": "abc-123"}"#)
        .expect("the root settings");

    let map = maps.join("abc-123");
    std::fs::create_dir_all(&map).expect("the map directory");

    std::fs::write(
        map.join("settings.json"),
        "{\n            \"image\": \"map.png\",\n            \"grid\": {\"x\": 0, \"y\": 0, \"sideLength\": 70},\n            \"gridColor\": \"#3a3a3a\",\n            \"showGrid\": true,\n            \"showGridToPlayers\": false\n        }",
    )
    .expect("the scene");

    // A 140x100 map.
    let mut rgba = Vec::with_capacity((140 * 100 * 4) as usize);
    for _ in 0..(140 * 100) {
        rgba.extend_from_slice(&[120, 110, 90, 255]);
    }
    image::RgbaImage::from_raw(140, 100, rgba)
        .expect("the map image")
        .save(map.join("map.png"))
        .expect("the map file");

    // The DM painted the top half; the players were shown the top third.
    write_mask(&map.join("fog.progress.png"), 140, 100, |_, y| y < 50);
    write_mask(&map.join("fog.live.png"), 140, 100, |_, y| y < 33);

    (directory, data)
}

#[test]
fn a_legacy_campaign_imports_its_map() {
    let (_directory, data) = legacy_campaign("campaign");
    let (maps, report) = import_campaign(&data).expect("the import");

    assert_eq!(report.imported, vec!["abc-123".to_string()]);
    assert!(report.skipped.is_empty(), "nothing was skipped");
    assert_eq!(maps.len(), 1);

    let map = &maps[0];
    assert_eq!(map.document.name, "abc-123");
    assert_eq!(map.document.grid.map_width, 140);
    assert_eq!(map.document.grid.map_height, 100);
    assert_eq!(
        map.document.grid.square_size, 70,
        "the side length came across"
    );
    assert_eq!(
        map.document.grid.color, "#3a3a3a",
        "the grid's colour came across"
    );
    assert!(map.document.grid.show_to_dm, "the DM sees the grid");
    assert!(
        !map.document.grid.show_to_players,
        "the players do not see the grid"
    );
    assert_eq!(report.current_map.as_deref(), Some("abc-123"));
}

#[test]
fn the_imported_fog_reveals_what_the_legacy_mask_revealed() {
    let (_directory, data) = legacy_campaign("fog");
    let (maps, _report) = import_campaign(&data).expect("the import");
    let document = &maps[0].document;

    let (columns, rows) = document.fog_resolution();
    assert_eq!(
        (columns, rows),
        (140, 100),
        "the fog sits on the map's lattice"
    );

    // The DM painted the top half, so the top is revealed and the bottom
    // is not.
    let revealed = |x: u32, y: u32| {
        document
            .fog
            .state(Cell::new(x, y))
            .is_some_and(|state| state.is_visible())
    };
    assert!(revealed(70, 10), "the painted top is revealed");
    assert!(!revealed(70, 90), "the unpainted bottom is not");
}

#[test]
fn the_published_fog_is_the_live_mask_and_not_the_working_one() {
    let (_directory, data) = legacy_campaign("published");
    let (maps, _report) = import_campaign(&data).expect("the import");
    let document = &maps[0].document;

    let published = document
        .published_fog
        .as_ref()
        .expect("the published fog came across");

    // The players were shown the top third, so the cell at y=10 is
    // published and the cell at y=40 is not - even though the DM had
    // revealed it in the working copy.
    assert!(
        published.is_revealed(Cell::new(70, 10)),
        "the published top"
    );
    assert!(
        !published.is_revealed(Cell::new(70, 40)),
        "the players were not shown what the DM painted afterwards"
    );
}

#[test]
fn the_import_is_idempotent() {
    let (_directory, data) = legacy_campaign("idempotent");

    let (first, first_report) = import_campaign(&data).expect("the first import");
    let (second, second_report) = import_campaign(&data).expect("the second import");

    assert_eq!(first_report.imported, second_report.imported);
    assert_eq!(
        first[0].document.fog.revealed_bits(),
        second[0].document.fog.revealed_bits(),
        "the fog came across the same way both times"
    );
}

#[test]
fn a_broken_map_is_skipped_and_reported_not_fatal() {
    let (_directory, data) = legacy_campaign("broken");
    let broken = data.join("maps").join("broken");
    std::fs::create_dir_all(&broken).expect("the map directory");
    // A scene that is not JSON at all.
    std::fs::write(broken.join("settings.json"), "this is not json").expect("the broken scene");

    let (maps, report) = import_campaign(&data).expect("the import");

    assert_eq!(
        report.imported,
        vec!["abc-123".to_string()],
        "the good map came across"
    );
    assert_eq!(report.skipped.len(), 1, "the broken map was skipped");
    assert_eq!(report.skipped[0].what, "broken");
    assert!(!report.skipped[0].why.is_empty(), "the skip says why");
    assert_eq!(maps.len(), 1, "the good map is still there");
}

#[test]
fn a_directory_that_is_not_a_legacy_campaign_is_an_error() {
    let directory = TempDir::new("not-legacy");
    let error = import_campaign(directory.path()).expect_err("the import failed");
    assert!(
        error.to_string().contains("maps"),
        "the error says what was missing: {error}"
    );
}

#[test]
fn the_maps_are_listed_without_reading_them() {
    let (_directory, data) = legacy_campaign("list");
    let maps = list_maps(&data);
    assert_eq!(maps.len(), 1);
    assert!(maps.contains_key("abc-123"));
}

#[test]
fn a_map_with_no_fog_imports_as_fully_shrouded() {
    let (_directory, data) = legacy_campaign("nofog");
    let map_dir = data.join("maps").join("abc-123");
    std::fs::remove_file(map_dir.join("fog.progress.png")).expect("the mask is gone");

    let map = import_map(&map_dir, "abc-123").expect("the import");
    let revealed = map
        .document
        .fog
        .state(Cell::new(70, 10))
        .is_some_and(|state| state.is_visible());
    assert!(!revealed, "a map with no fog mask is fully shrouded");
}
