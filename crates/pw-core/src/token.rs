//! Tokens: the movable markers placed on a map.
//!
//! The model here is the one the original Dungeon Revealer gives a DM to
//! set, and no more: a position, a size in grid cells, a rotation, a token
//! colour, a label and its own colour, a "position locked" flag, "visible
//! to players", "movable by players", an optional image and an optional
//! linked note. The original has no hit points, no conditions and no
//! per-token z-order, so neither does this: tokens share one layer and are
//! drawn in creation order.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The default token colour, for a session that predates the field.
fn default_token_color() -> TokenColor {
    TokenColor::RED
}

/// The default label colour, for a session that predates the field.
fn default_label_color() -> TokenColor {
    TokenColor::LIGHT
}

use crate::grid::GridSpec;
use crate::map::{AssetRef, Revisable, Revision};
use crate::Point;

/// The opacity a token the players may not see is drawn at in the DM's own
/// view.
///
/// The original draws a hidden token at half opacity on the DM's screen
/// (`map-view.tsx`: `opacity={values.isVisibleForPlayers ? 1 : 0.5}`), so the
/// DM can tell at a glance which tokens the players are not being shown,
/// and does not draw it at all in a player view.
pub const HIDDEN_TOKEN_OPACITY: f32 = 0.5;

/// The fraction of a grid cell a token's diameter fills.
///
/// The original's size presets set `radius = columnWidth / 2 * value * 0.9`,
/// so a `1x` token is 90% of a cell across and two neighbours do not touch.
///
/// Every size, preset or free, resolves through this one factor.
pub const TOKEN_CELL_FILL: f32 = 0.9;

/// Where a token snaps when it is placed or dragged.
///
/// Cell centres are the original application's behaviour and the default:
/// a token sits in the middle of a square. A grid vertex puts it on the
/// corner where the grid lines cross, which is useful for a map whose
/// figures straddle four squares.
///
/// The choice is not stored in the document: a token's position is a
/// map-image point either way, so a session written before this option
/// existed loads exactly where it was saved.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TokenSnap {
    /// The middle of the cell under the pointer.
    #[default]
    CellCentre,
    /// The nearest corner of the cell under the pointer.
    GridVertex,
}

impl TokenSnap {
    /// Both choices, in the order the Tokens panel shows them.
    pub const ALL: [Self; 2] = [Self::CellCentre, Self::GridVertex];

    /// The word the Tokens panel uses for this choice.
    pub fn label(self) -> &'static str {
        match self {
            Self::CellCentre => "Cell centres",
            Self::GridVertex => "Grid vertices",
        }
    }

    /// Snap a map-image point to this mode's place on the grid.
    ///
    /// A point outside the grid is left alone: there is no cell or vertex to
    /// snap it to.
    pub fn snap(self, point: Point, grid: &GridSpec) -> Point {
        match self {
            Self::CellCentre => grid
                .cell_at(point)
                .map(|cell| grid.cell_center(cell))
                .unwrap_or(point),
            Self::GridVertex => grid.nearest_vertex(point).unwrap_or(point),
        }
    }
}

/// A token's diameter, measured in grid cells.
///
/// Cells rather than pixels, because a token's size is a statement about
/// the grid: `1x` means one cell on every map, and it keeps meaning that
/// when the map's cell size changes. [`TokenSize::from_pixels`] converts a
/// pixel measurement, which is what the original's free-size control is.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct TokenSize {
    /// The diameter, in grid cells, before [`TOKEN_CELL_FILL`] is applied.
    pub cells: f32,
}

impl TokenSize {
    /// A quarter of a cell: the original's `0.25x` preset.
    pub const QUARTER: Self = Self::from_cells(0.25);
    /// Half a cell: the original's `0.5x` preset.
    pub const HALF: Self = Self::from_cells(0.5);
    /// One cell: the original's `1x` preset.
    pub const ONE: Self = Self::from_cells(1.0);
    /// Two cells: the original's `2x` preset.
    pub const TWO: Self = Self::from_cells(2.0);
    /// Three cells: the original's `3x` preset.
    pub const THREE: Self = Self::from_cells(3.0);

