//! Map documents: the thing a projection actually shows.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::fog::{recommended_resolution, FogGrid};
use crate::grid::{Cell, GridSpec};
use crate::hlc::Hlc;
use crate::player_view::PlayerView;
use crate::token::Token;

/// A content-addressed reference to a binary asset (image, audio).
///
/// Assets are immutable and identified by the hash of their bytes, so two
/// clients that hold "the same" asset do not need to transfer it twice and a
/// conflict over an asset is impossible by construction.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AssetRef(String);

impl AssetRef {
    pub fn new(hash: impl Into<String>) -> Self {
        Self(hash.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The version of a document, used for sync and conflict detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revision {
    /// Hybrid logical timestamp of the last change.
    pub hlc: Hlc,
    /// Monotonic counter, bumped on every local change.
    pub counter: u64,
}

impl Default for Revision {
    fn default() -> Self {
        Self {
            hlc: Hlc::ZERO,
            counter: 0,
        }
    }
}

/// What a layer draws.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum LayerKind {
    /// The map image itself.
    MapImage { asset: AssetRef },
    /// A fog overlay drawn on top of the map image.
    FogOverlay,
    /// A free-standing image (a handout, an overlay).
    Overlay { asset: AssetRef },
}

/// One drawable layer of a map.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Layer {
    pub id: Uuid,
    pub name: String,
    pub kind: LayerKind,
    pub opacity: f32,
    pub visible: bool,
    /// Version of this layer, used to merge concurrent edits.
    pub revision: Revision,
}

impl Layer {
    pub fn new(id: Uuid, name: impl Into<String>, kind: LayerKind) -> Self {
        Self {
            id,
            name: name.into(),
            kind,
            opacity: 1.0,
            visible: true,
            revision: Revision::default(),
        }
    }
}

/// A light source that brightens the map around it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LightSource {
    pub id: Uuid,
    /// Centre in map-image pixels.
    pub position: crate::Point,
    /// Radius in map-image pixels.
    pub radius: f32,
    /// Linear RGB, 0.0 - 1.0.
    pub color: [f32; 3],
    /// Version of this light, used to merge concurrent edits.
    pub revision: Revision,
}

impl LightSource {
    pub fn new(id: Uuid, position: crate::Point, radius: f32, color: [f32; 3]) -> Self {
        Self {
            id,
            position,
            radius,
            color,
            revision: Revision::default(),
        }
    }
}

/// An area of the map that plays an ambient sound.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AmbienceRegion {
    pub id: Uuid,
    /// The cell this ambience covers.
    pub cell: Cell,
    pub audio: AssetRef,
    pub looping: bool,
    /// Version of this region, used to merge concurrent edits.
    pub revision: Revision,
}

/// Anything in a map document that carries its own id and revision, and can
/// therefore be merged item by item.
pub trait Revisable {
    fn id(&self) -> Uuid;
    fn revision(&self) -> Revision;
}

impl Revisable for Layer {
    fn id(&self) -> Uuid {
        self.id
    }
    fn revision(&self) -> Revision {
        self.revision
    }
}

impl Revisable for LightSource {
    fn id(&self) -> Uuid {
        self.id
    }
    fn revision(&self) -> Revision {
        self.revision
    }
}

impl Revisable for AmbienceRegion {
    fn id(&self) -> Uuid {
        self.id
    }
    fn revision(&self) -> Revision {
        self.revision
    }
}

/// What the DM published for the players to see.
///
/// The published fog is a **snapshot** of the working grid: which cells
/// were revealed at the moment of publishing. It is a snapshot rather than
/// a second mergeable grid because the players' view is not something
/// anybody edits — it is what the DM published — and a snapshot cannot
/// drift away from what was published the way a live grid would.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedFog {
    /// The revision the working grid was at when this was published.
    pub revision: Revision,
    /// The revealed cells, one bit per cell, in the grid's own row order.
    ///
    /// A bit per cell rather than the full state: the published view only
    /// needs to know what is revealed, and a bit keeps the snapshot small
    /// enough to send with a revision.
    pub revealed: Vec<u8>,
    /// The grid's shape when it was published.
    pub columns: u32,
    pub rows: u32,
}

