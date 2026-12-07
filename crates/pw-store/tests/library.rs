//! The campaign library: discovery, metadata-only indexing, cached
//! thumbnails and import. These tests use temporary directories and small
//! generated PNGs; nothing here reads the user's real configuration.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use pw_store::library::{
    discover_campaigns, library_config_path, CampaignKind, CampaignLibrary, ImportStatus,
    LibraryConfig, ThumbnailError, CONFIG_ENV,
};

/// A directory that cleans itself up.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "planeweaver-campaigns-{}-{name}",
            std::process::id()
        ));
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

fn write_png(path: &Path, width: u32, height: u32, tone: u8) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("the image's directory");
    }
    image::RgbaImage::from_pixel(width, height, image::Rgba([tone, tone / 2, tone, 255]))
        .save(path)
        .expect("a PNG");
}

fn map_names(campaign: &pw_store::library::Campaign) -> Vec<String> {
    campaign.maps.iter().map(|map| map.name.clone()).collect()
}

#[test]
fn discovery_finds_campaigns_and_loose_folders() {
    let directory = TempDir::new("discovery");
    let root = directory.path().join("library");

    let crypt = root.join("Crypt");
    write_png(&crypt.join("maps/entry.png"), 80, 60, 90);
    std::fs::write(crypt.join("maps/notes.txt"), b"level 4").unwrap();
    // A subfolder of maps/ is a folder the panel can file maps in; one
    // level is read, and a campaign's own level is still not its maps.
    std::fs::create_dir_all(crypt.join("maps/backup")).unwrap();
    write_png(&crypt.join("maps/backup/old.png"), 40, 40, 50);
    std::fs::create_dir_all(crypt.join("maps/backup/deeper")).unwrap();
    write_png(&crypt.join("maps/backup/deeper/gone.png"), 40, 40, 50);
    write_png(&crypt.join("cover.png"), 40, 40, 70);
    std::fs::write(crypt.join("maps/entry.png.planeweaver.json"), b"{}").unwrap();

    let shrine = root.join("Shrine");
    write_png(&shrine.join("maps/altar.png"), 80, 60, 110);

    let loose = root.join("Loose");
    write_png(&loose.join("top.png"), 80, 60, 130);
    std::fs::write(loose.join("readme.md"), b"# not a map").unwrap();

    let empty = root.join("Empty");
    std::fs::create_dir_all(&empty).unwrap();

    let library = CampaignLibrary::new(vec![root.clone()], directory.path().join("cache"));
    let index = library.scan();

    let names: Vec<&str> = index
        .campaigns
        .iter()
        .map(|campaign| campaign.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["Crypt", "Loose", "Shrine"],
        "campaigns sort by display name; a folder with neither maps/ nor images is not a campaign"
    );
    assert_eq!(index.map_count(), 4, "the folder's map counts too");
    assert!(index.errors.is_empty());

    let crypt = index.campaign("Crypt").expect("the crypt campaign");
    assert_eq!(crypt.kind, CampaignKind::Campaign);
    assert_eq!(crypt.maps_dir, crypt.path.join("maps"));
    assert_eq!(map_names(crypt), vec!["entry", "old"]);
    assert_eq!(crypt.folders, vec!["backup"]);
    assert_eq!(
        crypt.maps[1].folder.as_deref(),
        Some("backup"),
        "the scan reads one folder level and not deeper"
    );
    assert!(crypt.maps[0].has_session, "the sidecar was found");
    assert!(crypt.maps[0].has_fog, "the session carries the fog");
    assert!(crypt.maps[0].size > 0);
    assert!(crypt.maps[0].modified.is_some());

    let loose = index.campaign("Loose").expect("the loose folder");
    assert_eq!(loose.kind, CampaignKind::LooseFolder);
    assert_eq!(
        loose.maps_dir, loose.path,
        "a plain folder of images is its own maps directory"
    );
    assert_eq!(map_names(loose), vec!["top"]);
}

