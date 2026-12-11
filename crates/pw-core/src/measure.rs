//! The Measure tool's geometry: a distance on the map, never in the document.
//!
//! A measurement is local view state like the camera. It is not a fog edit,
//! it is never saved, and changing the tool drops it. The types live here so
//! the player view, the DM's chrome and the renderer all read the same
//! geometry; the application decides whether a measurement exists and who
//! may see it.

use crate::grid::MeasureUnit;
use crate::Point;

/// How large one grid square is in the world.
///
/// A map document carries the square's size in pixels, not its physical
/// size; the original tabletop unit is a 5-foot square, so that is the
/// default.
pub const DEFAULT_CELL_FEET: f32 = 5.0;

/// Feet in one metre, to the definition. 5 ft is 1.524 m.
pub const FEET_TO_METRES: f32 = 0.3048;

/// The angle of a cone's opening, in degrees.
///
/// Fifth edition's spell areas are written as a 53-degree cone, which is the
/// angle a grid cone drawn from one square to the next actually sits at. The
/// measurement is the cone's **full** opening: each side is
/// [`CONE_HALF_ANGLE`] from the axis.
pub const CONE_DEGREES: f32 = 53.0;

/// Half a cone's opening, in radians.
pub const CONE_HALF_ANGLE: f32 = CONE_DEGREES / 2.0 * (std::f32::consts::PI / 180.0);

/// What a Measure drag draws.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MeasureMode {
    /// A straight line between the two ends: the distance.
    #[default]
    Line,
    /// A circle from the centre to the pointer: the radius.
    Circle,
    /// A cone from the first point, opening along the drag: the length.
    Cone,
    /// An axis-aligned square from the first corner to the pointer: the side.
    Square,
}

/// A measurement the DM can see on their map.
///
/// The points are map-image pixels, so zooming or panning moves the drawing
/// with the map instead of leaving it pinned to the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measurement {
    pub start: Point,
    pub end: Point,
    pub mode: MeasureMode,
}

impl Measurement {
    /// The drag's larger axis-aligned span, in map pixels.
    ///
    /// It is the square's side: the drag's longer dimension wins, and the
    /// shorter one only decides which way the square grows.
    pub fn side_pixels(&self) -> f32 {
        (self.end.x - self.start.x)
            .abs()
            .max((self.end.y - self.start.y).abs())
    }

    /// The line's length, the circle's radius, the cone's length along its
    /// axis, or the square's side, in map pixels.
    pub fn pixels(&self) -> f32 {
        match self.mode {
            MeasureMode::Square => self.side_pixels(),
            _ => (self.end.x - self.start.x).hypot(self.end.y - self.start.y),
        }
    }

    /// The square's four corners, starting at the drag's anchor and going
    /// round the shape.
    ///
    /// The drag's larger dimension is the side, and each axis grows in the
    /// direction the pointer moved, so the anchor is always a corner. A drag
    /// with no extent on an axis grows that axis in the positive direction.
    pub fn square_corners(&self) -> [Point; 4] {
        let side = self.side_pixels();
        let x = if self.end.x < self.start.x { -1.0 } else { 1.0 };
        let y = if self.end.y < self.start.y { -1.0 } else { 1.0 };
        [
            self.start,
            Point::new(self.start.x + x * side, self.start.y),
            Point::new(self.start.x + x * side, self.start.y + y * side),
            Point::new(self.start.x, self.start.y + y * side),
        ]
    }

    /// Whether `point` lies inside the square, its edges included.
    pub fn square_contains(&self, point: Point) -> bool {
        let corners = self.square_corners();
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
        let max_y = corners
            .iter()
            .map(|corner| corner.y)
            .fold(f32::NEG_INFINITY, f32::max);
        point.x >= min_x - 1e-6
            && point.x <= max_x + 1e-6
            && point.y >= min_y - 1e-6
            && point.y <= max_y + 1e-6
    }

    /// A cone's apex: the first point of the drag.
    ///
    /// It is the same point the line starts at, so a cone and a line dragged
    /// from the same place agree on where the caster stands.
    pub fn apex(&self) -> Point {
        self.start
    }

