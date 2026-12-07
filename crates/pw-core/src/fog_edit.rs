//! Editing the fog of war.
//!
//! # Why this layer exists
//!
//! Three modules already know part of the job: [`crate::brush`] knows how a
//! brush lands on cells, [`crate::fog`] knows how a cell's state is stored and
//! merged, and [`crate::map`] knows that a document carries a revision. What
//! none of them owns is the **transaction**: what an edit changed, which
//! rectangle of the fog it touched, and therefore whether the document's
//! revision should move.
//!
//! That belongs here rather than in a client's input handling, because every
//! client needs the same answer. A stroke that changes nothing must not be
//! published as an edit — the sync layer would send it to every peer and the
//! projector would rebuild a texture for it — and the renderer has to be told
//! which rectangle to rebuild, or a single dab would force it to assume the
//! whole fog had changed.
//!
//! # What "changed" means
//!
//! [`FogEdit::changed`] counts cells whose **visibility flipped**. Revealing a
//! cell that was already revealed is not a change, and neither is shrouding a
//! cell that was already hidden. That is the answer [`crate::fog::FogGrid`]
//! itself gives for a cell, summed over the edit, so the count cannot disagree
//! with the grid about what moved.
//!
//! An edit with `changed == 0` never calls [`MapDocument::touch`]. The
//! revision is what the sync layer gossips and what a player view compares
//! against, so bumping it for a paint that did nothing would make every peer
//! believe the fog had moved and would wake the projector for nothing.
//!
//! # Why the region is the touched rectangle
//!
//! The renderer rebuilds a rectangle of the fog texture, because that is what
//! a texture upload can address. A stroke therefore reports the union of the
//! rectangles the brush covered along it: a superset of the cells that
//! flipped, and a far smaller thing than the whole grid. Reporting it even
//! when nothing flipped is deliberate — those cells were read and written by
//! the stamp, and the grid marks them dirty for the same reason.
//!
//! # The brush's units
//!
//! The brush is measured in fog texels, so a brush of radius `n` is `n` cells
//! across. [`FogPlane::stamp`] converts that to map pixels itself and this
//! module never hands it a converted brush; the region is computed with
//! [`FogPlane::touched_cells`], which measures the brush the way `stamp` ends
//! up measuring it — in map pixels — so that conversion is made once, for the
//! region only, in [`stroke_region`].

use crate::brush::{Brush, BrushMode, FogPlane};
use crate::fog::{CellRegion, CellState, FogGrid};
use crate::grid::Cell;
use crate::hlc::Hlc;
use crate::map::MapDocument;
use crate::Point;

/// What an edit to the fog did.
///
/// `changed` is the number of cells whose visibility actually flipped, not
/// the number the brush covered, so a paint over fog that was already in the
/// target state reports zero. `region` is the rectangle the edit touched,
/// which the renderer uses to rebuild only that part of the fog texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FogEdit {
    /// How many cells changed state.
    pub changed: usize,
    /// The rectangle of cells the edit touched.
    pub region: CellRegion,
}

/// The region an edit that touched no cell reports.
///
/// It is the identity of [`CellRegion::union`] — the minimum corner above the
/// maximum corner at both ends — so unioning it with a real region leaves the
/// region unchanged, and [`CellRegion::cell_count`] already reports it as
/// empty. An edit that touched nothing therefore does not have to claim a
/// cell it never touched.
const NO_CELLS: CellRegion = CellRegion {
    min_x: u32::MAX,
    min_y: u32::MAX,
    max_x: 0,
    max_y: 0,
};

/// The fog's plane for a document: the geometry that connects the fog grid
/// to the map image.
///
/// The plane is rebuilt rather than stored on the document because the fog's
/// resolution is a property of the map and the map's pixel size already is
/// one; a second stored copy could disagree with either of them.
pub fn plane(document: &MapDocument) -> FogPlane {
    let (columns, rows) = document.fog_resolution();
    let (width, height) = document.size();
    FogPlane::new(columns, rows, width, height)
}

/// Reveal or shroud along a stroke. The points are in map-image pixels.
///
/// This is the entry point for a drag: the client hands over the pointer path
/// and the brush, and the stroke is stamped continuously along it. The brush
/// stays in fog texels, matching the existing application's brush size.
pub fn stroke(
    document: &mut MapDocument,
    points: &[Point],
    brush: &Brush,
    mode: BrushMode,
    at: Hlc,
) -> FogEdit {
    stroke_with(document, points, brush, mode, at, false)
}

