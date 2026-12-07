//! Campaign notes, characters and vault import, exercised against real
//! temporary directories. Nothing here needs a GPU, a window or a network.

use std::path::{Path, PathBuf};

use pw_core::grid::GridSpec;
use pw_core::map::MapDocument;
use pw_core::token::TokenSize;
use pw_core::Point;
use pw_store::characters::CharacterStore;
use pw_store::notes::{LinkKind, LinkOrigin, NoteStore, ResolvedLink};
use pw_store::vault::{import_vault, VaultFileKind, VaultImportStatus};
use pw_store::{parse_map, serialize_map};

/// A directory that cleans itself up.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("planeweaver-content-{}-{name}", std::process::id()));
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

fn campaign(name: &str) -> (TempDir, PathBuf) {
    let directory = TempDir::new(name);
    let campaign = directory.path().join("Campaign");
    std::fs::create_dir_all(campaign.join("maps")).unwrap();
    // The note index resolves a map by its existence, not by decoding it.
    std::fs::write(campaign.join("maps/Keep.png"), b"pretend PNG").unwrap();
    (directory, campaign)
}

fn note_id(store: &NoteStore, relative: &str) -> uuid::Uuid {
    store.load(relative).expect("the note").note.id
}

/// Copy a directory tree, as a DM copying a campaign folder would.
fn copy_tree(source: &Path, destination: &Path) {
    std::fs::create_dir_all(destination).unwrap();
    for entry in std::fs::read_dir(source).unwrap().flatten() {
        let from = entry.path();
        let to = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&from, &to);
        } else {
            std::fs::copy(&from, &to).unwrap();
        }
    }
}