#[test]
fn legacy_fog_masks_mark_the_one_map_beside_them() {
    let directory = TempDir::new("legacy-fog");
    let single = directory.path().join("single");
    write_png(&single.join("map.png"), 80, 60, 90);
    write_png(&single.join("fog.progress.png"), 20, 15, 10);
    write_png(&single.join("fog.live.png"), 20, 15, 10);

    let campaigns = discover_campaigns(&single).expect("a loose folder");
    assert_eq!(campaigns.len(), 1);
    assert_eq!(
        map_names(&campaigns[0]),
        vec!["map"],
        "the fog masks are not maps"
    );
    assert!(campaigns[0].maps[0].has_fog);

    // With several images the masks' owner is ambiguous, so no map claims
    // them.
    let shared = directory.path().join("shared");
    write_png(&shared.join("one.png"), 40, 40, 80);
    write_png(&shared.join("two.png"), 40, 40, 80);
    write_png(&shared.join("fog.live.png"), 20, 15, 10);

    let campaigns = discover_campaigns(&shared).expect("a loose folder");
    assert_eq!(map_names(&campaigns[0]), vec!["one", "two"]);
    assert!(campaigns[0].maps.iter().all(|map| !map.has_fog));
}

#[test]
fn a_root_with_maps_is_one_campaign() {
    let directory = TempDir::new("root-campaign");
    let campaign = directory.path().join("Tomb");
    write_png(&campaign.join("maps/a.png"), 40, 40, 40);
    // The campaign's own level holds an image too, but `maps/` is the
    // campaign's content, so this is not a second loose campaign.
    write_png(&campaign.join("cover.png"), 40, 40, 40);

    let campaigns = discover_campaigns(&campaign).expect("a campaign directory");

    assert_eq!(campaigns.len(), 1);
    assert_eq!(campaigns[0].name, "Tomb");
    assert_eq!(campaigns[0].kind, CampaignKind::Campaign);
    assert_eq!(map_names(&campaigns[0]), vec!["a"]);
}

#[test]
fn a_plain_folder_as_a_root_is_one_loose_campaign() {
    // This is what `--maps DIR` points at today.
    let directory = TempDir::new("plain-root");
    let root = directory.path().join("maps");
    write_png(&root.join("one.png"), 40, 40, 80);
    write_png(&root.join("two.png"), 40, 40, 90);
    std::fs::write(root.join("notes.txt"), b"not a map").unwrap();

    let library = CampaignLibrary::new(vec![root.clone()], directory.path().join("cache"));
    let index = library.scan();

    assert_eq!(index.campaigns.len(), 1);
    assert_eq!(index.campaigns[0].kind, CampaignKind::LooseFolder);
    assert_eq!(index.campaigns[0].maps_dir, root);
    assert_eq!(map_names(&index.campaigns[0]), vec!["one", "two"]);
}

#[test]
fn the_scan_lists_a_corrupt_image_without_decoding_it() {
    let directory = TempDir::new("metadata-only");
    let campaign = directory.path().join("Cave");
    write_png(&campaign.join("maps/good.png"), 640, 480, 120);
    std::fs::write(campaign.join("maps/broken.png"), b"this is not a PNG").unwrap();

    let library = CampaignLibrary::new(
        vec![directory.path().to_path_buf()],
        directory.path().join("cache"),
    );
    let index = library.scan();

    assert!(
        index.errors.is_empty(),
        "a corrupt image does not fail the scan"
    );
    let cave = index.campaign("Cave").expect("the cave campaign");
    assert_eq!(map_names(cave), vec!["broken", "good"]);
    let broken = &cave.maps[0];
    assert_eq!(
        broken.size,
        b"this is not a PNG".len() as u64,
        "the metadata was read without decoding"
    );
    assert!(broken.modified.is_some());
}