    /// The five presets, in the order the original shows them.
    pub const PRESETS: [Self; 5] = [Self::QUARTER, Self::HALF, Self::ONE, Self::TWO, Self::THREE];

    /// A free size, in grid cells.
    ///
    /// Negative sizes are clamped to zero rather than rejected: a token
    /// with a zero size is invisible, which is a drawing problem, while a
    /// panicking constructor is a session that will not open.
    pub const fn from_cells(cells: f32) -> Self {
        Self {
            cells: if cells > 0.0 { cells } else { 0.0 },
        }
    }

    /// A size measured in map-image pixels, converted to cells.
    ///
    /// This is what a free-size control in pixels resolves to: the same
    /// [`TokenSize`] a preset produces, so the rest of the model only ever
    /// deals with cells.
    pub fn from_pixels(pixels: f32, grid: &GridSpec) -> Self {
        let cell = grid.square_size as f32;
        if cell <= 0.0 {
            return Self::from_cells(0.0);
        }
        Self::from_cells(pixels / (cell * TOKEN_CELL_FILL))
    }

    /// The diameter this size gives on a grid, in map-image pixels.
    pub fn diameter(&self, grid: &GridSpec) -> f32 {
        self.cells * grid.square_size as f32 * TOKEN_CELL_FILL
    }
}

impl Default for TokenSize {
    fn default() -> Self {
        Self::ONE
    }
}

/// An sRGB colour, eight bits per channel.
///
/// The original stores its colours as CSS strings (`"red"`, `"#ff8800"`).
/// The model keeps the resolved channels instead, so a backend never has to
/// parse a colour to draw one, and a malformed string cannot reach the
/// renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl TokenColor {
    pub const BLACK: Self = Self::new(0, 0, 0);
    pub const WHITE: Self = Self::new(255, 255, 255);
    /// The original's default token colour (`server/maps.ts`: `"red"`).
    pub const RED: Self = Self::new(255, 0, 0);
    /// The default label colour: the light grey the label's halo treatment
    /// was built around, so the glyphs read on the players' black fog.
    pub const LIGHT: Self = Self::new(242, 242, 242);

    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

/// Who is looking at the map.
///
/// The DM and the players differ in two ways the model owns: the players do
/// not see a token that is not visible to them, and a token can be locked
/// against the DM while still being movable by the players, or the other
/// way round. Every decision that depends on the audience is made here, in
/// the model, so the viewer and every backend agree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenViewer {
    /// The DM's own screen: every token, hidden ones dimmed.
    DungeonMaster,
    /// A player-facing screen: only the tokens the players may see.
    Player,
}

/// What a token represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TokenKind {
    /// A player or NPC the DM can move around.
    Creature,
    /// A marker with no image, only a label.
    Marker,
    /// A point of interest.
    Annotation,
}

/// A token on the map.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Token {
    pub id: Uuid,
    pub kind: TokenKind,
    /// Position in map-image pixels.
    pub position: Point,
    /// The token's diameter, in grid cells.
    pub size: TokenSize,
    /// Rotation in degrees, clockwise on screen, in `[0, 360)`.
    ///
    /// A session written before the field existed has no rotation, so the
    /// default is zero: the token it stored was drawn upright.
    #[serde(default)]
    pub rotation: f32,
    /// The token's own colour: the disc of a token with no image.
    #[serde(default = "default_token_color")]
    pub color: TokenColor,
    /// The token image, if it has one.
    pub image: Option<AssetRef>,
    /// Short label drawn under the token.
    pub label: String,
    /// The label's colour. It is the token's own, not a global one: a DM
    /// puts a label on a token so it can be read against *that* map.
    #[serde(default = "default_label_color")]
    pub label_color: TokenColor,
    /// Whether the token's position is locked.
    ///
    /// A locked token is still selectable — the DM opens its panel and can
    /// unlock it — but it cannot be moved.
    #[serde(default)]
    pub locked: bool,
    /// Whether players can see this token.
    ///
    /// A file written before the token model landed already carried this
    /// flag, so the field is kept as it was stored. A file that omits it
    /// gets the model's own default: the token is the DM's until it is
    /// published to the players.
    #[serde(default)]
    pub visible_to_players: bool,
    /// Whether players can move this token themselves.
    #[serde(default)]
    pub movable_by_players: bool,
    /// The note this token is linked to, if any.
    #[serde(default)]
    pub note: Option<Uuid>,
    /// The character this token represents, if any.
    ///
    /// The link is by character id, not by name: renaming the character
    /// keeps the token attached to it, and deleting the character leaves a
    /// token whose id no longer resolves — which the character library
    /// reports rather than rewriting somebody's session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub character: Option<Uuid>,
    /// Version of this token, used to merge concurrent edits.
    pub revision: Revision,
}

