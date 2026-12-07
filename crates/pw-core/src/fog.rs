//! Fog of war.
//!
//! The fog is the heart of a projection tool, so it is modelled as a **CRDT**
//! rather than as "the current state of a boolean grid".
//!
//! # The state
//!
//! Each cell is in one of three states:
//!
//! * **Unmodified** - nobody has ever touched it,
//! * **Revealed** - the map shows through,
//! * **Shrouded** - the map is hidden.
//!
//! The "unmodified" state is what makes the model cheap. A cell that nobody
//! has touched carries no timestamp at all, so a map's storage is
//! proportional to the area the DM has actually explored rather than to the
//! area of the map.
//!
//! # The resolution
//!
//! The fog grid's resolution is **a property of the map, stored with it**,
//! not derived from the gameplay grid and not derived from the map's pixel
//! size at load time. That is deliberate: it means the recommended
//! resolution can change in a later release, and an existing campaign can
//! then be **migrated** — the grid is resampled in place — instead of being
//! re-imported from the original PNG, which may no longer exist.
//!
//! The recommended resolution is [`recommended_resolution`], which mirrors
//! what the existing Dungeon Revealer does: the fog canvas is the map image
//! at its natural size, scaled down so its long side is at most
//! [`MAX_FOG_TEXELS`] texels. Matching that is what makes a Planeweaver map
//! look the same as the map it replaced — and the measurement in
//! `tools/fog-measure` is what confirms that the lattice has to be the
//! canvas's own.
//!
//! # The merge
//!
//! A cell that has been touched also carries the hybrid logical timestamp of
//! the edit that touched it. Merging two grids is then a per-cell decision:
//!
//! * only one side touched the cell -> that side wins,
//! * both sides touched it -> the later timestamp wins.
//!
//! That is commutative, idempotent and associative, so two clients that
//! edited the same map offline converge to the same state no matter what
//! order the updates arrive in. It also never loses a reveal: a cell that
//! one side revealed and the other side never touched stays revealed.
//!
//! # How the timestamps are stored
//!
//! A dense per-cell timestamp would be ruinous. At the measured resolution
//! of 4096 cells across a 7000-pixel map there are sixteen million cells;
//! a seven-byte timestamp for each of them is 112 megabytes for one map,
//! and a `BTreeMap` of them costs more than that in overhead. The
//! measurement in `tools/fog-measure` is what forced the change.
//!
//! So the timestamps are stored **indirectly**:
//!
//! * the *state* is two bits per cell, packed into a byte array — four
//!   megabytes for a map at that resolution;
//! * the *stamp* is a 16-bit index into a per-grid table of the distinct
//!   timestamps the grid has used, which is small, because a brush stroke
//!   stamps every cell it touches with the same timestamp.
//!
//! The cost is therefore two bytes per cell for the stamp plus two bits for
//! the state: about 37 megabytes for a fully explored map at the largest
//! resolution, and only the state when nothing has been touched. The stamp
//! array is allocated lazily, so an untouched map costs four megabytes.
//!
//! See [`crate::merge`] for the wider conflict-resolution strategy, and
//! [`crate::hlc`] for the clock.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

use crate::grid::Cell;
use crate::hlc::Hlc;

/// The largest number of texels the fog canvas may have on its long side.
///
/// This is the existing Dungeon Revealer's own limit: it sizes the fog
/// canvas to `sqrt(maxTextureSize * 1024)`, which is 4096 on a GPU with a
/// 16384 texture limit. Matching it means a Planeweaver map's fog is
/// quantised exactly like the map it replaced.
pub const MAX_FOG_TEXELS: u32 = 4096;

/// The fog resolution a map of the given pixel size should use.
///
/// This mirrors the existing application's `getOptimalDimensions`: the fog
/// canvas is the map image at its natural size, scaled down so that its
/// long side is at most [`MAX_FOG_TEXELS`] texels, with the aspect ratio
/// preserved.
///
/// The measurement in `tools/fog-measure` is what settled that this is the
/// right target. A binary grid matches the existing grayscale raster at
/// every zoom **only** when it has the same texel lattice, which is what
/// this function produces.
pub fn recommended_resolution(map_width: u32, map_height: u32) -> (u32, u32) {
    if map_width == 0 || map_height == 0 {
        return (0, 0);
    }
    let longest = map_width.max(map_height);
    let scale = (MAX_FOG_TEXELS as f64 / longest as f64).min(1.0);
    let columns = ((map_width as f64 * scale).round() as u32).max(1);
    let rows = ((map_height as f64 * scale).round() as u32).max(1);
    (columns, rows)
}

/// A rectangle of fog cells, inclusive of both corners.
///
/// The fog's edits are tracked as a region rather than as a list of cells,
/// because a brush stroke touches a rectangle's worth of cells and the
/// renderer only has to rebuild that part of the fog texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellRegion {
    pub min_x: u32,
    pub min_y: u32,
    pub max_x: u32,
    pub max_y: u32,
}

impl CellRegion {
    /// The region covering a single cell.
    pub fn cell(cell: Cell) -> Self {
        Self {
            min_x: cell.x,
            min_y: cell.y,
            max_x: cell.x,
            max_y: cell.y,
        }
    }

    /// The smallest region covering both.
    pub fn union(&self, other: &CellRegion) -> CellRegion {
        CellRegion {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
        }
    }

    /// A region grown by `margin` cells on every side, clamped to the grid.
    pub fn expand(&self, margin: u32, columns: u32, rows: u32) -> CellRegion {
        if columns == 0 || rows == 0 {
            return *self;
        }
        CellRegion {
            min_x: self.min_x.saturating_sub(margin),
            min_y: self.min_y.saturating_sub(margin),
            max_x: self.max_x.saturating_add(margin).min(columns - 1),
            max_y: self.max_y.saturating_add(margin).min(rows - 1),
        }
    }

    /// How many cells the region covers.
    pub fn cell_count(&self) -> u64 {
        if self.min_x > self.max_x || self.min_y > self.max_y {
            return 0;
        }
        (self.max_x - self.min_x + 1) as u64 * (self.max_y - self.min_y + 1) as u64
    }
}

/// The largest number of rectangles a fog reports as changed at once.
///
/// The grid is cut into this many horizontal **bands**, and a band reports
/// the bounding rectangle of the cells that changed inside it. That is a
/// partition, not a list: the rectangles are disjoint by construction and
/// the count can never exceed the bound, so a pathological edit cannot make
/// the renderer do unbounded work.
///
/// The bands are what keep a flick across the map from collapsing into the
/// map's bounding box. A stroke that crosses a 4096-cell grid diagonally is
/// reported as thirty rectangles covering one million cells instead of one
/// rectangle of fourteen million (measured in `painting_performance`);
/// halving the band count roughly doubles the waste, and with no bands at
/// all the cost is the whole sixteen-million-cell bounding box. A change
/// that replaces the grid wholesale is still reported as **one** rectangle,
/// because it never goes through the bands, and a change whose bands cover
/// most of the grid is coalesced back into one.
///
/// Thirty-two bands is the number of `queue.write_texture` calls one frame
/// may make for the fog. The bookkeeping beside the grid is thirty-two
/// optional rectangles: a few hundred bytes, next to the megabytes of
/// state.
pub const MAX_DIRTY_REGIONS: usize = 32;

/// The rectangles changed since the renderer last collected them.
///
/// It is a partition into horizontal bands rather than a list of
/// disconnected areas. Two cells in the same band share a rectangle, so the
/// common edit is one rectangle; a diagonal stroke is cut into bands, each
/// a strip around the part of the stroke in its rows, instead of becoming
/// one rectangle around the whole stroke.
#[derive(Debug, Clone)]
struct DirtyRegions {
    /// One rectangle per horizontal band, or `None` if nothing in the band
    /// changed.
    bands: [Option<CellRegion>; MAX_DIRTY_REGIONS],
    /// A change that replaced the whole grid, reported as a single
    /// rectangle.
    ///
    /// It is kept apart from the bands because rebuilding the whole texture
    /// in one upload is cheaper and more honest than cutting it into
    /// thirty-two strips of the same total size. While it is set, marking a
    /// cell is a no-op: the rectangle already covers it.
    whole: Option<CellRegion>,
}

impl Default for DirtyRegions {
    fn default() -> Self {
        Self {
            bands: [None; MAX_DIRTY_REGIONS],
            whole: None,
        }
    }
}

impl DirtyRegions {
    /// The height of one band, in cells, for a grid of `rows` rows.
    fn band_height(rows: u32) -> u32 {
        rows.div_ceil(MAX_DIRTY_REGIONS as u32).max(1)
    }

    /// Mark one cell as changed.
    fn mark(&mut self, cell: Cell, rows: u32) {
        if self.whole.is_some() || rows == 0 {
            return;
        }
        let band = (cell.y / Self::band_height(rows)) as usize;
        let band = band.min(MAX_DIRTY_REGIONS - 1);
        let here = CellRegion::cell(cell);
        self.bands[band] = Some(match self.bands[band] {
            Some(existing) => existing.union(&here),
            None => here,
        });
    }

    /// Mark a whole rectangle as changed, splitting it across the bands it
    /// spans.
    fn mark_region(&mut self, region: CellRegion, rows: u32) {
        if self.whole.is_some() || rows == 0 {
            return;
        }
        if region.min_x > region.max_x || region.min_y > region.max_y {
            return;
        }
        let height = Self::band_height(rows);
        let first = (region.min_y / height) as usize;
        let last = ((region.max_y / height) as usize).min(MAX_DIRTY_REGIONS - 1);
        // `band` is the band id, which also fixes the row range below, not a position.
        #[allow(clippy::needless_range_loop)]
        for band in first..=last {
            let top = band as u32 * height;
            let bottom = (top + height - 1).min(rows - 1);
            let min_y = region.min_y.max(top);
            let max_y = region.max_y.min(bottom);
            if min_y > max_y {
                continue;
            }
            let part = CellRegion {
                min_x: region.min_x,
                min_y,
                max_x: region.max_x,
                max_y,
            };
            self.bands[band] = Some(match self.bands[band] {
                Some(existing) => existing.union(&part),
                None => part,
            });
        }
    }

    /// Mark every cell as changed, as one rectangle.
    fn mark_all(&mut self, region: CellRegion) {
        self.whole = Some(match self.whole {
            Some(existing) => existing.union(&region),
            None => region,
        });
        // The bands are redundant under the whole rectangle and a later
        // mark is a no-op, so drop them rather than leave stale work.
        self.bands = [None; MAX_DIRTY_REGIONS];
    }

    /// The changed rectangles, top to bottom.
    ///
    /// When the bands together already cover most of the grid, they are
    /// coalesced into the one rectangle the old code would have reported:
    /// there is no bounding box left to waste, and one upload is cheaper
    /// than thirty-two strips of the same total size. A diagonal stroke
    /// covers a small fraction of the grid, so it keeps its bands.
    fn regions(&self, columns: u32, rows: u32) -> impl Iterator<Item = CellRegion> + '_ {
        if let Some(whole) = self.whole {
            return vec![whole].into_iter();
        }
        let bands: Vec<CellRegion> = self.bands.iter().flatten().copied().collect();
        let area = columns as u64 * rows as u64;
        let covered: u64 = bands.iter().map(CellRegion::cell_count).sum();
        if area > 0 && covered.saturating_mul(4) >= area.saturating_mul(3) {
            if let Some(union) = bands.iter().copied().reduce(|a, b| a.union(&b)) {
                return vec![union].into_iter();
            }
        }
        bands.into_iter()
    }

    /// The smallest rectangle covering every changed cell, if any.
    fn union(&self) -> Option<CellRegion> {
        self.whole
            .into_iter()
            .chain(self.bands.iter().flatten().copied())
            .reduce(|existing, region| existing.union(&region))
    }

    /// Forget what changed.
    fn clear(&mut self) {
        *self = Self::default();
    }
}

/// The state of a single cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CellState {
    /// Nobody has touched this cell.
    Unmodified,
    /// The map shows through.
    Revealed,
    /// The map is hidden.
    Shrouded,
}

impl CellState {
    /// Whether the map shows through this cell.
    pub fn is_visible(&self) -> bool {
        matches!(self, CellState::Revealed)
    }

    /// The priority of this state when two edits carry the same timestamp.
    ///
    /// A tie is broken towards the state that shows more of the map:
    /// revealed beats shrouded beats unmodified. That direction matters
    /// because a tie is not a hypothetical — **resampling** synthesises one,
    /// when a coarse cell that was mostly shrouded inherits the timestamp
    /// of a finer cell that was partly revealed.
    ///
    /// Breaking such a tie towards *revealed* means a migration can never
    /// lose a reveal that the finer grid still had, which is the property
    /// the fog CRDT is built around.
    fn priority(&self) -> u8 {
        match self {
            CellState::Unmodified => 0,
            CellState::Shrouded => 1,
            CellState::Revealed => 2,
        }
    }
}

