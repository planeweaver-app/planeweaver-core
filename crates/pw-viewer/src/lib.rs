//! The shared projection viewer.
//!
//! The viewer's job is narrow and important: turn a [`MapDocument`] plus a
//! [`Projection`] into a **draw list** that any backend can execute.
//!
//! It deliberately knows nothing about GPUI, wgpu, canvases or DOM. That is
//! what lets the desktop client, the web client and the mobile clients render
//! the same projection from the same code, and what lets the fog compositing
//! be unit-tested without a window.
//!
//! The backend contract is small:
//!
//! 1. call [`Viewer::build`] with a document and a projection,
//! 2. upload the textures the returned [`DrawList`] refers to,
//! 3. execute the items in order.
//!
//! Items are already sorted back-to-front, and items outside the visible
//! rectangle are culled, so a backend can execute the list without doing any
//! further geometry work.
//!
//! # A label must read on the map and on the fog
//!
//! A token's label has no single background it can rely on. Under it may be
//! a bright battle map, a dark dungeon, or the players' opaque black fog,
//! and the map can change while the label stays where it is. A colour that
//! reads on one of those disappears on another: the label used to be black,
//! and black on the black fog is nothing at all.
//!
//! The viewer therefore draws the label twice in one draw list: the same
//! line in [`TOKEN_LABEL_HALO_COLOR`] at the eight offsets of
//! [`TOKEN_LABEL_HALO`], then the line itself in the token's own
//! [`pw_core::token::TokenColor`]. The halo is what a bright map shows, and
//! the glyphs are what the fog shows. Nothing about the treatment depends on
//! the view, so the DM and the players get the same one, and nothing about
//! it depends on the backend: it is the existing [`DrawItem::Text`], so the
//! glyph atlas still rasterises each label once and the extra cost is eight
//! quads.

use std::time::Instant;

use pw_core::events::AppEvent;
use pw_core::fog::FogGrid;
use pw_core::grid::Cell;
use pw_core::map::{AssetRef, MapDocument};
use pw_core::measure::{MeasureMode, Measurement};
use pw_core::ping::Ping;
use pw_core::projection::Projection;
use pw_core::token::{TokenColor, TokenViewer};
use pw_core::{Point, Rect};
use uuid::Uuid;

/// The opacity the fog is drawn at in the **DM's own view**.
///
/// The existing Dungeon Revealer draws the fog at half opacity for the DM
/// (`fogOpacity={0.5}` in `dm-map.tsx`) and at full opacity for players
/// (`fogOpacity={1}` in `player-area.tsx`). A DM who cannot see through
/// their own fog cannot plan an encounter, so this is parity with the
/// application being replaced, not a style choice.
pub const DM_FOG_OPACITY: f32 = 0.5;

/// The opacity the fog is drawn at in the **player-facing view**.
///
/// Opaque, so a player sees nothing they have not been shown.
pub const PLAYER_FOG_OPACITY: f32 = 1.0;

/// The height of a token's label, in screen pixels.
///
/// A label is read at a glance from the other side of a table, so it is
/// larger than the smallest legible size: 14 pixels rendered as a thin
/// grey smear at 1:1 on a projector.
pub const TOKEN_LABEL_SIZE: f32 = 16.0;

/// The radius of the halo drawn around a token's label, in screen pixels.
///
/// One pixel is enough to separate a glyph from what is behind it at
/// [`TOKEN_LABEL_SIZE`], and small enough not to make the label look bold.
pub const TOKEN_LABEL_HALO: f32 = 1.0;

/// The colour of a token label's glyphs when the token does not name one.
///
/// Light, so the glyphs read against the players' opaque black fog. A
/// single colour cannot read on both a bright battle map and the fog, which
/// is why the glyphs are drawn on top of a halo in
/// [`TOKEN_LABEL_HALO_COLOR`].
///
/// A token carries its own label colour; this is the default that
/// [`pw_core::token::TokenColor::LIGHT`] resolves to.
pub const TOKEN_LABEL_COLOR: Rgba = Rgba::new(242.0 / 255.0, 242.0 / 255.0, 242.0 / 255.0, 1.0);

/// The colour of the halo behind a token label's glyphs.
///
/// Dark, so the label reads on a bright battle map: the halo is the part
/// that contrasts with the map, and the glyphs contrast with the halo. On
/// the black fog the halo disappears and leaves the glyphs at full
/// contrast, which is the other extreme the same treatment has to survive.
pub const TOKEN_LABEL_HALO_COLOR: Rgba = Rgba::new(0.0, 0.0, 0.0, 1.0);

/// The colour of the ring drawn around the token the DM has selected.
///
/// Yellow, as in the original (`map-view.tsx` draws the selected token's
/// ring in `"yellow"`). It is drawn in the DM's pass only: a player has
/// nothing to select, and a ring on the projector would tell them which
/// token the DM is looking at.
pub const SELECTION_RING_COLOR: Rgba = Rgba::new(1.0, 1.0, 0.0, 1.0);

/// The colour of a ping's expanding ring.
///
/// Red, as in the original's `MarkedAreaRenderer` (`color={"red"}`).
pub const PING_COLOR: Rgba = Rgba::new(1.0, 0.0, 0.0, 1.0);

/// The colour of the Measure tool's line or circle in the players' picture.
///
/// The same light ink the DM's chrome uses, so both windows draw one mark.
pub const MEASURE_COLOR: Rgba = Rgba::new(242.0 / 255.0, 242.0 / 255.0, 242.0 / 255.0, 1.0);

/// The dark halo under the Measure tool's mark, which lets it read on any
/// map and on the players' black fog.
pub const MEASURE_HALO_COLOR: Rgba = Rgba::new(0.0, 0.0, 0.0, 0.8);

/// The height of the shared measurement's number, in screen pixels.
///
/// It matches [`TOKEN_LABEL_SIZE`]: a label read at a glance from across the
/// table, not a caption. The DM's chrome draws its own at 15 px semibold.
pub const MEASURE_LABEL_SIZE: f32 = 16.0;

/// The dark halo's offset around the shared measurement's number, in screen
/// pixels. Two pixels, not the token label's one: the number crosses a
/// measurement line and a busy map, so it needs a stronger edge.
pub const MEASURE_LABEL_HALO: f32 = 2.0;

/// How far above the line's midpoint or the circle's centre the number sits.
pub const MEASURE_LABEL_OFFSET: f32 = 26.0;

/// How many straight pieces a cone's far arc is drawn with in the draw list.
///
/// The list has no arc primitive, so a backend that can draw a line draws a
/// cone. Eighteen pieces put the chord's error at a large projector size
/// below a pixel, and both windows use the same list, so they agree.
pub const CONE_ARC_SEGMENTS: usize = 18;

/// The eight directions a label's halo is stamped in, in units of
/// [`TOKEN_LABEL_HALO`].
///
/// The four orthogonal directions alone leave a gap between them at a
/// glyph's corner, which the eye sees as a broken outline; the diagonals
/// close it.
const TOKEN_LABEL_HALO_OFFSETS: [(f32, f32); 8] = [
    (-1.0, -1.0),
    (0.0, -1.0),
    (1.0, -1.0),
    (-1.0, 0.0),
    (1.0, 0.0),
    (-1.0, 1.0),
    (0.0, 1.0),
    (1.0, 1.0),
];

/// A colour with straight (non-premultiplied) alpha.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const BLACK: Rgba = Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };

    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    /// A colour from eight-bit sRGB channels.
    ///
    /// The model stores colours as bytes, so this is the one conversion a
    /// backend needs and every backend gets the same floats.
    pub fn from_rgb8(r: u8, g: u8, b: u8, a: f32) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
            a,
        }
    }

    /// The same colour at a different opacity.
    pub fn with_alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }
}