#[test]
fn a_thumbnail_is_cached_and_reused() {
    let directory = TempDir::new("thumbnail-cache");
    let campaign = directory.path().join("Cave");
    let map = campaign.join("maps/good.png");
    write_png(&map, 640, 480, 120);

    let library = CampaignLibrary::new(
        vec![directory.path().to_path_buf()],
        directory.path().join("cache"),
    );
    let index = library.scan();
    let entry = index.campaign("Cave").unwrap().maps[0].clone();

    let first = library.thumbnail(&entry).expect("a preview");
    assert!(!first.cached, "the first call generated it");
    assert_eq!((first.width, first.height), (320, 240));
    assert!(first.path.is_file());
    assert!(first.path.starts_with(directory.path().join("cache")));

    // Removing the source proves the second call is served by the cache:
    // it does not open (or need) the map file.
    std::fs::remove_file(&map).unwrap();
    let second = library.thumbnail(&entry).expect("the cached preview");
    assert!(second.cached);
    assert_eq!(second.path, first.path);
    assert_eq!((second.width, second.height), (320, 240));
}

#[test]
fn a_new_mtime_invalidates_the_thumbnail() {
    let directory = TempDir::new("thumbnail-invalidate");
    let campaign = directory.path().join("Cave");
    let map = campaign.join("maps/good.png");
    write_png(&map, 640, 480, 100);

    let library = CampaignLibrary::new(
        vec![directory.path().to_path_buf()],
        directory.path().join("cache"),
    );
    let first_entry = library.scan().campaign("Cave").unwrap().maps[0].clone();
    let first = library.thumbnail(&first_entry).expect("a preview");
    assert_eq!((first.width, first.height), (320, 240));

    // Replace the file with a different aspect ratio and move its mtime
    // forward so the test does not depend on clock or filesystem
    // granularity.
    write_png(&map, 400, 800, 200);
    let file = std::fs::File::options().write(true).open(&map).unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(10))
        .unwrap();
    drop(file);

    let second_entry = library.scan().campaign("Cave").unwrap().maps[0].clone();
    assert_ne!(second_entry.modified, first_entry.modified);
    let second = library.thumbnail(&second_entry).expect("a new preview");
    assert!(!second.cached, "a replaced file is rendered again");
    assert_ne!(second.path, first.path, "the cache key changed");
    assert_eq!((second.width, second.height), (160, 320));
}

#[test]
fn a_decode_failure_is_reported_for_that_map_only() {
    let directory = TempDir::new("thumbnail-failure");
    let campaign = directory.path().join("Cave");
    write_png(&campaign.join("maps/good.png"), 80, 60, 120);
    std::fs::write(campaign.join("maps/broken.png"), b"this is not a PNG").unwrap();

    let library = CampaignLibrary::new(
        vec![directory.path().to_path_buf()],
        directory.path().join("cache"),
    );
    let index = library.scan();
    let cave = index.campaign("Cave").unwrap();
    assert_eq!(cave.maps.len(), 2, "the scan still listed both maps");

    let broken = cave.maps.iter().find(|map| map.name == "broken").unwrap();
    match library.thumbnail(broken) {
        Err(ThumbnailError::Decode { path, .. }) => assert_eq!(path, broken.path),
        other => panic!("expected a decode failure, got {other:?}"),
    }

    let good = cave.maps.iter().find(|map| map.name == "good").unwrap();
    assert!(library.thumbnail(good).is_ok(), "the other map still works");
}