/// An edit to the fog that can be undone.
///
/// The undo is stored as the **inverse** of the edit - the cells and the
/// state they had before it - rather than as the edit itself. That is
/// what makes undo work in a CRDT: an undo cannot remove an edit, because
/// another device may never have seen it. It has to be a **new edit**,
/// carrying a later timestamp, so that it wins the merge against the edit
/// it undoes and against anything that happened in between.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FogUndo {
    /// The cells the edit touched, and the state each had before it.
    ///
    /// The state is [`CellState::Unmodified`] for a cell the edit
    /// revealed and had not been touched before. Empty for a whole-map
    /// undo, which carries `mask` instead.
    pub cells: Vec<(Cell, CellState)>,
    /// The visibility of every cell before a whole-map edit, one bit per
    /// cell, when the edit replaced the grid wholesale.
    ///
    /// A whole-map reveal changes sixteen million cells; storing them as
    /// pairs costs about two hundred megabytes for a bookmark that is two
    /// megabytes as a mask.
    pub mask: Option<Vec<u8>>,
    /// The timestamp of the edit being undone.
    pub at: Hlc,
}

impl FogUndo {
    /// How many cells this undo covers.
    pub fn len(&self) -> usize {
        match &self.mask {
            Some(mask) => mask.len() * 8,
            None => self.cells.len(),
        }
    }

    /// Whether this undo covers nothing.
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty() && self.mask.is_none()
    }
}

/// The fog state of a single cell.
///
/// The timestamp is only present for cells that have been touched, which is
/// what keeps the storage proportional to the explored area rather than to
/// the size of the map.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CellFog {
    pub state: CellState,
    /// When the cell was last touched.
    pub modified_at: Option<Hlc>,
}

impl Default for CellFog {
    fn default() -> Self {
        Self {
            state: CellState::Unmodified,
            modified_at: None,
        }
    }
}

impl CellFog {
    /// Whether this cell currently shows the map.
    pub fn is_visible(&self) -> bool {
        self.state.is_visible()
    }

    /// Whether this cell currently hides the map.
    pub fn is_hidden(&self) -> bool {
        !self.is_visible()
    }
}

/// The largest number of distinct timestamps a grid can hold.
///
/// A 16-bit stamp indexes the table, and the stamp value is the index plus
/// one, so zero means "never touched". Sixty-five thousand distinct
/// timestamps is sixty-five thousand separate edits to one map, which is
/// far beyond anything a person does to a battle map; the table degrades
/// gracefully if it is ever reached.
const MAX_STAMPS: usize = 0xFFFF;

/// The side of a stamp chunk, in cells.
///
/// The stamps are stored in chunks so that their cost follows the
/// **explored area** rather than the size of the map. A chunk is allocated
/// when something inside it is touched, and a map the DM has barely
/// explored pays for almost none of them.
const CHUNK: u32 = 64;

/// The number of cells in one stamp chunk.
const CHUNK_CELLS: usize = (CHUNK * CHUNK) as usize;

/// A rectangular grid of fog cells.
///
/// The state is stored two bits per cell; the timestamps live in a separate
/// table, and each touched cell holds a two-byte index into it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FogGrid {
    columns: u32,
    rows: u32,
    /// Two bits per cell: 0 unmodified, 1 revealed, 2 shrouded.
    state: Vec<u8>,
    /// The stamp of every touched cell, by chunk.
    ///
    /// A chunk holds the stamps of its cells, zero meaning "never
    /// touched". Chunks are allocated on demand, so an untouched map costs
    /// only its state and a barely explored one costs only the chunks it
    /// has touched.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    chunks: BTreeMap<u32, Vec<u16>>,
    /// The distinct timestamps this grid has used.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    table: Vec<Hlc>,
    /// A lookup from a timestamp to its index in the table.
    ///
    /// Not serialised: it is rebuilt on demand.
    #[serde(skip)]
    index: HashMap<Hlc, u16>,
    /// The inverses of the recent edits, oldest first.
    ///
    /// This is the undo stack. It is local bookkeeping, like the dirty
    /// region: it is not serialised and it is not merged, because an undo
    /// is a local decision about a local edit.
    #[serde(skip)]
    undo: Vec<FogUndo>,
    ///
    /// This is local bookkeeping, not part of the document's state: it is
    /// not serialised and it is not merged. It exists so that the renderer
    /// can rebuild only the parts of the fog texture that changed, instead
    /// of the whole sixteen million cells of a large map. See
    /// [`MAX_DIRTY_REGIONS`] for how those parts are kept bounded.
    #[serde(skip)]
    dirty: DirtyRegions,
}

impl PartialEq for FogGrid {
    /// Compares two grids by what they *mean*, not by how they are stored.
    ///
    /// Two grids that have been edited in different orders hold the same
    /// timestamps in a different order in their tables, so comparing the
    /// tables would say they differ when they do not.
    fn eq(&self, other: &Self) -> bool {
        if self.columns != other.columns || self.rows != other.rows {
            return false;
        }
        if self.state != other.state {
            return false;
        }
        // The stamps are compared **resolved**: a stamp is an index into
        // the grid's own table, and two grids that were edited in different
        // orders number the same timestamps differently. Comparing the raw
        // indices would say they differ when they do not.
        //
        // The comparison walks chunk by chunk, so the hash lookup happens
        // once per chunk rather than once per cell.
        let mut keys: Vec<u32> = self.chunks.keys().copied().collect();
        keys.extend(other.chunks.keys().copied());
        keys.sort_unstable();
        keys.dedup();

        for key in keys {
            let ours = self.chunks.get(&key);
            let theirs = other.chunks.get(&key);
            for offset in 0..CHUNK_CELLS {
                let ours_at = ours.and_then(|chunk| self.resolve(chunk[offset])).ok_or(());
                let theirs_at = theirs
                    .and_then(|chunk| other.resolve(chunk[offset]))
                    .ok_or(());
                if ours_at != theirs_at {
                    return false;
                }
            }
        }
        true
    }
}

/// The packed state byte for each four-bit pattern of revealed cells.
///
/// Cell `n` of the nibble becomes the `2n`-th pair of bits: `1` when it is
/// revealed and `2` when it is shrouded. Written as a `const fn` so the
/// compiler materialises the table and the per-cell branch disappears from
/// the publish loop.
const fn packed_nibbles() -> [u8; 16] {
    let mut table = [0u8; 16];
    let mut pattern = 0usize;
    while pattern < 16 {
        let mut byte = 0u8;
        let mut cell = 0usize;
        while cell < 4 {
            let state: u8 = if (pattern >> cell) & 1 == 1 { 1 } else { 2 };
            byte |= state << (cell * 2);
            cell += 1;
        }
        table[pattern] = byte;
        pattern += 1;
    }
    table
}

impl FogGrid {
    /// A copy that can be serialised off the UI thread.
    ///
    /// The undo stack and the dirty regions are local bookkeeping and are
    /// not written, so they are dropped here instead of copied. The index is
    /// rebuilt lazily from the table when the copy is not touched.
    pub(crate) fn snapshot_for_save(&self) -> Self {
        Self {
            columns: self.columns,
            rows: self.rows,
            state: self.state.clone(),
            chunks: self.chunks.clone(),
            table: self.table.clone(),
            index: HashMap::new(),
            dirty: DirtyRegions::default(),
            undo: Vec::new(),
        }
    }

    /// A grid of `columns` x `rows` cells, every cell untouched.
    pub fn new(columns: u32, rows: u32) -> Self {
        Self {
            columns,
            rows,
            state: vec![0u8; packed_len(columns as usize * rows as usize)],
            chunks: BTreeMap::new(),
            table: Vec::new(),
            index: HashMap::new(),
            dirty: DirtyRegions::default(),
            undo: Vec::new(),
        }
    }

    /// Build a drawable grid from a published snapshot.
    ///
    /// The published fog is a **snapshot**: which cells were revealed when
    /// the DM published, and nothing else. It is not a working grid, so it
    /// cannot be painted on, and it cannot be merged - it is what was
    /// published, not something anybody edits.
    ///
    /// But a viewer draws a **grid**, not a snapshot. So this turns the
    /// snapshot back into a grid that can be drawn: the revealed cells are
    /// revealed and everything else is shrouded.
    ///
    /// It matters that this is a snapshot and not the working grid. If the
    /// player view were drawn from the working grid, painting after a
    /// publish would reach the players, which is exactly what the two
    /// copies exist to prevent.
    /// The snapshot's cells are written **packed**, four at a time, rather
    /// than through [`FogGrid::reveal`] and [`FogGrid::hide`]: a player
    /// grid is only ever drawn, so it needs no timestamps and no undo, and
    /// stamping sixteen million cells one call at a time is what made a
    /// publish with the player window open take three quarters of a second.
    pub fn from_published(published: &crate::map::PublishedFog) -> Self {
        let mut grid = Self::new(published.columns, published.rows);
        if let Some(visible) = published.uniform_visibility() {
            grid.fill_state(if visible { 0x55 } else { 0xAA });
        } else {
            grid.write_published_states(published);
        }
        // Every cell was set, so the renderer has to build the whole
        // texture.
        grid.mark_all_changed();
        grid
    }

    /// Overwrite every cell's state from a published bitmask.
    ///
    /// The resulting grid has states but **no timestamps**: it is the
    /// materialised player view, which is drawn and never edited or
    /// merged. That is why the packed state can be written directly.
    fn write_published_states(&mut self, published: &crate::map::PublishedFog) {
        // One state byte holds four cells, one mask byte holds eight, and
        // the four-bit pattern of each half-byte maps to the state byte
        // the packed grid wants: 1 for a revealed cell, 2 for a shrouded
        // one. The table is the whole mapping.
        const PACKED: [u8; 16] = packed_nibbles();
        for (index, mask) in published.revealed.iter().enumerate() {
            let byte = index * 2;
            if byte < self.state.len() {
                self.state[byte] = PACKED[(mask & 0x0F) as usize];
            }
            if byte + 1 < self.state.len() {
                self.state[byte + 1] = PACKED[(mask >> 4) as usize];
            }
        }
        // A cell count that is not a multiple of four leaves padding bits
        // in the last state byte. They are not cells; leave them
        // unmodified rather than claiming they are shrouded.
        let remainder = self.cell_count() % 4;
        if remainder != 0 {
            if let Some(last) = self.state.last_mut() {
                *last &= (1u8 << (remainder * 2)) - 1;
            }
        }
    }

    /// Apply a published snapshot to a grid that already holds the
    /// **previous** one, rewriting only the cells that differ.
    ///
    /// This is what the player window uses between publishes. Painting a
    /// room changes a few thousand cells of a sixteen-million-cell grid;
    /// rebuilding the whole grid and marking all of it dirty would make
    /// every stroke end cost a full texture rebuild.
    ///
    /// `previous` must be the snapshot `self` was built from. The changed
    /// rectangle is marked dirty, so the renderer rebuilds only that part
    /// of the fog texture. Returns `None` when nothing changed.
    ///
    /// A snapshot that does not match this grid's shape replaces the grid
    /// whole, as [`FogGrid::from_published`] does.
    pub fn apply_published(
        &mut self,
        previous: &crate::map::PublishedFog,
        published: &crate::map::PublishedFog,
    ) -> Option<CellRegion> {
        let same_shape = previous.columns == self.columns
            && previous.rows == self.rows
            && published.columns == self.columns
            && published.rows == self.rows
            && previous.revealed.len() == published.revealed.len();
        if !same_shape {
            *self = Self::from_published(published);
            return self.dirty_region();
        }
        if let Some(visible) = published.uniform_visibility() {
            if previous.uniform_visibility() == Some(visible) {
                return None;
            }
            self.fill_state(if visible { 0x55 } else { 0xAA });
            self.mark_all_changed();
            return self.dirty_region();
        }

        let columns = self.columns as usize;
        let cells = self.cell_count();
        let (mut min_x, mut min_y) = (u32::MAX, u32::MAX);
        let (mut max_x, mut max_y) = (0u32, 0u32);
        let mut any = false;
        for (byte_index, (old, new)) in previous
            .revealed
            .iter()
            .zip(&published.revealed)
            .enumerate()
        {
            let mut difference = old ^ new;
            if difference == 0 {
                continue;
            }
            let first = byte_index * 8;
            while difference != 0 {
                let bit = difference.trailing_zeros() as usize;
                difference &= difference - 1;
                let index = first + bit;
                if index >= cells {
                    break;
                }
                let revealed = (new >> bit) & 1 == 1;
                self.write_state(
                    index,
                    if revealed {
                        CellState::Revealed
                    } else {
                        CellState::Shrouded
                    },
                );
                let x = (index % columns) as u32;
                let y = (index / columns) as u32;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                any = true;
            }
        }
        if !any {
            return None;
        }
        let region = CellRegion {
            min_x,
            min_y,
            max_x,
            max_y,
        };
        self.mark_dirty_region(region);
        Some(region)
    }

    pub fn columns(&self) -> u32 {
        self.columns
    }

    pub fn rows(&self) -> u32 {
        self.rows
    }

    pub fn cell_count(&self) -> usize {
        self.columns as usize * self.rows as usize
    }

    fn index_of(&self, cell: Cell) -> Option<usize> {
        if cell.x >= self.columns || cell.y >= self.rows {
            return None;
        }
        Some((cell.y as usize) * (self.columns as usize) + (cell.x as usize))
    }

    fn read_state(&self, index: usize) -> CellState {
        match (self.state[index / 4] >> ((index % 4) * 2)) & 0b11 {
            1 => CellState::Revealed,
            2 => CellState::Shrouded,
            _ => CellState::Unmodified,
        }
    }