#[test]
fn a_note_index_resolves_links_backlinks_and_a_table_of_contents() {
    let (_directory, campaign) = campaign("index");
    let characters = CharacterStore::new(&campaign);
    let character = characters.create("Rowan").expect("the character");

    std::fs::create_dir_all(campaign.join("notes/attachments")).unwrap();
    std::fs::write(campaign.join("notes/attachments/keep-plan.png"), b"plan").unwrap();
    std::fs::create_dir_all(campaign.join("notes/lore")).unwrap();

    std::fs::write(
        campaign.join("notes/lore/Hall.md"),
        "---\nid: 11111111-1111-5111-8111-111111111111\ntitle: Hall\n---\n\n# Hall\n\n## The stair\n\nA cold stair.\n",
    )
    .unwrap();
    std::fs::write(
        campaign.join("notes/Keep.md"),
        format!(
            "---\n\
             id: 22222222-2222-5222-8222-222222222222\n\
             title: Keep\n\
             maps:\n  - maps/Keep.png\n\
             characters:\n  - Rowan\n\
             tags: [keep, faction]\n\
             owner:\n  name: Rowan\n---\n\n\
             # Keep\n\n\
             The gate is held by [[lore/Hall|the hall]].\n\
             The stair is [[Hall#The stair]].\n\
             The captain is [[character:{}]].\n\
             The map is [[map:maps/Keep.png]].\n\
             The plan is ![[attachments/keep-plan.png]].\n\
             This one is missing: [[No Such Note]].\n\
             A map that is missing: [[map:maps/Nowhere.png]].\n\
             A character that is missing: [[character:Nobody]].\n",
            character.id
        ),
    )
    .unwrap();

    let store = NoteStore::new(&campaign);
    let index = store.index();

    assert!(
        index.errors.is_empty(),
        "the fixture parses: {:?}",
        index.errors
    );
    assert_eq!(index.notes.len(), 2);

    let keep = index
        .notes
        .iter()
        .find(|entry| entry.note.title == "Keep")
        .expect("the keep note");
    assert_eq!(
        keep.headings
            .iter()
            .map(|heading| (heading.depth, heading.text.as_str()))
            .collect::<Vec<_>>(),
        vec![(1, "Keep")]
    );

    let hall_link = keep
        .links
        .iter()
        .find(|link| link.target == "lore/Hall")
        .expect("the hall link");
    assert_eq!(hall_link.alias.as_deref(), Some("the hall"));
    assert!(matches!(
        hall_link.resolved,
        Some(ResolvedLink::Note { id }) if id == uuid::Uuid::parse_str("11111111-1111-5111-8111-111111111111").unwrap()
    ));

    let heading_link = keep
        .links
        .iter()
        .find(|link| link.target == "Hall" && link.heading.as_deref() == Some("The stair"))
        .expect("the heading link");
    assert!(heading_link.is_resolved());

    let character_link = keep
        .links
        .iter()
        .find(|link| link.kind == LinkKind::Character)
        .expect("the character link");
    assert!(matches!(
        character_link.resolved,
        Some(ResolvedLink::Character { id, .. }) if id == character.id
    ));

    let map_link = keep
        .links
        .iter()
        .find(|link| link.kind == LinkKind::Map)
        .expect("the map link");
    assert!(matches!(
        &map_link.resolved,
        Some(ResolvedLink::Map { path }) if path == Path::new("maps/Keep.png")
    ));

    let embed = keep
        .links
        .iter()
        .find(|link| link.kind == LinkKind::Attachment)
        .expect("the attachment embed");
    assert!(embed.embed);
    assert!(matches!(
        &embed.resolved,
        Some(ResolvedLink::Attachment { path }) if path == Path::new("notes/attachments/keep-plan.png")
    ));

    let missing = index
        .unresolved
        .iter()
        .find(|link| link.target == "No Such Note")
        .expect("the unresolved note link is reported");
    assert_eq!(missing.note, keep.note.id);
    assert_eq!(missing.origin, LinkOrigin::Body);
    assert!(missing.reason.contains("no note or attachment"));

    assert!(index.unresolved.iter().any(|link| {
        link.target == "maps/Nowhere.png"
            && link.kind == LinkKind::Map
            && link.origin == LinkOrigin::Body
    }));
    assert!(index.unresolved.iter().any(|link| {
        link.target == "Nobody"
            && link.kind == LinkKind::Character
            && link.origin == LinkOrigin::Body
    }));

    let hall = index
        .notes
        .iter()
        .find(|entry| entry.note.title == "Hall")
        .expect("the hall note");
    assert!(
        index
            .backlinks_of(hall.note.id)
            .iter()
            .any(|entry| entry.note.id == keep.note.id),
        "the hall knows the keep links to it"
    );

    // The note is attached to a map and a character, from both sides.
    assert_eq!(index.notes_for_map("Keep").len(), 1);
    assert_eq!(index.notes_for_map("maps/Keep.png").len(), 1);
    assert_eq!(
        index.notes_for_map("maps/Keep.png")[0].note.id,
        keep.note.id
    );
    assert_eq!(index.notes_for_character("Rowan").len(), 1);
    assert_eq!(
        index.notes_for_character(&character.id.to_string()).len(),
        1
    );
    assert_eq!(index.notes_for_character("Rowan")[0].note.id, keep.note.id);

    // Unknown frontmatter fields are still there after a read and write.
    let mut loaded = store.load("Keep.md").expect("the keep file");
    assert!(loaded.note.to_markdown().contains("owner:"));
    assert!(loaded.note.to_markdown().contains("name: Rowan"));
    loaded.note.title = "The Keep".into();
    store.save("Keep.md", &loaded.note).unwrap();
    let reread = store.load("Keep.md").unwrap();
    assert_eq!(reread.note.title, "The Keep");
    assert_eq!(
        reread
            .note
            .frontmatter
            .get("owner")
            .and_then(|owner| owner.get("name"))
            .and_then(|name| name.as_str()),
        Some("Rowan")
    );
}