impl From<TokenColor> for Rgba {
    fn from(color: TokenColor) -> Self {
        Self::from_rgb8(color.r, color.g, color.b, 1.0)
    }
}

/// The outline an image is cut to inside its destination rectangle.
///
/// The shape belongs to the item, not to a parent, because a backend's clip
/// rectangle is a different thing: it is applied to a whole group and does
/// not reach a picture the way a corner radius reaches a UI image. A token's
/// picture is a disc because the ring and the marker are discs; the map and
/// its overlays fill their rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageShape {
    /// The whole rectangle: the map, an overlay.
    #[default]
    Square,
    /// The largest circle that fits the rectangle, so a token's photo meets
    /// its ring instead of showing four corners under it.
    Circle,
}

/// Something the backend has to draw.
///
/// The fog is **borrowed**, not copied. At the measured resolution of 2048
/// cells across a 7000-pixel map the fog grid is a megabyte of state, and
/// the draw list is rebuilt whenever the camera moves; copying it per frame
/// would cost more than the frame.
#[derive(Debug, Clone, PartialEq)]
pub enum DrawItem<'a> {
    /// An image (the map, an overlay, a token) drawn into a screen rectangle.
    Image {
        asset: AssetRef,
        /// Destination rectangle in logical screen pixels.
        dest: Rect,
        opacity: f32,
        /// Optional multiplicative tint.
        tint: Option<Rgba>,
        /// Clip rectangle in logical screen pixels, if the item is clipped.
        clip: Option<Rect>,
        /// Rotation in degrees, clockwise on screen, about the rectangle's
        /// centre. Zero for the map and its overlays; a token image turns
        /// with its token.
        rotation: f32,
        /// The outline the picture is cut to. A token's picture is a circle;
        /// everything else fills its rectangle.
        shape: ImageShape,
    },
    /// The fog of war, as a per-cell mask.
    ///
    /// The backend uploads the mask as an `R8` texture of `columns` x `rows`
    /// texels and samples it over the destination rectangle. Doing it as a
    /// mask rather than as geometry keeps the draw cost independent of how
    /// many cells are revealed, which is what makes a 200x200 grid project at
    /// full frame rate.
    ///
    /// The colour's alpha is the fog's **opacity in this view**: half for
    /// the DM, opaque for the players. See [`ViewOptions::fog_opacity`].
    Fog {
        /// The fog state, borrowed from the document.
        grid: &'a FogGrid,
        /// Destination rectangle in logical screen pixels.
        dest: Rect,
        /// Rotation in degrees, clockwise on screen, about the rectangle's
        /// centre. Zero for the DM's north-up view; the players' view turns
        /// the fog with the map.
        rotation: f32,
        /// Colour of the fog.
        color: Rgba,
    },
    /// A solid rectangle, used for grid lines and light falloff.
    Rect { dest: Rect, color: Rgba },
    /// A token with no image: a disc with a ring around it.
    ///
    /// A token that has an image is an ordinary [`DrawItem::Image`]. A
    /// token with only a label is this marker plus a [`DrawItem::Text`], so
    /// the DM can see where it is even before reading the label.
    ///
    /// `color` is the token's own colour, and its alpha is the token's
    /// opacity in this view: full for a token the players may see, half for
    /// one they may not.
    Marker {
        dest: Rect,
        color: Rgba,
        /// Rotation in degrees, clockwise on screen. A disc looks the same
        /// at every angle, but the token's rotation is still carried so a
        /// backend never has to consult the model.
        rotation: f32,
    },
    /// The ring around the DM's selected token.
    ///
    /// Only the DM's pass contains one: a player has nothing to select,
    /// and the ring would tell them which token the DM is looking at. It
    /// is drawn at the token's rim, so the token itself stays visible
    /// inside it.
    SelectionRing { dest: Rect, color: Rgba },
    /// The square grid, drawn as a repeating pattern over the map.
    GridLines {
        dest: Rect,
        /// Size of one grid square in screen pixels.
        cell_size: f32,
        /// Where the grid starts, relative to `dest`'s top-left corner, in
        /// screen pixels.
        origin: Point,
        /// Rotation in degrees, clockwise on screen, about the rectangle's
        /// centre. Zero for the DM's north-up view.
        rotation: f32,
        color: Rgba,
    },
    /// A ping's expanding ring, on a map point.
    ///
    /// The radius is in logical screen pixels; the caller reads it from the
    /// ping's age and the map's chosen reach, so a backend never has to know
    /// what a ping is.
    Ping {
        centre: Point,
        radius: f32,
        color: Rgba,
    },
    /// One segment of a line, with a thickness in logical pixels.
    ///
    /// Used by the Measure tool. A backend draws it as a rectangle turned to
    /// the segment's angle.
    Line {
        start: Point,
        end: Point,
        width: f32,
        color: Rgba,
    },
    /// A circle with a stroke of `width` logical pixels.
    Circle {
        centre: Point,
        radius: f32,
        width: f32,
        color: Rgba,
    },
    /// A filled dot, used for a measurement's endpoints.
    Dot {
        centre: Point,
        radius: f32,
        color: Rgba,
    },
    /// A single line of text.
    ///
    /// The backend rasterises it with its own font, so only the backend
    /// knows how wide the line is. That is why the alignment is part of
    /// the item: a label under a token has to be centred on the token, and
    /// the draw list cannot work out the centre without the metrics.
    ///
    /// `origin` is the top-left of the line's box in screen pixels, `size`
    /// its height in pixels, and `color` its colour.
    Text {
        text: String,
        origin: Point,
        size: f32,
        color: Rgba,
        align: TextAlign,
    },
}

/// Where a line of text sits horizontally relative to its origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    /// The origin is the line's left edge.
    #[default]
    Left,
    /// The origin is the line's horizontal centre.
    ///
    /// A token's label is centred under the token this way: the draw list
    /// names the token's centre line, and the backend, which owns the
    /// font, does the arithmetic.
    Centre,
}

/// The complete list of things to draw, in order.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawList<'a> {
    /// Screen-space items, back to front.
    pub items: Vec<DrawItem<'a>>,
    /// The rectangle of the visible area, in logical screen pixels.
    pub viewport: Rect,
    /// How many items were dropped by culling.
    pub culled: usize,
}

impl DrawList<'_> {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Options that change how the projection is built.
#[derive(Debug, Clone, Copy)]
pub struct ViewOptions {
    /// Whether the player-facing view is being built.
    ///
    /// The player view hides anything marked as not visible to players, and
    /// that decision is made here, once, so every backend agrees.
    pub player_view: bool,
    /// Whether to draw the grid.
    pub show_grid: bool,
    /// Whether to draw the ambient-light circles.
    pub show_lights: bool,
    /// The token the DM has selected, if any.
    ///
    /// Only the DM's pass draws its ring; a player view ignores it. It is
    /// view state rather than document state: a selection is where the DM's
    /// pointer is, not something to save or merge.
    pub selected_token: Option<Uuid>,
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self {
            player_view: false,
            show_grid: true,
            show_lights: true,
            selected_token: None,
        }
    }
}

impl ViewOptions {
    /// The opacity the fog is drawn at in this view.
    ///
    /// The DM's own view draws the fog at half opacity, so the DM sees the
    /// whole map through their own fog; the player view draws it opaque, so
    /// a player sees nothing they have not been shown.
    ///
    /// It is **derived** from `player_view` rather than being a separate
    /// setting, because getting it wrong in the player view leaks
    /// information: a translucent fog would show players the map they are
    /// not supposed to see. One field, one rule, no way to get it half
    /// right.
    pub fn fog_opacity(&self) -> f32 {
        if self.player_view {
            PLAYER_FOG_OPACITY
        } else {
            DM_FOG_OPACITY
        }
    }
}