    fn write_state(&mut self, index: usize, state: CellState) {
        let value = match state {
            CellState::Unmodified => 0u8,
            CellState::Revealed => 1,
            CellState::Shrouded => 2,
        };
        let shift = (index % 4) * 2;
        self.state[index / 4] = (self.state[index / 4] & !(0b11 << shift)) | (value << shift);
    }

    /// The number of chunks across the grid.
    fn chunk_columns(&self) -> u32 {
        self.columns.div_ceil(CHUNK)
    }

    /// The chunk a flat cell index belongs to.
    fn chunk_of(&self, index: usize) -> u32 {
        let columns = self.columns as usize;
        let x = index % columns;
        let y = index / columns;
        (y / CHUNK as usize) as u32 * self.chunk_columns() + (x / CHUNK as usize) as u32
    }

    /// The position of a flat cell index inside its chunk.
    fn chunk_offset(&self, index: usize) -> usize {
        let columns = self.columns as usize;
        let x = index % columns;
        let y = index / columns;
        (y % CHUNK as usize) * CHUNK as usize + (x % CHUNK as usize)
    }

    /// The stamp of a cell, by its flat index, if it has been touched.
    fn stamp_at(&self, index: usize) -> Option<Hlc> {
        let chunk = self.chunks.get(&self.chunk_of(index))?;
        let stamp = chunk[self.chunk_offset(index)];
        if stamp == 0 {
            None
        } else {
            self.table.get(stamp as usize - 1).copied()
        }
    }

    /// Record the stamp of a cell, allocating its chunk if needed.
    fn set_stamp(&mut self, index: usize, stamp: u16) {
        let key = self.chunk_of(index);
        let offset = self.chunk_offset(index);
        let chunk = self
            .chunks
            .entry(key)
            .or_insert_with(|| vec![0u16; CHUNK_CELLS]);
        chunk[offset] = stamp;
    }

    /// The timestamp a raw stamp index refers to.
    fn resolve(&self, stamp: u16) -> Option<Hlc> {
        if stamp == 0 {
            None
        } else {
            self.table.get(stamp as usize - 1).copied()
        }
    }

    /// The index of a timestamp in the table, adding it if it is new.
    fn intern(&mut self, at: Hlc) -> u16 {
        // The lookup table is rebuilt lazily, so a grid that has just been
        // deserialised has an empty index and a populated table.
        if self.index.len() != self.table.len() {
            self.index.clear();
            for (position, stamp) in self.table.iter().enumerate() {
                self.index.insert(*stamp, position as u16);
            }
        }
        if let Some(existing) = self.index.get(&at) {
            return *existing;
        }
        if self.table.len() >= MAX_STAMPS {
            self.discard_oldest_stamp();
        }
        self.table.push(at);
        let position = (self.table.len() - 1) as u16;
        self.index.insert(at, position);
        position
    }

    /// Drop the oldest timestamp, folding its cells onto the next one.
    ///
    /// This is the graceful degradation for a map that has been edited more
    /// times than the stamp table can hold. The oldest timestamp is the
    /// least likely to matter, because it is the one every later edit
    /// already beats.
    fn discard_oldest_stamp(&mut self) {
        if self.table.is_empty() {
            return;
        }
        let oldest = self
            .table
            .iter()
            .enumerate()
            .min_by_key(|(_, stamp)| **stamp)
            .map(|(position, _)| position);
        let Some(oldest) = oldest else {
            return;
        };
        let replacement = self
            .table
            .iter()
            .enumerate()
            .filter(|(position, _)| *position != oldest)
            .min_by_key(|(_, stamp)| **stamp)
            .map(|(position, _)| position as u16);

        self.table.remove(oldest);
        self.index.clear();

        match replacement {
            Some(replacement) => {
                // The cells that used the dropped timestamp now use the
                // next oldest one, which is later than the dropped one and
                // so never loses to it.
                let dropped = oldest as u16 + 1;
                for chunk in self.chunks.values_mut() {
                    for stamp in chunk.iter_mut() {
                        if *stamp == dropped {
                            *stamp = replacement + 1;
                        } else if *stamp > dropped {
                            *stamp -= 1;
                        }
                    }
                }
            }
            None => {
                for chunk in self.chunks.values_mut() {
                    for stamp in chunk.iter_mut() {
                        *stamp = 0;
                    }
                }
            }
        }
    }

    /// The state of every cell in a region, for recording an undo.
    ///
    /// The undo needs the state of each cell **before** the edit, so it
    /// has to be read before the edit changes anything. This is the
    /// region rather than the whole grid, because a stroke touches a
    /// rectangle's worth of cells and a 4096-cell map has sixteen million
    /// of them.
    pub fn states_in(&self, region: CellRegion) -> Vec<(Cell, CellState)> {
        let mut states = Vec::new();
        if region.min_x > region.max_x || region.min_y > region.max_y {
            return states;
        }
        for y in region.min_y..=region.max_y {
            for x in region.min_x..=region.max_x {
                let cell = Cell::new(x, y);
                if let Some(state) = self.state(cell) {
                    states.push((cell, state));
                }
            }
        }
        states
    }

    /// Record an edit, so that it can be undone.
    ///
    /// The inverse is the state of each cell **before** the edit, so the
    /// undo puts those cells back. An edit that changed nothing has no
    /// inverse worth keeping.
    pub fn record_undo(&mut self, cells: Vec<(Cell, CellState)>, at: Hlc) {
        if cells.is_empty() {
            return;
        }
        self.undo.push(FogUndo {
            cells,
            mask: None,
            at,
        });
        // The stack is bounded: a DM's undo habit does not go back to the
        // beginning of the campaign, and an unbounded stack on a large map
        // would cost more than the fog itself.
        const LIMIT: usize = 64;
        if self.undo.len() > LIMIT {
            self.undo.remove(0);
        }
    }

    /// Record a whole-map edit as a visibility mask.
    pub fn record_undo_whole(&mut self, mask: Vec<u8>, at: Hlc) {
        self.undo.push(FogUndo {
            cells: Vec::new(),
            mask: Some(mask),
            at,
        });
        const LIMIT: usize = 64;
        if self.undo.len() > LIMIT {
            self.undo.remove(0);
        }
    }

    /// The edits that can be undone, oldest first.
    pub fn undo_stack(&self) -> &[FogUndo] {
        &self.undo
    }

    /// Whether there is an edit to undo.
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Undo the most recent edit.
    ///
    /// The cells go back to the state they had before the edit, stamped
    /// with a **new, later** timestamp: an undo in a CRDT is a new edit,
    /// not the removal of an old one.
    ///
    /// A cell that was unmodified before the edit is hidden again, but it
    /// keeps a timestamp: an untouched cell carries none, and a cell with
    /// no timestamp loses the merge to any edit that touched it, which
    /// would leave the undo undone on the other device. So the undo
    /// leaves the cell hidden but marked as touched later.
    ///
    /// Returns the cells that changed, so the caller can tell the
    /// renderer which region to rebuild.
    pub fn undo(&mut self, at: Hlc) -> usize {
        let Some(edit) = self.undo.pop() else {
            return 0;
        };
        if let Some(mask) = edit.mask {
            let columns = self.columns as usize;
            let cells = self.cell_count();
            let (mut min_x, mut min_y) = (u32::MAX, u32::MAX);
            let (mut max_x, mut max_y) = (0u32, 0u32);
            let mut changed = 0usize;
            let stamp = self.intern(at) + 1;
            for index in 0..cells {
                let was_visible = mask
                    .get(index / 8)
                    .is_some_and(|byte| byte & (1 << (index % 8)) != 0);
                if was_visible == self.read_state(index).is_visible() {
                    continue;
                }
                self.write_state(
                    index,
                    if was_visible {
                        CellState::Revealed
                    } else {
                        CellState::Shrouded
                    },
                );
                self.set_stamp(index, stamp);
                let x = (index % columns) as u32;
                let y = (index / columns) as u32;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                changed += 1;
            }
            if changed > 0 {
                self.mark_dirty_region(CellRegion {
                    min_x,
                    min_y,
                    max_x,
                    max_y,
                });
            }
            return changed;
        }
        let mut changed = Vec::new();
        for (cell, state) in edit.cells {
            let Some(index) = self.index_of(cell) else {
                continue;
            };
            match state {
                CellState::Revealed | CellState::Shrouded => {
                    // Back to what it was, stamped with the undo's own
                    // timestamp: the undo has to be a later edit, or it
                    // loses the merge against the edit it undoes.
                    let stamp = self.intern(at);
                    self.write_state(index, state);
                    self.set_stamp(index, stamp + 1);
                    self.mark_dirty(cell);
                    changed.push(cell);
                }
                CellState::Unmodified => {
                    // Back to untouched: hidden, and carrying no
                    // timestamp, so it merges as "nobody has touched
                    // this" again.
                    //
                    // But an untouched cell carries NO timestamp, so it
                    // cannot beat the edit it undoes: the merge rule is
                    // "only one side touched it -> that side wins", and
                    // the other side touched it. So the undo of a reveal
                    // has to leave a **timestamp** behind, even though the
                    // cell is hidden again. The state says hidden; the
                    // timestamp says the DM was here later.
                    let stamp = self.intern(at);
                    self.write_state(index, CellState::Shrouded);
                    self.set_stamp(index, stamp + 1);
                    self.mark_dirty(cell);
                    changed.push(cell);
                }
            }
        }
        changed.len()
    }

    /// The cells that have changed since the renderer last collected them,
    /// as one rectangle.
    ///
    /// `None` means nothing has changed. This is the union of
    /// [`FogGrid::dirty_regions`], for the callers that only need to know
    /// how much changed (or that upload in one piece); a renderer should
    /// upload the disjoint rectangles instead, or a diagonal stroke pays for
    /// its bounding box.
    pub fn dirty_region(&self) -> Option<CellRegion> {
        self.dirty.union()
    }