impl PublishedFog {
    /// Take a snapshot of a grid's revealed cells.
    pub fn snapshot(grid: &FogGrid, revision: Revision) -> Self {
        Self {
            revision,
            revealed: grid.revealed_bits(),
            columns: grid.columns(),
            rows: grid.rows(),
        }
    }

    /// Whether a cell was revealed in the published fog.
    pub fn is_revealed(&self, cell: Cell) -> bool {
        if cell.x >= self.columns || cell.y >= self.rows {
            return false;
        }
        let index = cell.y as usize * self.columns as usize + cell.x as usize;
        self.revealed
            .get(index / 8)
            .map(|byte| byte & (1 << (index % 8)) != 0)
            .unwrap_or(false)
    }

    /// Whether every cell is revealed, every cell is hidden, or neither.
    ///
    /// A whole-map publish leaves a uniform mask; the player grid can then
    /// be filled in one pass instead of sixteen million cell writes.
    pub fn uniform_visibility(&self) -> Option<bool> {
        let cells = self.columns as usize * self.rows as usize;
        if cells == 0 {
            return None;
        }
        let full_bytes = cells / 8;
        let all_hidden = self.revealed.iter().all(|byte| *byte == 0);
        if all_hidden {
            return Some(false);
        }
        let full_visible = self.revealed[..full_bytes.min(self.revealed.len())]
            .iter()
            .all(|byte| *byte == 0xFF);
        let remainder = cells % 8;
        let tail_visible = if remainder == 0 {
            true
        } else {
            self.revealed
                .get(full_bytes)
                .is_some_and(|byte| byte & ((1u8 << remainder) - 1) == (1u8 << remainder) - 1)
        };
        (full_visible && tail_visible).then_some(true)
    }

    /// How many cells the published fog reveals.
    pub fn revealed_count(&self) -> usize {
        self.revealed
            .iter()
            .map(|byte| byte.count_ones() as usize)
            .sum()
    }
}

/// A complete map, as the DM authored it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MapDocument {
    pub id: Uuid,
    pub name: String,
    /// Grid geometry of this map.
    pub grid: GridSpec,
    /// Fog of war state.
    ///
    /// The fog has **its own resolution**, independent of the gameplay grid.
    /// That matters for two reasons: the existing Dungeon Revealer draws
    /// fog with a brush of 1-300 pixels and smooth edges, which a
    /// gameplay-square grid cannot represent; and the fog is the data that
    /// has to merge between devices, which wants a resolution fine enough to
    /// be honest about what was revealed.
    pub fog: FogGrid,
    /// Where the players' window looks, if the DM has moved it.
    ///
    /// The players' view is stored with the map, like the fog's resolution:
    /// it is a property of this map, not of the DM's camera, and it survives
    /// a save and a load. `None` means a document written before the view
    /// existed, or a map whose view has never been set; both resolve to a
    /// fit, upright view through [`MapDocument::player_view`].
    ///
    /// It is deliberately separate from [`crate::projection::Camera`]. The
    /// DM's pan and zoom are local view state; this is what the players see,
    /// so the two never fight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_view: Option<PlayerView>,
    pub layers: Vec<Layer>,
    pub tokens: Vec<Token>,
    pub lights: Vec<LightSource>,
    pub ambience: Vec<AmbienceRegion>,
    /// How this map draws a ping: its stroke width and colour.
    ///
    /// The ping itself is transient and never saved; its appearance is a map
    /// property, so every window that shows the map draws the same ring.
    #[serde(default)]
    pub ping: crate::ping::PingStyle,
    /// Version of this document.
    pub revision: Revision,
    /// The revision of the fog as last published to players.
    ///
    /// The existing application keeps two fog images: a working copy the DM
    /// paints on and a published copy the players see.
    ///
    /// Here the fog is **one grid**, and the published copy is a
    /// **snapshot** of it: the visibility of every cell at the moment of
    /// publishing, and the revision it was published at.
    ///
    /// A snapshot rather than a second grid, for two reasons. A second
    /// mergeable grid would have to be merged too, and its cells would
    /// carry timestamps that mean something different from the working
    /// copy's; and the players' view does not need to be mergeable — it is
    /// what the DM published, not something the players edit.
    ///
    /// It matters only when a remote player view is connected; locally the
    /// player window reads the same grid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_fog: Option<PublishedFog>,
    /// The tokens as they were at the last publish.
    ///
    /// Tokens are part of the players' picture, so they need the same
    /// working/published split as the fog: a token the DM drags is not
    /// shown on the projector until the next publish. This is a snapshot
    /// rather than a second editable list for the same reason the fog's is
    /// a snapshot: it records what the players saw, not another thing to
    /// merge.
    ///
    /// `None` means a session written before this snapshot existed, or a
    /// map that has never been published. The application treats that as
    /// "publish the working tokens once at startup", which is what it did
    /// before the snapshot was stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_tokens: Option<Vec<Token>>,
}