/// Builds draw lists from map documents.
pub struct Viewer {
    options: ViewOptions,
    /// Every token with a selection ring in the DM's pass.
    ///
    /// [`ViewOptions::selected_token`] remains the one-token ring the
    /// original API had; this carries the whole selection, so a DM who
    /// Ctrl+clicked several tokens sees all of them. The player view ignores
    /// both.
    selected_tokens: Vec<Uuid>,
    /// Transient pings to draw above the tokens.
    ///
    /// They are not part of the document; the application owns the board and
    /// hands over the pings that are alive when the frame is built. The
    /// viewer reads their age from the ping itself, so both windows agree.
    pings: Vec<Ping>,
    /// The ink a ping is drawn in, after the document's accent is resolved.
    ping_color: Rgba,
    /// The ping ring's final radius in logical screen pixels.
    ping_size: f32,
    /// The measurement to draw, when the DM has chosen to show it.
    measure: Option<Measurement>,
}

impl Viewer {
    pub fn new(options: ViewOptions) -> Self {
        Self {
            options,
            selected_tokens: Vec::new(),
            pings: Vec::new(),
            ping_color: PING_COLOR,
            ping_size: pw_core::ping::PING_END_RADIUS,
            measure: None,
        }
    }

    /// Ring every token in this selection in the DM's pass.
    pub fn with_selected_tokens(mut self, ids: impl IntoIterator<Item = Uuid>) -> Self {
        self.selected_tokens = ids.into_iter().collect();
        self
    }

    /// Draw these transient pings above the map.
    pub fn with_pings(mut self, pings: impl IntoIterator<Item = Ping>) -> Self {
        self.pings = pings.into_iter().collect();
        self
    }

    /// Draw pings in this ink, reaching this final radius.
    ///
    /// The application resolves the document's ping style against the theme
    /// before building a frame, so both windows pass the same two values and
    /// neither has to know what a theme is.
    pub fn with_ping_style(mut self, color: Rgba, size: f32) -> Self {
        self.ping_color = color;
        self.ping_size = size;
        self
    }

    /// Draw this measurement above the map.
    ///
    /// The caller decides whether the players may see it: this method only
    /// draws what it is given.
    pub fn with_measure(mut self, measure: Option<Measurement>) -> Self {
        self.measure = measure;
        self
    }

    pub fn options(&self) -> &ViewOptions {
        &self.options
    }

    /// Build the draw list for a document under a projection.
    ///
    /// The returned list borrows the document, so the fog is not copied.
    pub fn build<'a>(&self, document: &'a MapDocument, projection: &Projection) -> DrawList<'a> {
        let mut items: Vec<DrawItem<'a>> = Vec::new();
        let mut culled = 0usize;
        let viewport = Rect::new(
            0.0,
            0.0,
            projection.viewport.width,
            projection.viewport.height,
        );

        // Layers, bottom to top.
        for layer in &document.layers {
            if !layer.visible {
                continue;
            }
            let asset = match &layer.kind {
                pw_core::map::LayerKind::MapImage { asset }
                | pw_core::map::LayerKind::Overlay { asset } => asset,
                pw_core::map::LayerKind::FogOverlay => continue,
            };
            let (map_dest, rotation) = map_rect(document, projection);
            if !map_dest.intersects(&viewport) {
                culled += 1;
                continue;
            }
            items.push(DrawItem::Image {
                asset: asset.clone(),
                dest: map_dest,
                opacity: layer.opacity,
                tint: None,
                clip: None,
                rotation,
                shape: ImageShape::Square,
            });
        }

        // Ambient lights, as soft circles under the fog.
        if self.options.show_lights {
            for light in &document.lights {
                let centre = projection.map_to_screen(light.position);
                let radius = light.radius * projection.camera.zoom;
                let dest = Rect::new(
                    centre.x - radius,
                    centre.y - radius,
                    radius * 2.0,
                    radius * 2.0,
                );
                if !dest.intersects(&viewport) {
                    culled += 1;
                    continue;
                }
                items.push(DrawItem::Rect {
                    dest,
                    color: Rgba::new(light.color[0], light.color[1], light.color[2], 0.25),
                });
            }
        }

        // The grid.
        //
        // Whether the grid is drawn depends on who is looking: the legacy
        // application has a flag for the DM and a separate one for the
        // players, and a DM often wants the grid on their own screen and
        // off the players'.
        let show_grid = self.options.show_grid
            && if self.options.player_view {
                document.grid.show_to_players
            } else {
                document.grid.show_to_dm
            };
        if show_grid {
            let (map_dest, rotation) = map_rect(document, projection);
            if map_dest.intersects(&viewport) {
                items.push(DrawItem::GridLines {
                    dest: map_dest,
                    cell_size: document.grid.square_size as f32 * projection.camera.zoom,
                    // Relative to the map's top-left corner, so a turned
                    // map's grid turns with it rather than staying north-up.
                    origin: Point::new(
                        document.grid.offset_x as f32 * projection.camera.zoom,
                        document.grid.offset_y as f32 * projection.camera.zoom,
                    ),
                    rotation,
                    color: grid_color(&document.grid.color, 0.35),
                });
            }
        }

        // The fog goes on top of the map.
        //
        // It goes **under** the tokens: a token is the DM's own thing,
        // and the fog is what hides the *map* from the players. A token
        // the DM cannot see is a token they cannot move, and the legacy
        // application hides a token from the players with its own flag
        // rather than with the fog.
        let (map_dest, rotation) = map_rect(document, projection);
        if map_dest.intersects(&viewport) {
            items.push(DrawItem::Fog {
                grid: &document.fog,
                dest: map_dest,
                rotation,
                // The fog's alpha is the view's fog opacity: half for the
                // DM, opaque for the players. It is decided here, once, so
                // that every backend draws the fog the same way.
                color: Rgba::new(0.0, 0.0, 0.0, self.options.fog_opacity()),
            });
        } else {
            culled += 1;
        }

        // Tokens.
        //
        // The audience decides what exists here: the DM sees every token,
        // a hidden one at half opacity, and the players' list contains no
        // trace of a token they may not see. The decision is made by the
        // model, once, so the renderer has nothing left to decide.
        let audience = if self.options.player_view {
            TokenViewer::Player
        } else {
            TokenViewer::DungeonMaster
        };
        for token in &document.tokens {
            let Some(opacity) = token.opacity_for(audience) else {
                culled += 1;
                continue;
            };
            let centre = projection.map_to_screen(token.position);
            let half = token.diameter(&document.grid) * projection.camera.zoom / 2.0;
            let dest = Rect::new(centre.x - half, centre.y - half, half * 2.0, half * 2.0);
            // A rotated token reaches past its upright box, up to a corner
            // of it. Culling by the upright box would drop a token whose
            // turned corner is still on screen.
            let (sin, cos) = token.rotation.to_radians().sin_cos();
            let reach = half * (cos.abs() + sin.abs());
            let cull_dest = Rect::new(centre.x - reach, centre.y - reach, reach * 2.0, reach * 2.0);
            if !cull_dest.intersects(&viewport) {
                culled += 1;
                continue;
            }
            let rotation = token.rotation + projection.rotation;
            match &token.image {
                Some(image) => items.push(DrawItem::Image {
                    asset: image.clone(),
                    dest,
                    opacity,
                    tint: None,
                    clip: None,
                    rotation,
                    // A token's picture reads as the disc the marker and the
                    // selection ring already draw, at any rotation: the cut is
                    // in the item's own rectangle, which turns with it.
                    shape: ImageShape::Circle,
                }),
                // A token with no image is a marker: a disc in the token's
                // own colour. A token with an image is drawn as that image.
                None => items.push(DrawItem::Marker {
                    dest,
                    color: Rgba::from(token.color).with_alpha(opacity),
                    rotation,
                }),
            }

            // The selection ring is the DM's own view. It goes after the
            // token so it sits on top of it, and before the label so the
            // label stays legible over the ring.
            if audience == TokenViewer::DungeonMaster
                && (self.selected_tokens.contains(&token.id)
                    || self.options.selected_token == Some(token.id))
            {
                items.push(DrawItem::SelectionRing {
                    dest,
                    color: SELECTION_RING_COLOR,
                });
            }

            if !token.label.is_empty() {
                // The token's centre line, not its left edge: a label
                // that starts at the left edge hangs off to one side of
                // the token, which is exactly what the first render
                // showed. The label stays upright when the token turns:
                // the original moves it to a separate group for the same
                // reason, because turned text is hard to read.
                let origin = Point::new(dest.x + dest.width / 2.0, dest.y + dest.height + 10.0);

                // The halo first: the same label, in a dark colour, at
                // eight small offsets. It is what lets ONE treatment read
                // on both a bright map and the opaque black fog — the
                // glyphs carry the dark fog, the dark halo carries the
                // bright map, and neither case gets a colour chosen for
                // the other. The atlas caches glyphs by (text, size), not
                // by colour, so this costs eight more quads and no extra
                // rasterisation.
                for (dx, dy) in TOKEN_LABEL_HALO_OFFSETS {
                    items.push(DrawItem::Text {
                        text: token.label.clone(),
                        origin: Point::new(
                            origin.x + dx * TOKEN_LABEL_HALO,
                            origin.y + dy * TOKEN_LABEL_HALO,
                        ),
                        size: TOKEN_LABEL_SIZE,
                        color: TOKEN_LABEL_HALO_COLOR.with_alpha(opacity),
                        align: TextAlign::Centre,
                    });
                }

                // Then the glyphs themselves, in the token's own label
                // colour, on top of the halo. The origin is unchanged, so
                // the label stays centred on the token: the halo is
                // symmetric about it.
                items.push(DrawItem::Text {
                    text: token.label.clone(),
                    origin,
                    size: TOKEN_LABEL_SIZE,
                    color: Rgba::from(token.label_color).with_alpha(opacity),
                    align: TextAlign::Centre,
                });
            }
        }

        // Transient marks go above the tokens, as the original's ping layer
        // does (`LayerRenderOrder.marker` sits above the token layer). They
        // are view state, never document state.
        let now = Instant::now();
        for ping in &self.pings {
            if !ping.is_alive(now) {
                continue;
            }
            items.push(DrawItem::Ping {
                centre: projection.map_to_screen(ping.point),
                radius: ping.radius_at(now, self.ping_size),
                color: self.ping_color.with_alpha(ping.opacity(now)),
            });
        }
        if let Some(measurement) = self.measure {
            measure_items(&mut items, measurement, projection, document);
        }

        DrawList {
            items,
            viewport,
            culled,
        }
    }

    /// The fog cells whose visibility differs between two fog grids.
    ///
    /// This is what the renderer uses to repaint only the dirty region
    /// instead of the whole projection.
    ///
    /// It compares the two **visibility masks**, which are one bit per
    /// cell, rather than asking each grid for every cell in turn. At the
    /// measured resolution a grid holds sixteen million cells, and
    /// materialising them to compare them would cost hundreds of megabytes
    /// for a repaint list.
    pub fn fog_delta(previous: &FogGrid, current: &FogGrid) -> Vec<Cell> {
        let mut changed = Vec::new();
        let columns = current.columns() as usize;
        if columns == 0 || current.rows() == 0 {
            return changed;
        }

        let now = current.visibility_mask();
        let was = previous.visibility_mask();

        for index in 0..current.cell_count() {
            let now_visible = now[index / 8] & (1 << (index % 8)) != 0;
            let was_visible = was
                .get(index / 8)
                .map(|byte| byte & (1 << (index % 8)) != 0)
                .unwrap_or(false);
            if now_visible != was_visible {
                changed.push(Cell::new(
                    (index % columns) as u32,
                    (index / columns) as u32,
                ));
            }
        }
        changed
    }
}

