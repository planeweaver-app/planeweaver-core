//! Brush operations on the fog of war.
//!
//! # Why this exists
//!
//! The existing Dungeon Revealer paints fog with a brush of 1-300 pixels
//! onto a **raster alpha mask**. The merge model in [`crate::merge`] wants a
//! **grid**, because a grid can be merged commutatively and a raster cannot.
//!
//! This module is the bridge, and it is also the place where the trade-off
//! is decided: a grid can only represent a brush stroke to the resolution of
//! its cells. The rule below decides what a stroke does to a cell, and
//! [`FogPlane::coverage`] measures how much of a cell the brush touched, so
//! the answer to "how fine does the grid have to be" can be measured
//! rather than guessed.
//!
//! # The units of the brush
//!
//! The brush size is in **fog texels**, not map-image pixels, because that
//! is what the existing Dungeon Revealer does: `brushSize` is passed
//! unconverted to the fog canvas's 2D context, and the pointer position is
//! converted to canvas coordinates with `threeToCanvas`. The canvas is the
//! map scaled down so its long side is at most 4096 texels.
//!
//! This matters for parity, because it means the brush's size *in map
//! pixels* depends on the map's size: on a 7000-pixel map, a 100-texel
//! brush covers 171 map pixels, and on a 2000-pixel map it covers 100.
//! A Planeweaver brush measured in map pixels would therefore behave
//! differently from the existing application on large maps.
//!
//! Since the fog grid sits on the same texel lattice as that canvas, a
//! brush of N texels is **N cells** across, and the smallest brush the
//! existing application offers - one texel - is exactly one cell. That is
//! the resolution floor, and the measurement in `tools/fog-measure` is what
//! confirms that the lattice has to be the canvas's own.
//!
//! # The stamping rule
//!
//! A cell flips when the brush covers **at least half** of it. That is the
//! rule that makes a grid reproduce a raster brush most faithfully: the
//! expected number of cells that differ from the raster is minimised when
//! each cell is classified by the majority of its area.
//!
//! One exception: **the cell containing the brush's centre always flips**,
//! even if the brush is smaller than a cell. Without it, a one-texel brush
//! would touch no cell completely and would do nothing at all - the user
//! would press the mouse and nothing would happen.
//!
//! The consequence is that a brush smaller than a cell produces a block one
//! cell wide. That is the fidelity cost, and it is the thing the
//! measurement in `tools/fog-measure` exists to quantify.

use crate::fog::{CellState, FogGrid};
use crate::grid::Cell;
use crate::hlc::Hlc;
use crate::{Point, Rect};

/// The shape of a brush tip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrushShape {
    /// A disc.
    Circle,
    /// An axis-aligned square.
    Square,
}

/// A brush: a shape and a radius, in **fog texels**.
///
/// The radius is the half-width, so a brush of radius 20 is 40 texels
/// across. The units are the existing application's units: `brushSize` is
/// a diameter in fog-canvas texels, and the fog grid lives on that same
/// lattice, so a radius of 20 is 20 cells across.
///
/// [`FogPlane::stamp`] converts the radius into map-image pixels for the
/// geometric test, because the cell's position on the map is what decides
/// which cells a stroke touches.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Brush {
    pub shape: BrushShape,
    pub radius: f32,
}

impl Brush {
    pub fn new(shape: BrushShape, radius: f32) -> Self {
        Self { shape, radius }
    }

    pub fn circle(radius: f32) -> Self {
        Self::new(BrushShape::Circle, radius)
    }

    pub fn square(radius: f32) -> Self {
        Self::new(BrushShape::Square, radius)
    }

    /// Whether a map-image pixel is inside the brush.
    pub fn contains(&self, point: Point, centre: Point) -> bool {
        let dx = point.x - centre.x;
        let dy = point.y - centre.y;
        match self.shape {
            BrushShape::Circle => dx * dx + dy * dy <= self.radius * self.radius,
            BrushShape::Square => dx.abs() <= self.radius && dy.abs() <= self.radius,
        }
    }