#[test]
fn import_copies_never_overwrites_and_reports_each_file() {
    let directory = TempDir::new("import");
    let campaign_dir = directory.path().join("Cave");
    let maps_dir = campaign_dir.join("maps");
    std::fs::create_dir_all(&maps_dir).unwrap();
    std::fs::write(maps_dir.join("keeper.png"), b"the original").unwrap();

    let outside = directory.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let keeper = outside.join("keeper.png");
    let portrait = outside.join("portrait.jpg");
    let note = outside.join("notes.txt");
    let missing = outside.join("missing.png");
    std::fs::write(&keeper, b"the newcomer").unwrap();
    std::fs::write(&portrait, b"pretend JPEG bytes").unwrap();
    std::fs::write(&note, b"not an image").unwrap();

    let library = CampaignLibrary::new(
        vec![directory.path().to_path_buf()],
        directory.path().join("cache"),
    );
    let index = library.scan();
    let campaign = index.campaign("Cave").unwrap();

    let report = library.import(
        campaign,
        &[
            keeper.clone(),
            portrait.clone(),
            note.clone(),
            missing.clone(),
        ],
    );

    assert_eq!(report.maps_dir, maps_dir);
    assert_eq!(report.outcomes.len(), 4, "one result per source");
    assert_eq!(report.copied_count(), 2);

    let first = &report.outcomes[0];
    let destination = first.destination().expect("the keeper was copied");
    assert_eq!(destination.file_name().unwrap(), "keeper (2).png");
    assert!(matches!(
        first.status,
        ImportStatus::Copied { renamed: true, .. }
    ));
    assert_eq!(
        std::fs::read(maps_dir.join("keeper.png")).unwrap(),
        b"the original",
        "the existing map was not overwritten"
    );
    assert_eq!(std::fs::read(destination).unwrap(), b"the newcomer");
    assert!(keeper.is_file(), "import copies, never moves");

    let second = &report.outcomes[1];
    assert_eq!(
        second.destination().unwrap().file_name().unwrap(),
        "portrait.jpg"
    );
    assert!(matches!(
        second.status,
        ImportStatus::Copied { renamed: false, .. }
    ));

    let third = &report.outcomes[2];
    assert!(third.reason().unwrap().contains("not an image"));
    let fourth = &report.outcomes[3];
    assert_eq!(fourth.reason(), Some("not a file"));

    // An imported image gets no invented session or fog.
    for file in std::fs::read_dir(&maps_dir).unwrap().flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        assert!(
            !name.ends_with(".planeweaver.json") && !name.starts_with("fog."),
            "import must not invent saved state, found {name}"
        );
    }
}

/// Holding the lock keeps the environment test from overlapping another
/// test that reads the environment.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct EnvVar {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl EnvVar {
    fn set(key: &'static str, value: &Path) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvVar {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

#[test]
fn the_environment_override_selects_the_config_file() {
    let directory = TempDir::new("config-env");
    let config_path = directory.path().join("library.json");
    let root = directory.path().join("My Campaigns");
    let thumbnails = directory.path().join("thumbs");
    std::fs::create_dir_all(&root).unwrap();
    write_png(&root.join("Cave/maps/entry.png"), 40, 40, 100);
    let body = serde_json::json!({
        "roots": [root.clone()],
        "thumbnails": thumbnails.clone(),
    });
    std::fs::write(&config_path, body.to_string()).unwrap();

    let _guard = ENV_LOCK.lock().unwrap();
    let _env = EnvVar::set(CONFIG_ENV, &config_path);

    assert_eq!(
        library_config_path(),
        config_path,
        "the environment names the file, not the real user configuration"
    );
    let config = LibraryConfig::load().expect("the temporary configuration");
    assert_eq!(config.roots, vec![root.clone()]);
    assert_eq!(config.thumbnails, thumbnails);

    let library = CampaignLibrary::load().expect("a library from the environment");
    assert_eq!(library.roots(), &[root]);
    assert_eq!(library.thumbnail_dir(), thumbnails);
    assert_eq!(library.scan().campaigns[0].name, "Cave");
}

#[test]
fn a_missing_configuration_file_gets_a_sensible_default() {
    let directory = TempDir::new("config-default");
    let path = directory.path().join("new/library.json");

    assert!(LibraryConfig::ensure_file(&path).unwrap());
    assert!(path.is_file());
    assert!(
        !LibraryConfig::ensure_file(&path).unwrap(),
        "an existing file is never overwritten"
    );

    let config = LibraryConfig::load_from(&path).unwrap();
    assert_eq!(config, LibraryConfig::default());
    assert!(!config.roots.is_empty());
    assert!(config.thumbnails.is_absolute());
}

#[test]
fn a_missing_root_is_an_empty_scan() {
    let directory = TempDir::new("missing-root");
    let library = CampaignLibrary::new(
        vec![directory.path().join("unplugged")],
        directory.path().join("cache"),
    );
    let index = library.scan();
    assert!(index.campaigns.is_empty());
    assert!(index.errors.is_empty());
}