impl Token {
    pub fn new(id: Uuid, position: Point, size: TokenSize) -> Self {
        Self {
            id,
            kind: TokenKind::Creature,
            position,
            size,
            rotation: 0.0,
            color: TokenColor::RED,
            image: None,
            label: String::new(),
            label_color: TokenColor::LIGHT,
            locked: false,
            // The original's defaults: a new token is the DM's own until
            // the DM publishes it to the players.
            visible_to_players: false,
            movable_by_players: false,
            note: None,
            character: None,
            revision: Revision::default(),
        }
    }

    /// The token's diameter on a grid, in map-image pixels.
    pub fn diameter(&self, grid: &GridSpec) -> f32 {
        self.size.diameter(grid)
    }

    /// Half the token's diameter on a grid, in map-image pixels.
    pub fn half_extent(&self, grid: &GridSpec) -> f32 {
        self.diameter(grid) / 2.0
    }

    /// Set the rotation, wrapped into `[0, 360)`.
    ///
    /// Wrapping at the model's edge means a backend can rotate by the value
    /// it is given without normalising it first, and two ways of writing
    /// the same angle (`-90` and `270`) compare equal.
    pub fn set_rotation(&mut self, degrees: f32) {
        if !degrees.is_finite() {
            return;
        }
        let wrapped = degrees % 360.0;
        self.rotation = if wrapped < 0.0 {
            wrapped + 360.0
        } else {
            wrapped
        };
    }

    /// Whether a map-image point is inside the token's footprint.
    ///
    /// The footprint is the rotated square of the token's diameter, so a
    /// rotated token is hit where it is drawn, not in its unrotated box.
    /// Locked and hidden tokens are still hit: selection is not movement,
    /// and the DM must be able to select a token they cannot see.
    pub fn contains(&self, point: Point, grid: &GridSpec) -> bool {
        let half = self.half_extent(grid);
        if half <= 0.0 {
            return false;
        }
        let dx = point.x - self.position.x;
        let dy = point.y - self.position.y;
        // Rotate the point into the token's own axes: the inverse of the
        // clockwise rotation the renderer applies.
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let x = dx * cos + dy * sin;
        let y = -dx * sin + dy * cos;
        x.abs() <= half && y.abs() <= half
    }

    /// The axis-aligned box the rotated token occupies, in map-image pixels.
    pub fn bounds(&self, grid: &GridSpec) -> (Point, Point) {
        let half = self.half_extent(grid);
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        // A square rotated by θ spans half * (|cos θ| + |sin θ|) on each
        // axis.
        let extent = half * (cos.abs() + sin.abs());
        (
            Point::new(self.position.x - extent, self.position.y - extent),
            Point::new(self.position.x + extent, self.position.y + extent),
        )
    }

    /// Whether this viewer may see the token at all.
    pub fn is_visible_to(&self, viewer: TokenViewer) -> bool {
        self.opacity_for(viewer).is_some()
    }