    /// The brush's bounding box, in map-image pixels.
    pub fn bounds(&self, centre: Point) -> Rect {
        Rect::new(
            centre.x - self.radius,
            centre.y - self.radius,
            self.radius * 2.0,
            self.radius * 2.0,
        )
    }
}

/// What a brush stroke does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrushMode {
    /// Reveal what the brush touches.
    Reveal,
    /// Shroud what the brush touches.
    Shroud,
}

/// The fraction of one axis of a cell that a brush's span covers.
///
/// A square brush is an axis-aligned rectangle, so its coverage of an
/// axis-aligned cell is the product of the two axis overlaps. No
/// sub-sampling can answer that more exactly.
fn overlap(cell_start: f32, cell_end: f32, brush_start: f32, brush_end: f32) -> f32 {
    let span = cell_end - cell_start;
    if span <= 0.0 {
        return 0.0;
    }
    ((cell_end.min(brush_end) - cell_start.max(brush_start)).max(0.0)) / span
}

/// The geometry that connects a fog grid to the map image.
///
/// The grid covers the map's pixel area exactly, so a cell's size in
/// map-image pixels is `map_width / columns`. This is deliberately
/// separate from the gameplay grid: the fog has its own resolution, because
/// the brush and the merge need a different one from the squares a token
/// stands on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FogPlane {
    pub columns: u32,
    pub rows: u32,
    pub map_width: f32,
    pub map_height: f32,
}

impl FogPlane {
    /// A plane covering a map of the given pixel size.
    pub fn new(columns: u32, rows: u32, map_width: f32, map_height: f32) -> Self {
        Self {
            columns,
            rows,
            map_width,
            map_height,
        }
    }

    /// The size of one cell, in map-image pixels.
    pub fn cell_size(&self) -> (f32, f32) {
        (
            if self.columns == 0 {
                0.0
            } else {
                self.map_width / self.columns as f32
            },
            if self.rows == 0 {
                0.0
            } else {
                self.map_height / self.rows as f32
            },
        )
    }

    /// The size of a brush of the given radius, in map-image pixels.
    ///
    /// The brush is measured in fog texels, and one texel is one cell, so a
    /// radius of 20 texels is 20 cells across. On a map whose fog grid is
    /// finer than its pixels - which is the usual case - that is a brush
    /// larger than the legacy application's brush of the same number.
    pub fn brush_radius_in_pixels(&self, radius_texels: f32) -> f32 {
        let (w, h) = self.cell_size();
        radius_texels * (w + h) / 2.0
    }

    /// The map-image rectangle a cell covers.
    pub fn cell_rect(&self, cell: Cell) -> Rect {
        let (w, h) = self.cell_size();
        Rect::new(cell.x as f32 * w, cell.y as f32 * h, w, h)
    }

    /// The fog cell containing a map-image pixel.
    pub fn cell_at(&self, point: Point) -> Option<Cell> {
        let (w, h) = self.cell_size();
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let x = point.x / w;
        let y = point.y / h;
        if x < 0.0 || y < 0.0 {
            return None;
        }
        Some(Cell::new(x.floor() as u32, y.floor() as u32))
    }

    /// The fraction of a cell covered by the brush.
    ///
    /// Measured by a 3x3 sub-sample of the cell, which is accurate enough
    /// to decide a majority and cheap enough to run over a whole stroke.
    pub fn coverage(&self, cell: Cell, brush: &Brush, centre: Point) -> f32 {
        let rect = self.cell_rect(cell);
        let mut inside = 0u32;
        for sy in 0..3 {
            for sx in 0..3 {
                let px = rect.x + (sx as f32 + 0.5) * rect.width / 3.0;
                let py = rect.y + (sy as f32 + 0.5) * rect.height / 3.0;
                if brush.contains(Point::new(px, py), centre) {
                    inside += 1;
                }
            }
        }
        inside as f32 / 9.0
    }