/// The Measure tool's line, circle, cone or square and its number, as draw
/// items.
///
/// Every stroke is painted twice - a dark halo under a light line - which is
/// the DM's chrome's own treatment, so the players' picture reads on a bright
/// map and on the opaque fog alike. The number is the same text the DM reads,
/// from [`Measurement::text`], and gets the same halo treatment. The points
/// are map pixels; the items are screen geometry, so the mark moves and zooms
/// with the map, while the number stays upright and screen-sized.
fn measure_items<'a>(
    items: &mut Vec<DrawItem<'a>>,
    measurement: Measurement,
    projection: &Projection,
    document: &MapDocument,
) {
    let start = projection.map_to_screen(measurement.start);
    let end = projection.map_to_screen(measurement.end);
    let radius = (end.x - start.x).hypot(end.y - start.y);

    match measurement.mode {
        MeasureMode::Line => {
            items.push(DrawItem::Line {
                start,
                end,
                width: 5.0,
                color: MEASURE_HALO_COLOR,
            });
            items.push(DrawItem::Line {
                start,
                end,
                width: 2.0,
                color: MEASURE_COLOR,
            });
        }
        MeasureMode::Circle => {
            for (width, color) in [(5.0, MEASURE_HALO_COLOR), (2.0, MEASURE_COLOR)] {
                items.push(DrawItem::Circle {
                    centre: start,
                    radius,
                    width,
                    color,
                });
            }
        }
        MeasureMode::Cone => {
            // A cone is two sides and a sampled arc. The draw list has no
            // arc primitive, so the arc is the same straight pieces every
            // backend can already draw; the samples include the exact ends,
            // so the sides meet it without a gap.
            let (left, right) = measurement.cone_arc();
            let left = projection.map_to_screen(left);
            let right = projection.map_to_screen(right);
            let arc: Vec<Point> = measurement
                .cone_arc_points(CONE_ARC_SEGMENTS)
                .into_iter()
                .map(|point| projection.map_to_screen(point))
                .collect();
            for (width, color) in [(5.0, MEASURE_HALO_COLOR), (2.0, MEASURE_COLOR)] {
                for side in [left, right] {
                    items.push(DrawItem::Line {
                        start,
                        end: side,
                        width,
                        color,
                    });
                }
                for pair in arc.windows(2) {
                    items.push(DrawItem::Line {
                        start: pair[0],
                        end: pair[1],
                        width,
                        color,
                    });
                }
            }
        }
        MeasureMode::Square => {
            // The four sides are straight in map space, so projecting each
            // corner and joining neighbours keeps the square under the map's
            // zoom, pan and rotation.
            let corners: Vec<Point> = measurement
                .square_corners()
                .into_iter()
                .map(|corner| projection.map_to_screen(corner))
                .collect();
            for (width, color) in [(5.0, MEASURE_HALO_COLOR), (2.0, MEASURE_COLOR)] {
                for index in 0..corners.len() {
                    items.push(DrawItem::Line {
                        start: corners[index],
                        end: corners[(index + 1) % corners.len()],
                        width,
                        color,
                    });
                }
            }
        }
    }

    // A line and a cone mark their ends; a circle marks only its centre,
    // because its rim already says where the radius reaches.
    let dots: Vec<Point> = match measurement.mode {
        MeasureMode::Line => vec![start, end],
        MeasureMode::Circle => vec![start],
        MeasureMode::Cone => {
            let (left, right) = measurement.cone_arc();
            vec![
                start,
                projection.map_to_screen(left),
                projection.map_to_screen(right),
            ]
        }
        MeasureMode::Square => measurement
            .square_corners()
            .into_iter()
            .map(|corner| projection.map_to_screen(corner))
            .collect(),
    };
    for (dot_radius, color) in [(4.5, MEASURE_HALO_COLOR), (3.0, MEASURE_COLOR)] {
        for centre in dots.iter().copied() {
            items.push(DrawItem::Dot {
                centre,
                radius: dot_radius,
                color,
            });
        }
    }

    // The number, in the map's own unit: the same text the DM's chrome
    // reads, from the same `Measurement::text`. It sits above the line's
    // midpoint, the circle's centre or the cone's axis, and is clamped to
    // the viewport so a mark near an edge does not push its number off the
    // projector.
    let text = measurement.text(
        document.grid.measure_unit,
        document.grid.square_size.max(1) as f32,
    );
    let anchor = match measurement.mode {
        MeasureMode::Line => Point::new((start.x + end.x) * 0.5, (start.y + end.y) * 0.5),
        MeasureMode::Circle => start,
        MeasureMode::Cone => Point::new(
            start.x + (end.x - start.x) * 0.7,
            start.y + (end.y - start.y) * 0.7,
        ),
        MeasureMode::Square => {
            // The square's top edge in screen space, wherever the map's
            // rotation put it, so the number stays above the shape.
            let corners: Vec<Point> = measurement
                .square_corners()
                .into_iter()
                .map(|corner| projection.map_to_screen(corner))
                .collect();
            let min_x = corners
                .iter()
                .map(|corner| corner.x)
                .fold(f32::INFINITY, f32::min);
            let max_x = corners
                .iter()
                .map(|corner| corner.x)
                .fold(f32::NEG_INFINITY, f32::max);
            let min_y = corners
                .iter()
                .map(|corner| corner.y)
                .fold(f32::INFINITY, f32::min);
            Point::new((min_x + max_x) * 0.5, min_y)
        }
    };
    let origin = Point::new(
        anchor.x,
        (anchor.y - MEASURE_LABEL_OFFSET).clamp(
            4.0,
            (projection.viewport.height - MEASURE_LABEL_SIZE - 4.0).max(4.0),
        ),
    );
    for (dx, dy) in TOKEN_LABEL_HALO_OFFSETS {
        items.push(DrawItem::Text {
            text: text.clone(),
            origin: Point::new(
                origin.x + dx * MEASURE_LABEL_HALO,
                origin.y + dy * MEASURE_LABEL_HALO,
            ),
            size: MEASURE_LABEL_SIZE,
            color: MEASURE_HALO_COLOR,
            align: TextAlign::Centre,
        });
    }
    items.push(DrawItem::Text {
        text,
        origin,
        size: MEASURE_LABEL_SIZE,
        color: MEASURE_COLOR,
        align: TextAlign::Centre,
    });
}