    /// The opacity the token is drawn at for a viewer, or `None` when the
    /// viewer does not see it at all.
    ///
    /// The DM sees every token, a hidden one at [`HIDDEN_TOKEN_OPACITY`];
    /// a player sees only the visible ones, at full opacity.
    pub fn opacity_for(&self, viewer: TokenViewer) -> Option<f32> {
        match viewer {
            TokenViewer::DungeonMaster => Some(if self.visible_to_players {
                1.0
            } else {
                HIDDEN_TOKEN_OPACITY
            }),
            TokenViewer::Player => self.visible_to_players.then_some(1.0),
        }
    }

    /// Whether this viewer may move the token.
    ///
    /// A locked token is never movable. A player may move only a token that
    /// is visible to them and that the DM allowed them to move; the DM may
    /// move anything unlocked.
    pub fn is_movable(&self, viewer: TokenViewer) -> bool {
        if self.locked {
            return false;
        }
        match viewer {
            TokenViewer::DungeonMaster => true,
            TokenViewer::Player => self.visible_to_players && self.movable_by_players,
        }
    }

    /// Whether this viewer may pick the token up at a point.
    ///
    /// This is the drag hit test: inside the token's **rotated** footprint
    /// and allowed to move it. A locked token is still selectable through
    /// [`Token::contains`], because the DM opens its panel to unlock it;
    /// it just cannot be picked up.
    pub fn can_pick_up(&self, point: Point, grid: &GridSpec, viewer: TokenViewer) -> bool {
        self.contains(point, grid) && self.is_movable(viewer)
    }
}