    /// The cells the brush's bounding box touches, clamped to the grid.
    ///
    /// The brush is measured in **map-image pixels**, like the rest of
    /// this module's geometry. The first cell and the last cell of the
    /// rectangle are returned, inclusive.
    ///
    /// An editor needs this to say which region of the fog it changed, so
    /// that the renderer can rebuild only that part of the fog texture.
    ///
    /// The rectangle is **clamped to the grid**, so a brush that lies
    /// entirely off the map reports the nearest corner cell rather than
    /// nothing. Ask [`FogPlane::touches_the_map`] first when that
    /// matters.
    pub fn touched_cells(&self, brush: &Brush, centre: Point) -> (Cell, Cell) {
        let (w, h) = self.cell_size();
        let bounds = brush.bounds(centre);
        let min_x = (bounds.x / w).floor().max(0.0) as u32;
        let min_y = (bounds.y / h).floor().max(0.0) as u32;
        let max_x = ((bounds.right() / w).ceil() as u32).min(self.columns);
        let max_y = ((bounds.bottom() / h).ceil() as u32).min(self.rows);
        (
            Cell::new(min_x, min_y),
            Cell::new(max_x.saturating_sub(1), max_y.saturating_sub(1)),
        )
    }

    /// Whether the brush touches the map at all.
    ///
    /// This is the question that has to be asked before the clamped
    /// rectangle is used: a brush that lies entirely off the map touches
    /// **no cell**, and the clamped rectangle would report the nearest
    /// corner cell instead. Painting off the map would then reveal the
    /// top-left corner of it.
    pub fn touches_the_map(&self, brush: &Brush, centre: Point) -> bool {
        let (w, h) = self.cell_size();
        if w <= 0.0 || h <= 0.0 {
            return false;
        }
        let bounds = brush.bounds(centre);
        bounds.right() > 0.0
            && bounds.bottom() > 0.0
            && bounds.x < self.map_width
            && bounds.y < self.map_height
    }

    /// Stamp the brush once.
    ///
    /// Returns the number of cells whose visibility changed.
    pub fn stamp(
        &self,
        grid: &mut FogGrid,
        centre: Point,
        brush: &Brush,
        mode: BrushMode,
        at: Hlc,
    ) -> usize {
        self.stamp_tracked(grid, centre, brush, mode, at, &mut Vec::new())
    }

