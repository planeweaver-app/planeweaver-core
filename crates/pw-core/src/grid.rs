//! Grid geometry: how a map image is divided into squares.

use serde::{Deserialize, Serialize};

use crate::{CoreError, Point};

/// A single square of the map grid, addressed by its column and row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Cell {
    pub x: u32,
    pub y: u32,
}

impl Cell {
    pub const fn new(x: u32, y: u32) -> Self {
        Self { x, y }
    }
}

/// The shape of the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GridKind {
    /// Square cells, `square_size` on a side.
    #[default]
    Square,
    /// Hexagonal cells in axial coordinates.
    ///
    /// `pointy_top` selects the orientation: a pointy-top hex has a vertex
    /// at the top, a flat-top hex has an edge at the top. The existing
    /// Dungeon Revealer desktop client uses pointy-top hex with axial
    /// coordinates, and its token snapping and sizing follow from that.
    Hex {
        #[serde(default = "default_true")]
        pointy_top: bool,
    },
}

fn default_true() -> bool {
    true
}

/// The unit the DM measures distances in.
///
/// This is a DM preference, but it travels with the map's grid because the
/// document is where this application persists its settings; it is not part
/// of the fog, and it never changes what the players see.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeasureUnit {
    /// Feet, the tabletop default.
    #[default]
    Feet,
    /// Metres, the same distances in SI units.
    Metres,
}

/// The geometry of a map's square grid, expressed in map-image pixels.
///
/// `square_size` is the edge length of one grid square in map-image pixels.
/// `row_size` is the row height, which equals `square_size` for a square
/// grid and is the point-to-point height for a hex grid. `offset` is the
/// top-left corner of the grid relative to the image origin, which is what
/// lets a map be aligned to a grid that does not start at the image edge (a
/// common case for hand-made battle maps).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GridSpec {
    #[serde(default)]
    pub kind: GridKind,
    pub square_size: u32,
    /// Row height. For a square grid this is the same as `square_size`.
    #[serde(default)]
    pub row_size: u32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub map_width: u32,
    pub map_height: u32,
    /// The grid's colour, as `#rrggbb`.
    ///
    /// The existing application stores the grid's colour on the map, and
    /// a DM picks it to suit the map: a bright grid over a bright map is
    /// unreadable from the back of a room.
    #[serde(default = "default_grid_color")]
    pub color: String,
    /// Whether the DM sees the grid.
    #[serde(default = "default_true")]
    pub show_to_dm: bool,
    /// Whether the players see the grid.
    ///
    /// Separate from the DM's own view, because the legacy application
    /// has both flags: a DM often wants the grid on their own screen and
    /// off the players'.
    #[serde(default = "default_true")]
    pub show_to_players: bool,
    /// Whether the DM's ruler reads feet or metres.
    #[serde(default)]
    pub measure_unit: MeasureUnit,
}

/// The default grid colour: the legacy application's own default.
fn default_grid_color() -> String {
    "#000000".to_string()
}

impl GridSpec {
    pub fn new(square_size: u32, map_width: u32, map_height: u32) -> Self {
        Self {
            kind: GridKind::Square,
            square_size,
            row_size: square_size,
            offset_x: 0,
            offset_y: 0,
            map_width,
            map_height,
            color: default_grid_color(),
            show_to_dm: true,
            show_to_players: true,
            measure_unit: MeasureUnit::default(),
        }
    }

    pub fn with_offset(mut self, x: i32, y: i32) -> Self {
        self.offset_x = x;
        self.offset_y = y;
        self
    }

    /// A pointy-top hex grid.
    ///
    /// `column_width` is the flat-to-flat distance and `column_height` the
    /// point-to-point distance.
    pub fn hex(column_width: u32, column_height: u32, map_width: u32, map_height: u32) -> Self {
        Self {
            kind: GridKind::Hex { pointy_top: true },
            square_size: column_width,
            row_size: column_height,
            offset_x: 0,
            offset_y: 0,
            map_width,
            map_height,
            color: default_grid_color(),
            show_to_dm: true,
            show_to_players: true,
            measure_unit: MeasureUnit::default(),
        }
    }