    /// The disjoint rectangles that have changed since the renderer last
    /// collected them, top to bottom.
    ///
    /// Each is a bounding rectangle within one horizontal band of the grid,
    /// so they never overlap and there are never more than
    /// [`MAX_DIRTY_REGIONS`] of them. An empty iterator means nothing has
    /// changed.
    ///
    /// A change that covers most of the grid is coalesced back into the one
    /// rectangle the old code reported: once the bands cover three quarters
    /// of the grid there is no bounding box left to waste, and one upload is
    /// cheaper than thirty-two strips of the same total size. A stroke that
    /// crosses the map diagonally covers a small fraction, so it keeps its
    /// bands.
    ///
    /// These are the cells that changed, not the texels to upload: a
    /// smoothed texture also changes up to the kernel's margin around them.
    /// [`FogTexture::affected_region`] grows a rectangle to that extent.
    ///
    /// A full-grid change — an import, a migration, a publish materialised
    /// from scratch — reports one rectangle covering the grid, exactly as
    /// it used to.
    pub fn dirty_regions(&self) -> impl Iterator<Item = CellRegion> + '_ {
        self.dirty.regions(self.columns, self.rows)
    }

    /// Forget the changed cells, after the renderer has rebuilt them.
    ///
    /// This is idempotent: clearing a grid with nothing to do is a no-op.
    pub fn clear_dirty(&mut self) {
        self.dirty.clear();
    }

    /// Mark the cell at a flat index as changed.
    fn mark_index_dirty(&mut self, index: usize) {
        let columns = self.columns.max(1) as usize;
        let cell = Cell::new((index % columns) as u32, (index / columns) as u32);
        self.mark_dirty(cell);
    }

    /// Mark a cell as changed.
    fn mark_dirty(&mut self, cell: Cell) {
        let rows = self.rows;
        self.dirty.mark(cell, rows);
    }

    /// Mark a whole range of cells as changed.
    pub(crate) fn mark_dirty_region(&mut self, region: CellRegion) {
        let rows = self.rows;
        self.dirty.mark_region(region, rows);
    }

    /// Reveal or shroud a contiguous run of cells in one row, with a stamp
    /// slot already resolved.
    ///
    /// This is the brush's bulk path. A cap-sized disc covers most of a row
    /// at once, and doing it one `reveal_stamped` at a time pays a chunk
    /// lookup and a dirty-region update per cell. Here the state byte and
    /// the stamp chunk are addressed once per run, and the dirty rectangle
    /// is one row of the run.
    ///
    /// Cells already in the target state still get the stamp: the merge
    /// order is an edit, even when the picture does not change. Only a
    /// visibility flip is counted and recorded for undo.
    pub(crate) fn stamp_run(
        &mut self,
        y: u32,
        x_start: u32,
        x_end: u32,
        reveal: bool,
        stamp: u16,
        before: &mut Vec<(Cell, CellState)>,
    ) -> usize {
        let Some(last_x) = self.columns.checked_sub(1) else {
            return 0;
        };
        if y >= self.rows || x_start > x_end {
            return 0;
        }
        let x_end = x_end.min(last_x);
        if x_start > x_end {
            return 0;
        }
        let target: u8 = if reveal { 1 } else { 2 };
        let columns = self.columns as usize;
        let row = y as usize * columns;
        let chunk_columns = self.chunk_columns() as usize;
        let chunk_row = y as usize / CHUNK as usize;
        let offset_row = (y as usize % CHUNK as usize) * CHUNK as usize;
        let state = &mut self.state;
        let chunks = &mut self.chunks;
        let mut changed = 0;
        let mut first_changed = u32::MAX;
        let mut last_changed = 0;
        let mut x = x_start as usize;
        let end = x_end as usize;
        while x <= end {
            let chunk_x = x / CHUNK as usize;
            let segment_end = (((chunk_x + 1) * CHUNK as usize) - 1).min(end);
            let chunk = chunks
                .entry((chunk_row * chunk_columns + chunk_x) as u32)
                .or_insert_with(|| vec![0u16; CHUNK_CELLS]);
            for xx in x..=segment_end {
                let index = row + xx;
                let byte = index >> 2;
                let shift = (index & 3) * 2;
                let previous = (state[byte] >> shift) & 0b11;
                if previous != target {
                    state[byte] = (state[byte] & !(0b11 << shift)) | (target << shift);
                }
                // The picture changes only when the map starts or stops
                // showing through. Writing `Shrouded` over an untouched
                // cell is bookkeeping, like the stamp itself: it is not a
                // visible edit and it has no undo.
                let visible_before = previous == 1;
                let flipped = if reveal {
                    !visible_before
                } else {
                    visible_before
                };
                if flipped {
                    let previous_state = match previous {
                        1 => CellState::Revealed,
                        2 => CellState::Shrouded,
                        _ => CellState::Unmodified,
                    };
                    before.push((Cell::new(xx as u32, y), previous_state));
                    changed += 1;
                    first_changed = first_changed.min(xx as u32);
                    last_changed = (xx as u32).max(last_changed);
                }
                chunk[offset_row + (xx % CHUNK as usize)] = stamp;
            }
            x = segment_end + 1;
        }
        if changed > 0 {
            self.mark_dirty_region(CellRegion {
                min_x: first_changed,
                min_y: y,
                max_x: last_changed,
                max_y: y,
            });
        }
        changed
    }

    /// The state of a cell, or `None` if the cell is outside the grid.
    pub fn state(&self, cell: Cell) -> Option<CellState> {
        let index = self.index_of(cell)?;
        Some(self.read_state(index))
    }

    /// The fog state of a cell, or `None` if the cell is outside the grid.
    pub fn get(&self, cell: Cell) -> Option<CellFog> {
        let index = self.index_of(cell)?;
        Some(CellFog {
            state: self.read_state(index),
            modified_at: self.stamp_at(index),
        })
    }

    /// The number of cells that have been touched.
    pub fn modified_count(&self) -> usize {
        self.chunks
            .values()
            .map(|chunk| chunk.iter().filter(|stamp| **stamp != 0).count())
            .sum()
    }

    /// The number of stamp chunks this grid has allocated.
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// The size of the packed state, in bytes.
    ///
    /// Two bits per cell, so a grid of `n` cells costs `n / 4` bytes. The
    /// timestamps are *not* included: they live in the sparse overlay, and
    /// that is the whole point of the model.
    pub fn packed_state_bytes(&self) -> usize {
        self.state.len()
    }

    /// The size of the stamp storage, in bytes.
    ///
    /// Two bytes per cell, but only for the chunks that have been touched.
    pub fn stamp_bytes(&self) -> usize {
        self.chunks.len() * CHUNK_CELLS * 2
    }

    /// The number of bytes the timestamp table occupies.
    pub fn table_bytes(&self) -> usize {
        self.table.len() * std::mem::size_of::<Hlc>()
    }

    /// Reveal a cell at the given timestamp.
    ///
    /// Returns `true` when the cell actually changed, so the renderer can be
    /// told exactly which region needs repainting.
    pub fn reveal(&mut self, cell: Cell, at: Hlc) -> bool {
        let Some(index) = self.index_of(cell) else {
            return false;
        };
        let was_visible = self.read_state(index).is_visible();
        let stamp = self.intern(at);
        self.write_state(index, CellState::Revealed);
        self.set_stamp(index, stamp + 1);
        // The texture draws visibility, not the timestamp. Re-stamping a
        // cell that is already revealed changes the merge order and nothing
        // anybody can see, so it is not renderer work.
        if !was_visible {
            self.mark_dirty(cell);
        }
        !was_visible
    }

    /// Hide a cell at the given timestamp.
    pub fn hide(&mut self, cell: Cell, at: Hlc) -> bool {
        let Some(index) = self.index_of(cell) else {
            return false;
        };
        let was_visible = self.read_state(index).is_visible();
        let stamp = self.intern(at);
        self.write_state(index, CellState::Shrouded);
        self.set_stamp(index, stamp + 1);
        if was_visible {
            self.mark_dirty(cell);
        }
        was_visible
    }

    /// The stamp slot an edit at `at` writes, resolved **once** for a batch
    /// of cells.
    ///
    /// [`FogGrid::reveal`] and [`FogGrid::hide`] resolve it themselves, once
    /// per cell. A brush stamping a disc of radius 120 writes forty-five
    /// thousand cells with the same timestamp, and hashing that timestamp
    /// forty-five thousand times is about a third of the stamp's cost
    /// (measured: 51 ns per cell before, 35 ns after). Resolving it once and
    /// handing it to [`FogGrid::reveal_stamped`] gives every cell the same
    /// bytes as the one-at-a-time path.
    ///
    /// The value is opaque: it is what `set_stamp` stores, not an `Hlc`, and
    /// it is only valid while the grid's stamp table does not discard that
    /// edit. A stamp is a single event, so the table cannot turn over under
    /// it.
    pub(crate) fn stamp_for(&mut self, at: Hlc) -> u16 {
        self.intern(at) + 1
    }

    /// Reveal a cell with a stamp slot already resolved by
    /// [`FogGrid::stamp_for`].
    pub(crate) fn reveal_stamped(&mut self, cell: Cell, stamp: u16) -> bool {
        let Some(index) = self.index_of(cell) else {
            return false;
        };
        let was_visible = self.read_state(index).is_visible();
        self.write_state(index, CellState::Revealed);
        self.set_stamp(index, stamp);
        if !was_visible {
            self.mark_dirty(cell);
        }
        !was_visible
    }

    /// Hide a cell with a stamp slot already resolved by
    /// [`FogGrid::stamp_for`].
    pub(crate) fn hide_stamped(&mut self, cell: Cell, stamp: u16) -> bool {
        let Some(index) = self.index_of(cell) else {
            return false;
        };
        let was_visible = self.read_state(index).is_visible();
        self.write_state(index, CellState::Shrouded);
        self.set_stamp(index, stamp);
        if was_visible {
            self.mark_dirty(cell);
        }
        was_visible
    }

    /// Reveal a circular area of cells, measured in cells.
    pub fn reveal_radius(&mut self, center: Cell, radius: u32, at: Hlc) -> usize {
        let mut changed = 0;
        let r = radius as i64;
        let cx = center.x as i64;
        let cy = center.y as i64;
        for y in (cy - r)..=(cy + r) {
            for x in (cx - r)..=(cx + r) {
                let dx = x - cx;
                let dy = y - cy;
                if dx * dx + dy * dy > r * r {
                    continue;
                }
                if x < 0 || y < 0 || x > self.columns as i64 || y > self.rows as i64 {
                    continue;
                }
                if self.reveal(Cell::new(x as u32, y as u32), at) {
                    changed += 1;
                }
            }
        }
        changed
    }

    /// Hide every cell.
    pub fn hide_all(&mut self, at: Hlc) -> usize {
        let changed = self.visible_count();
        if changed == 0 {
            return 0;
        }
        self.mark_all_dirty();
        self.fill_state(0xAA);
        let stamp = self.intern(at);
        self.stamp_everything(stamp + 1);
        changed
    }

    /// Reveal every cell.
    pub fn reveal_all(&mut self, at: Hlc) -> usize {
        let cells = self.cell_count();
        let changed = cells - self.visible_count();
        if changed == 0 {
            return 0;
        }
        self.mark_all_dirty();
        self.fill_state(0x55);
        let stamp = self.intern(at);
        self.stamp_everything(stamp + 1);
        changed
    }

    /// Fill every cell's two state bits with `pair`, four cells per byte.
    fn fill_state(&mut self, pair: u8) {
        let cells = self.cell_count();
        let full_bytes = cells / 4;
        let value = pair | (pair << 2) | (pair << 4) | (pair << 6);
        self.state[..full_bytes].fill(value);
        if !cells.is_multiple_of(4) {
            if let Some(last) = self.state.get_mut(full_bytes) {
                let mask = (1u8 << ((cells % 4) * 2)) - 1;
                *last = (*last & !mask) | (value & mask);
            }
        }
    }

    /// Mark every cell as changed.
    ///
    /// For the cases that replace the grid wholesale — a migration to a
    /// new resolution, an import from a raster mask — where the renderer
    /// cannot work out what changed by looking at the cells.
    pub fn mark_all_changed(&mut self) {
        self.mark_all_dirty();
    }

    /// Mark every cell as changed.
    fn mark_all_dirty(&mut self) {
        if self.columns == 0 || self.rows == 0 {
            return;
        }
        self.dirty.mark_all(CellRegion {
            min_x: 0,
            min_y: 0,
            max_x: self.columns - 1,
            max_y: self.rows - 1,
        });
    }

    /// Give every cell the given stamp.
    ///
    /// This allocates every chunk, which is what "every cell" means.
    fn stamp_everything(&mut self, stamp: u16) {
        let chunks_x = self.chunk_columns();
        let chunks_y = self.rows.div_ceil(CHUNK);
        for chunk_y in 0..chunks_y {
            for chunk_x in 0..chunks_x {
                self.chunks
                    .entry(chunk_y * chunks_x + chunk_x)
                    .or_insert_with(|| vec![stamp; CHUNK_CELLS])
                    .fill(stamp);
            }
        }
    }

    /// Merge another fog grid into this one.
    ///
    /// Per cell:
    ///
    /// * only one side touched it -> that side wins,
    /// * both sides touched it -> the later timestamp wins.
    ///
    /// The grid shapes must match; a mismatch is a programming error, not a
    /// runtime condition, so it is reported by the caller before merging.
    pub fn merge(&mut self, other: &FogGrid) {
        debug_assert_eq!(self.columns, other.columns);
        debug_assert_eq!(self.rows, other.rows);

        let total = self.cell_count();
        for index in 0..total {
            let ours = self.stamp_at(index);
            let theirs = other.stamp_at(index);
            match (ours, theirs) {
                (None, None) => continue,
                (Some(_), None) => continue,
                (None, Some(theirs_at)) => {
                    // Only the other side touched it: take it.
                    let stamp = self.intern(theirs_at);
                    self.write_state(index, other.read_state(index));
                    self.set_stamp(index, stamp + 1);
                    self.mark_index_dirty(index);
                }
                (Some(ours_at), Some(theirs_at)) => {
                    // The later timestamp wins. On an exact tie — which
                    // resampling can synthesise — the state that shows more
                    // of the map wins, so that the merge is
                    // **commutative**: `merge(a, b)` and `merge(b, a)` must
                    // agree, or two clients would not converge.
                    let theirs_state = other.read_state(index);
                    let ours_state = self.read_state(index);
                    let theirs_wins = theirs_at > ours_at
                        || (theirs_at == ours_at
                            && theirs_state.priority() > ours_state.priority());
                    if theirs_wins {
                        let stamp = self.intern(theirs_at);
                        self.write_state(index, theirs_state);
                        self.set_stamp(index, stamp + 1);
                        self.mark_index_dirty(index);
                    }
                }
            }
        }
    }

    /// Resample this grid to a different resolution.
    ///
    /// This is the **migration** path: when the recommended fog resolution
    /// changes, an existing campaign's fog is resampled in place rather than
    /// re-imported from the original PNG, which may no longer exist.
    ///
    /// The resampling is by **area**, not by cell index. Each new cell takes
    /// the visibility of the old cells it covers, weighted by how much of
    /// the new cell they cover, and is revealed when at least half of its
    /// area was revealed. That is the same majority rule the brush uses, so
    /// a migration and a brush stroke agree about what "half" means.
    ///
    /// The result is lossy at the edges, exactly as importing a raster mask
    /// is: a stroke one cell wide can vanish into a coarse grid, and a
    /// coarse revealed cell can become a partially revealed fine cell. The
    /// *shape* is preserved to within one cell.
    ///
    /// Timestamps are carried by the maximum of the old cells a new cell
    /// covers, so a migrated cell still sorts correctly against an
    /// unmigrated one.
    pub fn resample(&self, columns: u32, rows: u32) -> FogGrid {
        if columns == self.columns && rows == self.rows {
            return self.clone();
        }
        if columns == 0 || rows == 0 {
            return FogGrid::new(columns, rows);
        }

        let old_columns = self.columns as f64;
        let old_rows = self.rows as f64;
        let mut next = FogGrid::new(columns, rows);

        for y in 0..rows {
            // The vertical span of the new cell, in old-cell units.
            let y0 = y as f64 * old_rows / rows as f64;
            let y1 = (y + 1) as f64 * old_rows / rows as f64;
            let first_row = (y0.floor() as u32).min(self.rows.saturating_sub(1));
            let last_row = ((y1.ceil() as u32).saturating_sub(1)).min(self.rows.saturating_sub(1));

            for x in 0..columns {
                let x0 = x as f64 * old_columns / columns as f64;
                let x1 = (x + 1) as f64 * old_columns / columns as f64;
                let first_column = (x0.floor() as u32).min(self.columns.saturating_sub(1));
                let last_column =
                    ((x1.ceil() as u32).saturating_sub(1)).min(self.columns.saturating_sub(1));

                let total_area = (x1 - x0) * (y1 - y0);
                let mut visible_area = 0f64;
                let mut latest: Option<Hlc> = None;

                for old_y in first_row..=last_row {
                    let overlap_y = (y1.min(old_y as f64 + 1.0) - y0.max(old_y as f64)).max(0.0);
                    if overlap_y <= 0.0 {
                        continue;
                    }
                    for old_x in first_column..=last_column {
                        let overlap_x =
                            (x1.min(old_x as f64 + 1.0) - x0.max(old_x as f64)).max(0.0);
                        if overlap_x <= 0.0 {
                            continue;
                        }
                        let area = overlap_x * overlap_y;
                        let old_cell = Cell::new(old_x, old_y);
                        if let Some(old) = self.get(old_cell) {
                            if old.is_visible() {
                                visible_area += area;
                            }
                            if let Some(at) = old.modified_at {
                                latest = Some(match latest {
                                    Some(current) if current >= at => current,
                                    _ => at,
                                });
                            }
                        }
                    }
                }

                let fraction = if total_area > 0.0 {
                    visible_area / total_area
                } else {
                    0.0
                };
                let new_cell = Cell::new(x, y);
                match latest {
                    Some(at) if fraction >= 0.5 => {
                        next.reveal(new_cell, at);
                    }
                    Some(at) => {
                        next.hide(new_cell, at);
                    }
                    None => {}
                }
            }
        }
        next
    }

    /// Iterate over the cells that are currently visible.
    pub fn visible_cells(&self) -> impl Iterator<Item = Cell> + '_ {
        let columns = self.columns as usize;
        (0..self.cell_count()).filter_map(move |index| {
            if self.read_state(index).is_visible() {
                Some(Cell::new(
                    (index % columns) as u32,
                    (index / columns) as u32,
                ))
            } else {
                None
            }
        })
    }

    /// Iterate over the cells that currently hide the map.
    ///
    /// The all-or-nothing edits need exactly these for their undo: revealing
    /// everything changes every one of them, and the cells that were already
    /// visible have nothing to restore.
    pub fn hidden_cells(&self) -> impl Iterator<Item = Cell> + '_ {
        let columns = self.columns as usize;
        (0..self.cell_count()).filter_map(move |index| {
            if self.read_state(index).is_visible() {
                None
            } else {
                Some(Cell::new(
                    (index % columns) as u32,
                    (index / columns) as u32,
                ))
            }
        })
    }

    /// Count of currently visible cells, by packed state byte.
    pub fn visible_count(&self) -> usize {
        let cells = self.cell_count();
        let full_bytes = cells / 4;
        let mut visible: usize = self.state[..full_bytes]
            .iter()
            .map(|byte| ((byte & !(byte >> 1)) & 0x55).count_ones() as usize)
            .sum();
        // The last byte can hold padding cells; count only real ones.
        if !cells.is_multiple_of(4) {
            if let Some(byte) = self.state.get(full_bytes) {
                for cell in 0..(cells % 4) {
                    if (byte >> (cell * 2)) & 0b11 == 1 {
                        visible += 1;
                    }
                }
            }
        }
        visible
    }

    /// Whether every cell is visible, every cell is hidden, or neither.
    ///
    /// A whole-map reveal or shroud leaves a uniform grid, and its texture
    /// is one constant byte per cell: the smoothing pass is not needed. The
    /// check is a scan of the packed state, not a per-cell iterator.
    pub fn uniform_visibility(&self) -> Option<bool> {
        let cells = self.cell_count();
        let full_bytes = cells / 4;
        let mut all_visible = true;
        let mut all_hidden = true;
        for byte in &self.state[..full_bytes] {
            if *byte != 0x55 {
                all_visible = false;
            }
            if *byte & 0x55 != 0 {
                all_hidden = false;
            }
            if !all_visible && !all_hidden {
                return None;
            }
        }
        if !cells.is_multiple_of(4) {
            if let Some(byte) = self.state.get(full_bytes) {
                for cell in 0..(cells % 4) {
                    if (byte >> (cell * 2)) & 0b11 == 1 {
                        all_hidden = false;
                    } else {
                        all_visible = false;
                    }
                }
            }
        }
        if all_visible {
            Some(true)
        } else if all_hidden {
            Some(false)
        } else {
            None
        }
    }

    /// A compact bitmask of visible cells, one bit per cell.
    ///
    /// The renderer uploads this as a texture, so it is the hot path: one
    /// bit per cell rather than the full state.
    ///
    /// It reads the packed state directly rather than materialising a
    /// [`CellFog`] for every cell, because at the measured resolution a
    /// grid holds sixteen million cells and materialising them would cost
    /// hundreds of megabytes for a mask that is two megabytes.
    pub fn revealed_bits(&self) -> Vec<u8> {
        self.visibility_mask()
    }

    pub fn visibility_mask(&self) -> Vec<u8> {
        let cells = self.cell_count();
        let mut mask = vec![0u8; cells.div_ceil(8)];
        if let Some(visible) = self.uniform_visibility() {
            if visible {
                mask.fill(0xFF);
                let remainder = cells % 8;
                if remainder != 0 {
                    if let Some(last) = mask.last_mut() {
                        *last = (1u8 << remainder) - 1;
                    }
                }
            }
            return mask;
        }
        // Four cells per state byte, so the packed state is walked once
        // rather than cell by cell.
        for (byte_index, byte) in self.state.iter().enumerate() {
            for cell in 0..4 {
                let index = byte_index * 4 + cell;
                if index >= self.cell_count() {
                    break;
                }
                if (byte >> (cell * 2)) & 0b11 == 1 {
                    mask[index / 8] |= 1 << (index % 8);
                }
            }
        }
        mask
    }

    /// The alpha texture the renderer uploads for the fog.
    ///
    /// One texel per cell: 0 where the cell is revealed, 255 where it is
    /// shrouded — and **pre-smoothed**, so that the fog's edge does not
    /// terrace.
    ///
    /// The default smoothing is [`EdgeSmoothing::Full`], which the images
    /// in `tools/fog-measure` picked: it is the only one whose edge has
    /// no visible staircase in it. The cost is a softer boundary than the
    /// legacy application's single-texel antialiasing — the fog's edge
    /// spans about four cells instead of one texel — which the same images
    /// show as indistinguishable. [`EdgeSmoothing::Light`] is crisper and
    /// still shows faint steps.
    ///
    /// The smoothing is not cosmetic. The grid is binary, so the fog's edge
    /// is a hard step between cells. A GPU samples a linear-filtered
    /// texture with bilinear interpolation, which turns that step into a
    /// ramp whose *slope* changes at every cell boundary; the eye reads
    /// the slope changes as a staircase along the edge. The measurement in
    /// `tools/fog-measure` puts a number on it: the worst second
    /// difference along the edge is 105 coverage levels with bilinear
    /// sampling, against 81 for the legacy application, which antialiases
    /// its edge when the brush paints it.
    ///
    /// Two passes along each axis of the `[1, 4, 1]` kernel — the cubic
    /// B-spline — bring that down to 58, which is *smoother* than the
    /// legacy's edge, and they cost nothing per frame: the texture is
    /// rebuilt when the fog changes, not when the camera moves.
    ///
    /// The kernel cannot overshoot, so a revealed cell stays fully
    /// revealed and a shrouded cell stays fully shrouded.
    pub fn alpha_texture(&self) -> Vec<u8> {
        self.alpha_texture_with(EdgeSmoothing::Full)
    }

    /// The alpha texture, with a chosen amount of edge smoothing.
    ///
    /// See [`EdgeSmoothing`] for what the choice is.
    pub fn alpha_texture_with(&self, smoothing: EdgeSmoothing) -> Vec<u8> {
        FogTexture::new(self, smoothing).bytes().to_vec()
    }

    /// The mask value of a cell: 0 where it is revealed, 255 where it is
    /// shrouded.
    fn mask_value(&self, x: usize, y: usize) -> u16 {
        let index = y * self.columns as usize + x;
        if self.read_state(index).is_visible() {
            0
        } else {
            255
        }
    }

    /// The fog's coverage at a cell: 0 where it is revealed, 255 where it
    /// is shrouded.
    ///
    /// This is what the renderer samples, so it is the **coverage** and
    /// not the alpha: the fog's opacity is applied on top of it, in the
    /// shader, from the view. Sampling the alpha instead would draw the
    /// fog over the revealed cells and leave the shrouded ones clear.
    pub fn coverage_value(&self, x: usize, y: usize) -> u16 {
        self.mask_value(x, y)
    }

    /// Build a fog grid from a raster alpha mask.
    ///
    /// This is the **import adapter**. The existing Dungeon Revealer stores
    /// fog as a PNG alpha mask - a smooth, brush-drawn image - while this
    /// model stores it as a mergeable grid. Importing samples the mask: a
    /// cell is revealed when enough of it is transparent.
    ///
    /// The mask has its own resolution, `mask_width` by `mask_height`, which
    /// is independent of the grid's. The mask is sampled by area, so a
    /// 4096-pixel mask imported into a 2048-cell grid loses detail but not
    /// shape.
    ///
    /// `threshold` is the fraction of a cell that must be revealed for the
    /// cell to count as revealed. `0.5` is the obvious default.
    pub fn from_alpha_mask(
        mask: &[u8],
        mask_width: u32,
        mask_height: u32,
        columns: u32,
        rows: u32,
        threshold: f32,
    ) -> Self {
        let mut grid = Self::new(columns, rows);
        if columns == 0 || rows == 0 || mask_width == 0 || mask_height == 0 {
            return grid;
        }
        let expected = mask_width as usize * mask_height as usize;
        if mask.len() < expected {
            return grid;
        }
        let at = Hlc::new(1, 0, [0; 16]);
        for y in 0..rows {
            for x in 0..columns {
                let x0 = (x as u64 * mask_width as u64 / columns as u64) as usize;
                let x1 = (((x + 1) as u64 * mask_width as u64 / columns as u64) as usize)
                    .min(mask_width as usize);
                let y0 = (y as u64 * mask_height as u64 / rows as u64) as usize;
                let y1 = (((y + 1) as u64 * mask_height as u64 / rows as u64) as usize)
                    .min(mask_height as usize);
                let mut revealed = 0usize;
                let mut total = 0usize;
                for row in y0..y1 {
                    let start = row * mask_width as usize;
                    for value in &mask[start + x0..start + x1] {
                        total += 1;
                        if *value < 128 {
                            revealed += 1;
                        }
                    }
                }
                if total > 0 && (revealed as f32 / total as f32) >= threshold {
                    grid.reveal(Cell::new(x, y), at);
                }
            }
        }
        // The import set every cell, so the renderer's texture has to be
        // rebuilt whole.
        grid.mark_all_changed();
        grid
    }

    /// Render the fog back into a raster alpha mask.
    ///
    /// This is the **export adapter**: the inverse of
    /// [`FogGrid::from_alpha_mask`]. A visible cell becomes transparent,
    /// a hidden cell becomes opaque.
    pub fn to_alpha_mask(&self) -> Vec<u8> {
        let mut mask = vec![255u8; self.cell_count()];
        for (index, state) in (0..self.cell_count()).map(|index| (index, self.read_state(index))) {
            if state.is_visible() {
                mask[index] = 0;
            }
        }
        mask
    }
}

