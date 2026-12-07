//! The projection: how map-image space maps onto screen space.
//!
//! The projection is deliberately a tiny value type with no renderer
//! attached. The desktop client, the web client and the mobile clients all
//! compute the same numbers, which is what makes "the same map looks the
//! same everywhere" a checkable property rather than a hope.

use serde::{Deserialize, Serialize};

use crate::{CoreError, Point, Rect};

/// Where the camera is looking, in map-image pixels, and how far it is zoomed.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Camera {
    /// Map-image pixel at the centre of the viewport.
    pub center: Point,
    /// Screen pixels per map-image pixel. `1.0` is 100%.
    pub zoom: f32,
}

/// The area of the screen the projection is drawn into, in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Viewport {
    pub width: f32,
    pub height: f32,
    /// Device pixel ratio; the renderer multiplies by it, the maths does not.
    pub device_pixel_ratio: f32,
}

// Not derivable: the default zoom is 1.0, not 0.0.
#[allow(clippy::derivable_impls)]
impl Default for Camera {
    fn default() -> Self {
        Self {
            center: Point::new(0.0, 0.0),
            zoom: 1.0,
        }
    }
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            width: 1280.0,
            height: 720.0,
            device_pixel_ratio: 1.0,
        }
    }
}

/// A camera paired with the viewport it is projected into.
///
/// `rotation` turns the whole scene clockwise about the centre of the
/// viewport. It is zero for the DM's own camera, which is always north-up,
/// and it is the players' view's rotation when the players' window or its
/// preview resolves a [`crate::player_view::PlayerCamera`].
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Projection {
    pub camera: Camera,
    pub viewport: Viewport,
    /// Clockwise rotation of the map on the screen, in degrees.
    #[serde(default)]
    pub rotation: f32,
}

impl Projection {
    pub fn new(camera: Camera, viewport: Viewport) -> Self {
        Self {
            camera,
            viewport,
            rotation: 0.0,
        }
    }

    /// The same projection turned about the centre of the viewport.
    pub fn with_rotation(self, rotation: f32) -> Self {
        Self { rotation, ..self }
    }

    /// Convert a map-image pixel to a screen pixel (logical, not device).
    ///
    /// With a rotation, the map point is first turned clockwise about the
    /// camera's centre and then placed on the screen, which is exactly the
    /// players' frame's own mapping.
    pub fn map_to_screen(&self, point: Point) -> Point {
        let half = Point::new(self.viewport.width / 2.0, self.viewport.height / 2.0);
        let dx = (point.x - self.camera.center.x) * self.camera.zoom;
        let dy = (point.y - self.camera.center.y) * self.camera.zoom;
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        Point {
            x: half.x + cos * dx - sin * dy,
            y: half.y + sin * dx + cos * dy,
        }
    }

    /// Convert a screen pixel back to a map-image pixel.
    pub fn screen_to_map(&self, point: Point) -> Point {
        let half = Point::new(self.viewport.width / 2.0, self.viewport.height / 2.0);
        let dx = point.x - half.x;
        let dy = point.y - half.y;
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        Point {
            x: self.camera.center.x + (cos * dx + sin * dy) / self.camera.zoom,
            y: self.camera.center.y + (-sin * dx + cos * dy) / self.camera.zoom,
        }
    }

    /// The map-image rectangle currently visible, axis-aligned.
    ///
    /// An unrotated view's visible area is exactly this rectangle. A rotated
    /// one's is a turned rectangle, and this is its axis-aligned bounding
    /// box; the DM's camera never rotates, so clamping the camera to it is
    /// the unrotated case.
    pub fn visible_map_rect(&self) -> Rect {
        let half_w = self.viewport.width / 2.0 / self.camera.zoom;
        let half_h = self.viewport.height / 2.0 / self.camera.zoom;
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let width = (half_w * cos).abs() + (half_h * sin).abs();
        let height = (half_w * sin).abs() + (half_h * cos).abs();
        Rect::new(
            self.camera.center.x - width,
            self.camera.center.y - height,
            width * 2.0,
            height * 2.0,
        )
    }

    /// Pan the camera by a screen-space delta.
    pub fn pan_by_screen(&mut self, delta: Point) {
        self.camera.center.x -= delta.x / self.camera.zoom;
        self.camera.center.y -= delta.y / self.camera.zoom;
    }

    /// Zoom around a fixed screen point, so the map does not slide under the
    /// cursor. This is the behaviour every map viewer is expected to have.
    pub fn zoom_at(&mut self, screen_point: Point, factor: f32) -> Result<(), CoreError> {
        let target = self.camera.zoom * factor;
        if !target.is_finite() || target <= 0.0 {
            return Err(CoreError::InvalidProjection("zoom must be positive".into()));
        }
        let anchor = self.screen_to_map(screen_point);
        self.camera.zoom = target;
        let moved = self.map_to_screen(anchor);
        // Compensate so that `anchor` stays under `screen_point`.
        self.camera.center.x += (moved.x - screen_point.x) / target;
        self.camera.center.y += (moved.y - screen_point.y) / target;
        Ok(())
    }