impl Revisable for Token {
    fn id(&self) -> Uuid {
        self.id
    }
    fn revision(&self) -> Revision {
        self.revision
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> GridSpec {
        GridSpec::new(70, 700, 700)
    }

    fn token() -> Token {
        Token::new(Uuid::nil(), Point::new(100.0, 100.0), TokenSize::ONE)
    }

    #[test]
    fn bounds_are_centred_on_the_position() {
        let token = Token::new(
            Uuid::nil(),
            Point::new(100.0, 100.0),
            TokenSize::from_cells(0.5),
        );
        // Half a cell of 70 pixels, filled to 90%: 31.5 pixels across.
        let (min, max) = token.bounds(&grid());
        assert!((min.x - (100.0 - 15.75)).abs() < 1e-4, "{min:?}");
        assert!((max.x - (100.0 + 15.75)).abs() < 1e-4, "{max:?}");
        assert!((min.y - (100.0 - 15.75)).abs() < 1e-4, "{min:?}");
        assert!((max.y - (100.0 + 15.75)).abs() < 1e-4, "{max:?}");
    }

    #[test]
    fn the_presets_and_a_free_size_resolve_to_the_same_thing() {
        // A preset is just a particular number of cells: `1x` and a free
        // size of one cell are the same value and the same diameter, so the
        // UI never needs a second path for one of them.
        assert_eq!(TokenSize::ONE, TokenSize::from_cells(1.0));
        assert_eq!(TokenSize::HALF, TokenSize::from_cells(0.5));
        assert_eq!(
            TokenSize::from_cells(1.0).diameter(&grid()),
            TokenSize::from_pixels(63.0, &grid()).diameter(&grid())
        );
        // A `1x` token is 90% of a cell across, so neighbours do not touch.
        assert!((TokenSize::ONE.diameter(&grid()) - 63.0).abs() < 1e-4);
        assert!((TokenSize::QUARTER.diameter(&grid()) - 15.75).abs() < 1e-4);
        assert!((TokenSize::THREE.diameter(&grid()) - 189.0).abs() < 1e-4);
    }

    #[test]
    fn a_size_in_cells_keeps_its_meaning_on_another_grid() {
        // Cells, not pixels: the same token is the same fraction of a cell
        // on a map whose squares are twice as large.
        let token = Token::new(Uuid::nil(), Point::new(0.0, 0.0), TokenSize::ONE);
        assert!((token.diameter(&GridSpec::new(70, 700, 700)) - 63.0).abs() < 1e-4);
        assert!((token.diameter(&GridSpec::new(140, 1400, 1400)) - 126.0).abs() < 1e-4);
    }

    #[test]
    fn a_size_cannot_be_negative() {
        assert_eq!(TokenSize::from_cells(-2.0).cells, 0.0);
        assert_eq!(TokenSize::from_pixels(-10.0, &grid()).cells, 0.0);
    }

    #[test]
    fn the_original_defaults_are_kept() {
        let token = token();
        assert_eq!(token.rotation, 0.0);
        assert!(!token.locked);
        assert!(!token.visible_to_players);
        assert!(!token.movable_by_players);
        assert_eq!(token.note, None);
        assert_eq!(token.character, None);
        assert_eq!(token.color, TokenColor::RED);
        assert_eq!(token.label_color, TokenColor::LIGHT);
    }

    #[test]
    fn rotation_wraps_into_a_circle() {
        let mut token = token();
        token.set_rotation(90.0);
        assert_eq!(token.rotation, 90.0);
        token.set_rotation(-90.0);
        assert_eq!(token.rotation, 270.0);
        token.set_rotation(450.0);
        assert_eq!(token.rotation, 90.0);
        // A non-finite angle is ignored rather than turning the token into
        // an invisible NaN.
        token.set_rotation(f32::NAN);
        assert_eq!(token.rotation, 90.0);
    }

    #[test]
    fn hit_testing_follows_the_rotation() {
        let mut token = Token::new(Uuid::nil(), Point::new(0.0, 0.0), TokenSize::ONE);
        let grid = grid();
        let half = token.half_extent(&grid);
        // A point inside the unrotated square, just short of its corner.
        let corner = Point::new(half * 0.9, half * 0.9);
        assert!(token.contains(corner, &grid));

        // Rotated by 45 degrees the square no longer covers that corner:
        // the point is now outside the rotated footprint.
        token.set_rotation(45.0);
        assert!(
            !token.contains(corner, &grid),
            "a rotated token must not be hit where it no longer is"
        );
        // But a point along the new diagonal is inside.
        let diagonal = Point::new(0.0, half * 0.9);
        assert!(token.contains(diagonal, &grid));

        // The centre is always inside.
        assert!(token.contains(Point::new(0.0, 0.0), &grid));
    }

    #[test]
    fn a_locked_token_is_still_selectable_but_never_movable() {
        let mut token = token();
        token.visible_to_players = true;
        token.movable_by_players = true;
        token.locked = true;
        let grid = grid();
        let centre = Point::new(100.0, 100.0);

        assert!(
            token.contains(centre, &grid),
            "a locked token can still be selected"
        );
        assert!(!token.is_movable(TokenViewer::DungeonMaster));
        assert!(!token.is_movable(TokenViewer::Player));
        assert!(
            !token.can_pick_up(centre, &grid, TokenViewer::DungeonMaster),
            "a locked token cannot be picked up"
        );
    }

    #[test]
    fn the_drag_hit_test_is_the_rotated_footprint() {
        let mut token = token();
        token.visible_to_players = true;
        let grid = grid();
        let half = token.half_extent(&grid);
        let corner = Point::new(100.0 + half * 0.9, 100.0 + half * 0.9);

        assert!(token.can_pick_up(corner, &grid, TokenViewer::DungeonMaster));
        token.set_rotation(45.0);
        assert!(
            !token.can_pick_up(corner, &grid, TokenViewer::DungeonMaster),
            "a turned token is not picked up where it is no longer drawn"
        );
    }

    #[test]
    fn a_hidden_token_is_half_opacity_for_the_dm_and_absent_for_players() {
        let mut token = token();
        token.visible_to_players = false;

        assert_eq!(
            token.opacity_for(TokenViewer::DungeonMaster),
            Some(HIDDEN_TOKEN_OPACITY)
        );
        assert_eq!(token.opacity_for(TokenViewer::Player), None);
        assert!(token.is_visible_to(TokenViewer::DungeonMaster));
        assert!(!token.is_visible_to(TokenViewer::Player));
    }

    #[test]
    fn a_visible_token_is_opaque_for_everyone() {
        let mut token = token();
        token.visible_to_players = true;

        assert_eq!(token.opacity_for(TokenViewer::DungeonMaster), Some(1.0));
        assert_eq!(token.opacity_for(TokenViewer::Player), Some(1.0));
    }

    #[test]
    fn only_a_token_the_dm_allowed_is_movable_by_players() {
        let mut token = token();
        token.visible_to_players = true;
        assert!(!token.is_movable(TokenViewer::Player));
        assert!(token.is_movable(TokenViewer::DungeonMaster));

        token.movable_by_players = true;
        assert!(token.is_movable(TokenViewer::Player));

        // A token the players cannot see is not theirs to move, whatever
        // the flag says.
        token.visible_to_players = false;
        assert!(!token.is_movable(TokenViewer::Player));
    }

    #[test]
    fn a_token_round_trips_through_json() {
        // The session format is the model: every property the DM can set
        // has to survive a save and a load.
        let mut token = token();
        token.set_rotation(135.0);
        token.color = TokenColor::new(1, 2, 3);
        token.label = "Scout".into();
        token.label_color = TokenColor::new(4, 5, 6);
        token.locked = true;
        token.visible_to_players = true;
        token.movable_by_players = true;
        token.note = Some(Uuid::new_v4());
        token.character = Some(Uuid::new_v4());

        let body = serde_json::to_string(&token).expect("the token");
        let parsed: Token = serde_json::from_str(&body).expect("the token back");
        assert_eq!(parsed, token);
    }

    #[test]
    fn a_token_without_the_new_fields_gets_the_models_defaults() {
        // A session written before the token model has none of the fields
        // this model added. They must not turn into a parse error: the
        // token was drawn upright, in the original's red, with a light
        // label, unlocked and the DM's own.
        let body = r#"{
            "id": "00000000-0000-0000-0000-000000000000",
            "kind": "Creature",
            "position": { "x": 10.0, "y": 20.0 },
            "size": { "cells": 0.8888889 },
            "image": null,
            "label": "Old",
            "visible_to_players": true,
            "revision": {
                "hlc": {
                    "wall_time": 0,
                    "counter": 0,
                    "actor": [0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0]
                },
                "counter": 0
            }
        }"#;
        let token: Token = serde_json::from_str(body).expect("an old token parses");
        assert_eq!(token.rotation, 0.0);
        assert_eq!(token.color, TokenColor::RED);
        assert_eq!(token.label_color, TokenColor::LIGHT);
        assert!(!token.locked);
        assert!(token.visible_to_players, "the stored flag is kept");
        assert!(!token.movable_by_players);
        assert_eq!(token.note, None);
        assert_eq!(token.character, None);
    }