/// How far the fog's edge is smoothed when the renderer uploads it.
///
/// The grid's fog edge is a hard step between cells, and a GPU's bilinear
/// sampling turns that into a ramp whose slope changes at every cell
/// boundary — which the eye reads as a staircase. Smoothing the mask when
/// the fog changes removes it. How much smoothing is a judgement about
/// how crisp the fog's edge should look, which is why it is a parameter
/// rather than a constant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeSmoothing {
    /// One pass of the kernel along each axis: the edge spans about two
    /// cells, and stays fairly crisp.
    Light,
    /// The cubic B-spline: the edge spans about four cells, and is
    /// smoother than the legacy application's antialiased edge.
    Full,
}

impl EdgeSmoothing {
    /// The reconstruction weights, at offsets -2, -1, 0, +1, +2, and the
    /// sum they divide by.
    ///
    /// The weights are positive, so the reconstruction cannot overshoot:
    /// a revealed cell stays fully revealed and a shrouded cell stays
    /// fully shrouded.
    fn kernel(&self) -> ([u32; 5], u32) {
        match self {
            // [1, 4, 1] / 6, one pass along each axis.
            EdgeSmoothing::Light => ([0, 1, 4, 1, 0], 6),
            // The cubic B-spline, [1, 8, 18, 8, 1] / 36.
            EdgeSmoothing::Full => ([1, 8, 18, 8, 1], 36),
        }
    }

    /// How far the kernel reaches, in cells.
    ///
    /// A region has to be grown by this much before it can be rebuilt on
    /// its own, because the kernel reads that many cells beyond it.
    fn margin(&self) -> u32 {
        match self {
            EdgeSmoothing::Light => 1,
            EdgeSmoothing::Full => 2,
        }
    }
}