    /// The angle of the drag, in radians, from the apex through [`end`].
    ///
    /// A zero-length drag has no direction; it reads as zero, pointing right,
    /// which only matters for a one-frame cone that has no length anyway.
    ///
    /// [`end`]: Measurement::end
    pub fn axis_angle(&self) -> f32 {
        (self.end.y - self.start.y).atan2(self.end.x - self.start.x)
    }

    /// The two points where the cone's sides meet its far arc.
    ///
    /// The arc is centred on the drag's direction, opens [`CONE_HALF_ANGLE`]
    /// either side, and sits at the drag's distance from the apex. The first
    /// point is the left side looking along the drag.
    pub fn cone_arc(&self) -> (Point, Point) {
        let length = self.pixels();
        let axis = self.axis_angle();
        let side = |offset: f32| {
            let angle = axis + offset;
            Point::new(
                self.start.x + length * angle.cos(),
                self.start.y + length * angle.sin(),
            )
        };
        (side(-CONE_HALF_ANGLE), side(CONE_HALF_ANGLE))
    }

    /// The points along a cone's far arc, from its left side to its right.
    ///
    /// `segments` is the number of straight pieces a backend that has no arc
    /// primitive draws. One is a chord between the two sides; more follows
    /// the curve. The endpoints are always the exact [`cone_arc`] points, so
    /// the sides and the arc meet without a gap.
    ///
    /// [`cone_arc`]: Measurement::cone_arc
    pub fn cone_arc_points(&self, segments: usize) -> Vec<Point> {
        let segments = segments.max(1);
        let length = self.pixels();
        let axis = self.axis_angle();
        (0..=segments)
            .map(|step| {
                let angle =
                    axis - CONE_HALF_ANGLE + 2.0 * CONE_HALF_ANGLE * step as f32 / segments as f32;
                Point::new(
                    self.start.x + length * angle.cos(),
                    self.start.y + length * angle.sin(),
                )
            })
            .collect()
    }

    /// Whether `point` lies inside the cone, apex and far arc included.
    ///
    /// The test is the shape's own: inside the drag's distance from the apex,
    /// and within [`CONE_HALF_ANGLE`] of its direction. A point behind the
    /// apex is outside however close it is.
    pub fn cone_contains(&self, point: Point) -> bool {
        let dx = point.x - self.start.x;
        let dy = point.y - self.start.y;
        let distance = dx.hypot(dy);
        let length = self.pixels();
        if length <= f32::EPSILON {
            return distance <= f32::EPSILON;
        }
        if distance > length {
            return false;
        }
        // Fold the difference into (-π, π] so a drag pointing left does not
        // read as a difference of two turns.
        let mut difference = dy.atan2(dx) - self.axis_angle();
        while difference > std::f32::consts::PI {
            difference -= std::f32::consts::TAU;
        }
        while difference <= -std::f32::consts::PI {
            difference += std::f32::consts::TAU;
        }
        difference.abs() <= CONE_HALF_ANGLE + 1e-6
    }

    /// The measured distance in the map's unit: the line's length, the
    /// circle's radius, the cone's length along its axis, or the square's
    /// side.
    ///
    /// `square_pixels` is the grid's square size in map pixels; one square is
    /// [`DEFAULT_CELL_FEET`] feet.
    pub fn distance(&self, unit: MeasureUnit, square_pixels: f32) -> f32 {
        let square = square_pixels.max(1.0);
        let feet = self.pixels() / square * DEFAULT_CELL_FEET;
        match unit {
            MeasureUnit::Feet => feet,
            MeasureUnit::Metres => feet * FEET_TO_METRES,
        }
    }

    /// How many grid squares the measurement spans.
    ///
    /// A square is a tabletop unit, not a physical one, so it is the same
    /// number in either measure unit and is what a DM counting a spell's
    /// reach reads first.
    pub fn squares(&self, square_pixels: f32) -> f32 {
        self.pixels() / square_pixels.max(1.0)
    }

