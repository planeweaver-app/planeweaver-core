//! The players' camera: where the players' window looks, kept apart from the
//! DM's camera.
//!
//! The two cameras never fight because they are different values. The DM's
//! camera is a [`crate::projection::Camera`] that the DM pans and zooms; this
//! one is document state, saved per map, and the players' window derives its
//! own transform from it. Nothing the DM does to their camera enters this
//! module, and [`PlayerCamera::from_view`] has no argument through which it
//! could.
//!
//! The model is the existing application's: a centre in map-image pixels, a
//! `scale` that is a multiplier over the players' **own fit** (`1.0` means the
//! whole map is visible when the frame is upright), and a rotation in degrees.
//! `scale` is therefore not a zoom in screen pixels: it says nothing about how
//! large the players' window is, which is why a projector and a tablet show
//! the same centre at the same zoom and the wider one simply sees more.
//!
//! # The frame is an aspect, not a size
//!
//! The players' window reports its **aspect**; the view does not store it,
//! because a window can be resized without the DM's framing changing. Given
//! the map's size and that aspect, the frame's size at scale one is known in
//! map pixels ([`player_fit_size`]): the map fills the frame's width or its
//! height, whichever is the tighter constraint, and the other side follows
//! the aspect. Scaling shrinks the visible span; rotation turns it.
//! [`PlayerCamera`] is that resolved camera, and it converts a map point into
//! the frame's own coordinates and back.
//!
//! # What this is for
//!
//! The DM's tool draws the players' frame as a rectangle over the map: move
//! it ([`PlayerView::with_center`]), resize it ([`PlayerView::with_scale`]),
//! rotate it ([`PlayerView::with_rotation`]). A dragged, rotated rectangle in
//! map coordinates becomes a view with [`PlayerView::for_rect`], and a view
//! becomes the rectangle the DM sees with [`PlayerCamera::visible_rect`]. The
//! two directions round-trip, which is what lets the rectangle be the data.

use serde::{Deserialize, Serialize};

use crate::Point;

/// The smallest players' zoom: the upright map fits the frame.
pub const MIN_PLAYER_SCALE: f32 = 1.0;

/// The largest players' zoom, matching the existing application's limit.
pub const MAX_PLAYER_SCALE: f32 = 20.0;

/// Where the players' window looks, as document state.
///
/// The values are the existing application's `viewState {cx, cy, scale,
/// rotation}`: a centre in map-image pixels, a zoom as a multiple of the
/// players' own fit, and a clockwise rotation in degrees. It is stored with
/// the map, so it is part of a save and a load, and it is separate from the
/// DM's camera, so the DM's zoom cannot move the players' picture.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PlayerView {
    /// Map-image pixel at the centre of the players' frame.
    pub center: Point,
    /// Zoom as a multiple of the players' fit, kept inside
    /// [`MIN_PLAYER_SCALE`]..=[`MAX_PLAYER_SCALE`].
    pub scale: f32,
    /// Clockwise rotation of the map on the players' screen, in degrees,
    /// kept inside `[0, 360)`.
    pub rotation: f32,
}

impl PlayerView {
    /// The view that shows the whole map: scale one, upright, centred.
    ///
    /// This is also what a document without a stored view resolves to, which
    /// is why it takes the map's size: "fit" is a fact about the map, not a
    /// constant.
    pub fn fit(map_size: (f32, f32)) -> Self {
        Self {
            center: Point::new(map_size.0 / 2.0, map_size.1 / 2.0),
            scale: MIN_PLAYER_SCALE,
            rotation: 0.0,
        }
    }

    /// A view, with the scale and rotation clamped to their ranges.
    ///
    /// Clamping here rather than at the caller keeps a bad value out of the
    /// document: every constructor and every setter goes through it.
    pub fn new(center: Point, scale: f32, rotation: f32) -> Self {
        Self {
            center,
            scale,
            rotation,
        }
        .clamped()
    }

    /// The same view with the scale and rotation clamped to their ranges.
    pub fn clamped(self) -> Self {
        Self {
            center: self.center,
            scale: clamp_scale(self.scale),
            rotation: normalize_rotation(self.rotation),
        }
    }

    /// The same view centred on another map pixel.
    pub fn with_center(self, center: Point) -> Self {
        Self { center, ..self }.clamped()
    }