/// The fog's alpha texture: one smoothed byte per cell.
///
/// The renderer uploads this rather than the raw grid, because the grid's
/// edge is a hard step between cells and a GPU's bilinear sampling turns
/// that into a staircase. See [`FogGrid::alpha_texture`].
///
/// The texture can be rebuilt **partly**: [`FogTexture::update`] recomputes
/// only the cells a region covers, which is what keeps a brush stroke on a
/// large map from rebuilding all sixteen million cells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FogTexture {
    columns: u32,
    rows: u32,
    bytes: Vec<u8>,
    smoothing: EdgeSmoothing,
    cells_recomputed: u64,
}

impl FogTexture {
    /// Build the whole texture from a grid.
    pub fn new(grid: &FogGrid, smoothing: EdgeSmoothing) -> Self {
        let mut texture = Self {
            columns: grid.columns(),
            rows: grid.rows(),
            bytes: vec![0u8; grid.cell_count()],
            smoothing,
            cells_recomputed: 0,
        };
        if texture.columns > 0 && texture.rows > 0 {
            texture.update(
                grid,
                CellRegion {
                    min_x: 0,
                    min_y: 0,
                    max_x: texture.columns - 1,
                    max_y: texture.rows - 1,
                },
            );
        }
        texture
    }

    /// The texture's bytes: one per cell, 0 revealed and 255 shrouded.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The texture's size, in texels.
    pub fn size(&self) -> (u32, u32) {
        (self.columns, self.rows)
    }

    /// How the edge is smoothed.
    pub fn smoothing(&self) -> EdgeSmoothing {
        self.smoothing
    }

    /// How many cells the last update recomputed.
    ///
    /// This is the number that says whether painting stays fast: a brush
    /// stroke should recompute a few hundred cells, not the whole map.
    pub fn cells_recomputed(&self) -> u64 {
        self.cells_recomputed
    }

    /// The texels a rebuild of `region` can change: the region plus the
    /// margin the smoothing kernel reaches.
    ///
    /// A backend that uploads in pieces must write **this** rectangle, not
    /// the dirty one. A changed cell moves the smoothed edge up to `margin`
    /// texels beyond itself, so uploading only the dirty cells would leave
    /// a stale ring around every region — a seam where the fog's edge was.
    /// The rectangle is clamped to the texture.
    pub fn affected_region(&self, region: CellRegion) -> CellRegion {
        region.expand(self.smoothing.margin(), self.columns, self.rows)
    }

    /// Rebuild the part of the texture a region covers.
    ///
    /// Only the region's cells are written, plus the margin the smoothing
    /// kernel reaches beyond it — the kernel reads that many cells, so
    /// they have to be recomputed for the result to be the same as a full
    /// rebuild.
    ///
    /// Returns how many cells it recomputed, margin included, and records
    /// that as [`FogTexture::cells_recomputed`].
    pub fn update(&mut self, grid: &FogGrid, region: CellRegion) -> u64 {
        let columns = self.columns as usize;
        let rows = self.rows as usize;
        if columns == 0 || rows == 0 {
            return 0;
        }
        let (weights, sum) = self.smoothing.kernel();
        let margin = self.smoothing.margin() as usize;

        let region = region.expand(self.smoothing.margin(), self.columns, self.rows);
        let full_grid = region.min_x == 0
            && region.min_y == 0
            && region.max_x as usize == columns - 1
            && region.max_y as usize == rows - 1;
        if full_grid {
            if let Some(visible) = grid.uniform_visibility() {
                self.bytes.fill(if visible { 0 } else { 255 });
                let recomputed = self.bytes.len() as u64;
                self.cells_recomputed = recomputed;
                return recomputed;
            }
        }
        let x0 = region.min_x as usize;
        let y0 = region.min_y as usize;
        let x1 = region.max_x as usize;
        let y1 = region.max_y as usize;

        // The horizontal pass is needed over the rows and columns the
        // vertical pass reads.
        let hx0 = x0.saturating_sub(margin);
        let hy0 = y0.saturating_sub(margin);
        let hx1 = (x1 + margin).min(columns - 1);
        let hy1 = (y1 + margin).min(rows - 1);
        let h_width = hx1 - hx0 + 1;
        let h_height = hy1 - hy0 + 1;
        let mut horizontal = vec![0u16; h_width * h_height];

        let threads = std::thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(1)
            .min(8);
        let parallel = threads > 1 && h_width * h_height >= 1_000_000;

        if parallel {
            let rows_per = h_height.div_ceil(threads);
            std::thread::scope(|scope| {
                for (index, chunk) in horizontal.chunks_mut(rows_per * h_width).enumerate() {
                    let y_start = hy0 + index * rows_per;
                    let weights = &weights;
                    scope.spawn(move || {
                        for (row, out) in chunk.chunks_mut(h_width).enumerate() {
                            let y = y_start + row;
                            for x in hx0..=hx1 {
                                let mut total = 0u32;
                                for (offset, weight) in weights.iter().enumerate() {
                                    if *weight == 0 {
                                        continue;
                                    }
                                    let sx = (x as isize + offset as isize - 2)
                                        .clamp(0, columns as isize - 1)
                                        as usize;
                                    total += weight * grid.mask_value(sx, y) as u32;
                                }
                                out[x - hx0] = ((total + sum / 2) / sum) as u16;
                            }
                        }
                    });
                }
            });
        } else {
            for y in hy0..=hy1 {
                for x in hx0..=hx1 {
                    let mut total = 0u32;
                    for (offset, weight) in weights.iter().enumerate() {
                        if *weight == 0 {
                            continue;
                        }
                        let sx = (x as isize + offset as isize - 2).clamp(0, columns as isize - 1)
                            as usize;
                        total += weight * grid.mask_value(sx, y) as u32;
                    }
                    // Rounded, not truncated: the ramp at the edge is only
                    // a few levels wide.
                    horizontal[(y - hy0) * h_width + (x - hx0)] = ((total + sum / 2) / sum) as u16;
                }
            }
        }

        let out_height = y1 - y0 + 1;
        if parallel && (x1 - x0 + 1) * out_height >= 1_000_000 {
            let rows_per = out_height.div_ceil(threads);
            let horizontal = &horizontal;
            let region_bytes = &mut self.bytes[y0 * columns..(y1 + 1) * columns];
            std::thread::scope(|scope| {
                for (index, chunk) in region_bytes.chunks_mut(rows_per * columns).enumerate() {
                    let y_start = y0 + index * rows_per;
                    scope.spawn(move || {
                        for (row, out) in chunk.chunks_mut(columns).enumerate() {
                            let y = y_start + row;
                            for x in x0..=x1 {
                                let mut total = 0u32;
                                for (offset, weight) in weights.iter().enumerate() {
                                    if *weight == 0 {
                                        continue;
                                    }
                                    let sy = (y as isize + offset as isize - 2)
                                        .clamp(0, rows as isize - 1)
                                        as usize;
                                    total += weight
                                        * horizontal[(sy - hy0) * h_width + (x - hx0)] as u32;
                                }
                                out[x] = ((total + sum / 2) / sum) as u8;
                            }
                        }
                    });
                }
            });
        } else {
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let mut total = 0u32;
                    for (offset, weight) in weights.iter().enumerate() {
                        if *weight == 0 {
                            continue;
                        }
                        let sy =
                            (y as isize + offset as isize - 2).clamp(0, rows as isize - 1) as usize;
                        total += weight * horizontal[(sy - hy0) * h_width + (x - hx0)] as u32;
                    }
                    self.bytes[y * columns + x] = ((total + sum / 2) / sum) as u8;
                }
            }
        }

        let recomputed = ((x1 - x0 + 1) * (y1 - y0 + 1)) as u64;
        self.cells_recomputed = recomputed;
        recomputed
    }

    /// Rebuild every region a frame's dirty list covers.
    ///
    /// The regions are the disjoint rectangles [`FogGrid::dirty_regions`]
    /// reports. They may be adjacent, in which case their margins overlap;
    /// recomputing a cell twice gives the same value, so the result is
    /// still byte-for-byte what a full rebuild produces. The regions are
    /// applied in order and `cells_recomputed` is their total.
    pub fn update_regions(
        &mut self,
        grid: &FogGrid,
        regions: impl IntoIterator<Item = CellRegion>,
    ) {
        let mut total = 0;
        for region in regions {
            total += self.update(grid, region);
        }
        self.cells_recomputed = total;
    }
}