impl MapDocument {
    /// A copy that can be serialised on a background thread.
    ///
    /// It carries no undo history and no dirty regions - neither is written
    /// to the session - so this clone is proportional to the document, not
    /// to how long the DM has been painting. The worker owns it; the UI
    /// keeps editing the real document.
    pub fn snapshot_for_save(&self) -> Self {
        Self {
            id: self.id,
            name: self.name.clone(),
            grid: self.grid.clone(),
            fog: self.fog.snapshot_for_save(),
            player_view: self.player_view.map(PlayerView::clamped),
            layers: self.layers.clone(),
            tokens: self.tokens.clone(),
            lights: self.lights.clone(),
            ambience: self.ambience.clone(),
            ping: self.ping,
            revision: self.revision,
            published_fog: self.published_fog.clone(),
            published_tokens: self.published_tokens.clone(),
        }
    }

    /// A new, fully hidden map.
    ///
    /// The fog starts at the **recommended fog resolution** for the map's
    /// pixel size, which is the same resolution the existing Dungeon
    /// Revealer uses for its fog canvas: the map at its natural size,
    /// scaled down so its long side is at most [`crate::fog::MAX_FOG_TEXELS`]
    /// texels.
    ///
    /// The resolution is then a property of the map, and changing it is a
    /// migration rather than a re-import. See
    /// [`MapDocument::set_fog_resolution`].
    pub fn new(name: impl Into<String>, grid: GridSpec) -> Self {
        let (fog_columns, fog_rows) = recommended_resolution(grid.map_width, grid.map_height);
        let fog = FogGrid::new(fog_columns, fog_rows);
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            grid,
            fog,
            player_view: None,
            layers: Vec::new(),
            tokens: Vec::new(),
            lights: Vec::new(),
            ambience: Vec::new(),
            ping: crate::ping::PingStyle::default(),
            revision: Revision::default(),
            published_fog: None,
            published_tokens: None,
        }
    }

    /// Record a local change, made at the given timestamp.
    ///
    /// The revision is what the sync layer sends and what the conflict
    /// resolution compares, so every edit has to bump it.
    pub fn touch(&mut self, at: Hlc) {
        self.revision = Revision {
            hlc: at,
            counter: self.revision.counter + 1,
        };
    }

    /// Publish the current fog for the players to see.
    ///
    /// This is the existing application's "publish to players": the fog as
    /// it is now becomes what the players see, and the working copy stays
    /// editable. The published view is a **snapshot**, so painting after a
    /// publish does not change what the players are looking at until the
    /// next publish — which is what the existing application does with its
    /// two fog images.
    ///
    /// Publishing is not an edit of the document: it does not change the
    /// fog, so it does not move the document's revision. The revision it
    /// records is the one the fog is at.
    pub fn publish_fog(&mut self) {
        let revision = self.revision;
        self.published_fog = Some(PublishedFog::snapshot(&self.fog, revision));
    }

    /// The published fog, if it has been published.
    pub fn published_fog(&self) -> Option<&PublishedFog> {
        self.published_fog.as_ref()
    }

    /// Publish the current tokens for the players to see.
    ///
    /// Like [`MapDocument::publish_fog`], this is not an edit: it snapshots
    /// what the players should see now and leaves the working tokens
    /// editable.
    pub fn publish_tokens(&mut self) {
        self.published_tokens = Some(self.tokens.clone());
    }

    /// The tokens as last published, if they have been published.
    pub fn published_tokens(&self) -> Option<&[Token]> {
        self.published_tokens.as_deref()
    }

    /// Give the fog a different resolution, **migrating** the existing fog.
    ///
    /// The fog is *not* tied to the gameplay grid: a map with 70-pixel
    /// squares may want its fog at a much finer resolution so that a brush
    /// stroke has a believable edge.
    ///
    /// The existing fog is resampled rather than dropped or cropped, so
    /// changing the resolution is a **migration**, not a re-import. That is
    /// why the resolution is stored with the map instead of being derived:
    /// a later release can raise the recommended resolution and every
    /// existing campaign can be brought up to it, even though the original
    /// raster mask is long gone.
    ///
    /// The migration is lossy at the edges, to within one cell.
    pub fn set_fog_resolution(&mut self, columns: u32, rows: u32) {
        if self.fog.columns() != columns || self.fog.rows() != rows {
            self.fog = self.fog.resample(columns, rows);
            // The migration changed every cell, so the renderer's texture
            // has to be rebuilt whole.
            self.fog.mark_all_changed();
        }
    }

    /// The fog resolution, as (columns, rows).
    ///
    /// This is a property of the map, stored with it. It is not derived
    /// from the gameplay grid, and it is not re-derived from the map's
    /// pixel size when the map is loaded.
    pub fn fog_resolution(&self) -> (u32, u32) {
        (self.fog.columns(), self.fog.rows())
    }

    /// Where the players' window looks on this map.
    ///
    /// A document saved before the players' view was stored has no value;
    /// it reads as the fit, upright view for this map, which is the same
    /// picture the players had before the DM moved their frame. Values that
    /// reached the document without going through [`PlayerView::new`] are
    /// clamped here as well, so a hand-edited session cannot escape the
    /// zoom range.
    pub fn player_view(&self) -> PlayerView {
        self.player_view
            .map(PlayerView::clamped)
            .unwrap_or_else(|| PlayerView::fit(self.size()))
    }

    /// Store where the players' window looks.
    ///
    /// The view is clamped before it is stored and is saved with the map.
    /// This is the only place the DM's tool writes the players' framing;
    /// their own camera is never involved. The caller records the revision
    /// the way it records any other local change.
    pub fn set_player_view(&mut self, view: PlayerView) {
        self.player_view = Some(view.clamped());
    }

    /// The size of the map image in pixels.
    pub fn size(&self) -> (f32, f32) {
        (self.grid.map_width as f32, self.grid.map_height as f32)
    }

    /// Find a layer by id.
    pub fn layer(&self, id: Uuid) -> Option<&Layer> {
        self.layers.iter().find(|layer| layer.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_map_has_a_fog_at_the_recommended_resolution() {
        let grid = GridSpec::new(70, 700, 700);
        let map = MapDocument::new("Test", grid);
        // A 700-pixel map is used at its natural size, like the existing
        // application's fog canvas.
        assert_eq!(map.fog.columns(), 700);
        assert_eq!(map.fog.rows(), 700);
        assert_eq!(map.fog.visible_count(), 0);
    }

    #[test]
    fn a_large_map_gets_a_capped_fog_resolution() {
        let map = MapDocument::new("Big", GridSpec::new(35, 7000, 7000));
        assert_eq!(map.fog_resolution(), (4096, 4096));
    }

    #[test]
    fn the_fog_resolution_is_independent_of_the_gameplay_grid() {
        let mut map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        map.fog
            .reveal(crate::grid::Cell::new(1, 1), Hlc::new(10, 0, [0; 16]));

        // Changing the gameplay grid must not disturb the fog.
        map.grid = GridSpec::new(35, 700, 700);
        assert_eq!(map.fog.columns(), 700);
        assert_eq!(map.fog.visible_count(), 1);

        // Giving the fog a different resolution is a separate decision, and
        // it migrates rather than drops the existing fog. Coarsening is
        // lossy at the edges: a single revealed cell is a small enough
        // fraction of a coarse cell to be lost.
        map.set_fog_resolution(80, 80);
        assert_eq!(map.fog_resolution(), (80, 80));
    }

    #[test]
    fn publishing_snapshots_the_fog_the_players_see() {
        let mut map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        let at = Hlc::new(1, 0, [0; 16]);
        map.fog.reveal(crate::grid::Cell::new(10, 10), at);
        map.fog.reveal(crate::grid::Cell::new(20, 20), at);
        map.touch(at);

        map.publish_fog();
        let published = map.published_fog().expect("published");
        assert_eq!(published.columns, 700);
        assert_eq!(published.rows, 700);
        assert_eq!(published.revealed_count(), 2);
        assert!(published.is_revealed(crate::grid::Cell::new(10, 10)));
        assert!(!published.is_revealed(crate::grid::Cell::new(30, 30)));
    }

    #[test]
    fn painting_after_a_publish_does_not_change_what_the_players_see() {
        // The existing application keeps two fog images for this reason:
        // the DM can paint without the players seeing it.
        let mut map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        let at = Hlc::new(1, 0, [0; 16]);
        map.fog.reveal(crate::grid::Cell::new(10, 10), at);
        map.publish_fog();

        map.fog.reveal(crate::grid::Cell::new(20, 20), at);
        map.fog.reveal(crate::grid::Cell::new(30, 30), at);

        let published = map.published_fog().expect("published");
        assert_eq!(published.revealed_count(), 1);
        assert!(!published.is_revealed(crate::grid::Cell::new(20, 20)));
    }

    #[test]
    fn publishing_does_not_move_the_documents_revision() {
        // Publishing is not an edit of the fog: it does not change the
        // fog, so it does not move the revision, so it is not something
        // the sync layer has to carry.
        let mut map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        let before = map.revision;
        map.publish_fog();
        assert_eq!(map.revision, before);
    }

    #[test]
    fn a_migration_marks_the_whole_grid_changed() {
        // A migration replaces every cell, so the renderer's texture has
        // to be rebuilt whole rather than in the region that changed.
        let mut map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        map.fog.clear_dirty();
        map.set_fog_resolution(350, 350);
        let region = map
            .fog
            .dirty_region()
            .expect("a migration changes every cell");
        assert_eq!(region.cell_count(), 350 * 350);
    }

    #[test]
    fn changing_the_fog_resolution_migrates_the_existing_fog() {
        let mut map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        // Reveal a quarter of the map.
        for x in 0..350 {
            for y in 0..350 {
                map.fog
                    .reveal(crate::grid::Cell::new(x, y), Hlc::new(10, 0, [0; 16]));
            }
        }
        assert_eq!(map.fog.visible_count(), 350 * 350);

        // Migrate to half the resolution. The *area* that is revealed is
        // preserved; the cell count falls because the cells are twice as
        // wide, which is the whole point of the migration.
        map.set_fog_resolution(350, 350);
        assert_eq!(map.fog_resolution(), (350, 350));
        let revealed = map.fog.visible_count();
        let expected = 175 * 175;
        assert!(
            revealed.abs_diff(expected) < expected / 20,
            "expected about {expected} revealed cells, got {revealed}"
        );

        // And migrating back up restores the area.
        map.set_fog_resolution(700, 700);
        assert_eq!(map.fog.visible_count(), 350 * 350);
    }

    #[test]
    fn publishing_snapshots_the_tokens_the_players_see() {
        let mut map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        map.tokens.push(Token::new(
            Uuid::new_v4(),
            crate::Point::new(100.0, 100.0),
            crate::token::TokenSize::ONE,
        ));
        map.publish_tokens();
        assert_eq!(map.published_tokens().expect("published").len(), 1);

        // Moving the working token afterwards does not move the snapshot;
        // that is the same rule as the fog's.
        map.tokens[0].position = crate::Point::new(200.0, 200.0);
        assert_eq!(
            map.published_tokens().expect("published")[0].position,
            crate::Point::new(100.0, 100.0)
        );
    }

    #[test]
    fn a_document_written_before_the_published_tokens_existed_still_parses() {
        // The session format must stay tolerant: an old file has no
        // `published_tokens` at all, and a newer tool that does not know
        // the field must ignore it.
        let map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        let mut body = serde_json::to_value(&map).expect("a document");
        body.as_object_mut()
            .expect("an object")
            .remove("published_tokens");
        let parsed: MapDocument = serde_json::from_value(body).expect("an older session");
        assert_eq!(parsed.published_tokens, None);
    }

    #[test]
    fn the_players_view_survives_a_save_and_a_load() {
        // The players' view is document state, like the fog's resolution:
        // it is written with the map and comes back unchanged.
        let mut map = MapDocument::new("Test", GridSpec::new(70, 700, 500));
        let view = PlayerView::new(crate::Point::new(123.0, 246.0), 4.5, 90.0);
        map.set_player_view(view);

        let text = serde_json::to_string(&map).expect("a saved map");
        let restored: MapDocument = serde_json::from_str(&text).expect("a loaded map");
        assert_eq!(restored.player_view(), view);
    }

    #[test]
    fn a_map_without_a_players_view_reads_as_fit_and_upright() {
        // A session written before the players' view existed has no field.
        // It must open, and it must show the whole map, upright — the
        // picture the players had before the DM moved their frame.
        let map = MapDocument::new("Test", GridSpec::new(70, 700, 500));
        let mut body = serde_json::to_value(&map).expect("a document");
        body.as_object_mut()
            .expect("an object")
            .remove("player_view");
        let parsed: MapDocument = serde_json::from_value(body).expect("an older session");

        assert_eq!(parsed.player_view, None);
        let view = parsed.player_view();
        assert_eq!(view.center, crate::Point::new(350.0, 250.0));
        assert_eq!(view.scale, 1.0);
        assert_eq!(view.rotation, 0.0);
    }

    #[test]
    fn a_stored_players_view_is_clamped_when_read_and_written() {
        // A hand-edited or older session cannot put the players' camera
        // outside the model's ranges, and the setter does not store one
        // either.
        let mut map = MapDocument::new("Test", GridSpec::new(70, 700, 500));
        map.player_view = Some(PlayerView {
            center: crate::Point::new(10.0, 20.0),
            scale: 100.0,
            rotation: -90.0,
        });

        let view = map.player_view();
        assert_eq!(view.scale, 20.0);
        assert_eq!(view.rotation, 270.0);

        map.set_player_view(PlayerView {
            center: crate::Point::new(10.0, 20.0),
            scale: 0.25,
            rotation: 400.0,
        });
        let stored = map.player_view;
        assert_eq!(
            stored,
            Some(PlayerView::new(crate::Point::new(10.0, 20.0), 1.0, 40.0))
        );
    }
}