    /// The same view at another scale, clamped.
    pub fn with_scale(self, scale: f32) -> Self {
        Self { scale, ..self }.clamped()
    }

    /// The same view turned to another angle, normalised into `[0, 360)`.
    pub fn with_rotation(self, rotation: f32) -> Self {
        Self { rotation, ..self }.clamped()
    }

    /// The view that shows exactly `rect` in a frame of `aspect`.
    ///
    /// This is the inverse of [`PlayerCamera::visible_rect`], and it is what
    /// makes the DM's "screen-sized rectangle" expressible as data: the
    /// rectangle is the players' frame placed on the map.
    ///
    /// `aspect` is the players' frame width divided by its height. For a
    /// rectangle of the frame's own shape — which is what a screen-sized
    /// rectangle is — its width and height ask for the same scale and the
    /// camera shows it exactly. The frame's shape is fixed, so a rectangle of
    /// another shape cannot be shown exactly; it is shown with **all of it**
    /// inside the frame, at the smaller of the two scales its sides ask for,
    /// because cropping a rectangle the DM drew would hide part of what they
    /// chose.
    ///
    /// The rotation is the rectangle's own, turned the other way: the map
    /// turns clockwise in the players' window, so their frame's top edge
    /// points the other way on the DM's north-up map.
    ///
    /// A rectangle larger than the fit or smaller than the fit at
    /// [`MAX_PLAYER_SCALE`] is shown at the corresponding limit, because the
    /// model cannot zoom out past the whole map or in past twenty times its
    /// fit.
    pub fn for_rect(rect: &OrientedRect, map_size: (f32, f32), aspect: f32) -> Self {
        let (fit_width, fit_height) = player_fit_size(map_size, aspect);
        let by_width = if rect.width.is_finite() && rect.width > 0.0 {
            Some(fit_width / rect.width)
        } else {
            None
        };
        let by_height = if rect.height.is_finite() && rect.height > 0.0 {
            Some(fit_height / rect.height)
        } else {
            None
        };
        let scale = match (by_width, by_height) {
            (Some(by_width), Some(by_height)) => by_width.min(by_height),
            (Some(by_width), None) => by_width,
            (None, Some(by_height)) => by_height,
            (None, None) => MAX_PLAYER_SCALE,
        };
        Self::new(rect.center, scale, -rect.rotation)
    }
}

/// A rectangle placed in map-image space, turned about its centre.
///
/// The counterpart of the players' frame when the DM draws it on their own
/// north-up map: `width` and `height` are measured along the rectangle's own
/// axes, and `rotation` is the clockwise angle of the width axis in map
/// coordinates. Its four corners are [`OrientedRect::corners`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrientedRect {
    /// Map-image pixel at the rectangle's centre.
    pub center: Point,
    /// Extent along the rectangle's own x axis, in map pixels.
    pub width: f32,
    /// Extent along the rectangle's own y axis, in map pixels.
    pub height: f32,
    /// Clockwise angle of the width axis in map coordinates, in degrees.
    pub rotation: f32,
}

impl OrientedRect {
    /// The four corners, clockwise from the top-left of the rectangle's own
    /// frame, in map-image pixels.
    pub fn corners(&self) -> [Point; 4] {
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        let half_width = self.width / 2.0;
        let half_height = self.height / 2.0;
        let corner = |x: f32, y: f32| {
            Point::new(
                self.center.x + cos * x - sin * y,
                self.center.y + sin * x + cos * y,
            )
        };
        [
            corner(-half_width, -half_height),
            corner(half_width, -half_height),
            corner(half_width, half_height),
            corner(-half_width, half_height),
        ]
    }
}

/// The players' camera, resolved against the map and the frame's aspect.
///
/// `width` and `height` are the **visible map span** in map pixels, measured
/// along the frame's own axes. They are not an axis-aligned rectangle when
/// `rotation` is not zero; [`PlayerCamera::visible_rect`] carries the
/// rotation, and [`PlayerCamera::corners`] has the four corners.
///
/// Frame coordinates run from `0..width` across and `0..height` down, in map
/// pixels; a backend whose window is `pixels` tall multiplies by
/// `pixels / height` to draw them. The units are the camera's current span,
/// not the frame at scale one: that one is [`player_fit_size`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerCamera {
    /// Map-image pixel at the centre of the players' frame.
    pub center: Point,
    /// Visible map span across the frame, in map pixels.
    pub width: f32,
    /// Visible map span down the frame, in map pixels.
    pub height: f32,
    /// Clockwise rotation of the map on the players' screen, in degrees.
    pub rotation: f32,
}

