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

/// What a Measure drag draws.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MeasureMode {
    /// A straight line between the two ends: the distance.
    #[default]
    Line,
    /// A circle from the centre to the pointer: the radius.
    Circle,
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
    /// The line's length, or the circle's radius, in map pixels.
    pub fn pixels(&self) -> f32 {
        (self.end.x - self.start.x).hypot(self.end.y - self.start.y)
    }

    /// The measured distance in the map's unit: the line's length, or the
    /// circle's radius.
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

    /// The distance as the chrome shows it.
    pub fn text(&self, unit: MeasureUnit, square_pixels: f32) -> String {
        let distance = self.distance(unit, square_pixels);
        match unit {
            MeasureUnit::Feet => format!("{distance:.1} ft"),
            MeasureUnit::Metres => format!("{distance:.2} m"),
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
}