/// Reveal or shroud the part of a stroke after its first point.
///
/// The coalesced paint path calls this for every frame after the press:
/// the point the segment starts from was stamped by the previous frame,
/// and stamping its whole disc again is a second copy of the same work.
/// The first point of the very first segment must be stamped with
/// [`stroke`], which includes it.
pub fn stroke_continuing(
    document: &mut MapDocument,
    points: &[Point],
    brush: &Brush,
    mode: BrushMode,
    at: Hlc,
) -> FogEdit {
    stroke_with(document, points, brush, mode, at, true)
}

fn stroke_with(
    document: &mut MapDocument,
    points: &[Point],
    brush: &Brush,
    mode: BrushMode,
    at: Hlc,
    continuing: bool,
) -> FogEdit {
    // Taken before the mutable borrow so the geometry cannot observe a
    // half-applied stroke.
    let plane = plane(document);
    let region = stroke_region(&plane, points, brush);
    // The undo records the cells the brush actually changed, captured as
    // they are written. Reading the stroke's bounding box instead would be
    // quadratic on a fast flick, whose box can be the whole map.
    let mut before = Vec::new();
    let changed = if continuing {
        plane.stroke_tracked_continuing(&mut document.fog, points, brush, mode, at, &mut before)
    } else {
        plane.stroke_tracked(&mut document.fog, points, brush, mode, at, &mut before)
    };
    if !before.is_empty() {
        document.fog.record_undo(before, at);
    }
    finish(document, changed, region, at)
}

/// Reveal or shroud a set of cells.
///
/// This is the area-select path. The client resolves the selection to cells —
/// it is the one that knows whether the selection is a rectangle, a disc, or
/// the squares under a marquee — and this applies it in one edit, so the
/// document's revision moves once rather than once per cell.
///
/// Cells outside the grid are **ignored** instead of clamped, because a
/// selection can hang off the edge of the map and clamping would paint cells
/// the DM never selected. They do not widen the region either, for the same
/// reason.
pub fn cells(
    document: &mut MapDocument,
    cells: impl IntoIterator<Item = Cell>,
    mode: BrushMode,
    at: Hlc,
) -> FogEdit {
    let (columns, rows) = document.fog_resolution();
    let mut changed = 0;
    let mut region: Option<CellRegion> = None;
    // The state before the edit, for the undo.
    let mut before: Vec<(Cell, CellState)> = Vec::new();
    for cell in cells {
        if cell.x >= columns || cell.y >= rows {
            continue;
        }
        // The state before the edit, for the undo.
        if let Some(state) = document.fog.state(cell) {
            before.push((cell, state));
        }
        let flipped = match mode {
            BrushMode::Reveal => document.fog.reveal(cell, at),
            BrushMode::Shroud => document.fog.hide(cell, at),
        };
        if flipped {
            changed += 1;
        }
        let here = CellRegion::cell(cell);
        region = Some(match region {
            Some(existing) => existing.union(&here),
            None => here,
        });
    }
    // The region covers the cells that were given, not only the ones that
    // changed: the renderer still has to read the ones that did not.
    let region = region.unwrap_or(NO_CELLS);
    record_undo(&mut document.fog, before, at);
    finish(document, changed, region, at)
}

/// Record an edit's inverse, so that it can be undone.
///
/// Only the cells that actually changed are kept: an undo that carried
/// every cell the brush passed over would be as big as the edit, and the
/// cells that did not change have nothing to undo.
///
/// The cells that did not change are still in `before`, so they are
/// compared against the state after the edit and dropped if it is the
/// same.
fn record_undo(fog: &mut FogGrid, before: Vec<(Cell, CellState)>, at: Hlc) {
    let mut inverse = Vec::new();
    for (cell, state) in before {
        let after = fog.state(cell);
        // The change that matters is whether the map **shows through**,
        // which is the rule the fog's own edits use: shrouding a cell
        // that was already hidden changes nothing anybody can see, even
        // though it writes a timestamp.
        if after.map(|state| state.is_visible()) == Some(state.is_visible()) {
            continue;
        }
        inverse.push((cell, state));
    }
    if inverse.is_empty() {
        return;
    }
    fog.record_undo(inverse, at);
}