    /// The distance as the chrome shows it.
    ///
    /// A line and a circle show the map's unit alone; a cone also shows the
    /// squares it spans, because a spell's area is counted in squares at the
    /// table. The squares are the same grid step the distance is derived
    /// from, so the two numbers cannot disagree.
    pub fn text(&self, unit: MeasureUnit, square_pixels: f32) -> String {
        let distance = self.distance(unit, square_pixels);
        let measure = match unit {
            MeasureUnit::Feet => format!("{distance:.1} ft"),
            MeasureUnit::Metres => format!("{distance:.2} m"),
        };
        if self.mode == MeasureMode::Cone {
            format!("{measure} \u{b7} {:.1} sq", self.squares(square_pixels))
        } else {
            measure
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_five_foot_square_is_a_grid_step() {
        let measurement = Measurement {
            start: Point::new(0.0, 0.0),
            end: Point::new(70.0, 0.0),
            mode: MeasureMode::Line,
        };
        assert!((measurement.distance(MeasureUnit::Feet, 70.0) - 5.0).abs() < 1e-4);
        assert!((measurement.distance(MeasureUnit::Metres, 70.0) - 1.524).abs() < 1e-4);
        assert_eq!(measurement.text(MeasureUnit::Feet, 70.0), "5.0 ft");
        assert_eq!(measurement.text(MeasureUnit::Metres, 70.0), "1.52 m");
    }

    #[test]
    fn a_circle_measures_its_radius() {
        let measurement = Measurement {
            start: Point::new(10.0, 10.0),
            end: Point::new(10.0, 80.0),
            mode: MeasureMode::Circle,
        };
        assert!((measurement.distance(MeasureUnit::Feet, 70.0) - 5.0).abs() < 1e-4);
    }

    #[test]
    fn a_square_uses_the_larger_drag_span_as_its_side() {
        // A 70 by 20 drag is one grid square wide and only a third down.
        let square = Measurement {
            start: Point::new(10.0, 10.0),
            end: Point::new(80.0, 30.0),
            mode: MeasureMode::Square,
        };
        assert!((square.side_pixels() - 70.0).abs() < 1e-4);
        assert!((square.distance(MeasureUnit::Feet, 70.0) - 5.0).abs() < 1e-4);
        assert_eq!(square.text(MeasureUnit::Feet, 70.0), "5.0 ft");
        assert_eq!(square.text(MeasureUnit::Metres, 70.0), "1.52 m");
        // The drag is wider than it is tall, so the square is 70 by 70 and
        // the anchor is its top-left corner.
        assert_eq!(
            square.square_corners(),
            [
                Point::new(10.0, 10.0),
                Point::new(80.0, 10.0),
                Point::new(80.0, 80.0),
                Point::new(10.0, 80.0),
            ]
        );
        assert!(square.square_contains(Point::new(45.0, 45.0)));
        assert!(square.square_contains(Point::new(80.0, 80.0)));
        assert!(!square.square_contains(Point::new(81.0, 45.0)));

        // Dragging up and left grows the same side from the same anchor.
        let up_left = Measurement {
            end: Point::new(-60.0, 0.0),
            ..square
        };
        assert_eq!(
            up_left.square_corners(),
            [
                Point::new(10.0, 10.0),
                Point::new(-60.0, 10.0),
                Point::new(-60.0, -60.0),
                Point::new(10.0, -60.0),
            ]
        );

        // A drag taller than it is wide uses the height, so the square is
        // still square while the pointer lies on its side.
        let tall = Measurement {
            start: Point::new(0.0, 0.0),
            end: Point::new(20.0, 70.0),
            mode: MeasureMode::Square,
        };
        assert!((tall.side_pixels() - 70.0).abs() < 1e-4);
        assert!((tall.distance(MeasureUnit::Feet, 70.0) - 5.0).abs() < 1e-4);
        assert!(tall.square_contains(Point::new(60.0, 60.0)));
    }

    #[test]
    fn a_cone_opens_fifty_three_degrees_from_its_first_point() {
        let cone = Measurement {
            start: Point::new(0.0, 0.0),
            end: Point::new(100.0, 0.0),
            mode: MeasureMode::Cone,
        };
        assert_eq!(cone.apex(), Point::new(0.0, 0.0));

        let (left, right) = cone.cone_arc();
        // The drag points right and is 100 pixels long; each side is 26.5°
        // away, so the arc's ends are at 100 * cos/sin of that angle.
        assert!((left.x - 100.0 * 26.5f32.to_radians().cos()).abs() < 1e-3);
        assert!((left.y + 100.0 * 26.5f32.to_radians().sin()).abs() < 1e-3);
        assert!((right.x - left.x).abs() < 1e-3);
        assert!((right.y + left.y).abs() < 1e-3);

        // Both ends sit on the arc at the drag's distance, and the angle
        // between them is the cone's 53 degrees.
        for point in [left, right] {
            assert!((point.x.hypot(point.y) - 100.0).abs() < 1e-3);
        }
        let opening = right.y.atan2(right.x) - left.y.atan2(left.x);
        assert!(
            (opening.to_degrees() - 53.0).abs() < 1e-3,
            "the opening is 53 degrees, got {}",
            opening.to_degrees()
        );

        // A cone dragged in another direction turns the same shape.
        let turned = Measurement {
            end: Point::new(0.0, 100.0),
            ..cone
        };
        let (left, right) = turned.cone_arc();
        assert!(left.x > 0.0 && right.x < 0.0, "the sides straddle the axis");
        assert!((left.y - right.y).abs() < 1e-3, "the arc is level");
        assert!(left.y > 80.0, "the arc lies in the drag's direction");
    }

    #[test]
    fn the_cone_arc_samples_keep_the_exact_ends() {
        let cone = Measurement {
            start: Point::new(40.0, 30.0),
            end: Point::new(40.0, 130.0),
            mode: MeasureMode::Cone,
        };
        let points = cone.cone_arc_points(12);
        assert_eq!(points.len(), 13);
        let (left, right) = cone.cone_arc();
        assert_eq!(points.first().copied(), Some(left));
        assert_eq!(points.last().copied(), Some(right));
        for point in &points {
            let distance = (point.x - cone.start.x).hypot(point.y - cone.start.y);
            assert!((distance - 100.0).abs() < 1e-3);
        }
    }

    #[test]
    fn the_cone_hit_test_is_the_shape_not_its_bounding_box() {
        let cone = Measurement {
            start: Point::new(0.0, 0.0),
            end: Point::new(100.0, 0.0),
            mode: MeasureMode::Cone,
        };
        // On the axis, inside the length.
        assert!(cone.cone_contains(Point::new(50.0, 0.0)));
        // Inside the opening: 20 pixels off the axis at 50 along it is 21.8°.
        assert!(cone.cone_contains(Point::new(50.0, 20.0)));
        // Just outside the 26.5° half-angle: 30 pixels off at 50 is 31°.
        assert!(!cone.cone_contains(Point::new(50.0, 30.0)));
        // Behind the apex, and beyond the arc.
        assert!(!cone.cone_contains(Point::new(-10.0, 0.0)));
        assert!(!cone.cone_contains(Point::new(110.0, 0.0)));
        // The far arc and its middle are included.
        let (left, right) = cone.cone_arc();
        assert!(cone.cone_contains(left));
        assert!(cone.cone_contains(right));
        assert!(cone.cone_contains(cone.end));
        // A zero-length drag is the apex alone.
        let dot = Measurement {
            end: cone.start,
            ..cone
        };
        assert!(dot.cone_contains(dot.start));
        assert!(!dot.cone_contains(Point::new(1.0, 0.0)));
    }

    #[test]
    fn a_cone_labels_its_length_in_feet_and_squares() {
        // Five 70-pixel squares along the axis: 25 ft and 5 squares.
        let cone = Measurement {
            start: Point::new(0.0, 0.0),
            end: Point::new(350.0, 0.0),
            mode: MeasureMode::Cone,
        };
        assert!((cone.distance(MeasureUnit::Feet, 70.0) - 25.0).abs() < 1e-4);
        assert!((cone.squares(70.0) - 5.0).abs() < 1e-4);
        assert_eq!(cone.text(MeasureUnit::Feet, 70.0), "25.0 ft \u{b7} 5.0 sq");
        assert_eq!(cone.text(MeasureUnit::Metres, 70.0), "7.62 m \u{b7} 5.0 sq");
    }
}
