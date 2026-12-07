//! Pure domain model for Planeweaver.
//!
//! This crate is the single source of truth for what a *map projection* is.
//! It deliberately depends on nothing but `serde`, `uuid` and `thiserror`:
//!
//! * no UI framework types, so the desktop client (GPUI), the web client and
//!   the mobile clients can all read the same documents,
//! * no filesystem or network access, so it can run inside a WebAssembly
//!   sandbox and inside a plugin sandbox without extra grants,
//! * no GPU dependency, so the fog and projection maths are unit-testable
//!   and identical on every target.
//!
//! The desktop app, the web app and the backend all agree on the types in
//! this crate. The backend speaks the *wire* types in `pw-api`, which are a
//! projection of these types, never a fork of them.

pub mod brush;
pub mod character;
pub mod events;
pub mod fog;
pub mod fog_edit;
pub mod grid;
pub mod hlc;
pub mod map;
pub mod measure;
pub mod merge;
pub mod ping;
pub mod player_view;
pub mod projection;
pub mod token;

/// Errors produced by the domain layer.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("unknown grid cell ({0}, {1})")]
    CellOutOfBounds(u32, u32),
    #[error("invalid grid specification: {0}")]
    InvalidGrid(String),
    #[error("invalid projection: {0}")]
    InvalidProjection(String),
}

/// A geometric point in map-image pixel space.
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// An axis-aligned rectangle in map-image pixel space.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    pub fn intersects(&self, other: &Rect) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    /// Clamp `point` into this rectangle.
    pub fn clamp(&self, point: Point) -> Point {
        Point {
            x: point.x.clamp(self.x, self.right()),
            y: point.y.clamp(self.y, self.bottom()),
        }
    }
}

/// A point in screen (device) pixels.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ScreenPoint {
    pub x: f32,
    pub y: f32,
}