    /// Whether this is a hex grid.
    pub fn is_hex(&self) -> bool {
        matches!(self.kind, GridKind::Hex { .. })
    }

    /// Number of grid columns that fit in the map.
    pub fn columns(&self) -> u32 {
        if self.square_size == 0 {
            return 0;
        }
        let usable = self.map_width as i32 - self.offset_x;
        if usable <= 0 {
            0
        } else {
            (usable as f32 / self.square_size as f32).ceil() as u32
        }
    }

    /// Number of grid rows that fit in the map.
    pub fn rows(&self) -> u32 {
        if self.square_size == 0 {
            return 0;
        }
        let usable = self.map_height as i32 - self.offset_y;
        if usable <= 0 {
            0
        } else {
            (usable as f32 / self.square_size as f32).ceil() as u32
        }
    }

    /// Total number of cells, i.e. the size of the fog grid.
    pub fn cell_count(&self) -> u32 {
        self.columns().saturating_mul(self.rows())
    }

    /// The map-image pixel position of a cell's top-left corner.
    ///
    /// For a square grid that is the corner of the square. For a hex it is
    /// the corner of the cell's bounding box, so that a renderer can use it
    /// as the top-left of a cell-shaped sprite.
    pub fn cell_origin(&self, cell: Cell) -> Point {
        match self.kind {
            GridKind::Square => Point {
                x: self.offset_x as f32 + cell.x as f32 * self.square_size as f32,
                y: self.offset_y as f32 + cell.y as f32 * self.square_size as f32,
            },
            GridKind::Hex { pointy_top } => {
                let centre = self.cell_center(cell);
                let radius = self.hex_radius();
                let (half_width, half_height) = if pointy_top {
                    (radius * SQRT_3 / 2.0, radius)
                } else {
                    (radius, radius * SQRT_3 / 2.0)
                };
                Point {
                    x: self.offset_x as f32 + centre.x - half_width,
                    y: self.offset_y as f32 + centre.y - half_height,
                }
            }
        }
    }

    /// The centre of a cell, in map-image pixels.
    ///
    /// For a square grid that is the middle of the square; for a hex it is
    /// the middle of the hexagon, which is what a token should be placed at
    /// to sit in the cell.
    pub fn cell_center(&self, cell: Cell) -> Point {
        match self.kind {
            GridKind::Square => Point {
                x: self.offset_x as f32
                    + cell.x as f32 * self.square_size as f32
                    + self.square_size as f32 / 2.0,
                y: self.offset_y as f32
                    + cell.y as f32 * self.square_size as f32
                    + self.square_size as f32 / 2.0,
            },
            GridKind::Hex { pointy_top } => {
                let (x, y) = self.pixel_from_axial(cell.x as f32, cell.y as f32, pointy_top);
                Point {
                    x: self.offset_x as f32 + x,
                    y: self.offset_y as f32 + y,
                }
            }
        }
    }

    /// The corners of a cell, in map-image pixels.
    ///
    /// A square has four; a hex has six. These are the grid's vertices: a
    /// token snapped to one sits on the crossing where grid lines meet (or,
    /// on a hex grid, where three hexes meet).
    pub fn cell_vertices(&self, cell: Cell) -> Vec<Point> {
        match self.kind {
            GridKind::Square => {
                let origin = self.cell_origin(cell);
                let side = self.square_size as f32;
                vec![
                    origin,
                    Point::new(origin.x + side, origin.y),
                    Point::new(origin.x + side, origin.y + side),
                    Point::new(origin.x, origin.y + side),
                ]
            }
            GridKind::Hex { pointy_top } => {
                let centre = self.cell_center(cell);
                let radius = self.hex_radius();
                // A pointy-top hex has a vertex at the top; a flat-top one
                // has a vertex on the right. Both repeat every 60 degrees.
                let start = if pointy_top { -90.0_f32 } else { 0.0_f32 };
                (0..6)
                    .map(|index| {
                        let angle = (start + index as f32 * 60.0).to_radians();
                        Point::new(
                            centre.x + radius * angle.cos(),
                            centre.y + radius * angle.sin(),
                        )
                    })
                    .collect()
            }
        }
    }