/// Shroud the whole map.
///
/// This is the "hide everything" button: one edit, one timestamp, and the
/// whole grid as the region, because every cell has to be rebuilt.
///
/// A grid with nothing visible is left alone. `FogGrid::hide_all` stamps a
/// timestamp onto every cell even when no state changes, so calling it
/// unconditionally would rewrite the fog's timestamps without moving the
/// document's revision — a document change that sync would never see. An
/// unmodified cell already reads as hidden, so making it explicitly shrouded
/// would change bookkeeping, not what the map shows, and is not an edit.
pub fn shroud_all(document: &mut MapDocument, at: Hlc) -> FogEdit {
    let region = whole(document);
    // A grid with nothing visible is left alone by `hide_all`; only build
    // the inverse when there is a visible cell to change.
    let mask = document.fog.visibility_mask();
    let changed = document.fog.hide_all(at);
    if changed > 0 {
        document.fog.record_undo_whole(mask, at);
    }
    finish(document, changed, region, at)
}

/// Reveal the whole map.
///
/// The counterpart of [`shroud_all`], with the same rule: a map that is
/// already fully revealed is not re-stamped, because that would be a change
/// to the fog's timestamps that no revision records.
pub fn clear_all(document: &mut MapDocument, at: Hlc) -> FogEdit {
    let region = whole(document);
    let mask = document.fog.visibility_mask();
    let changed = document.fog.reveal_all(at);
    if changed > 0 {
        document.fog.record_undo_whole(mask, at);
    }
    finish(document, changed, region, at)
}

/// Record the edit on the document, and report what it did.
///
/// Touching only when something changed is the rule that keeps a no-op paint
/// out of the sync stream. It lives in one place so no entry point can forget
/// it or apply it twice.
fn finish(document: &mut MapDocument, changed: usize, region: CellRegion, at: Hlc) -> FogEdit {
    if changed > 0 {
        document.touch(at);
    }
    FogEdit { changed, region }
}

/// The region covering every cell of the grid.
///
/// An empty grid has no cells to cover, and the region's corners are unsigned,
/// so it reports [`NO_CELLS`] rather than underflowing to the grid's far edge.
fn whole(document: &MapDocument) -> CellRegion {
    let (columns, rows) = document.fog_resolution();
    if columns == 0 || rows == 0 {
        return NO_CELLS;
    }
    CellRegion {
        min_x: 0,
        min_y: 0,
        max_x: columns - 1,
        max_y: rows - 1,
    }
}