/// The number of bytes needed to hold `count` two-bit states.
fn packed_len(count: usize) -> usize {
    count.div_ceil(4)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hlc::Hlc;

    fn ts(millis: u64) -> Hlc {
        Hlc {
            wall_time: millis,
            counter: 0,
            actor: [0; 16],
        }
    }

    #[test]
    fn a_fresh_grid_is_fully_hidden_and_untouched() {
        let fog = FogGrid::new(4, 4);
        assert_eq!(fog.visible_count(), 0);
        assert_eq!(fog.modified_count(), 0);
        assert!(fog.get(Cell::new(0, 0)).unwrap().is_hidden());
    }

    #[test]
    fn revealing_and_hiding_always_applies_locally() {
        let mut fog = FogGrid::new(2, 2);
        assert!(fog.reveal(Cell::new(1, 1), ts(100)));
        assert!(fog.get(Cell::new(1, 1)).unwrap().is_visible());

        // A local edit always applies: the DM just hid it.
        fog.hide(Cell::new(1, 1), ts(50));
        assert!(fog.get(Cell::new(1, 1)).unwrap().is_hidden());
    }

    #[test]
    fn untouched_cells_carry_no_timestamp() {
        let mut fog = FogGrid::new(4, 4);
        fog.reveal(Cell::new(1, 1), ts(10));
        assert_eq!(fog.modified_count(), 1);
        assert_eq!(fog.cell_count(), 16);
    }

    #[test]
    fn merging_two_grids_converges_regardless_of_order() {
        let mut a = FogGrid::new(2, 2);
        a.reveal(Cell::new(0, 0), ts(100));
        a.reveal(Cell::new(1, 1), ts(120));

        let mut b = FogGrid::new(2, 2);
        b.reveal(Cell::new(1, 1), ts(120));
        b.reveal(Cell::new(0, 1), ts(110));

        let mut left = a.clone();
        left.merge(&b);
        let mut right = b.clone();
        right.merge(&a);

        assert_eq!(left, right);
        assert_eq!(left.visible_count(), 3);
    }

    #[test]
    fn a_reveal_is_never_lost_to_an_untouched_cell() {
        let mut ours = FogGrid::new(2, 2);
        ours.reveal(Cell::new(0, 0), ts(100));

        let theirs = FogGrid::new(2, 2);
        // Their side never touched that cell.
        ours.merge(&theirs);
        assert!(ours.get(Cell::new(0, 0)).unwrap().is_visible());
    }

    #[test]
    fn a_later_touch_wins_a_contested_cell() {
        let mut ours = FogGrid::new(1, 1);
        ours.reveal(Cell::new(0, 0), ts(100));

        let mut theirs = FogGrid::new(1, 1);
        theirs.hide(Cell::new(0, 0), ts(200));

        ours.merge(&theirs);
        assert!(ours.get(Cell::new(0, 0)).unwrap().is_hidden());
    }

    #[test]
    fn merging_is_commutative_even_on_a_tie() {
        // Two sides that touched the same cell with the same timestamp but
        // different states. The merge must not depend on which side is
        // local, or the two clients would not converge.
        let mut ours = FogGrid::new(1, 1);
        ours.reveal(Cell::new(0, 0), ts(100));

        let mut theirs = FogGrid::new(1, 1);
        theirs.hide(Cell::new(0, 0), ts(100));

        let mut left = ours.clone();
        left.merge(&theirs);
        let mut right = theirs.clone();
        right.merge(&ours);
        assert_eq!(left, right);
    }

    #[test]
    fn merging_is_idempotent() {
        let mut a = FogGrid::new(2, 2);
        a.reveal(Cell::new(0, 0), ts(100));
        let mut b = FogGrid::new(2, 2);
        b.reveal(Cell::new(1, 1), ts(120));

        let mut merged = a.clone();
        merged.merge(&b);
        let once = merged.clone();
        merged.merge(&b);
        merged.merge(&a);
        assert_eq!(merged, once);
    }

    #[test]
    fn merging_is_associative() {
        let mut a = FogGrid::new(2, 2);
        a.reveal(Cell::new(0, 0), ts(100));

        let mut b = FogGrid::new(2, 2);
        b.hide(Cell::new(0, 0), ts(200));

        let mut c = FogGrid::new(2, 2);
        c.reveal(Cell::new(1, 1), ts(150));

        let mut left = a.clone();
        left.merge(&b);
        left.merge(&c);

        let mut bc = b.clone();
        bc.merge(&c);
        let mut right = a.clone();
        right.merge(&bc);

        assert_eq!(left, right);
    }

    #[test]
    fn reveal_radius_touches_a_disc() {
        let mut fog = FogGrid::new(9, 9);
        let changed = fog.reveal_radius(Cell::new(4, 4), 2, ts(10));
        // A disc of radius 2 covers 13 cells.
        assert_eq!(changed, 13);
    }

    #[test]
    fn resampling_preserves_the_revealed_shape() {
        // A quarter of the grid revealed, then resampled to half the
        // resolution and back.
        let mut fog = FogGrid::new(8, 8);
        for x in 0..4 {
            for y in 0..4 {
                fog.reveal(Cell::new(x, y), ts(10));
            }
        }
        assert_eq!(fog.visible_count(), 16);

        let coarser = fog.resample(4, 4);
        assert_eq!(coarser.columns(), 4);
        assert_eq!(coarser.visible_count(), 4);

        let finer = coarser.resample(8, 8);
        assert_eq!(finer.visible_count(), 16);
    }

    #[test]
    fn resampling_to_the_same_resolution_changes_nothing() {
        let mut fog = FogGrid::new(4, 4);
        fog.reveal(Cell::new(1, 1), ts(10));
        let same = fog.resample(4, 4);
        assert_eq!(same, fog);
    }

    #[test]
    fn resampling_keeps_the_latest_timestamp() {
        let mut fog = FogGrid::new(2, 2);
        fog.reveal(Cell::new(0, 0), ts(100));
        fog.reveal(Cell::new(1, 1), ts(300));
        let resampled = fog.resample(1, 1);
        // One cell covering both: the later timestamp wins.
        assert_eq!(
            resampled.get(Cell::new(0, 0)).unwrap().modified_at,
            Some(ts(300))
        );
    }

    #[test]
    fn the_recommended_resolution_matches_the_legacy_fog_canvas() {
        // The existing application sizes the fog canvas to
        // `sqrt(maxTextureSize * 1024)` on the long side.
        assert_eq!(recommended_resolution(7000, 7000), (4096, 4096));
        assert_eq!(recommended_resolution(2048, 2048), (2048, 2048));
        // A wide map keeps its aspect ratio.
        assert_eq!(recommended_resolution(8192, 4096), (4096, 2048));
        // A small map is used at its natural size.
        assert_eq!(recommended_resolution(700, 700), (700, 700));
    }

    #[test]
    fn two_clients_at_different_resolutions_converge() {
        // The realistic case: one client has migrated to a newer fog
        // resolution and the other has not. They must still converge.
        let mut fine = FogGrid::new(4, 4);
        fine.reveal(Cell::new(0, 0), ts(100));
        fine.reveal(Cell::new(1, 1), ts(100));
        fine.reveal(Cell::new(3, 3), ts(100));

        // The coarse client holds the same fog, downsampled.
        let coarse = fine.resample(2, 2);

        // Each merges the other.
        let mut from_fine = fine.clone();
        crate::merge::merge_fog_shaped(&mut from_fine, &coarse);
        let mut from_coarse = coarse.clone();
        crate::merge::merge_fog_shaped(&mut from_coarse, &fine);

        assert_eq!(from_fine, from_coarse);
        assert_eq!(from_fine.visible_count(), from_coarse.visible_count());
    }

    #[test]
    fn the_alpha_texture_has_one_texel_per_cell() {
        let fog = FogGrid::new(64, 32);
        assert_eq!(fog.alpha_texture().len(), 64 * 32);
    }

    /// A grid with a hard vertical edge: the left half revealed, the
    /// right half shrouded.
    fn edge_grid(columns: u32, rows: u32) -> FogGrid {
        let mut fog = FogGrid::new(columns, rows);
        for y in 0..rows {
            for x in 0..columns / 2 {
                fog.reveal(crate::grid::Cell::new(x, y), ts(10));
            }
            for x in columns / 2..columns {
                fog.hide(crate::grid::Cell::new(x, y), ts(10));
            }
        }
        fog
    }

    #[test]
    fn the_alpha_texture_softens_the_edge_of_the_fog() {
        let fog = edge_grid(16, 4);
        let texture = fog.alpha_texture();

        // One row, crossing the edge.
        let row = &texture[0..16];

        // The edge must not be a step: there are intermediate values
        // between the revealed cell and the shrouded one.
        let intermediates = row
            .iter()
            .filter(|value| **value > 0 && **value < 255)
            .count();
        assert!(
            intermediates >= 2,
            "expected a soft edge, got {intermediates} intermediate values in {row:?}"
        );

        // Far from the edge nothing changes: a revealed cell is fully
        // revealed and a shrouded cell is fully shrouded.
        assert_eq!(row[0], 0);
        assert_eq!(row[15], 255);

        // And the profile never goes back down, which is what overshoot
        // would look like.
        for pair in row.windows(2) {
            assert!(
                pair[1] >= pair[0],
                "the edge profile must be monotone, got {row:?}"
            );
        }
    }

    #[test]
    fn the_fully_smoothed_alpha_texture_has_a_wider_ramp() {
        let fog = edge_grid(16, 4);
        let texture = fog.alpha_texture_with(EdgeSmoothing::Full);
        let row = &texture[0..16];

        // Two passes along each axis make the cubic B-spline, whose ramp
        // is four cells wide: it starts and ends softly and reaches both
        // ends exactly.
        assert_eq!(row[6], 7, "expected the B-spline ramp, got {row:?}");
        assert_eq!(row[9], 248, "expected the B-spline ramp, got {row:?}");

        let intermediates = row
            .iter()
            .filter(|value| **value > 0 && **value < 255)
            .count();
        assert!(
            intermediates >= 4,
            "expected a four-cell ramp, got {intermediates} intermediate values in {row:?}"
        );
    }

    #[test]
    fn the_alpha_texture_never_overshoots() {
        let fog = edge_grid(32, 32);
        let texture = fog.alpha_texture();
        // The kernel is positive, so the values stay inside the range of
        // the two states: no value above 255, and the far field still
        // reaches both ends.
        assert_eq!(texture.iter().copied().max(), Some(255));
        assert_eq!(texture.iter().copied().min(), Some(0));
    }

    #[test]
    fn a_published_snapshot_materialises_to_the_same_states() {
        // The player grid is written packed, four cells per state byte,
        // rather than through `reveal`/`hide` per cell. The shortcut must
        // not change what a viewer sees, and an odd cell count must not
        // invent cells in the padding of the last byte.
        let mut fog = FogGrid::new(65, 33);
        let at = ts(10);
        for x in 0..10 {
            fog.reveal(Cell::new(x, 3), at);
        }
        fog.hide(Cell::new(40, 5), at);

        let published = crate::map::PublishedFog::snapshot(&fog, crate::map::Revision::default());
        let materialised = FogGrid::from_published(&published);

        for y in 0..33 {
            for x in 0..65 {
                let cell = Cell::new(x, y);
                assert_eq!(
                    materialised.state(cell).map(|state| state.is_visible()),
                    fog.state(cell).map(|state| state.is_visible()),
                    "cell {cell:?}"
                );
            }
        }

        // Every cell was written, so the renderer must upload the whole
        // texture once.
        let region = materialised.dirty_region().expect("a full rebuild");
        assert_eq!(
            (region.min_x, region.min_y, region.max_x, region.max_y),
            (0, 0, 64, 32)
        );
    }

    #[test]
    fn applying_a_publish_rewrites_only_the_cells_that_differ() {
        let mut fog = FogGrid::new(20, 10);
        let at = ts(10);
        fog.reveal(Cell::new(1, 1), at);
        let first = crate::map::PublishedFog::snapshot(&fog, crate::map::Revision::default());
        let mut player = FogGrid::from_published(&first);
        player.clear_dirty();

        // A small room is revealed and one cell is shrouded again.
        for x in 10..14 {
            for y in 4..6 {
                fog.reveal(Cell::new(x, y), at);
            }
        }
        fog.hide(Cell::new(1, 1), at);
        let second = crate::map::PublishedFog::snapshot(&fog, crate::map::Revision::default());

        let region = player.apply_published(&first, &second).expect("a change");
        assert_eq!(
            (region.min_x, region.min_y, region.max_x, region.max_y),
            (1, 1, 13, 5)
        );
        assert_eq!(
            player.dirty_region(),
            Some(region),
            "the renderer is told exactly which rectangle to rebuild"
        );

        let full = FogGrid::from_published(&second);
        for y in 0..10 {
            for x in 0..20 {
                let cell = Cell::new(x, y);
                assert_eq!(
                    player.state(cell),
                    full.state(cell),
                    "cell {cell:?} matches a full materialisation"
                );
            }
        }

        // Publishing the same snapshot again changes nothing, so there is
        // nothing for the renderer to rebuild.
        player.clear_dirty();
        assert!(player.apply_published(&second, &second).is_none());
        assert!(player.dirty_region().is_none());
    }

    #[test]
    fn an_incremental_update_matches_a_full_rebuild() {
        // The property the incremental rebuild rests on: updating part of
        // the texture must give exactly the same bytes as rebuilding all
        // of it. If it does not, the renderer would show a seam where the
        // stroke ended.
        let mut grid = edge_grid(64, 64);
        let mut texture = FogTexture::new(&grid, EdgeSmoothing::Full);

        let at = ts(10);
        for x in 20..30 {
            for y in 20..30 {
                grid.reveal(Cell::new(x, y), at);
            }
        }
        texture.update(
            &grid,
            CellRegion {
                min_x: 20,
                min_y: 20,
                max_x: 29,
                max_y: 29,
            },
        );

        let full = FogTexture::new(&grid, EdgeSmoothing::Full);
        assert_eq!(texture.bytes(), full.bytes());
    }

    #[test]
    fn an_incremental_update_matches_a_full_rebuild_at_the_edge() {
        // The same property, at the border of the map, where the kernel
        // has to clamp.
        let mut grid = edge_grid(64, 64);
        let mut texture = FogTexture::new(&grid, EdgeSmoothing::Light);

        let at = ts(10);
        for x in 0..5 {
            for y in 0..5 {
                grid.hide(Cell::new(x, y), at);
            }
        }
        texture.update(
            &grid,
            CellRegion {
                min_x: 0,
                min_y: 0,
                max_x: 4,
                max_y: 4,
            },
        );

        let full = FogTexture::new(&grid, EdgeSmoothing::Light);
        assert_eq!(texture.bytes(), full.bytes());
    }

    #[test]
    fn updating_a_small_region_costs_a_small_amount_of_work() {
        // Painting has to stay fast on a large map: a stroke must rebuild
        // the cells it touched, not the whole grid.
        let grid = edge_grid(1024, 1024);
        let mut texture = FogTexture::new(&grid, EdgeSmoothing::Full);
        let before = texture.cells_recomputed();

        texture.update(
            &grid,
            CellRegion {
                min_x: 100,
                min_y: 100,
                max_x: 110,
                max_y: 110,
            },
        );

        // Eleven by eleven cells, plus the kernel's margin of two.
        assert!(texture.cells_recomputed() <= 15 * 15);
        // The full build was the whole map, and this was not.
        assert!(texture.cells_recomputed() < before / 100);
    }

    #[test]
    fn a_multi_region_update_matches_a_full_rebuild() {
        // The property the per-rectangle upload rests on: rebuilding the
        // disjoint rectangles the grid reports must give exactly the bytes
        // a full rebuild gives. If it does not, a band boundary would show
        // as a seam.
        let mut grid = edge_grid(256, 256);
        let mut texture = FogTexture::new(&grid, EdgeSmoothing::Full);
        grid.clear_dirty();

        let at = ts(10);
        for (x, y) in [(10u32, 10u32), (200, 20), (30, 120), (240, 250), (128, 128)] {
            grid.reveal(Cell::new(x, y), at);
            grid.hide(Cell::new(x + 1, y + 1), at);
        }

        let regions: Vec<CellRegion> = grid.dirty_regions().collect();
        assert!(
            regions.len() > 1,
            "the changes are in different bands, got {regions:?}"
        );
        // The rectangles are disjoint and together they cover every cell
        // that changed.
        for (index, region) in regions.iter().enumerate() {
            for later in &regions[index + 1..] {
                assert!(
                    region.max_y < later.min_y || later.max_y < region.min_y,
                    "regions overlap: {region:?} and {later:?}"
                );
            }
        }

        texture.update_regions(&grid, regions.iter().copied());
        let full = FogTexture::new(&grid, EdgeSmoothing::Full);
        assert_eq!(texture.bytes(), full.bytes());
    }

    #[test]
    fn more_changed_spots_than_the_bound_are_still_bounded_and_covered() {
        // A pathological edit: several dabs in every band of the grid. A
        // list of rectangles would grow without bound; the partition can
        // never exceed the bound, and every changed cell must still be
        // inside one of the rectangles it reports.
        let columns = 64;
        let rows = MAX_DIRTY_REGIONS as u32 * 10;
        let mut fog = FogGrid::new(columns, rows);
        fog.clear_dirty();

        let mut changed = Vec::new();
        for band in 0..MAX_DIRTY_REGIONS as u32 {
            let y = band * 10 + 5;
            for x in [1, 31, 62] {
                let cell = Cell::new(x, y);
                fog.reveal(cell, ts(10));
                changed.push(cell);
            }
        }

        let regions: Vec<CellRegion> = fog.dirty_regions().collect();
        assert_eq!(
            regions.len(),
            MAX_DIRTY_REGIONS,
            "each band reports its own rectangle"
        );
        for cell in changed {
            assert!(
                regions.iter().any(|region| {
                    region.min_x <= cell.x
                        && cell.x <= region.max_x
                        && region.min_y <= cell.y
                        && cell.y <= region.max_y
                }),
                "cell {cell:?} is not covered by {regions:?}"
            );
        }
    }

    #[test]
    fn a_pathological_change_is_still_byte_for_byte_a_full_rebuild() {
        // The same pathological case, through the texture: more changed
        // spots than rectangles, every band dirty, and the bytes still
        // match a full rebuild.
        let mut grid = edge_grid(128, 512);
        let mut texture = FogTexture::new(&grid, EdgeSmoothing::Full);
        grid.clear_dirty();

        let at = ts(10);
        for band in 0..MAX_DIRTY_REGIONS as u32 {
            let y = band * 16 + 8;
            for column in [3u32, 40, 90, 124] {
                grid.reveal(Cell::new(column, y), at);
                grid.hide(Cell::new(column + 1, y), at);
            }
        }

        let regions: Vec<CellRegion> = grid.dirty_regions().collect();
        assert!(
            regions.len() <= MAX_DIRTY_REGIONS,
            "the number of rectangles is bounded"
        );
        texture.update_regions(&grid, regions.iter().copied());
        let full = FogTexture::new(&grid, EdgeSmoothing::Full);
        assert_eq!(texture.bytes(), full.bytes());
    }

    #[test]
    fn a_parallel_whole_rebuild_matches_serial_regions() {
        // The whole rebuild above the parallel threshold and the same grid
        // rebuilt as four small regions must produce identical bytes.
        let columns = 1200u32;
        let rows = 1200u32;
        let at = ts(10);
        let mut grid = FogGrid::new(columns, rows);
        for y in (100..1100).step_by(37) {
            for x in (80..1120).step_by(53) {
                grid.reveal(Cell::new(x, y), at);
            }
        }
        let whole = FogTexture::new(&grid, EdgeSmoothing::Full);
        let mut parts = FogTexture::new(&FogGrid::new(columns, rows), EdgeSmoothing::Full);
        for y in 0..2 {
            for x in 0..2 {
                parts.update(
                    &grid,
                    CellRegion {
                        min_x: x * 600,
                        min_y: y * 600,
                        max_x: x * 600 + 599,
                        max_y: y * 600 + 599,
                    },
                );
            }
        }
        assert_eq!(whole.bytes(), parts.bytes());
    }

    #[test]
    fn a_flick_reports_bands_instead_of_its_bounding_box() {
        // Two dabs far apart vertically: two rectangles, not the box
        // around both. That is the whole point of the partition.
        let mut fog = FogGrid::new(64, 640);
        fog.clear_dirty();
        fog.reveal(Cell::new(1, 1), ts(10));
        fog.reveal(Cell::new(62, 638), ts(10));

        let regions: Vec<CellRegion> = fog.dirty_regions().collect();
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0], CellRegion::cell(Cell::new(1, 1)));
        assert_eq!(regions[1], CellRegion::cell(Cell::new(62, 638)));
        assert!(
            regions[0].max_y < regions[1].min_y,
            "the rectangles are disjoint"
        );
        // The union is the old single rectangle, and it is far bigger.
        assert_eq!(fog.dirty_region().unwrap().cell_count(), 62 * 638);
        assert_eq!(
            regions
                .iter()
                .map(|region| region.cell_count())
                .sum::<u64>(),
            2
        );
    }

    #[test]
    fn a_change_inside_one_band_is_one_rectangle() {
        // The common case: a horizontal stroke, or a dab. The renderer
        // makes one upload, as it always did.
        let mut fog = FogGrid::new(64, 640);
        fog.clear_dirty();
        for x in 0..64 {
            fog.reveal(Cell::new(x, 300), ts(10));
        }

        let regions: Vec<CellRegion> = fog.dirty_regions().collect();
        assert_eq!(regions.len(), 1);
        assert_eq!(
            regions[0],
            CellRegion {
                min_x: 0,
                min_y: 300,
                max_x: 63,
                max_y: 300,
            }
        );
    }

    #[test]
    fn a_whole_grid_change_is_one_rectangle() {
        // An import, a migration or a materialised publish replaces every
        // cell. It must not be cut into bands: one rectangle, exactly as
        // before.
        let mut fog = FogGrid::new(64, 64);
        fog.mark_all_changed();

        let regions: Vec<CellRegion> = fog.dirty_regions().collect();
        assert_eq!(regions.len(), 1);
        assert_eq!(regions[0].cell_count(), 64 * 64);
        assert_eq!(fog.dirty_region(), Some(regions[0]));

        // A cell marked under a whole-grid change adds no work: the one
        // rectangle already covers it.
        fog.reveal(Cell::new(3, 3), ts(20));
        assert_eq!(fog.dirty_regions().count(), 1);
    }

    #[test]
    fn a_change_that_covers_most_of_the_grid_is_one_rectangle() {
        // A merge that brings in most of a map's fog marks cells band by
        // band. Once the bands cover most of the grid, the union is cheaper
        // to upload than thirty-two strips, and it is what the old code
        // reported.
        let columns = 64;
        let mut fog = FogGrid::new(columns, 64);
        fog.clear_dirty();
        for y in 0..64 {
            for x in 0..(columns * 3 / 4) {
                fog.reveal(Cell::new(x, y), ts(10));
            }
        }

        let regions: Vec<CellRegion> = fog.dirty_regions().collect();
        assert_eq!(regions.len(), 1, "the pathological case is one rectangle");
        assert_eq!(
            regions[0].cell_count(),
            (columns as u64 * 3 / 4) * 64,
            "the coalesced rectangle is the union of the bands"
        );
    }

    #[test]
    fn clearing_the_dirty_rectangles_is_idempotent() {
        let mut fog = FogGrid::new(64, 640);
        fog.reveal(Cell::new(1, 1), ts(10));
        fog.clear_dirty();
        fog.clear_dirty();
        assert!(fog.dirty_region().is_none());
        assert_eq!(fog.dirty_regions().count(), 0);
    }

    #[test]
    fn the_dirty_region_covers_what_changed() {
        let mut fog = FogGrid::new(64, 64);
        assert!(fog.dirty_region().is_none());

        fog.reveal(Cell::new(10, 10), ts(10));
        let region = fog.dirty_region().expect("a change was made");
        assert!(region.min_x <= 10 && region.max_x >= 10);
        assert!(region.min_y <= 10 && region.max_y >= 10);

        fog.reveal(Cell::new(40, 40), ts(20));
        let region = fog.dirty_region().expect("a change was made");
        assert!(region.min_x <= 10 && region.max_x >= 40);
        assert!(region.min_y <= 10 && region.max_y >= 40);

        fog.clear_dirty();
        assert!(fog.dirty_region().is_none());
    }

    #[test]
    fn an_undo_puts_the_cells_back() {
        let mut fog = FogGrid::new(8, 8);
        let at = ts(10);
        // The edit: reveal three cells.
        let before: Vec<(Cell, CellState)> = [Cell::new(1, 1), Cell::new(2, 2), Cell::new(3, 3)]
            .into_iter()
            .map(|cell| {
                let state = fog.state(cell).unwrap_or(CellState::Unmodified);
                (cell, state)
            })
            .collect();
        for (cell, _) in &before {
            fog.reveal(*cell, at);
        }
        fog.record_undo(before, at);

        assert!(fog.can_undo());
        let changed = fog.undo(ts(20));
        assert_eq!(changed, 3);
        for cell in [Cell::new(1, 1), Cell::new(2, 2), Cell::new(3, 3)] {
            assert!(
                !fog.get(cell).unwrap().is_visible(),
                "the cell {cell:?} should be hidden again"
            );
        }
        assert!(!fog.can_undo());
    }

    #[test]
    fn an_undo_is_a_new_edit_and_wins_the_merge() {
        // The point of undoing this way: the undo carries a LATER
        // timestamp, so it beats the edit it undoes and anything that
        // happened in between, on every device.
        let mut fog = FogGrid::new(2, 2);
        let at = ts(10);
        fog.reveal(Cell::new(0, 0), at);
        fog.record_undo(vec![(Cell::new(0, 0), CellState::Unmodified)], at);

        // Another device revealed the cell again in between.
        let mut other = fog.clone();
        other.reveal(Cell::new(0, 0), ts(15));

        // The undo happens later still, and hides the cell.
        fog.undo(ts(20));
        assert!(
            !fog.get(Cell::new(0, 0)).unwrap().is_visible(),
            "the undo should hide the cell again"
        );

        // Merging: the undo's later timestamp wins, so the cell stays
        // hidden, and the two devices agree.
        let mut left = fog.clone();
        crate::merge::merge_fog_shaped(&mut left, &other);
        let mut right = other.clone();
        crate::merge::merge_fog_shaped(&mut right, &fog);
        assert_eq!(left, right, "the two devices must converge");
        assert!(
            !left.get(Cell::new(0, 0)).unwrap().is_visible(),
            "the undo's later timestamp should win: the cell stays hidden"
        );
    }

    #[test]
    fn an_undo_of_a_shroud_restores_the_shroud() {
        let mut fog = FogGrid::new(4, 4);
        let at = ts(10);
        fog.reveal(Cell::new(1, 1), at);
        let before = fog.state(Cell::new(1, 1)).unwrap();
        fog.hide(Cell::new(1, 1), ts(20));
        fog.record_undo(vec![(Cell::new(1, 1), before)], ts(20));

        fog.undo(ts(30));
        assert!(
            fog.get(Cell::new(1, 1)).unwrap().is_visible(),
            "the cell should be revealed again"
        );
    }

    #[test]
    fn a_save_snapshot_keeps_the_cells_and_drops_local_history() {
        let mut fog = FogGrid::new(8, 8);
        fog.reveal(Cell::new(1, 1), ts(10));
        fog.record_undo(vec![(Cell::new(1, 1), CellState::Unmodified)], ts(10));
        fog.reveal(Cell::new(2, 2), ts(11));
        let snapshot = fog.snapshot_for_save();
        assert!(
            snapshot.undo_stack().is_empty(),
            "the undo stack is not written to the session"
        );
        assert_eq!(
            snapshot.state(Cell::new(1, 1)),
            fog.state(Cell::new(1, 1)),
            "the snapshot carries the same cells"
        );
        assert_eq!(snapshot.state(Cell::new(2, 2)), fog.state(Cell::new(2, 2)));
    }

    #[test]
    fn an_undo_stack_is_bounded() {
        let mut fog = FogGrid::new(4, 4);
        let at = ts(10);
        for _ in 0..200 {
            fog.record_undo(vec![(Cell::new(0, 0), CellState::Unmodified)], at);
        }
        // The stack does not grow without bound: an undo habit does not
        // go back to the beginning of the campaign.
        assert!(fog.undo_stack().len() <= 64);
    }

    #[test]
    fn an_import_marks_the_whole_grid_changed() {
        // The renderer cannot work out what an import changed by looking
        // at the cells, so the grid has to say so.
        let mask = vec![255u8; 16 * 16];
        let grid = FogGrid::from_alpha_mask(&mask, 16, 16, 8, 8, 0.5);
        let region = grid.dirty_region().expect("an import changes every cell");
        assert_eq!(region.cell_count(), 64);
    }

    #[test]
    fn the_alpha_mask_adapters_round_trip() {
        let mut fog = FogGrid::new(4, 4);
        fog.reveal(Cell::new(0, 0), ts(10));
        fog.reveal(Cell::new(1, 1), ts(10));

        let mask = fog.to_alpha_mask();
        assert_eq!(mask.len(), 16);
        assert_eq!(mask[0], 0);
        assert_eq!(mask[1], 255);

        let restored = FogGrid::from_alpha_mask(&mask, 4, 4, 4, 4, 0.5);
        assert_eq!(restored.visible_count(), 2);
    }

    #[test]
    fn the_state_costs_two_bits_per_cell() {
        // 4096 x 4096 cells is the resolution the measurement settled on
        // for a 7000-pixel map.
        let fog = FogGrid::new(4096, 4096);
        assert_eq!(fog.packed_state_bytes(), 4096 * 4096 / 4);
        assert_eq!(fog.packed_state_bytes(), 4_194_304);
    }

    #[test]
    fn an_untouched_grid_costs_nothing_but_its_state() {
        let fog = FogGrid::new(4096, 4096);
        assert_eq!(fog.modified_count(), 0);
        assert_eq!(fog.stamp_bytes(), 0);
        assert_eq!(fog.table_bytes(), 0);
    }

    #[test]
    fn the_timestamps_are_proportional_to_the_explored_area() {
        // The whole point of the sparse overlay: a map that has been
        // explored in a corner does not pay for the whole grid.
        let mut fog = FogGrid::new(2048, 2048);
        for x in 0..100 {
            for y in 0..100 {
                fog.reveal(Cell::new(x, y), ts(10));
            }
        }
        assert_eq!(fog.modified_count(), 10_000);
        // Ten thousand timestamps, not four million.
        assert!(fog.modified_count() * 100 < fog.cell_count());
    }

    #[test]
    fn a_stamp_is_shared_by_every_cell_a_stroke_touches() {
        // A brush stroke stamps every cell it covers with one timestamp, so
        // the table holds one entry for the whole stroke.
        let mut fog = FogGrid::new(64, 64);
        for x in 0..32 {
            for y in 0..32 {
                fog.reveal(Cell::new(x, y), ts(10));
            }
        }
        assert_eq!(fog.modified_count(), 1024);
        assert_eq!(fog.table_bytes(), std::mem::size_of::<Hlc>());
    }
}