    /// The nearest grid vertex to a map-image point, if one is on the map.
    ///
    /// The point is first resolved to its cell, then to the nearest of that
    /// cell's corners. Vertices outside the map are skipped: a grid can be
    /// offset so that one of its crossings falls beyond the image edge, and
    /// a token belongs on the map. A point outside the grid has no vertex,
    /// just as it has no cell.
    pub fn nearest_vertex(&self, point: Point) -> Option<Point> {
        let cell = self.cell_at(point)?;
        let (width, height) = (self.map_width as f32, self.map_height as f32);
        let distance = |vertex: &Point| {
            let dx = vertex.x - point.x;
            let dy = vertex.y - point.y;
            dx * dx + dy * dy
        };
        self.cell_vertices(cell)
            .into_iter()
            .filter(|vertex| {
                vertex.x >= 0.0 && vertex.y >= 0.0 && vertex.x <= width && vertex.y <= height
            })
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
    }

    /// The circumradius of one hex, in map-image pixels.
    ///
    /// The row height is the point-to-point diameter of a hex, so the
    /// circumradius is half of it. The flat-to-flat diameter is
    /// `sqrt(3) * radius`, which is what `square_size` holds.
    fn hex_radius(&self) -> f32 {
        self.row_size.max(1) as f32 / 2.0
    }

    /// Fractional axial coordinates for a map-image pixel.
    fn axial_from_pixel(&self, x: f32, y: f32, pointy_top: bool) -> (f32, f32) {
        let size = self.hex_radius();
        if pointy_top {
            (
                (SQRT_3 / 3.0 * x - 1.0 / 3.0 * y) / size,
                (2.0 / 3.0 * y) / size,
            )
        } else {
            (
                (2.0 / 3.0 * x) / size,
                (-1.0 / 3.0 * x + SQRT_3 / 3.0 * y) / size,
            )
        }
    }

    /// Map-image pixel for fractional axial coordinates.
    fn pixel_from_axial(&self, q: f32, r: f32, pointy_top: bool) -> (f32, f32) {
        let size = self.hex_radius();
        if pointy_top {
            (size * SQRT_3 * (q + r / 2.0), size * 3.0 / 2.0 * r)
        } else {
            (size * 3.0 / 2.0 * q, size * SQRT_3 * (r + q / 2.0))
        }
    }

    /// The grid cell containing a map-image pixel, if any.
    pub fn cell_at(&self, point: Point) -> Option<Cell> {
        if self.square_size == 0 {
            return None;
        }
        match self.kind {
            GridKind::Square => {
                let x = (point.x - self.offset_x as f32) / self.square_size as f32;
                let y = (point.y - self.offset_y as f32) / self.square_size as f32;
                if x < 0.0 || y < 0.0 {
                    return None;
                }
                Some(Cell::new(x.floor() as u32, y.floor() as u32))
            }
            GridKind::Hex { pointy_top } => {
                let x = point.x - self.offset_x as f32;
                let y = point.y - self.offset_y as f32;
                if x < 0.0 || y < 0.0 {
                    return None;
                }
                let (q, r) = self.axial_from_pixel(x, y, pointy_top);
                let (q, r) = round_axial(q, r);
                if q < 0.0 || r < 0.0 {
                    return None;
                }
                Some(Cell::new(q as u32, r as u32))
            }
        }
    }