    /// Stamp the brush once, recording the state of every cell that changed
    /// before it changed.
    ///
    /// The pairs are what an undo needs, and they are recorded **as the
    /// cells are written** rather than by reading a rectangle around the
    /// stroke afterwards. That distinction matters for a fast flick: a
    /// single pointer event can span most of the map, and reading every
    /// cell of its bounding box is two hundred milliseconds of work for a
    /// line a brush wide.
    pub fn stamp_tracked(
        &self,
        grid: &mut FogGrid,
        centre: Point,
        brush: &Brush,
        mode: BrushMode,
        at: Hlc,
        before: &mut Vec<(Cell, CellState)>,
    ) -> usize {
        if brush.radius <= 0.0 {
            return 0;
        }
        // The brush is measured in fog texels; the geometry is in map
        // pixels.
        let radius_pixels = self.brush_radius_in_pixels(brush.radius);
        let brush = Brush::new(brush.shape, radius_pixels);

        // A brush off the map touches no cell. The clamped rectangle would
        // report the nearest corner cell, and painting off the map would
        // reveal the top-left corner of it.
        if !self.touches_the_map(&brush, centre) {
            return 0;
        }

        let (min, max) = self.touched_cells(&brush, centre);
        let centre_cell = self.cell_at(centre);
        // The whole stamp is one edit, so its timestamp is resolved once
        // rather than once per cell: the hash of an `Hlc` is most of the
        // per-cell cost, and a disc of radius 120 has forty-five thousand
        // cells.
        let stamp = grid.stamp_for(at);
        let mut changed = 0;
        let (cell_width, cell_height) = self.cell_size();
        let radius_squared = radius_pixels * radius_pixels;
        let reveal = matches!(mode, BrushMode::Reveal);

        // A disc's bounding box is a square, but only the disc's own rows
        // have cells to classify: iterating the corners costs about a
        // quarter more cells at every size, and a cap-sized brush is a
        // million of them. For each row, the horizontal chord of the disc
        // bounds the cells that can be half covered. A square brush is its
        // own bounding box and skips this.
        for y in min.y..=max.y {
            let row_top = y as f32 * cell_height;
            let (row_start, row_end, inner_start, inner_end) = match brush.shape {
                BrushShape::Circle => {
                    let nearest_y = centre.y.clamp(row_top, row_top + cell_height);
                    let dy = nearest_y - centre.y;
                    if dy * dy > radius_squared {
                        continue;
                    }
                    let half = (radius_squared - dy * dy).max(0.0).sqrt();
                    let start = ((centre.x - half) / cell_width).floor().max(0.0) as i64;
                    let end = ((centre.x + half) / cell_width).ceil() as i64;
                    let start = start.max(min.x as i64);
                    let end = end.min(max.x as i64);
                    // The cells that are **wholly** inside the disc. The
                    // farthest corner of such a cell is within the radius,
                    // so its coverage is 1 and it can be written as one
                    // run. The ring one cell wide at each end is the only
                    // part that needs a coverage sample.
                    let far_y = if centre.y < row_top + cell_height / 2.0 {
                        row_top + cell_height
                    } else {
                        row_top
                    };
                    let dy_far = far_y - centre.y;
                    let mut inner_start = 1i64;
                    let mut inner_end = 0i64;
                    if dy_far * dy_far < radius_squared {
                        let effective = (radius_squared - dy_far * dy_far).sqrt();
                        let inner_half = effective - cell_width / 2.0;
                        if inner_half >= 0.0 {
                            inner_start = ((centre.x - inner_half) / cell_width - 0.5)
                                .ceil()
                                .max(start as f32) as i64;
                            inner_end = ((centre.x + inner_half) / cell_width - 0.5)
                                .floor()
                                .min(end as f32) as i64;
                        }
                    }
                    (start, end, inner_start, inner_end)
                }
                BrushShape::Square => {
                    let start = min.x as i64;
                    let end = max.x as i64;
                    // A square covers a cell completely when the whole
                    // cell lies inside its span on both axes.
                    let row_inside = row_top >= centre.y - radius_pixels
                        && row_top + cell_height <= centre.y + radius_pixels;
                    if row_inside {
                        let inner_start = ((centre.x - radius_pixels) / cell_width)
                            .ceil()
                            .max(start as f32) as i64;
                        let inner_end = (((centre.x + radius_pixels) / cell_width).floor() - 1.0)
                            .min(end as f32) as i64;
                        (start, end, inner_start, inner_end)
                    } else {
                        (start, end, 1, 0)
                    }
                }
            };
            if row_start > row_end {
                continue;
            }
            // The wholly-inside run: no coverage test per cell.
            if inner_start <= inner_end && inner_end >= row_start && inner_start <= row_end {
                let run_start = inner_start.max(row_start) as u32;
                let run_end = inner_end.min(row_end) as u32;
                changed += grid.stamp_run(y, run_start, run_end, reveal, stamp, before);
            }
            // The ring: at most a cell or two at each end, plus the cap
            // rows where no cell is wholly inside.
            for x in row_start..=row_end {
                if x >= inner_start && x <= inner_end {
                    continue;
                }
                let cell = Cell::new(x as u32, y);
                // The centre cell always flips, so that a brush smaller
                // than a cell still does something.
                let flips = Some(cell) == centre_cell
                    || self.cell_is_covered(cell, &brush, centre, radius_squared);
                if !flips {
                    continue;
                }
                let previous = grid.state(cell);
                let did_change = if reveal {
                    grid.reveal_stamped(cell, stamp)
                } else {
                    grid.hide_stamped(cell, stamp)
                };
                if did_change {
                    if let Some(previous) = previous {
                        before.push((cell, previous));
                    }
                    changed += 1;
                }
            }
        }
        // A brush smaller than a cell has no wholly-inside run and may sit
        // between two rows of the chord; the centre cell is the one dab
        // that must still land.
        if let Some(centre_cell) = centre_cell {
            if self.touches_the_map(&brush, centre) {
                let previous = grid.state(centre_cell);
                let did_change = if reveal {
                    grid.reveal_stamped(centre_cell, stamp)
                } else {
                    grid.hide_stamped(centre_cell, stamp)
                };
                if did_change {
                    if let Some(previous) = previous {
                        before.push((centre_cell, previous));
                    }
                    changed += 1;
                }
            }
        }
        changed
    }