impl PlayerCamera {
    /// Resolve a stored view for a map and a players' frame aspect.
    ///
    /// The view is clamped first, so a value that reached the document
    /// without going through [`PlayerView::new`] still produces a valid
    /// camera. `aspect` is the frame width divided by its height; a
    /// non-positive or non-finite aspect falls back to the map's own, which
    /// makes the fit show the map exactly.
    pub fn from_view(view: &PlayerView, map_size: (f32, f32), aspect: f32) -> Self {
        let view = view.clamped();
        let (fit_width, fit_height) = player_fit_size(map_size, aspect);
        Self {
            center: view.center,
            width: fit_width / view.scale,
            height: fit_height / view.scale,
            rotation: view.rotation,
        }
    }

    /// The visible map area as a turned rectangle in map coordinates.
    ///
    /// Its rotation is the negated camera rotation: when the map turns
    /// clockwise on the players' screen, the visible area turns the other way
    /// on a north-up map.
    pub fn visible_rect(&self) -> OrientedRect {
        OrientedRect {
            center: self.center,
            width: self.width,
            height: self.height,
            rotation: normalize_rotation(-self.rotation),
        }
    }

    /// The four corners of the visible area, in map-image pixels.
    ///
    /// Clockwise from the top-left of the players' frame.
    pub fn corners(&self) -> [Point; 4] {
        [
            self.frame_to_map(Point::new(0.0, 0.0)),
            self.frame_to_map(Point::new(self.width, 0.0)),
            self.frame_to_map(Point::new(self.width, self.height)),
            self.frame_to_map(Point::new(0.0, self.height)),
        ]
    }

    /// Map-image pixel to a point in the players' frame.
    pub fn map_to_frame(&self, point: Point) -> Point {
        let dx = point.x - self.center.x;
        let dy = point.y - self.center.y;
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        Point::new(
            self.width / 2.0 + cos * dx - sin * dy,
            self.height / 2.0 + sin * dx + cos * dy,
        )
    }

    /// A point in the players' frame back to a map-image pixel.
    pub fn frame_to_map(&self, point: Point) -> Point {
        let dx = point.x - self.width / 2.0;
        let dy = point.y - self.height / 2.0;
        let (sin, cos) = self.rotation.to_radians().sin_cos();
        Point::new(
            self.center.x + cos * dx + sin * dy,
            self.center.y - sin * dx + cos * dy,
        )
    }
}

/// The players' frame at scale one, in map pixels.
///
/// The whole map has to fit inside the frame, so the tighter dimension
/// decides: a map wider than the frame fills the frame's width, and one
/// taller than the frame fills its height. The other side follows the
/// aspect, which is why the frame's size in map pixels is knowable from its
/// shape alone.
///
/// A non-positive map or aspect falls back sensibly rather than producing
/// infinities: a degenerate map has a zero-sized frame, and a bad aspect uses
/// the map's own, which makes the frame exactly the map.
pub fn player_fit_size(map_size: (f32, f32), aspect: f32) -> (f32, f32) {
    let (width, height) = map_size;
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return (width.max(0.0), height.max(0.0));
    }
    let map_aspect = width / height;
    let aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect
    } else {
        map_aspect
    };
    if map_aspect >= aspect {
        // The map is at least as wide as the frame: fill the width.
        (width, width / aspect)
    } else {
        // The map is narrower than the frame: fill the height.
        (aspect * height, height)
    }
}

/// Keep a scale inside the players' zoom range.
fn clamp_scale(scale: f32) -> f32 {
    if scale.is_nan() {
        MIN_PLAYER_SCALE
    } else {
        scale.clamp(MIN_PLAYER_SCALE, MAX_PLAYER_SCALE)
    }
}