    #[test]
    fn the_default_snap_is_the_cell_centre() {
        assert_eq!(TokenSnap::default(), TokenSnap::CellCentre);
        assert_eq!(
            TokenSnap::ALL,
            [TokenSnap::CellCentre, TokenSnap::GridVertex]
        );
        assert_eq!(TokenSnap::CellCentre.label(), "Cell centres");
        assert_eq!(TokenSnap::GridVertex.label(), "Grid vertices");
    }

    #[test]
    fn both_snap_modes_place_the_same_point_differently() {
        let grid = grid();
        // 341,341 is in cell 4, nine pixels from the vertex at 350 and 61
        // from the one at 280.
        let point = Point::new(341.0, 341.0);
        assert_eq!(
            TokenSnap::CellCentre.snap(point, &grid),
            Point::new(315.0, 315.0),
            "the cell's middle"
        );
        assert_eq!(
            TokenSnap::GridVertex.snap(point, &grid),
            Point::new(350.0, 350.0),
            "the crossing"
        );
        // Outside the grid neither mode moves the point.
        let outside = Point::new(-10.0, -10.0);
        assert_eq!(TokenSnap::CellCentre.snap(outside, &grid), outside);
        assert_eq!(TokenSnap::GridVertex.snap(outside, &grid), outside);
    }
}