    /// Clamp the camera so the map stays in view. `map_size` is the map image
    /// size in pixels.
    ///
    /// When the visible area is larger than the map, the map is centred
    /// instead of being pinned to an edge, which is what a DM expects when
    /// projecting onto a 4K TV from a 1080p map.
    pub fn clamp_to_map(&mut self, map_size: (f32, f32)) {
        let (w, h) = map_size;
        let rect = self.visible_map_rect();
        if rect.width >= w {
            self.camera.center.x = w / 2.0;
        } else {
            let min = rect.width / 2.0;
            let max = (w - rect.width / 2.0).max(min);
            self.camera.center.x = self.camera.center.x.clamp(min, max);
        }
        if rect.height >= h {
            self.camera.center.y = h / 2.0;
        } else {
            let min = rect.height / 2.0;
            let max = (h - rect.height / 2.0).max(min);
            self.camera.center.y = self.camera.center.y.clamp(min, max);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_and_screen_round_trip() {
        let projection = Projection::new(
            Camera {
                center: Point::new(500.0, 300.0),
                zoom: 2.0,
            },
            Viewport {
                width: 1920.0,
                height: 1080.0,
                device_pixel_ratio: 1.0,
            },
        );
        let map = Point::new(123.0, 456.0);
        let screen = projection.map_to_screen(map);
        let back = projection.screen_to_map(screen);
        assert!((back.x - map.x).abs() < 0.001);
        assert!((back.y - map.y).abs() < 0.001);
    }

    #[test]
    fn zooming_keeps_the_point_under_the_cursor() {
        let mut projection = Projection::new(
            Camera {
                center: Point::new(500.0, 300.0),
                zoom: 1.0,
            },
            Viewport::default(),
        );
        let cursor = Point::new(800.0, 400.0);
        let before = projection.screen_to_map(cursor);
        projection.zoom_at(cursor, 1.5).unwrap();
        let after = projection.screen_to_map(cursor);
        assert!((after.x - before.x).abs() < 0.01);
        assert!((after.y - before.y).abs() < 0.01);
    }

    #[test]
    fn panning_moves_the_map_with_the_pointer() {
        let mut projection = Projection::default();
        projection.camera.center = Point::new(100.0, 100.0);
        projection.pan_by_screen(Point::new(50.0, 0.0));
        assert_eq!(projection.camera.center.x, 50.0);
    }

    #[test]
    fn a_rotated_projection_round_trips_and_turns_about_the_centre() {
        let projection = Projection::new(
            Camera {
                center: Point::new(300.0, 200.0),
                zoom: 2.0,
            },
            Viewport {
                width: 800.0,
                height: 600.0,
                device_pixel_ratio: 1.0,
            },
        )
        .with_rotation(37.0);

        let centre = projection.map_to_screen(projection.camera.center);
        assert!((centre.x - 400.0).abs() < 1e-4);
        assert!((centre.y - 300.0).abs() < 1e-4);

        for point in [
            Point::new(0.0, 0.0),
            Point::new(700.0, 500.0),
            Point::new(-40.0, 260.0),
        ] {
            let back = projection.screen_to_map(projection.map_to_screen(point));
            assert!((back.x - point.x).abs() < 1e-3);
            assert!((back.y - point.y).abs() < 1e-3);
        }

        // A quarter turn puts a point to the map's right below the centre on
        // screen, because the y axis points down.
        let right = Projection::new(
            Camera {
                center: Point::new(0.0, 0.0),
                zoom: 1.0,
            },
            Viewport {
                width: 100.0,
                height: 100.0,
                device_pixel_ratio: 1.0,
            },
        )
        .with_rotation(90.0)
        .map_to_screen(Point::new(10.0, 0.0));
        assert!((right.x - 50.0).abs() < 1e-4);
        assert!((right.y - 60.0).abs() < 1e-4);
    }

    #[test]
    fn a_rotated_visible_rect_is_the_turned_box_s_bounds() {
        let projection = Projection::new(
            Camera {
                center: Point::new(0.0, 0.0),
                zoom: 1.0,
            },
            Viewport {
                width: 100.0,
                height: 50.0,
                device_pixel_ratio: 1.0,
            },
        )
        .with_rotation(90.0);
        // A 100x50 view turned a quarter turn occupies 50x100 on the map.
        let rect = projection.visible_map_rect();
        assert!((rect.width - 50.0).abs() < 1e-4);
        assert!((rect.height - 100.0).abs() < 1e-4);
    }
}