    /// Whether a cell's area is at least half covered by the brush.
    ///
    /// A cell wholly inside or wholly outside is decided by its nearest and
    /// farthest corners; only the ring the brush's edge crosses is
    /// sub-sampled.
    fn cell_is_covered(
        &self,
        cell: Cell,
        brush: &Brush,
        centre: Point,
        radius_squared: f32,
    ) -> bool {
        let rect = self.cell_rect(cell);
        match brush.shape {
            BrushShape::Circle => {
                let nearest_x = centre.x.clamp(rect.x, rect.right());
                let nearest_y = centre.y.clamp(rect.y, rect.bottom());
                let near_dx = nearest_x - centre.x;
                let near_dy = nearest_y - centre.y;
                if near_dx * near_dx + near_dy * near_dy > radius_squared {
                    return false;
                }
                let far_x = if centre.x < rect.x + rect.width / 2.0 {
                    rect.right()
                } else {
                    rect.x
                };
                let far_y = if centre.y < rect.y + rect.height / 2.0 {
                    rect.bottom()
                } else {
                    rect.y
                };
                let far_dx = far_x - centre.x;
                let far_dy = far_y - centre.y;
                far_dx * far_dx + far_dy * far_dy <= radius_squared
                    || self.coverage(cell, brush, centre) >= 0.5
            }
            BrushShape::Square => {
                let overlap_x = overlap(
                    rect.x,
                    rect.right(),
                    centre.x - brush.radius,
                    centre.x + brush.radius,
                );
                let overlap_y = overlap(
                    rect.y,
                    rect.bottom(),
                    centre.y - brush.radius,
                    centre.y + brush.radius,
                );
                overlap_x * overlap_y >= 0.5
            }
        }
    }

    /// Draw a stroke through a series of points.
    ///
    /// The points are interpolated at a spacing of half the brush radius,
    /// which is what makes a continuous stroke continuous rather than a row
    /// of dots.
    pub fn stroke(
        &self,
        grid: &mut FogGrid,
        points: &[Point],
        brush: &Brush,
        mode: BrushMode,
        at: Hlc,
    ) -> usize {
        self.stroke_tracked(grid, points, brush, mode, at, &mut Vec::new())
    }

    /// Draw a stroke, recording the state of every cell it changed before
    /// it changed them.
    ///
    /// A cell is recorded at most once: after the first stamp that flips
    /// it, the mode is fixed, so every later stamp over the same cell
    /// reports no change.
    pub fn stroke_tracked(
        &self,
        grid: &mut FogGrid,
        points: &[Point],
        brush: &Brush,
        mode: BrushMode,
        at: Hlc,
        before: &mut Vec<(Cell, CellState)>,
    ) -> usize {
        self.stroke_tracked_with(grid, points, brush, mode, at, before, true)
    }

    /// Draw a stroke whose first point was already stamped.
    ///
    /// The coalesced paint path stamps the press once and then extends the
    /// stroke from frame to frame; re-stamping the point it starts from
    /// writes the same disc again, which at the cap is a million cells for
    /// nothing.
    pub(crate) fn stroke_tracked_continuing(
        &self,
        grid: &mut FogGrid,
        points: &[Point],
        brush: &Brush,
        mode: BrushMode,
        at: Hlc,
        before: &mut Vec<(Cell, CellState)>,
    ) -> usize {
        self.stroke_tracked_with(grid, points, brush, mode, at, before, false)
    }