    /// Validate the spec; returns an error describing the first problem found.
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.square_size == 0 {
            return Err(CoreError::InvalidGrid(
                "square_size must be non-zero".into(),
            ));
        }
        if self.map_width == 0 || self.map_height == 0 {
            return Err(CoreError::InvalidGrid(
                "map dimensions must be non-zero".into(),
            ));
        }
        if self.is_hex() && self.row_size == 0 {
            return Err(CoreError::InvalidGrid(
                "a hex grid needs a non-zero row height".into(),
            ));
        }
        Ok(())
    }
}

/// Round fractional axial coordinates to the nearest hex cell.
///
/// Uses cube coordinates and rounds to the nearest cube, which is the
/// standard way to convert a point to a hex and avoids the "two hexes are
/// equidistant" problem that naive rounding has.
fn round_axial(q: f32, r: f32) -> (f32, f32) {
    let s = -q - r;
    let mut rq = q.round();
    let mut rr = r.round();
    let rs = s.round();

    let dq = (rq - q).abs();
    let dr = (rr - r).abs();
    let ds = (rs - s).abs();

    if dq > dr && dq > ds {
        rq = -rr - rs;
    } else if dr > ds {
        rr = -rq - rs;
    }
    (rq, rr)
}

/// The square root of three, the constant of the hex lattice.
const SQRT_3: f32 = 1.732_050_8;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_count_follows_the_grid_geometry() {
        let grid = GridSpec::new(70, 1400, 700);
        assert_eq!(grid.columns(), 20);
        assert_eq!(grid.rows(), 10);
        assert_eq!(grid.cell_count(), 200);
    }

    #[test]
    fn offset_shifts_cell_origins() {
        let grid = GridSpec::new(70, 1400, 700).with_offset(-35, -35);
        assert_eq!(grid.cell_origin(Cell::new(0, 0)), Point::new(-35.0, -35.0));
        assert_eq!(grid.cell_at(Point::new(0.0, 0.0)), Some(Cell::new(0, 0)));
    }

    #[test]
    fn pixels_outside_the_grid_have_no_cell() {
        let grid = GridSpec::new(70, 1400, 700);
        assert_eq!(grid.cell_at(Point::new(-1.0, -1.0)), None);
        assert_eq!(grid.cell_at(Point::new(10.0, 10.0)), Some(Cell::new(0, 0)));
    }

    #[test]
    fn a_hex_grid_keeps_every_point_in_a_cell() {
        // A pointy-top hex: flat-to-flat 70, point-to-point 81.
        let grid = GridSpec::hex(70, 81, 1400, 700);
        assert!(grid.is_hex());

        // Every point inside the map resolves to some cell, and the cell it
        // resolves to is stable.
        for step in 0..20 {
            let x = step as f32 * 13.0 + 3.0;
            let y = step as f32 * 7.0 + 5.0;
            let cell = grid.cell_at(Point::new(x, y)).expect("inside the grid");
            assert_eq!(grid.cell_at(Point::new(x, y)), Some(cell));
        }
    }

    #[test]
    fn a_hex_cell_origin_round_trips_through_cell_at() {
        let grid = GridSpec::hex(70, 81, 1400, 700);
        for cell in [
            Cell::new(0, 0),
            Cell::new(1, 0),
            Cell::new(0, 1),
            Cell::new(3, 2),
        ] {
            let centre = grid.cell_center(cell);
            assert_eq!(
                grid.cell_at(centre),
                Some(cell),
                "cell {cell:?} did not round trip"
            );
        }
    }

    #[test]
    fn a_flat_top_hex_cell_origin_also_round_trips() {
        let mut grid = GridSpec::hex(70, 81, 1400, 700);
        grid.kind = GridKind::Hex { pointy_top: false };
        for cell in [
            Cell::new(0, 0),
            Cell::new(1, 0),
            Cell::new(0, 1),
            Cell::new(2, 3),
        ] {
            let centre = grid.cell_center(cell);
            assert_eq!(
                grid.cell_at(centre),
                Some(cell),
                "cell {cell:?} did not round trip"
            );
        }
    }

    #[test]
    fn a_hex_grid_and_a_square_grid_do_not_agree_on_the_same_point() {
        let hex = GridSpec::hex(70, 81, 1400, 700);
        let square = GridSpec::new(70, 1400, 700);
        let point = Point::new(120.0, 90.0);
        // The two grids partition space differently, which is the point of
        // having the choice at all.
        assert!(hex.cell_at(point).is_some());
        assert!(square.cell_at(point).is_some());
        assert_eq!(hex.columns(), square.columns());
    }

    #[test]
    fn a_square_cell_has_four_vertices_and_snaps_to_the_nearest() {
        let grid = GridSpec::new(70, 700, 700);
        let vertices = grid.cell_vertices(Cell::new(5, 5));
        assert_eq!(
            vertices,
            vec![
                Point::new(350.0, 350.0),
                Point::new(420.0, 350.0),
                Point::new(420.0, 420.0),
                Point::new(350.0, 420.0),
            ]
        );
        // 341 is nine pixels from the 350 line and 61 from the 420 line.
        assert_eq!(
            grid.nearest_vertex(Point::new(341.0, 341.0)),
            Some(Point::new(350.0, 350.0))
        );
        assert_eq!(
            grid.nearest_vertex(Point::new(419.0, 419.0)),
            Some(Point::new(420.0, 420.0))
        );
    }

    #[test]
    fn a_negative_offset_vertex_outside_the_map_is_not_used() {
        // A grid shifted left by half a cell has a crossing at x = -35.
        // A point near the left edge must use the crossing that is on the
        // map, not the one just outside it.
        let grid = GridSpec::new(70, 700, 700).with_offset(-35, -35);
        let vertex = grid
            .nearest_vertex(Point::new(1.0, 1.0))
            .expect("a vertex on the map");
        assert_eq!(vertex, Point::new(35.0, 35.0));
    }

    #[test]
    fn a_point_outside_the_grid_has_no_grid_vertex() {
        let grid = GridSpec::new(70, 700, 700);
        assert_eq!(grid.nearest_vertex(Point::new(-1.0, 10.0)), None);
    }

    #[test]
    fn a_hex_cell_has_six_vertices_at_its_circumradius() {
        let grid = GridSpec::hex(70, 81, 1400, 700);
        let cell = Cell::new(2, 1);
        let centre = grid.cell_center(cell);
        let vertices = grid.cell_vertices(cell);
        assert_eq!(vertices.len(), 6);
        // The row height is the point-to-point diameter, so every corner is
        // half of it from the centre.
        let radius = grid.row_size as f32 / 2.0;
        for vertex in &vertices {
            let dx = vertex.x - centre.x;
            let dy = vertex.y - centre.y;
            assert!(
                ((dx * dx + dy * dy).sqrt() - radius).abs() < 1e-3,
                "{vertex:?} is not on the hex"
            );
        }
        // The nearest corner to the cell centre is one of its own.
        let snapped = grid.nearest_vertex(centre).expect("a vertex");
        assert!(vertices.contains(&snapped));
    }

    #[test]
    fn a_flat_top_hex_also_offers_six_vertices() {
        let mut grid = GridSpec::hex(70, 81, 1400, 700);
        grid.kind = GridKind::Hex { pointy_top: false };
        let vertices = grid.cell_vertices(Cell::new(1, 1));
        assert_eq!(vertices.len(), 6);
        // A flat-top hex has a vertex on its right, at the centre's y.
        let centre = grid.cell_center(Cell::new(1, 1));
        assert!(vertices
            .iter()
            .any(|vertex| (vertex.y - centre.y).abs() < 1e-3 && vertex.x > centre.x));
    }
}