/// Fold an angle into `[0, 360)`, and a non-finite one to zero.
fn normalize_rotation(rotation: f32) -> f32 {
    if !rotation.is_finite() {
        return 0.0;
    }
    let normalized = rotation % 360.0;
    if normalized < 0.0 {
        normalized + 360.0
    } else {
        normalized
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::{Camera, Projection};

    const MAP: (f32, f32) = (700.0, 500.0);
    const ASPECT: f32 = 16.0 / 9.0;
    const EPSILON: f32 = 1e-4;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < EPSILON
    }

    fn close_point(a: Point, b: Point) -> bool {
        close(a.x, b.x) && close(a.y, b.y)
    }

    #[test]
    fn fit_is_the_whole_map_at_scale_one_upright() {
        let view = PlayerView::fit(MAP);
        assert!(close_point(view.center, Point::new(350.0, 250.0)));
        assert_eq!(view.scale, 1.0);
        assert_eq!(view.rotation, 0.0);

        let camera = PlayerCamera::from_view(&view, MAP, ASPECT);
        // The whole map is inside the frame, and it touches it on the tighter
        // side, so this is a fit and not a zoom-out.
        assert!(camera.width >= MAP.0 - EPSILON);
        assert!(camera.height >= MAP.1 - EPSILON);
        assert!(close(camera.width, MAP.0) || close(camera.height, MAP.1));
        // The map is centred in the frame.
        assert!(close_point(camera.visible_rect().center, view.center));
    }

    #[test]
    fn an_aspect_change_keeps_the_centre_and_the_scale() {
        // A window can be resized without the DM's framing changing: the
        // view is the same value, and only the frame's shape differs. At
        // scale one the frame still contains the whole map and is tight on
        // one side, so a resize shows more, never a zoom.
        let view = PlayerView::fit(MAP);
        for aspect in [0.5, 1.0, 16.0 / 9.0, 2.0] {
            let camera = PlayerCamera::from_view(&view, MAP, aspect);
            assert!(
                close_point(camera.center, view.center),
                "the centre is kept"
            );
            assert!(
                close(camera.width / camera.height, aspect),
                "the frame keeps its aspect at {aspect}"
            );
            assert!(
                camera.width >= MAP.0 - EPSILON && camera.height >= MAP.1 - EPSILON,
                "the whole map is inside a scale-one frame of aspect {aspect}"
            );
            assert!(
                close(camera.width, MAP.0) || close(camera.height, MAP.1),
                "the frame is tight on one side at aspect {aspect}"
            );
        }

        // At any scale, the span is the fit divided by the same scale, so the
        // zoom is unchanged by the aspect; a wider frame simply sees more.
        let view = PlayerView::new(Point::new(100.0, 200.0), 3.0, 0.0);
        let narrow = PlayerCamera::from_view(&view, MAP, 16.0 / 9.0);
        let wide = PlayerCamera::from_view(&view, MAP, 2.0);
        assert!(close_point(narrow.center, wide.center));
        assert!(close(narrow.height, wide.height));
        assert!(wide.width > narrow.width);
        assert!(close(
            narrow.height,
            player_fit_size(MAP, 16.0 / 9.0).1 / 3.0
        ));
    }

    #[test]
    fn scale_two_shows_half_the_span_of_scale_one() {
        let fit = PlayerView::fit(MAP);
        let one = PlayerCamera::from_view(&fit, MAP, ASPECT);
        let two = PlayerCamera::from_view(&fit.with_scale(2.0), MAP, ASPECT);

        assert!(close(two.width, one.width / 2.0));
        assert!(close(two.height, one.height / 2.0));
        assert!(close_point(two.center, one.center), "zooming does not pan");
    }

    #[test]
    fn a_quarter_turn_turns_the_visible_rectangle() {
        let fit = PlayerView::fit(MAP);
        let upright = PlayerCamera::from_view(&fit, MAP, ASPECT);
        let turned = PlayerCamera::from_view(&fit.with_rotation(90.0), MAP, ASPECT);

        // The visible area has the same span and centre; only its orientation
        // changes, and it changes by the other direction on the map.
        assert!(close(
            turned.visible_rect().width,
            upright.visible_rect().width
        ));
        assert!(close(
            turned.visible_rect().height,
            upright.visible_rect().height
        ));
        assert!(close_point(
            turned.visible_rect().center,
            upright.visible_rect().center
        ));
        assert!(close(turned.visible_rect().rotation, 270.0));

        // Turning the frame a quarter turn clockwise turns its top edge to
        // the map's left: the corners are the upright ones turned the other
        // way about the centre.
        let upright_corners = upright.corners();
        let turned_corners = turned.corners();
        for (before, after) in upright_corners.iter().zip(turned_corners.iter()) {
            let dx = before.x - upright.center.x;
            let dy = before.y - upright.center.y;
            // A quarter turn counter-clockwise in y-down coordinates:
            // (x, y) -> (y, -x).
            assert!(close_point(
                *after,
                Point::new(upright.center.x + dy, upright.center.y - dx)
            ));
        }
    }

    #[test]
    fn clamping_keeps_the_scale_and_the_rotation_in_range() {
        let center = Point::new(10.0, 20.0);
        assert_eq!(PlayerView::new(center, 0.5, 0.0).scale, MIN_PLAYER_SCALE);
        assert_eq!(PlayerView::new(center, 21.0, 0.0).scale, MAX_PLAYER_SCALE);
        assert_eq!(
            PlayerView::new(center, f32::NAN, 0.0).scale,
            MIN_PLAYER_SCALE
        );

        assert_eq!(PlayerView::new(center, 1.0, -90.0).rotation, 270.0);
        assert_eq!(PlayerView::new(center, 1.0, 360.0).rotation, 0.0);
        assert_eq!(PlayerView::new(center, 1.0, 725.0).rotation, 5.0);
        assert_eq!(PlayerView::new(center, 1.0, f32::NAN).rotation, 0.0);
        // A value that did not go through the constructor is clamped when
        // the camera resolves it, so a hand-edited document cannot escape.
        let raw = PlayerView {
            center,
            scale: 100.0,
            rotation: -1.0,
        };
        let camera = PlayerCamera::from_view(&raw, MAP, ASPECT);
        assert_eq!(
            camera.width,
            player_fit_size(MAP, ASPECT).0 / MAX_PLAYER_SCALE
        );
        assert_eq!(camera.rotation, 359.0);
    }

    #[test]
    fn the_dm_camera_cannot_move_the_players_camera() {
        // The players' camera is a function of the stored view, the map and
        // the frame's aspect. There is no argument for the DM's camera, and
        // moving the DM's camera leaves the result identical.
        let view = PlayerView::new(Point::new(170.0, 260.0), 3.5, 40.0);
        let before = PlayerCamera::from_view(&view, MAP, ASPECT);

        let mut dm = Projection {
            camera: Camera {
                center: Point::new(10.0, 20.0),
                zoom: 6.0,
            },
            ..Projection::default()
        };
        dm.pan_by_screen(Point::new(300.0, 150.0));
        dm.zoom_at(Point::new(100.0, 100.0), 1.7)
            .expect("a valid zoom");

        let after = PlayerCamera::from_view(&view, MAP, ASPECT);
        assert_eq!(before, after);
    }

    #[test]
    fn the_frame_and_the_map_convert_back_and_forth() {
        let view = PlayerView::new(Point::new(123.0, 456.0), 6.5, 123.0);
        let camera = PlayerCamera::from_view(&view, MAP, ASPECT);

        for point in [
            Point::new(0.0, 0.0),
            Point::new(700.0, 500.0),
            Point::new(-40.0, 260.0),
        ] {
            let back = camera.frame_to_map(camera.map_to_frame(point));
            assert!(close_point(back, point), "{point:?} came back as {back:?}");
        }
        // The centre of the map is the centre of the frame.
        assert!(close_point(
            camera.map_to_frame(view.center),
            Point::new(camera.width / 2.0, camera.height / 2.0)
        ));
    }

    #[test]
    fn the_visible_rectangle_has_the_cameras_corners() {
        let view = PlayerView::new(Point::new(300.0, 240.0), 2.0, 30.0);
        let camera = PlayerCamera::from_view(&view, MAP, ASPECT);
        let rect = camera.visible_rect();
        for (from_rect, from_camera) in rect.corners().iter().zip(camera.corners().iter()) {
            assert!(close_point(*from_rect, *from_camera));
        }
    }

    #[test]
    fn a_view_round_trips_through_its_camera() {
        for (scale, rotation) in [(1.0, 0.0), (2.0, 90.0), (7.5, 215.0), (20.0, 359.0)] {
            let view = PlayerView::new(Point::new(123.0, 456.0), scale, rotation);
            let camera = PlayerCamera::from_view(&view, MAP, ASPECT);
            let back = PlayerView::for_rect(&camera.visible_rect(), MAP, ASPECT);

            assert!(close_point(back.center, view.center));
            assert!(
                close(back.scale, view.scale),
                "scale {scale} became {}",
                back.scale
            );
            assert!(
                close(back.rotation, view.rotation),
                "rotation {rotation} became {}",
                back.rotation
            );
        }
    }

    #[test]
    fn the_inverse_shows_exactly_the_rectangle_the_dm_drew() {
        // A frame-shaped box the DM moved, resized and rotated in map space.
        let (frame_width, frame_height) = player_fit_size(MAP, ASPECT);
        let rect = OrientedRect {
            center: Point::new(250.0, 260.0),
            width: frame_width / 4.0,
            height: frame_height / 4.0,
            rotation: 30.0,
        };

        let view = PlayerView::for_rect(&rect, MAP, ASPECT);
        let shown = PlayerCamera::from_view(&view, MAP, ASPECT).visible_rect();

        assert!(close_point(shown.center, rect.center));
        assert!(close(shown.width, rect.width));
        assert!(close(shown.height, rect.height));
        assert!(close(shown.rotation, rect.rotation));
        // And the box's own corners are the frame's corners on the map.
        let camera = PlayerCamera::from_view(&view, MAP, ASPECT);
        for (from_box, from_camera) in rect.corners().iter().zip(camera.corners().iter()) {
            assert!(close_point(*from_box, *from_camera));
        }
    }

    #[test]
    fn a_box_of_another_shape_is_shown_whole_inside_the_frame() {
        // The frame's shape is fixed, so a box the DM stretched cannot be
        // shown exactly. It must not be cropped: every corner of the box is
        // inside the players' frame.
        let (frame_width, frame_height) = player_fit_size(MAP, ASPECT);
        for (width, height) in [
            (frame_width / 2.0, frame_height / 8.0),
            (frame_width / 8.0, frame_height / 2.0),
        ] {
            let rect = OrientedRect {
                center: Point::new(250.0, 260.0),
                width,
                height,
                rotation: 30.0,
            };
            let view = PlayerView::for_rect(&rect, MAP, ASPECT);
            let camera = PlayerCamera::from_view(&view, MAP, ASPECT);
            for corner in rect.corners() {
                let in_frame = camera.map_to_frame(corner);
                assert!(
                    in_frame.x >= -EPSILON
                        && in_frame.x <= camera.width + EPSILON
                        && in_frame.y >= -EPSILON
                        && in_frame.y <= camera.height + EPSILON,
                    "a corner at {in_frame:?} is outside the frame {}x{}",
                    camera.width,
                    camera.height
                );
            }
            // Tight on the side that asked for the smaller scale, not shrunk
            // further than the box needs.
            assert!(
                close(camera.width, width) || close(camera.height, height),
                "the frame is as tight as the box allows"
            );
        }
    }

    #[test]
    fn the_inverse_clamps_a_box_outside_the_zoom_range() {
        let (frame_width, frame_height) = player_fit_size(MAP, ASPECT);
        // Bigger than the whole map: scale would be below one.
        let huge = OrientedRect {
            center: Point::new(350.0, 250.0),
            width: frame_width * 2.0,
            height: frame_height * 2.0,
            rotation: 0.0,
        };
        assert_eq!(
            PlayerView::for_rect(&huge, MAP, ASPECT).scale,
            MIN_PLAYER_SCALE
        );

        // Smaller than the fit at twenty times: scale would be above twenty.
        let tiny = OrientedRect {
            width: frame_width / 40.0,
            height: frame_height / 40.0,
            ..huge
        };
        assert_eq!(
            PlayerView::for_rect(&tiny, MAP, ASPECT).scale,
            MAX_PLAYER_SCALE
        );
    }

    #[test]
    fn a_degenerate_aspect_falls_back_to_the_maps_own() {
        // No window has a zero or negative aspect; a bad number must not
        // produce an infinite or negative frame.
        for aspect in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            let (width, height) = player_fit_size(MAP, aspect);
            assert_eq!((width, height), MAP);
        }
        assert_eq!(player_fit_size((0.0, 0.0), ASPECT), (0.0, 0.0));
    }
}