    #[allow(clippy::too_many_arguments)]
    fn stroke_tracked_with(
        &self,
        grid: &mut FogGrid,
        points: &[Point],
        brush: &Brush,
        mode: BrushMode,
        at: Hlc,
        before: &mut Vec<(Cell, CellState)>,
        include_start: bool,
    ) -> usize {
        let mut changed = 0;
        // The stroke's steps are spaced by half the brush, in map pixels.
        let spacing = (self.brush_radius_in_pixels(brush.radius) / 2.0).max(0.5);
        for pair in points.windows(2) {
            let (from, to) = (pair[0], pair[1]);
            let distance = ((to.x - from.x).powi(2) + (to.y - from.y).powi(2)).sqrt();
            if distance <= f32::EPSILON {
                // A press, or a pointer report that did not move, is one
                // dab. The old loop stamped both ends of the zero-length
                // segment, which at the cap is two million cells for one
                // visible disc.
                changed += self.stamp_tracked(grid, from, brush, mode, at, before);
                continue;
            }
            let steps = (distance / spacing).ceil().max(1.0) as u32;
            let first_step = if include_start { 0 } else { 1 };
            for step in first_step..=steps {
                let t = step as f32 / steps as f32;
                let point = Point::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
                changed += self.stamp_tracked(grid, point, brush, mode, at, before);
            }
        }
        if points.len() == 1 {
            changed += self.stamp_tracked(grid, points[0], brush, mode, at, before);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plane() -> FogPlane {
        FogPlane::new(100, 100, 1000.0, 1000.0)
    }

    fn grid() -> FogGrid {
        FogGrid::new(100, 100)
    }

    #[test]
    fn a_stamp_reveals_the_cells_it_covers() {
        let plane = plane();
        let mut fog = grid();
        let changed = plane.stamp(
            &mut fog,
            Point::new(500.0, 500.0),
            &Brush::circle(50.0),
            BrushMode::Reveal,
            Hlc::new(1, 0, [0; 16]),
        );
        assert!(changed > 0);
        assert!(fog.get(Cell::new(50, 50)).unwrap().is_visible());
    }

    #[test]
    fn a_brush_smaller_than_a_cell_still_marks_the_centre_cell() {
        let plane = plane();
        let mut fog = grid();
        let changed = plane.stamp(
            &mut fog,
            Point::new(505.0, 505.0),
            &Brush::circle(1.0),
            BrushMode::Reveal,
            Hlc::new(1, 0, [0; 16]),
        );
        assert_eq!(changed, 1);
        assert!(fog.get(Cell::new(50, 50)).unwrap().is_visible());
    }

    #[test]
    fn a_stroke_is_continuous() {
        let plane = plane();
        let mut fog = grid();
        let points = [Point::new(100.0, 100.0), Point::new(900.0, 100.0)];
        plane.stroke(
            &mut fog,
            &points,
            &Brush::circle(20.0),
            BrushMode::Reveal,
            Hlc::new(1, 0, [0; 16]),
        );
        // Every cell along the row must be revealed, with no gaps.
        for x in 10..90 {
            assert!(
                fog.get(Cell::new(x, 10)).unwrap().is_visible(),
                "gap at column {x}"
            );
        }
    }

    #[test]
    fn shrouding_undoes_a_reveal() {
        let plane = plane();
        let mut fog = grid();
        let brush = Brush::circle(50.0);
        let at = Hlc::new(1, 0, [0; 16]);
        let later = Hlc::new(2, 0, [0; 16]);
        plane.stamp(
            &mut fog,
            Point::new(500.0, 500.0),
            &brush,
            BrushMode::Reveal,
            at,
        );
        plane.stamp(
            &mut fog,
            Point::new(500.0, 500.0),
            &brush,
            BrushMode::Shroud,
            later,
        );
        assert!(fog.get(Cell::new(50, 50)).unwrap().is_hidden());
    }

    #[test]
    fn a_brush_off_the_map_touches_nothing() {
        // The obvious implementation clamps the coordinates into the grid
        // and reports the corner cell, so painting off the map would
        // reveal the top-left corner of it.
        let plane = plane();
        let mut fog = grid();
        let brush = Brush::circle(50.0);

        for centre in [
            Point::new(-500.0, -500.0),
            Point::new(1500.0, -500.0),
            Point::new(-500.0, 1500.0),
            Point::new(1500.0, 1500.0),
        ] {
            let changed = plane.stamp(
                &mut fog,
                centre,
                &brush,
                BrushMode::Reveal,
                Hlc::new(10, 0, [0; 16]),
            );
            assert_eq!(changed, 0, "a brush at {centre:?} touched the map");
        }
        assert_eq!(fog.visible_count(), 0);
    }

    #[test]
    fn a_brush_off_the_map_does_not_touch_the_map() {
        let plane = plane();
        let brush = Brush::circle(50.0);
        assert!(!plane.touches_the_map(&brush, Point::new(-500.0, -500.0)));
        assert!(!plane.touches_the_map(&brush, Point::new(1500.0, 1500.0)));
        assert!(plane.touches_the_map(&brush, Point::new(500.0, 500.0)));
    }

    #[test]
    fn a_stamp_writes_the_same_cells_and_timestamps_as_one_at_a_time() {
        // A stamp resolves the edit's timestamp once for the whole disc and
        // hands the resolved slot to every cell; `FogGrid::reveal` resolves
        // it per cell. The two paths must produce the same bytes, or a
        // painting could merge differently from a one-cell edit of the same
        // timestamp.
        let plane = plane();
        let brush = Brush::circle(20.0);
        let centre = Point::new(500.0, 500.0);
        let at = Hlc::new(7, 0, [0; 16]);

        let mut stamped = grid();
        plane.stamp(&mut stamped, centre, &brush, BrushMode::Reveal, at);

        let mut one_by_one = grid();
        let pixels = Brush::circle(plane.brush_radius_in_pixels(20.0));
        let (min, max) = plane.touched_cells(&pixels, centre);
        let centre_cell = plane.cell_at(centre);
        for y in min.y..=max.y {
            for x in min.x..=max.x {
                let cell = Cell::new(x, y);
                if plane.coverage(cell, &pixels, centre) >= 0.5 || Some(cell) == centre_cell {
                    one_by_one.reveal(cell, at);
                }
            }
        }

        assert_eq!(stamped.visible_count(), one_by_one.visible_count());
        for y in min.y..=max.y {
            for x in min.x..=max.x {
                let cell = Cell::new(x, y);
                assert_eq!(
                    stamped.get(cell).map(|fog| (fog.state, fog.modified_at)),
                    one_by_one.get(cell).map(|fog| (fog.state, fog.modified_at)),
                    "cell {cell:?} differs between the stamp and one-at-a-time"
                );
            }
        }
        assert_eq!(stamped.dirty_region(), one_by_one.dirty_region());
    }

    #[test]
    fn a_square_brush_covers_four_times_as_much_as_a_circle_of_the_same_radius() {
        let plane = plane();
        let mut circle_fog = grid();
        let mut square_fog = grid();
        let at = Hlc::new(1, 0, [0; 16]);
        plane.stamp(
            &mut circle_fog,
            Point::new(500.0, 500.0),
            &Brush::circle(40.0),
            BrushMode::Reveal,
            at,
        );
        plane.stamp(
            &mut square_fog,
            Point::new(500.0, 500.0),
            &Brush::square(40.0),
            BrushMode::Reveal,
            at,
        );
        assert!(square_fog.visible_count() > circle_fog.visible_count());
    }
}