#[test]
fn a_character_and_its_avatar_round_trip_and_make_a_token() {
    let (_directory, campaign) = campaign("character");
    let store = CharacterStore::new(&campaign);

    let mut character = store.create("Rowan").expect("the character");
    let portrait = campaign.join("portrait.png");
    std::fs::write(&portrait, b"pretend portrait").unwrap();
    let avatar = store
        .set_avatar(&mut character, &portrait)
        .expect("the avatar");
    let avatar_ref = character.avatar.as_deref().expect("an avatar path");
    assert!(avatar_ref.starts_with("characters/avatars/"));
    assert!(avatar_ref.ends_with(".png"));
    assert!(avatar.is_file());
    assert!(avatar.starts_with(campaign.join("characters/avatars")));
    character.set_attribute("Level", 4_i64);
    character.set_attribute("Class", "Rogue");
    store.save(&character).unwrap();

    let loaded = store.load(character.id).expect("the character back");
    assert_eq!(loaded, character);
    assert_eq!(
        loaded.attribute("Level").unwrap().value.as_number(),
        Some(4.0)
    );

    // A filesystem copy of the campaign carries the character and its
    // portrait; the id in the file is still the same id.
    let copy = _directory.path().join("CampaignCopy");
    copy_tree(&campaign, &copy);
    let copied_store = CharacterStore::new(&copy);
    let copied = copied_store
        .load(character.id)
        .expect("the copied character");
    assert_eq!(copied, character);
    assert!(copy
        .join(character.avatar.as_deref().expect("an avatar"))
        .is_file());

    let token = store
        .token_for(
            character.id,
            uuid::Uuid::new_v4(),
            Point::new(70.0, 70.0),
            TokenSize::ONE,
        )
        .expect("the token");
    assert_eq!(token.character, Some(character.id));
    assert_eq!(token.label, "Rowan");
    assert_eq!(
        token.image.as_ref().map(|image| image.as_str()),
        character.avatar.as_deref()
    );
}

#[test]
fn a_token_associated_with_a_character_survives_save_and_load() {
    let (_directory, campaign) = campaign("token");
    let characters = CharacterStore::new(&campaign);
    let character = characters.create("Rowan").expect("the character");

    let mut map = MapDocument::new("Keep", GridSpec::new(70, 700, 700));
    map.tokens.push(
        characters
            .token_for(
                character.id,
                uuid::Uuid::new_v4(),
                Point::new(70.0, 70.0),
                TokenSize::ONE,
            )
            .unwrap(),
    );

    let body = serialize_map(&map).unwrap();
    let loaded = parse_map(&body).unwrap();
    assert_eq!(loaded.tokens.len(), 1);
    assert_eq!(loaded.tokens[0].character, Some(character.id));
    assert_eq!(loaded.tokens[0].label, "Rowan");
}

#[test]
fn deleting_a_character_reports_notes_and_tokens_without_rewriting_them() {
    let (_directory, campaign) = campaign("delete");
    let characters = CharacterStore::new(&campaign);
    let character = characters.create("Rowan").expect("the character");

    std::fs::create_dir_all(campaign.join("notes")).unwrap();
    let note_path = campaign.join("notes/Rowan.md");
    let note_body = "---\ncharacters:\n  - Rowan\n---\n\n# Rowan\n\nSee [[character:Rowan]].\n";
    std::fs::write(&note_path, note_body).unwrap();

    let mut map = MapDocument::new("Keep", GridSpec::new(70, 700, 700));
    let token_id = uuid::Uuid::new_v4();
    map.tokens.push(
        characters
            .token_for(
                character.id,
                token_id,
                Point::new(70.0, 70.0),
                TokenSize::ONE,
            )
            .unwrap(),
    );
    std::fs::write(
        campaign.join("maps/Keep.png.planeweaver.json"),
        serialize_map(&map).unwrap(),
    )
    .unwrap();

    let report = characters.delete(character.id).expect("the delete");
    assert!(report.has_dangling());
    assert!(report
        .notes
        .iter()
        .any(|reference| reference.path == note_path));
    assert!(report
        .tokens
        .iter()
        .any(|reference| reference.token == token_id && !reference.published));
    assert!(
        characters.load(character.id).is_err(),
        "the character is gone"
    );
    assert_eq!(
        std::fs::read_to_string(&note_path).unwrap(),
        note_body,
        "the note is reported, never rewritten"
    );
    let session = std::fs::read_to_string(campaign.join("maps/Keep.png.planeweaver.json")).unwrap();
    assert!(
        session.contains(&character.id.to_string()),
        "the session is reported, never rewritten"
    );
}