/// The union of the rectangles the brush touches along a stroke.
///
/// The far corners of that union are the brush's extent around the stroke's
/// own two extreme points, because the brush's box is the same at every
/// stamp and the path between two points never leaves their bounding box.
/// So the first cell comes from the path's top-left extreme and the last from
/// its bottom-right one — no need to repeat the interpolation
/// `FogPlane::stroke` does, and no chance of the two drifting apart.
///
/// Quantising those corners goes through [`FogPlane::touched_cells`] rather
/// than through a copy of its arithmetic, so `brush.rs` stays the one place
/// that decides which cells a brush lands on.
fn stroke_region(plane: &FogPlane, points: &[Point], brush: &Brush) -> CellRegion {
    if brush.radius <= 0.0 || points.is_empty() {
        return NO_CELLS;
    }
    if plane.columns == 0 || plane.rows == 0 {
        return NO_CELLS;
    }
    // `stamp` converts the texel radius into map pixels before asking where
    // the brush lands, and `touched_cells` measures the brush in those same
    // map pixels. The brush handed to `stamp` stays in texels and is
    // converted exactly once, here.
    let brush = Brush::new(brush.shape, plane.brush_radius_in_pixels(brush.radius));

    let mut first = points[0];
    let mut last = points[0];
    for point in &points[1..] {
        first.x = first.x.min(point.x);
        first.y = first.y.min(point.y);
        last.x = last.x.max(point.x);
        last.y = last.y.max(point.y);
    }

    // A stroke entirely off the map touches no cell. This has to be checked
    // before asking `touched_cells`, because it saturates a brush that sits
    // beyond the map's origin to the origin cell.
    let before = brush.bounds(first);
    let after = brush.bounds(last);
    if after.right() <= 0.0
        || after.bottom() <= 0.0
        || before.x >= plane.map_width
        || before.y >= plane.map_height
    {
        return NO_CELLS;
    }

    let (top_left, _) = plane.touched_cells(&brush, first);
    let (_, bottom_right) = plane.touched_cells(&brush, last);
    CellRegion {
        min_x: top_left.x,
        min_y: top_left.y,
        max_x: bottom_right.x,
        max_y: bottom_right.y,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fog::CellRegion;
    use crate::grid::GridSpec;

    /// A square map whose image is `pixels` across, and whose fog is at the
    /// same resolution, so one fog cell is one map pixel.
    fn map(pixels: u32) -> MapDocument {
        MapDocument::new("Test", GridSpec::new(10, pixels, pixels))
    }

    fn ts(millis: u64) -> Hlc {
        Hlc::new(millis, 0, [0; 16])
    }

    fn visible(document: &MapDocument) -> Vec<Cell> {
        document.fog.visible_cells().collect()
    }

    fn covers(region: CellRegion, cells: &[Cell]) -> bool {
        cells.iter().all(|cell| {
            region.min_x <= cell.x
                && cell.x <= region.max_x
                && region.min_y <= cell.y
                && cell.y <= region.max_y
        })
    }

    #[test]
    fn the_plane_matches_the_documents_fog_and_image() {
        let document = map(1000);
        let plane = plane(&document);
        assert_eq!((plane.columns, plane.rows), (1000, 1000));
        assert_eq!((plane.map_width, plane.map_height), (1000.0, 1000.0));
        assert_eq!(plane.cell_size(), (1.0, 1.0));
    }

    #[test]
    fn a_stroke_reveals_the_cells_along_it_and_reports_a_region_covering_them() {
        let mut document = map(100);
        let before = document.revision.counter;
        let edit = stroke(
            &mut document,
            &[Point::new(10.0, 50.0), Point::new(90.0, 50.0)],
            &Brush::circle(3.0),
            BrushMode::Reveal,
            ts(1),
        );

        assert!(edit.changed > 0);
        assert_eq!(
            document.revision.counter,
            before + 1,
            "one stroke is one revision"
        );

        // Continuous, with no gaps.
        for x in 10..90 {
            assert!(
                document.fog.get(Cell::new(x, 50)).unwrap().is_visible(),
                "gap at column {x}"
            );
        }

        // The region covers everything the stroke revealed, and its bounding
        // box is never smaller than the number of cells that changed.
        let shown = visible(&document);
        assert!(covers(edit.region, &shown));
        assert!(edit.region.cell_count() >= edit.changed as u64);

        // It spans both ends of the stroke rather than the whole map.
        assert!(edit.region.min_x <= 10);
        assert!(edit.region.max_x >= 80);
        assert!(edit.region.min_x > 0 && edit.region.max_x < 99);
    }

    #[test]
    fn a_multi_segment_stroke_reports_a_region_covering_every_segment() {
        let mut document = map(100);
        let edit = stroke(
            &mut document,
            &[
                Point::new(10.0, 10.0),
                Point::new(50.0, 50.0),
                Point::new(90.0, 10.0),
            ],
            &Brush::circle(4.0),
            BrushMode::Reveal,
            ts(1),
        );

        assert!(edit.changed > 0);
        assert!(covers(edit.region, &visible(&document)));
        assert!(edit.region.min_x <= 10 && edit.region.max_x >= 89);
        assert!(edit.region.min_y <= 10 && edit.region.max_y >= 49);
    }

    #[test]
    fn painting_over_revealed_fog_changes_nothing_and_keeps_the_revision() {
        let mut document = map(100);
        let points = [Point::new(20.0, 20.0), Point::new(80.0, 80.0)];
        let brush = Brush::circle(5.0);

        let first = stroke(&mut document, &points, &brush, BrushMode::Reveal, ts(1));
        assert!(first.changed > 0);
        let revision = document.revision.counter;

        let again = stroke(&mut document, &points, &brush, BrushMode::Reveal, ts(2));
        assert_eq!(again.changed, 0, "nothing was left to reveal");
        assert_eq!(
            document.revision.counter, revision,
            "a paint that changed nothing must not touch the document"
        );
    }

    #[test]
    fn shrouding_after_revealing_hides_the_cells_again() {
        let mut document = map(100);
        let points = [Point::new(20.0, 20.0), Point::new(80.0, 80.0)];
        let brush = Brush::circle(5.0);

        stroke(&mut document, &points, &brush, BrushMode::Reveal, ts(1));
        assert!(visible(&document).contains(&Cell::new(50, 50)));

        let edit = stroke(&mut document, &points, &brush, BrushMode::Shroud, ts(2));
        assert!(edit.changed > 0);
        assert!(document.fog.get(Cell::new(50, 50)).unwrap().is_hidden());
        assert_eq!(document.revision.counter, 2);
    }

    #[test]
    fn a_square_brush_reveals_more_than_a_circle_of_the_same_radius() {
        let mut circle_map = map(100);
        let mut square_map = map(100);
        let centre = [Point::new(50.0, 50.0)];

        let circle = stroke(
            &mut circle_map,
            &centre,
            &Brush::circle(10.0),
            BrushMode::Reveal,
            ts(1),
        );
        let square = stroke(
            &mut square_map,
            &centre,
            &Brush::square(10.0),
            BrushMode::Reveal,
            ts(1),
        );

        assert!(
            square.changed > circle.changed,
            "a square of radius 10 covered {} cells, a circle {}",
            square.changed,
            circle.changed
        );
        assert_eq!(square_map.fog.visible_count(), square.changed);
        assert_eq!(circle_map.fog.visible_count(), circle.changed);
    }

    #[test]
    fn the_brush_is_measured_in_fog_texels_not_map_pixels() {
        // Cells are two map pixels across, so a ten-texel brush is ten cells
        // (twenty pixels) across; reading the brush as pixels would make it
        // five cells wide instead.
        let mut document = map(1000);
        document.set_fog_resolution(500, 500);
        let plane = plane(&document);
        assert_eq!(plane.cell_size(), (2.0, 2.0));

        let edit = stroke(
            &mut document,
            &[Point::new(500.0, 500.0)],
            &Brush::circle(10.0),
            BrushMode::Reveal,
            ts(1),
        );

        assert!(
            edit.changed > 200,
            "a ten-texel circle should cover about 300 cells, covered {}",
            edit.changed
        );

        let row = (0..500)
            .filter(|x| document.fog.get(Cell::new(*x, 250)).unwrap().is_visible())
            .count();
        assert!(
            row >= 18,
            "the brush should span about 21 cells across the centre row, spanned {row}"
        );
    }

    #[test]
    fn shroud_all_hides_everything_and_reports_the_whole_grid() {
        let mut document = map(40);
        stroke(
            &mut document,
            &[Point::new(20.0, 20.0)],
            &Brush::circle(8.0),
            BrushMode::Reveal,
            ts(1),
        );
        let revealed = document.fog.visible_count();
        assert!(revealed > 0);

        let edit = shroud_all(&mut document, ts(2));

        assert_eq!(document.fog.visible_count(), 0);
        assert_eq!(edit.changed, revealed);
        assert_eq!(
            edit.region,
            CellRegion {
                min_x: 0,
                min_y: 0,
                max_x: 39,
                max_y: 39,
            }
        );
        assert_eq!(document.revision.counter, 2);
    }

    #[test]
    fn clear_all_reveals_everything() {
        let mut document = map(40);
        let edit = clear_all(&mut document, ts(1));

        assert_eq!(edit.changed, 40 * 40);
        assert_eq!(document.fog.visible_count(), 40 * 40);
        assert_eq!(
            edit.region,
            CellRegion {
                min_x: 0,
                min_y: 0,
                max_x: 39,
                max_y: 39,
            }
        );
        assert_eq!(document.revision.counter, 1);
    }

    #[test]
    fn clearing_an_already_revealed_map_changes_nothing() {
        let mut document = map(40);
        clear_all(&mut document, ts(1));
        let revision = document.revision.counter;

        let again = clear_all(&mut document, ts(2));
        assert_eq!(again.changed, 0);
        assert_eq!(document.revision.counter, revision);
    }

    #[test]
    fn shrouding_an_already_shrouded_map_changes_nothing() {
        let mut document = map(40);
        let edit = shroud_all(&mut document, ts(1));
        assert_eq!(edit.changed, 0);
        assert_eq!(
            document.revision.counter, 0,
            "there was nothing to hide, so there was no edit"
        );
        assert!(
            !document.fog.can_undo(),
            "a no-op all-or-nothing edit records no undo"
        );
    }

    #[test]
    fn shrouding_everything_is_one_undo_that_puts_it_back() {
        let mut document = map(40);
        stroke(
            &mut document,
            &[Point::new(20.0, 20.0)],
            &Brush::circle(8.0),
            BrushMode::Reveal,
            ts(1),
        );
        let visible = document.fog.visible_count();
        assert!(visible > 0);
        let undos = document.fog.undo_stack().len();

        let edit = shroud_all(&mut document, ts(2));

        assert_eq!(edit.changed, visible);
        assert_eq!(document.fog.visible_count(), 0);
        assert_eq!(
            document.fog.undo_stack().len(),
            undos + 1,
            "hide-all is one undo entry"
        );
        document.fog.undo(ts(3));
        assert_eq!(
            document.fog.visible_count(),
            visible,
            "undo put the visible cells back"
        );
    }

    #[test]
    fn revealing_everything_is_one_undo_that_hides_it_again() {
        let mut document = map(20);
        let hidden = document.fog.cell_count();
        assert_eq!(document.fog.visible_count(), 0);
        assert_eq!(document.fog.undo_stack().len(), 0);

        let edit = clear_all(&mut document, ts(1));

        assert_eq!(edit.changed, hidden);
        assert_eq!(document.fog.visible_count(), hidden);
        assert_eq!(
            document.fog.undo_stack().len(),
            1,
            "show-all is one undo entry"
        );
        document.fog.undo(ts(2));
        assert_eq!(document.fog.visible_count(), 0, "undo hid the cells again");
    }

    #[test]
    fn revealing_an_already_revealed_map_records_no_second_undo() {
        let mut document = map(20);
        clear_all(&mut document, ts(1));
        let undos = document.fog.undo_stack().len();

        let again = clear_all(&mut document, ts(2));

        assert_eq!(again.changed, 0);
        assert_eq!(
            document.fog.undo_stack().len(),
            undos,
            "a no-op all-or-nothing edit adds no undo"
        );
    }

    #[test]
    fn cells_reveals_exactly_the_cells_it_is_given() {
        let mut document = map(20);
        let given = [Cell::new(1, 1), Cell::new(5, 3), Cell::new(12, 9)];

        let edit = cells(
            &mut document,
            given.iter().copied(),
            BrushMode::Reveal,
            ts(1),
        );

        assert_eq!(edit.changed, 3);
        assert_eq!(document.fog.visible_count(), 3);
        for cell in given {
            assert!(document.fog.get(cell).unwrap().is_visible());
        }
        assert_eq!(
            edit.region,
            CellRegion {
                min_x: 1,
                min_y: 1,
                max_x: 12,
                max_y: 9,
            }
        );
        assert_eq!(edit.region.cell_count(), 12 * 9);
    }

    #[test]
    fn cells_can_shroud_what_was_revealed() {
        let mut document = map(20);
        let given = [Cell::new(2, 2), Cell::new(3, 2)];
        cells(
            &mut document,
            given.iter().copied(),
            BrushMode::Reveal,
            ts(1),
        );
        let edit = cells(
            &mut document,
            given.iter().copied(),
            BrushMode::Shroud,
            ts(2),
        );

        assert_eq!(edit.changed, 2);
        assert_eq!(document.fog.visible_count(), 0);
    }

    #[test]
    fn cells_outside_the_grid_are_ignored() {
        let mut document = map(20);
        let edit = cells(
            &mut document,
            [Cell::new(1, 1), Cell::new(20, 20), Cell::new(0, 500)],
            BrushMode::Reveal,
            ts(1),
        );

        assert_eq!(edit.changed, 1);
        assert_eq!(document.fog.visible_count(), 1);
        assert_eq!(edit.region, CellRegion::cell(Cell::new(1, 1)));
        assert_eq!(document.revision.counter, 1);
    }

    #[test]
    fn cells_with_nothing_inside_the_grid_are_not_an_edit() {
        let mut document = map(20);
        let edit = cells(
            &mut document,
            [Cell::new(20, 0), Cell::new(100, 100)],
            BrushMode::Reveal,
            ts(1),
        );

        assert_eq!(edit.changed, 0);
        assert_eq!(edit.region.cell_count(), 0);
        assert_eq!(document.revision.counter, 0);
    }

    #[test]
    fn cells_that_are_already_in_the_target_state_do_not_count() {
        let mut document = map(20);
        cells(&mut document, [Cell::new(4, 4)], BrushMode::Reveal, ts(1));
        let revision = document.revision.counter;

        let edit = cells(
            &mut document,
            [Cell::new(4, 4), Cell::new(5, 4)],
            BrushMode::Reveal,
            ts(2),
        );

        assert_eq!(edit.changed, 1);
        assert_eq!(document.revision.counter, revision + 1);
        // The region still covers the cell that was already revealed.
        assert!(covers(edit.region, &[Cell::new(4, 4)]));
    }

    #[test]
    fn a_single_point_stroke_still_marks_a_cell() {
        let mut document = map(100);
        // Smaller than a cell: the cell containing the centre always flips.
        let edit = stroke(
            &mut document,
            &[Point::new(50.0, 50.0)],
            &Brush::circle(0.25),
            BrushMode::Reveal,
            ts(1),
        );

        assert_eq!(edit.changed, 1);
        assert!(document.fog.get(Cell::new(50, 50)).unwrap().is_visible());
    }

    #[test]
    fn an_empty_stroke_changes_nothing() {
        let mut document = map(100);
        let edit = stroke(
            &mut document,
            &[],
            &Brush::circle(5.0),
            BrushMode::Reveal,
            ts(1),
        );

        assert_eq!(edit.changed, 0);
        assert_eq!(edit.region.cell_count(), 0);
        assert_eq!(document.revision.counter, 0);
    }

    #[test]
    fn a_stroke_entirely_off_the_map_changes_nothing() {
        let mut document = map(100);
        let edit = stroke(
            &mut document,
            &[Point::new(-80.0, -80.0), Point::new(-40.0, -40.0)],
            &Brush::circle(3.0),
            BrushMode::Reveal,
            ts(1),
        );

        assert_eq!(edit.changed, 0);
        assert_eq!(
            edit.region.cell_count(),
            0,
            "an off-map stroke must not claim the cell at the origin"
        );
        assert_eq!(document.revision.counter, 0);
    }

    #[test]
    fn a_stroke_hanging_off_the_edge_clamps_to_the_grid() {
        let mut document = map(100);
        let edit = stroke(
            &mut document,
            &[Point::new(-10.0, 50.0), Point::new(10.0, 50.0)],
            &Brush::circle(3.0),
            BrushMode::Reveal,
            ts(1),
        );

        assert!(edit.changed > 0);
        assert_eq!(edit.region.min_x, 0);
        assert!(edit.region.max_x <= 99 && edit.region.max_y <= 99);
        assert!(covers(edit.region, &visible(&document)));
    }

    #[test]
    fn an_empty_grid_reports_an_empty_region() {
        // A zero-sized map has no cells, and the region's corners are
        // unsigned, so this must not underflow to the grid's far edge.
        let mut document = MapDocument::new("Empty", GridSpec::new(1, 0, 0));

        let shroud = shroud_all(&mut document, ts(1));
        assert_eq!(shroud.changed, 0);
        assert_eq!(shroud.region.cell_count(), 0);

        let clear = clear_all(&mut document, ts(2));
        assert_eq!(clear.changed, 0);
        assert_eq!(clear.region.cell_count(), 0);
        assert_eq!(document.revision.counter, 0);
    }

    #[test]
    fn the_region_covers_every_cell_any_stroke_changes() {
        use crate::brush::BrushShape;

        let paths = [
            vec![Point::new(5.0, 5.0), Point::new(30.0, 55.0)],
            // Through the map's edge and back out.
            vec![Point::new(-20.0, 30.0), Point::new(70.0, 30.0)],
            // A single dab.
            vec![Point::new(30.0, 30.0)],
            // Entering from beyond the bottom-right corner.
            vec![Point::new(80.0, 80.0), Point::new(50.0, 50.0)],
        ];

        for radius in [0.5f32, 1.0, 3.0, 8.0, 20.0] {
            for shape in [BrushShape::Circle, BrushShape::Square] {
                for path in &paths {
                    let mut document = map(60);
                    let edit = stroke(
                        &mut document,
                        path,
                        &Brush::new(shape, radius),
                        BrushMode::Reveal,
                        ts(1),
                    );
                    let shown = visible(&document);
                    assert_eq!(
                        shown.len(),
                        edit.changed,
                        "{shape:?} radius {radius}, path {path:?}"
                    );
                    assert!(
                        covers(edit.region, &shown),
                        "{shape:?} radius {radius}, path {path:?}: region {:?} misses a revealed cell",
                        edit.region
                    );
                }
            }
        }
    }

    #[test]
    fn the_region_is_never_smaller_than_what_changed_across_every_edit_kind() {
        let mut document = map(60);
        let edits = [
            stroke(
                &mut document,
                &[Point::new(5.0, 5.0), Point::new(55.0, 55.0)],
                &Brush::square(6.0),
                BrushMode::Reveal,
                ts(1),
            ),
            cells(
                &mut document,
                [Cell::new(0, 59), Cell::new(59, 0)],
                BrushMode::Shroud,
                ts(2),
            ),
            shroud_all(&mut document, ts(3)),
            clear_all(&mut document, ts(4)),
        ];

        for edit in edits {
            assert!(
                edit.region.cell_count() >= edit.changed as u64,
                "region of {} cells cannot cover {} changed cells",
                edit.region.cell_count(),
                edit.changed
            );
        }
    }
    #[test]
    fn an_edit_records_an_undo_that_puts_the_fog_back() {
        let mut document = map(20);
        let brush = Brush::circle(2.0);

        stroke(
            &mut document,
            &[Point::new(10.0, 10.0)],
            &brush,
            BrushMode::Reveal,
            ts(10),
        );
        assert!(visible(&document).contains(&Cell::new(10, 10)));
        assert!(document.fog.can_undo(), "the edit is undoable");

        let changed = document.fog.undo(ts(20));
        assert!(changed > 0, "the undo changed something");
        assert!(
            !visible(&document).contains(&Cell::new(10, 10)),
            "the cell is hidden again"
        );
    }

    #[test]
    fn an_edit_that_changed_nothing_records_no_undo() {
        let mut document = map(20);
        let brush = Brush::circle(2.0);

        // Shrouding a cell that is already shrouded changes nothing, so
        // there is nothing to undo.
        stroke(
            &mut document,
            &[Point::new(10.0, 10.0)],
            &brush,
            BrushMode::Shroud,
            ts(10),
        );
        assert!(
            !document.fog.can_undo(),
            "an edit that changed nothing leaves no undo"
        );
    }

    #[test]
    fn a_fast_flick_records_an_undo_for_the_cells_it_changed() {
        // One pointer event can span the map: a compositor coalesces a
        // fast drag into one motion. The undo has to follow the cells the
        // brush actually wrote, not the rectangle around the line, or the
        // event costs as much as painting the whole map.
        let mut document = map(600);
        let edit = stroke(
            &mut document,
            &[Point::new(20.0, 20.0), Point::new(580.0, 580.0)],
            &Brush::circle(6.0),
            BrushMode::Reveal,
            ts(10),
        );

        let undo = document.fog.undo_stack().last().expect("an undo");
        assert_eq!(
            undo.len(),
            edit.changed,
            "the undo holds exactly the cells that flipped"
        );
        assert!(
            edit.region.cell_count() > 100_000,
            "the diagonal's box is most of the map"
        );
        assert!(
            undo.len() < edit.region.cell_count() as usize / 10,
            "the undo is a line, not the box around it"
        );
    }

    #[test]
    fn an_undo_survives_a_merge_with_the_edit_it_undoes() {
        // The whole point of the undo being a new edit with a later
        // timestamp: a merge against the original edit must keep the
        // undo, or the DM's undo would silently do nothing on the other
        // device.
        let mut local = map(20);
        let mut remote = map(20);
        let brush = Brush::circle(2.0);

        // The same reveal on both sides, at the same time.
        stroke(
            &mut local,
            &[Point::new(10.0, 10.0)],
            &brush,
            BrushMode::Reveal,
            ts(10),
        );
        stroke(
            &mut remote,
            &[Point::new(10.0, 10.0)],
            &brush,
            BrushMode::Reveal,
            ts(10),
        );

        // The DM undoes it, later.
        local.fog.undo(ts(20));
        assert!(
            !visible(&local).contains(&Cell::new(10, 10)),
            "the undo hid the cell"
        );

        // The other device's copy arrives.
        crate::merge::merge_fog_shaped(&mut local.fog, &remote.fog);

        assert!(
            !visible(&local).contains(&Cell::new(10, 10)),
            "the undo won the merge: the cell is still hidden"
        );
    }
}