/// A map-sized destination rectangle and its rotation in screen space.
///
/// The rectangle is centred on the projected map's centre, and its rotation
/// is the projection's, so a turned players' view turns the map, its fog and
/// its grid about the same point. An unrotated projection produces exactly
/// the axis-aligned rectangle the DM's camera has always produced.
fn map_rect(document: &MapDocument, projection: &Projection) -> (Rect, f32) {
    let (width, height) = document.size();
    let centre = projection.map_to_screen(Point::new(width / 2.0, height / 2.0));
    let screen_width = width * projection.camera.zoom;
    let screen_height = height * projection.camera.zoom;
    (
        Rect::new(
            centre.x - screen_width / 2.0,
            centre.y - screen_height / 2.0,
            screen_width,
            screen_height,
        ),
        projection.rotation,
    )
}

/// The document a viewer is currently showing, plus how it got there.
#[derive(Debug, Clone)]
pub struct ViewerState {
    pub document_id: Uuid,
    pub projection: Projection,
    /// The last event that produced this state.
    pub last_event: Option<AppEvent>,
}

/// The grid's colour, as the legacy application stores it: `#rrggbb`.
///
/// A malformed colour falls back to black rather than failing the frame:
/// a grid in the wrong colour is a small thing, and a map that will not
/// draw is not.
fn grid_color(color: &str, alpha: f32) -> Rgba {
    let hex = color.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return Rgba::new(0.0, 0.0, 0.0, alpha);
    }
    let channel = |start: usize| -> f32 {
        u8::from_str_radix(&hex[start..start + 2], 16)
            .map(|value| value as f32 / 255.0)
            .unwrap_or(0.0)
    };
    Rgba::new(channel(0), channel(2), channel(4), alpha)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pw_core::grid::GridSpec;
    use pw_core::map::MapDocument;
    use pw_core::projection::{Camera, Viewport};
    use pw_core::token::HIDDEN_TOKEN_OPACITY;

    fn projection() -> Projection {
        Projection::new(
            Camera {
                center: Point::new(350.0, 350.0),
                zoom: 1.0,
            },
            Viewport {
                width: 1920.0,
                height: 1080.0,
                device_pixel_ratio: 1.0,
            },
        )
    }

    #[test]
    fn a_token_is_drawn_above_the_fog() {
        // The fog hides the **map** from the players. A token is the DM's
        // own thing: a token the DM cannot see is a token they cannot
        // move, and the legacy application hides a token from the players
        // with its own flag rather than with the fog.
        let mut map = MapDocument::new("m", GridSpec::new(70, 700, 700));
        map.tokens.push(pw_core::token::Token::new(
            uuid::Uuid::new_v4(),
            Point::new(350.0, 350.0),
            pw_core::token::TokenSize::ONE,
        ));

        let list = Viewer::new(ViewOptions::default()).build(&map, &projection());

        let fog_at = list
            .items
            .iter()
            .position(|item| matches!(item, DrawItem::Fog { .. }));
        let token_at = list
            .items
            .iter()
            .position(|item| matches!(item, DrawItem::Marker { .. }));
        assert!(fog_at.is_some(), "the fog is in the list");
        assert!(token_at.is_some(), "the token is in the list");
        assert!(
            token_at > fog_at,
            "the token is drawn after the fog, so it is on top of it"
        );
    }

    #[test]
    fn a_token_label_is_a_light_line_on_a_dark_halo_centred_on_the_token() {
        // One treatment has to read on both a bright battle map and the
        // players' opaque black fog, so the label is the token's own colour
        // on a dark halo: the glyphs carry the fog, the halo carries the
        // map. The halo is the same line at eight offsets around the real
        // one, so the atlas rasterises it once and every backend draws it.
        let mut map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        let mut token = pw_core::token::Token::new(
            uuid::Uuid::new_v4(),
            Point::new(350.0, 350.0),
            pw_core::token::TokenSize::ONE,
        );
        token.label = "Goblin".into();
        // The players have to see the token for their pass to draw it.
        token.visible_to_players = true;
        map.tokens.push(token);

        for options in [
            ViewOptions::default(),
            ViewOptions {
                player_view: true,
                ..Default::default()
            },
        ] {
            let list = Viewer::new(options).build(&map, &projection());
            let texts: Vec<(&str, Point, f32, Rgba)> = list
                .items
                .iter()
                .filter_map(|item| match item {
                    DrawItem::Text {
                        text,
                        origin,
                        size,
                        color,
                        ..
                    } => Some((text.as_str(), *origin, *size, *color)),
                    _ => None,
                })
                .collect();

            // Eight halo offsets and the glyphs themselves.
            assert_eq!(texts.len(), 9, "a label and its eight-way halo");
            let (fill_text, fill_origin, fill_size, fill_color) = texts[8];
            assert_eq!(fill_text, "Goblin");
            assert_eq!(fill_color, TOKEN_LABEL_COLOR);
            assert_eq!(fill_size, TOKEN_LABEL_SIZE);

            // The glyphs stay where they were: centred on the token's
            // centre line, ten pixels below the token's bottom edge.
            // The projection's camera is on the map's middle, so the map
            // point (350, 350) is the screen's middle (960, 540). A `1x`
            // token is 90% of the 70-pixel cell across: 63 pixels, so its
            // bottom edge is at 540 + 31.5.
            assert_eq!(fill_origin, Point::new(960.0, 540.0 + 31.5 + 10.0));

            let mut dx = 0.0;
            let mut dy = 0.0;
            for (text, origin, size, color) in &texts[..8] {
                assert_eq!(*text, "Goblin", "the halo is the same line");
                assert_eq!(*size, TOKEN_LABEL_SIZE, "the halo is the same size");
                assert_eq!(*color, TOKEN_LABEL_HALO_COLOR, "the halo is dark");
                let offset = (origin.x - fill_origin.x, origin.y - fill_origin.y);
                assert!(
                    offset.0.abs() <= TOKEN_LABEL_HALO && offset.1.abs() <= TOKEN_LABEL_HALO,
                    "the halo is more than a halo away: {offset:?}"
                );
                assert_ne!(offset, (0.0, 0.0), "a halo is not the label");
                dx += offset.0;
                dy += offset.1;
            }
            // Symmetric about the label, which is what keeps it centred.
            assert_eq!((dx, dy), (0.0, 0.0), "the halo is symmetric");
        }
    }

    #[test]
    fn the_fog_is_borrowed_from_the_document_not_copied() {
        // At the measured resolution the fog grid is a megabyte of state
        // and the draw list is rebuilt on every camera move, so copying it
        // would cost more than the frame.
        let map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        let viewer = Viewer::new(ViewOptions::default());
        let list = viewer.build(&map, &projection());

        let borrowed = list.items.iter().find_map(|item| match item {
            DrawItem::Fog { grid, .. } => Some(*grid as *const FogGrid),
            _ => None,
        });
        assert_eq!(borrowed, Some(&map.fog as *const FogGrid));
    }

    #[test]
    fn a_bare_map_draws_the_grid_and_the_fog_and_nothing_else() {
        let map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        let viewer = Viewer::new(ViewOptions::default());
        let list = viewer.build(&map, &projection());

        // No layers, no tokens: the grid overlay and the fog, in that
        // order, and nothing else.
        assert_eq!(list.items.len(), 2);
        assert!(matches!(list.items[0], DrawItem::GridLines { .. }));
        assert!(matches!(list.items[1], DrawItem::Fog { .. }));
    }

    /// The opacity of the fog in a built draw list.
    fn fog_alpha(list: &DrawList) -> Option<f32> {
        list.items.iter().find_map(|item| match item {
            DrawItem::Fog { color, .. } => Some(color.a),
            _ => None,
        })
    }

    #[test]
    fn the_dm_sees_their_own_fog_at_half_opacity() {
        // The existing application draws the fog at 50% for the DM and at
        // 100% for players. A DM who cannot see through their own fog
        // cannot plan, so this is parity, not a style choice.
        let map = MapDocument::new("Test", GridSpec::new(70, 700, 700));

        let dm = Viewer::new(ViewOptions::default());
        let player = Viewer::new(ViewOptions {
            player_view: true,
            ..Default::default()
        });

        assert_eq!(
            fog_alpha(&dm.build(&map, &projection())),
            Some(DM_FOG_OPACITY)
        );
        assert_eq!(
            fog_alpha(&player.build(&map, &projection())),
            Some(PLAYER_FOG_OPACITY)
        );
    }

    #[test]
    fn the_player_view_fog_is_never_translucent() {
        // Whatever else happens, a player must not be able to see through
        // the fog. This is the failure the shared viewer exists to prevent.
        let map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        let player = Viewer::new(ViewOptions {
            player_view: true,
            ..Default::default()
        });
        let alpha = fog_alpha(&player.build(&map, &projection())).expect("a fog item");
        assert!(alpha >= 1.0, "the player view's fog was {alpha} opaque");
    }

    /// The draw list's marker for the only token in a map.
    fn marker(list: &DrawList<'_>) -> Option<(Rect, Rgba, f32)> {
        list.items.iter().find_map(|item| match item {
            DrawItem::Marker {
                dest,
                color,
                rotation,
            } => Some((*dest, *color, *rotation)),
            _ => None,
        })
    }

    fn one_token(visible: bool) -> MapDocument {
        let mut map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        let mut token = pw_core::token::Token::new(
            uuid::Uuid::nil(),
            Point::new(350.0, 350.0),
            pw_core::token::TokenSize::ONE,
        );
        token.visible_to_players = visible;
        map.tokens.push(token);
        map
    }

    #[test]
    fn the_draw_list_carries_the_rotation_and_both_colours() {
        // A backend executes the draw list and nothing else, so the token's
        // rotation, its colour and its label colour have to be in the list.
        // The renderer must never have to look at the model to draw a
        // token.
        let mut map = one_token(true);
        let token = &mut map.tokens[0];
        token.set_rotation(30.0);
        token.color = pw_core::token::TokenColor::new(10, 20, 30);
        token.label = "Scout".into();
        token.label_color = pw_core::token::TokenColor::new(200, 100, 50);

        let list = Viewer::new(ViewOptions::default()).build(&map, &projection());

        let (dest, colour, rotation) = marker(&list).expect("the marker is in the list");
        assert_eq!(rotation, 30.0, "the rotation is the token's");
        assert_eq!(colour, Rgba::from_rgb8(10, 20, 30, 1.0));
        // A `1x` token on a 70-pixel grid is 63 pixels across at zoom 1.
        assert!((dest.width - 63.0).abs() < 1e-4, "{dest:?}");

        let label = list
            .items
            .iter()
            .find_map(|item| match item {
                DrawItem::Text { color, text, .. }
                    if text == "Scout" && *color != TOKEN_LABEL_HALO_COLOR =>
                {
                    Some(*color)
                }
                _ => None,
            })
            .expect("the label's glyphs");
        assert_eq!(label, Rgba::from_rgb8(200, 100, 50, 1.0));
    }

    #[test]
    fn a_hidden_token_is_half_opacity_for_the_dm_and_absent_for_players() {
        let map = one_token(false);

        let dm = Viewer::new(ViewOptions::default()).build(&map, &projection());
        let (_, colour, _) = marker(&dm).expect("the DM sees a hidden token");
        assert_eq!(
            colour.a, HIDDEN_TOKEN_OPACITY,
            "a hidden token is drawn at half opacity for the DM"
        );
        // Its label dims with it: a full-bright label would make a hidden
        // token the most visible thing on the DM's screen.
        for item in &dm.items {
            if let DrawItem::Text { color, .. } = item {
                assert_eq!(color.a, HIDDEN_TOKEN_OPACITY);
            }
        }

        let player = Viewer::new(ViewOptions {
            player_view: true,
            ..Default::default()
        })
        .build(&map, &projection());
        assert!(
            marker(&player).is_none(),
            "a player must not be able to see a hidden token"
        );
        assert!(
            !player
                .items
                .iter()
                .any(|item| matches!(item, DrawItem::Text { .. })),
            "not even its label"
        );
        assert!(player.culled > dm.culled, "the player's list culled it");
    }

    #[test]
    fn the_selection_ring_is_the_dms_alone() {
        let mut map = one_token(true);
        let id = map.tokens[0].id;
        let selected = ViewOptions {
            selected_token: Some(id),
            ..Default::default()
        };

        let dm = Viewer::new(selected).build(&map, &projection());
        assert!(
            dm.items
                .iter()
                .any(|item| matches!(item, DrawItem::SelectionRing { .. })),
            "the DM sees the ring around the selected token"
        );

        let player = Viewer::new(ViewOptions {
            player_view: true,
            ..selected
        })
        .build(&map, &projection());
        assert!(
            !player
                .items
                .iter()
                .any(|item| matches!(item, DrawItem::SelectionRing { .. })),
            "the players never see the DM's selection"
        );

        // And a different token is not ringed.
        map.tokens[0].id = uuid::Uuid::new_v4();
        let dm = Viewer::new(selected).build(&map, &projection());
        assert!(!dm
            .items
            .iter()
            .any(|item| matches!(item, DrawItem::SelectionRing { .. })));
    }

    #[test]
    fn every_selected_token_is_ringed_for_the_dm_and_none_for_players() {
        let mut map = one_token(true);
        let first = map.tokens[0].id;
        let second = uuid::Uuid::new_v4();
        map.tokens.push(pw_core::token::Token::new(
            second,
            Point::new(500.0, 200.0),
            pw_core::token::TokenSize::ONE,
        ));

        let selected = [first, second];
        let dm = Viewer::new(ViewOptions::default())
            .with_selected_tokens(selected)
            .build(&map, &projection());
        assert_eq!(
            dm.items
                .iter()
                .filter(|item| matches!(item, DrawItem::SelectionRing { .. }))
                .count(),
            2,
            "both selected tokens are ringed for the DM"
        );

        let player = Viewer::new(ViewOptions {
            player_view: true,
            ..Default::default()
        })
        .with_selected_tokens(selected)
        .build(&map, &projection());
        assert!(
            !player
                .items
                .iter()
                .any(|item| matches!(item, DrawItem::SelectionRing { .. })),
            "the players never see the DM's selection"
        );
    }

    #[test]
    fn a_token_image_turns_with_its_token() {
        let mut map = one_token(true);
        map.tokens[0].image = Some(AssetRef::new("scout"));
        map.tokens[0].set_rotation(120.0);

        let list = Viewer::new(ViewOptions::default()).build(&map, &projection());
        let rotation = list
            .items
            .iter()
            .find_map(|item| match item {
                DrawItem::Image { rotation, .. } => Some(*rotation),
                _ => None,
            })
            .expect("the token's image");
        assert_eq!(rotation, 120.0);
    }

    #[test]
    fn a_token_image_is_a_circle_and_the_map_is_not() {
        // The token's ring and its colour-only marker are discs, so the
        // picture has to be one too: four square corners under a circular
        // ring is the defect this decides against, and a backend cannot
        // infer the shape from the asset or from the token.
        let mut map = one_token(true);
        map.tokens[0].image = Some(AssetRef::new("scout"));

        let list = Viewer::new(ViewOptions::default()).build(&map, &projection());
        let shapes: Vec<(&str, ImageShape)> = list
            .items
            .iter()
            .filter_map(|item| match item {
                DrawItem::Image { asset, shape, .. } => Some((asset.as_str(), *shape)),
                _ => None,
            })
            .collect();
        let token = shapes
            .iter()
            .find(|(asset, _)| *asset == "scout")
            .expect("the token's image");
        assert_eq!(token.1, ImageShape::Circle, "a token's picture is a disc");
        assert!(
            shapes
                .iter()
                .filter(|(asset, _)| *asset != "scout")
                .all(|(_, shape)| *shape == ImageShape::Square),
            "the map and its overlays fill their rectangle: {shapes:?}"
        );
    }

    #[test]
    fn a_turned_projection_turns_the_map_the_fog_the_grid_and_the_tokens() {
        let mut map = MapDocument::new("turned", GridSpec::new(70, 700, 700));
        map.tokens.push(pw_core::token::Token::new(
            uuid::Uuid::new_v4(),
            Point::new(300.0, 300.0),
            pw_core::token::TokenSize::ONE,
        ));
        let projection = projection().with_rotation(33.0);
        let list = Viewer::new(ViewOptions::default()).build(&map, &projection);

        let fog = list
            .items
            .iter()
            .find_map(|item| match item {
                DrawItem::Fog { dest, rotation, .. } => Some((*dest, *rotation)),
                _ => None,
            })
            .expect("the fog");
        assert!((fog.1 - 33.0).abs() < 1e-4);

        let grid = list
            .items
            .iter()
            .find_map(|item| match item {
                DrawItem::GridLines {
                    dest,
                    origin,
                    rotation,
                    ..
                } => Some((*dest, *origin, *rotation)),
                _ => None,
            })
            .expect("the grid");
        assert!((grid.2 - 33.0).abs() < 1e-4);
        assert_eq!(grid.1, Point::new(0.0, 0.0), "the origin is map-relative");

        let token = list
            .items
            .iter()
            .find_map(|item| match item {
                DrawItem::Marker { rotation, .. } => Some(*rotation),
                _ => None,
            })
            .expect("the marker");
        assert!((token - 33.0).abs() < 1e-4, "the token turns with the map");
    }

    #[test]
    fn a_ping_is_a_red_ring_that_grows_and_expires() {
        let map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        let now = std::time::Instant::now();
        let ping = pw_core::ping::Ping {
            id: uuid::Uuid::new_v4(),
            point: Point::new(350.0, 350.0),
            born: now,
        };

        let list = Viewer::new(ViewOptions::default())
            .with_pings([ping])
            .build(&map, &projection());
        let ring = list
            .items
            .iter()
            .find_map(|item| match item {
                DrawItem::Ping {
                    centre,
                    radius,
                    color,
                } => Some((*centre, *radius, *color)),
                _ => None,
            })
            .expect("the ping is in the draw list");
        assert_eq!(ring.0, projection().map_to_screen(Point::new(350.0, 350.0)));
        assert!(
            (ring.1 - pw_core::ping::PING_START_RADIUS).abs() < 1.5,
            "the ring starts at its tuned radius"
        );
        assert_eq!((ring.2.r, ring.2.g, ring.2.b), (1.0, 0.0, 0.0));
        assert!(ring.2.a > 0.9, "and starts opaque");

        // The map's own size reaches the draw list, in both views: halfway
        // through its life an 80-pixel ring is halfway from 12 to 80.
        let halfway = pw_core::ping::Ping {
            born: now - pw_core::ping::PING_LIFETIME / 2,
            ..ping
        };
        for player_view in [false, true] {
            let styled = Viewer::new(ViewOptions {
                player_view,
                ..Default::default()
            })
            .with_pings([halfway])
            .with_ping_style(Rgba::new(0.0, 1.0, 0.0, 1.0), 80.0)
            .build(&map, &projection());
            let ring = styled
                .items
                .iter()
                .find_map(|item| match item {
                    DrawItem::Ping { radius, color, .. } => Some((*radius, *color)),
                    _ => None,
                })
                .expect("the styled ping");
            assert!(
                (ring.0 - (pw_core::ping::PING_START_RADIUS + 80.0) / 2.0).abs() < 2.0,
                "the ring reaches the map's chosen size"
            );
            assert_eq!((ring.1.r, ring.1.g, ring.1.b), (0.0, 1.0, 0.0));
        }

        // An expired ping produces nothing at all.
        let expired = pw_core::ping::Ping {
            born: now - pw_core::ping::PING_LIFETIME,
            ..ping
        };
        let list = Viewer::new(ViewOptions::default())
            .with_pings([expired])
            .build(&map, &projection());
        assert!(!list
            .items
            .iter()
            .any(|item| matches!(item, DrawItem::Ping { .. })));
    }

    #[test]
    fn a_measurement_is_the_same_line_or_circle_in_whichever_view_draws_it() {
        let map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        let measurement = pw_core::measure::Measurement {
            start: Point::new(140.0, 140.0),
            end: Point::new(350.0, 350.0),
            mode: pw_core::measure::MeasureMode::Line,
        };
        let list = Viewer::new(ViewOptions::default())
            .with_measure(Some(measurement))
            .build(&map, &projection());
        assert_eq!(
            list.items
                .iter()
                .filter(|item| matches!(item, DrawItem::Line { .. }))
                .count(),
            2,
            "a dark halo and a light line"
        );
        assert_eq!(
            list.items
                .iter()
                .filter(|item| matches!(item, DrawItem::Dot { .. }))
                .count(),
            4,
            "two endpoints, each with its halo"
        );

        // The number is the same text the DM reads, in the same unit, with
        // eight halo runs behind its one fill run.
        let expected = measurement.text(map.grid.measure_unit, map.grid.square_size as f32);
        let texts: Vec<&DrawItem> = list
            .items
            .iter()
            .filter(|item| matches!(item, DrawItem::Text { .. }))
            .collect();
        assert_eq!(texts.len(), 9, "one fill and eight halo runs");
        let fill = texts
            .iter()
            .find_map(|item| match item {
                DrawItem::Text {
                    text,
                    size,
                    color,
                    align,
                    ..
                } if *color == MEASURE_COLOR => Some((text, size, align)),
                _ => None,
            })
            .expect("the number's fill run");
        assert_eq!(*fill.0, expected);
        assert_eq!(*fill.1, MEASURE_LABEL_SIZE);
        assert_eq!(*fill.2, TextAlign::Centre);

        // The same measurement in metres is the DM's other unit, not a
        // second formatting rule.
        let mut metres = map.clone();
        metres.grid.measure_unit = pw_core::grid::MeasureUnit::Metres;
        let list = Viewer::new(ViewOptions::default())
            .with_measure(Some(measurement))
            .build(&metres, &projection());
        let metres_text = list
            .items
            .iter()
            .find_map(|item| match item {
                DrawItem::Text { text, color, .. } if *color == MEASURE_COLOR => Some(text),
                _ => None,
            })
            .expect("the metres label");
        assert_eq!(
            *metres_text,
            measurement.text(
                pw_core::grid::MeasureUnit::Metres,
                metres.grid.square_size as f32
            )
        );
        assert!(metres_text.ends_with(" m"));

        let measurement = pw_core::measure::Measurement {
            mode: pw_core::measure::MeasureMode::Circle,
            ..measurement
        };
        let list = Viewer::new(ViewOptions {
            player_view: true,
            ..Default::default()
        })
        .with_measure(Some(measurement))
        .build(&map, &projection());
        assert_eq!(
            list.items
                .iter()
                .filter(|item| matches!(item, DrawItem::Circle { .. }))
                .count(),
            2,
            "the players' view draws the same circle"
        );
    }

    #[test]
    fn a_cone_is_two_sides_an_arc_and_the_same_number_in_both_views() {
        let map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        let cone = pw_core::measure::Measurement {
            start: Point::new(140.0, 140.0),
            end: Point::new(350.0, 140.0),
            mode: pw_core::measure::MeasureMode::Cone,
        };
        let list = Viewer::new(ViewOptions::default())
            .with_measure(Some(cone))
            .build(&map, &projection());

        // Two sides and an eighteen-piece arc, each painted twice for the
        // halo and the light stroke.
        let lines = list
            .items
            .iter()
            .filter(|item| matches!(item, DrawItem::Line { .. }))
            .count();
        assert_eq!(lines, (2 + CONE_ARC_SEGMENTS) * 2);
        let dots = list
            .items
            .iter()
            .filter(|item| matches!(item, DrawItem::Dot { .. }))
            .count();
        assert_eq!(dots, 6, "the apex and both arc ends, each with a halo");

        let expected = cone.text(map.grid.measure_unit, map.grid.square_size as f32);
        assert!(expected.contains(" sq"), "a cone labels its squares");
        let fill = list
            .items
            .iter()
            .find_map(|item| match item {
                DrawItem::Text { text, color, .. } if *color == MEASURE_COLOR => Some(text),
                _ => None,
            })
            .expect("the cone's number");
        assert_eq!(*fill, expected);

        // The players' view reads the same geometry and the same text.
        let players = Viewer::new(ViewOptions {
            player_view: true,
            ..Default::default()
        })
        .with_measure(Some(cone))
        .build(&map, &projection());
        assert_eq!(
            players
                .items
                .iter()
                .filter(|item| matches!(item, DrawItem::Line { .. }))
                .count(),
            lines
        );
        let players_text = players
            .items
            .iter()
            .find_map(|item| match item {
                DrawItem::Text { text, color, .. } if *color == MEASURE_COLOR => Some(text),
                _ => None,
            })
            .expect("the players' cone number");
        assert_eq!(*players_text, expected);
    }

    #[test]
    fn a_square_is_four_sides_its_corners_and_its_side_in_both_views() {
        let map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        let square = pw_core::measure::Measurement {
            start: Point::new(140.0, 140.0),
            end: Point::new(350.0, 210.0),
            mode: pw_core::measure::MeasureMode::Square,
        };
        let list = Viewer::new(ViewOptions::default())
            .with_measure(Some(square))
            .build(&map, &projection());

        assert_eq!(
            list.items
                .iter()
                .filter(|item| matches!(item, DrawItem::Line { .. }))
                .count(),
            8,
            "four sides, each with its halo"
        );
        assert_eq!(
            list.items
                .iter()
                .filter(|item| matches!(item, DrawItem::Dot { .. }))
                .count(),
            8,
            "four corners, each with its halo"
        );
        let expected = square.text(map.grid.measure_unit, map.grid.square_size as f32);
        assert_eq!(expected, "15.0 ft", "the side, not the area");
        let fill = list
            .items
            .iter()
            .find_map(|item| match item {
                DrawItem::Text { text, color, .. } if *color == MEASURE_COLOR => Some(text),
                _ => None,
            })
            .expect("the square's number");
        assert_eq!(*fill, expected);

        let players = Viewer::new(ViewOptions {
            player_view: true,
            ..Default::default()
        })
        .with_measure(Some(square))
        .build(&map, &projection());
        assert_eq!(
            players
                .items
                .iter()
                .filter(|item| matches!(item, DrawItem::Line { .. }))
                .count(),
            8
        );
        let players_text = players
            .items
            .iter()
            .find_map(|item| match item {
                DrawItem::Text { text, color, .. } if *color == MEASURE_COLOR => Some(text),
                _ => None,
            })
            .expect("the players' square number");
        assert_eq!(*players_text, expected);
    }

    #[test]
    fn the_shared_measurement_carries_its_number_only_when_it_is_given() {
        let map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        let measurement = pw_core::measure::Measurement {
            start: Point::new(140.0, 140.0),
            end: Point::new(350.0, 350.0),
            mode: pw_core::measure::MeasureMode::Line,
        };

        let off = Viewer::new(ViewOptions::default()).build(&map, &projection());
        assert!(
            !off.items
                .iter()
                .any(|item| matches!(item, DrawItem::Text { .. })),
            "off: no measurement and therefore no number"
        );

        let on = Viewer::new(ViewOptions::default())
            .with_measure(Some(measurement))
            .build(&map, &projection());
        assert!(
            on.items.iter().any(
                |item| matches!(item, DrawItem::Text { color, .. } if *color == MEASURE_COLOR)
            ),
            "on: the number is in the players' draw list"
        );
    }

    #[test]
    fn no_measurement_and_no_ping_means_no_transient_items() {
        let map = MapDocument::new("Test", GridSpec::new(70, 700, 700));
        let list = Viewer::new(ViewOptions::default()).build(&map, &projection());
        assert!(!list.items.iter().any(|item| matches!(
            item,
            DrawItem::Ping { .. }
                | DrawItem::Line { .. }
                | DrawItem::Circle { .. }
                | DrawItem::Dot { .. }
        )));
    }
}