#[test]
fn renaming_a_character_reports_notes_that_use_the_old_name() {
    let (_directory, campaign) = campaign("rename");
    let characters = CharacterStore::new(&campaign);
    let character = characters.create("Rowan").expect("the character");

    std::fs::create_dir_all(campaign.join("notes")).unwrap();
    let note_path = campaign.join("notes/Rowan.md");
    let note_body = "# Rowan\n\nSee [[character:Rowan]].\n";
    std::fs::write(&note_path, note_body).unwrap();

    let report = characters
        .rename(character.id, "Rowan the Grey")
        .expect("the rename");
    assert!(report.has_dangling(), "the note still uses the old name");
    assert_eq!(report.notes.len(), 1);
    assert_eq!(report.name, "Rowan the Grey");
    assert_eq!(
        characters.load(character.id).unwrap().name,
        "Rowan the Grey"
    );
    assert_eq!(
        std::fs::read_to_string(&note_path).unwrap(),
        note_body,
        "the note is not rewritten"
    );
}

#[test]
fn a_vault_is_imported_with_its_links_attachments_and_unknown_frontmatter() {
    let directory = TempDir::new("vault");
    let vault = directory.path().join("Vault");
    let campaign = directory.path().join("Campaign");
    std::fs::create_dir_all(&campaign).unwrap();

    std::fs::create_dir_all(vault.join(".obsidian")).unwrap();
    std::fs::write(vault.join(".obsidian/workspace.json"), b"{}").unwrap();
    std::fs::create_dir_all(vault.join("assets")).unwrap();
    std::fs::create_dir_all(vault.join("sub")).unwrap();
    std::fs::write(vault.join("pic.png"), b"picture").unwrap();
    std::fs::write(vault.join("assets/map.png"), b"map").unwrap();
    std::fs::write(vault.join("sub/sub-pic.png"), b"sub picture").unwrap();
    std::fs::write(vault.join("unused.png"), b"nobody uses me").unwrap();
    std::fs::write(vault.join("board.canvas"), b"{}").unwrap();

    std::fs::write(
        vault.join("Keep.md"),
        "---\n\
         aliases: [The Keep]\n\
         custom:\n  nested: true\n---\n\n\
         # Keep\n\n\
         The hall is [[Hall|the hall]] and [[Hall#The stair]].\n\
         ![[pic.png]]\n\
         ![](assets/map.png)\n",
    )
    .unwrap();
    std::fs::write(
        vault.join("Hall.md"),
        "# Hall\n\n## The stair\n\nBack to [[Keep]].\n",
    )
    .unwrap();
    std::fs::write(vault.join("sub/Deep.md"), "# Deep\n\n![[sub-pic.png]]\n").unwrap();

    let report = import_vault(&vault, &campaign).expect("the vault imports");
    assert_eq!(report.copied_note_count(), 3, "{report:#?}");
    assert_eq!(report.copied_attachment_count(), 3, "{report:#?}");
    assert!(report.unresolved.is_empty(), "{:?}", report.unresolved);
    assert!(
        report
            .ignored
            .iter()
            .any(|entry| entry.reason.contains("Obsidian Canvas")),
        "canvas is reported, not half-supported"
    );
    assert!(
        report
            .ignored
            .iter()
            .any(|entry| entry.reason.contains("Obsidian or repository state")),
        ".obsidian is reported"
    );
    assert!(
        report
            .ignored
            .iter()
            .any(|entry| entry.source.ends_with("unused.png")),
        "an unreferenced attachment is not imported"
    );
    assert!(!campaign.join("notes/unused.png").is_file());
    assert!(!campaign.join("notes/board.canvas").is_file());
    assert!(campaign.join("notes/sub/sub-pic.png").is_file());

    let imported = std::fs::read_to_string(campaign.join("notes/Keep.md")).unwrap();
    assert!(imported.contains("custom:"));
    assert!(imported.contains("nested: true"));
    assert!(
        imported.contains("id:"),
        "an imported note is given a stable id"
    );

    let store = NoteStore::new(&campaign);
    let index = store.index();
    assert!(index.errors.is_empty(), "{:?}", index.errors);
    assert!(index.unresolved.is_empty(), "{:?}", index.unresolved);
    assert_eq!(index.notes.len(), 3);

    let keep = index
        .notes
        .iter()
        .find(|entry| entry.note.title == "Keep")
        .expect("Keep");
    assert!(keep.links.iter().any(|link| {
        link.target == "Hall" && link.alias.as_deref() == Some("the hall") && link.is_resolved()
    }));
    assert!(keep.links.iter().any(|link| {
        link.target == "Hall" && link.heading.as_deref() == Some("The stair") && link.is_resolved()
    }));
    assert!(keep
        .links
        .iter()
        .any(|link| { link.kind == LinkKind::Attachment && link.embed && link.is_resolved() }));
    assert!(keep.links.iter().any(|link| {
        link.target == "assets/map.png" && link.kind == LinkKind::Attachment && link.is_resolved()
    }));

    let hall = index
        .notes
        .iter()
        .find(|entry| entry.note.title == "Hall")
        .expect("Hall");
    assert!(index
        .backlinks_of(hall.note.id)
        .iter()
        .any(|entry| entry.note.title == "Keep"));

    // Importing again never overwrites; the second run reports a skip for
    // each existing note.
    let before = std::fs::read_to_string(campaign.join("notes/Keep.md")).unwrap();
    let second = import_vault(&vault, &campaign).expect("the second import");
    assert!(
        second
            .outcomes
            .iter()
            .filter(|outcome| matches!(outcome.status, VaultImportStatus::Skipped { .. }))
            .count()
            >= 3
    );
    assert_eq!(
        std::fs::read_to_string(campaign.join("notes/Keep.md")).unwrap(),
        before
    );
    assert!(!second.outcomes.iter().any(|outcome| matches!(
        &outcome.status,
        VaultImportStatus::Copied {
            kind: VaultFileKind::Note,
            ..
        }
    )));
    assert_eq!(note_id(&store, "Keep.md"), keep.note.id);
}

#[test]
fn an_unresolved_heading_is_reported_without_dropping_the_link() {
    let (_directory, campaign) = campaign("heading");
    std::fs::create_dir_all(campaign.join("notes")).unwrap();
    std::fs::write(campaign.join("notes/A.md"), "# A\n\n[[B#Gone|there]].\n").unwrap();
    std::fs::write(campaign.join("notes/B.md"), "# B\n\n## Present\n").unwrap();

    let index = NoteStore::new(&campaign).index();
    let a = index
        .notes
        .iter()
        .find(|entry| entry.note.title == "A")
        .unwrap();
    let link = a.links.iter().find(|link| link.target == "B").unwrap();
    assert!(matches!(link.resolved, Some(ResolvedLink::Note { .. })));
    assert!(link.problem.as_deref().unwrap().contains("Gone"));
    assert!(index
        .unresolved
        .iter()
        .any(|unresolved| unresolved.target == "B" && unresolved.reason.contains("Gone")));
}
