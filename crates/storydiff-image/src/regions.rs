use std::ops::Range;

use storydiff_core::Rect;

/// Edge length of the square tiles that changed pixels mark dirty.
pub const TILE_SIZE: u32 = 32;
/// Most regions a diff reports; more connected components are merged with their neighbors.
pub const MAX_REGIONS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Bounds {
    min_x: u32,
    min_y: u32,
    max_x: u32,
    max_y: u32,
}

impl Bounds {
    fn union(self, other: Self) -> Self {
        Self {
            min_x: self.min_x.min(other.min_x),
            min_y: self.min_y.min(other.min_y),
            max_x: self.max_x.max(other.max_x),
            max_y: self.max_y.max(other.max_y),
        }
    }

    fn rect(self) -> Rect {
        Rect {
            x: self.min_x,
            y: self.min_y,
            width: self.max_x - self.min_x + 1,
            height: self.max_y - self.min_y + 1,
        }
    }
}

fn merge(cell: &mut Option<Bounds>, b: Bounds) {
    *cell = Some(cell.map_or(b, |c| c.union(b)));
}

#[derive(Debug, Clone)]
pub(crate) struct TileGrid {
    cols: usize,
    rows: usize,
    cells: Vec<Option<Bounds>>,
}

impl TileGrid {
    pub(crate) fn new(width: u32, height: u32) -> Self {
        let cols = width.div_ceil(TILE_SIZE) as usize;
        let rows = height.div_ceil(TILE_SIZE) as usize;
        Self {
            cols,
            rows,
            cells: vec![None; cols * rows],
        }
    }

    pub(crate) fn mark_span(&mut self, y: u32, xs: Range<u32>) {
        debug_assert!(!xs.is_empty());
        let last = xs.end - 1;
        let row = (y / TILE_SIZE) as usize * self.cols;
        for tx in xs.start / TILE_SIZE..=last / TILE_SIZE {
            let tile_start = tx * TILE_SIZE;
            let b = Bounds {
                min_x: xs.start.max(tile_start),
                min_y: y,
                max_x: last.min(tile_start + TILE_SIZE - 1),
                max_y: y,
            };
            merge(&mut self.cells[row + tx as usize], b);
        }
    }

    pub(crate) fn bbox(&self) -> Option<Rect> {
        self.cells
            .iter()
            .flatten()
            .copied()
            .reduce(Bounds::union)
            .map(Bounds::rect)
    }

    pub(crate) fn regions(self) -> Vec<Rect> {
        let mut grid = self;
        let mut components = grid.components();
        while components.len() > MAX_REGIONS {
            grid = grid.coarsen();
            components = grid.components();
        }
        let mut rects: Vec<Rect> = components.into_iter().map(Bounds::rect).collect();
        rects.sort_by_key(|r| {
            let area = u64::from(r.width) * u64::from(r.height);
            (std::cmp::Reverse(area), r.y, r.x)
        });
        rects
    }

    fn components(&self) -> Vec<Bounds> {
        let mut seen = vec![false; self.cells.len()];
        let mut stack = Vec::new();
        let mut out = Vec::new();
        for start in 0..self.cells.len() {
            let Some(first) = self.cells[start] else {
                continue;
            };
            if seen[start] {
                continue;
            }
            seen[start] = true;
            stack.push(start);
            let mut bounds = first;
            while let Some(i) = stack.pop() {
                let (r, c) = (i / self.cols, i % self.cols);
                for nr in r.saturating_sub(1)..=(r + 1).min(self.rows - 1) {
                    for nc in c.saturating_sub(1)..=(c + 1).min(self.cols - 1) {
                        let j = nr * self.cols + nc;
                        if let (Some(b), false) = (self.cells[j], seen[j]) {
                            seen[j] = true;
                            bounds = bounds.union(b);
                            stack.push(j);
                        }
                    }
                }
            }
            out.push(bounds);
        }
        out
    }

    fn coarsen(&self) -> Self {
        let (cols, rows) = (self.cols.div_ceil(2), self.rows.div_ceil(2));
        let mut cells = vec![None; cols * rows];
        for (i, cell) in self.cells.iter().enumerate() {
            if let Some(b) = *cell {
                let (r, c) = (i / self.cols, i % self.cols);
                merge(&mut cells[(r / 2) * cols + c / 2], b);
            }
        }
        Self { cols, rows, cells }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: u32, y: u32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    fn contains(r: &Rect, x: u32, y: u32) -> bool {
        (r.x..r.x + r.width).contains(&x) && (r.y..r.y + r.height).contains(&y)
    }

    #[test]
    fn diagonal_tiles_join_and_regions_hug_pixels() {
        let mut grid = TileGrid::new(256, 256);
        grid.mark_span(10, 5..8);
        grid.mark_span(40, 33..34);
        grid.mark_span(200, 200..210);
        assert_eq!(grid.bbox(), Some(rect(5, 10, 205, 191)));
        assert_eq!(
            grid.regions(),
            vec![rect(5, 10, 29, 31), rect(200, 200, 10, 1)]
        );
    }

    #[test]
    fn spans_crossing_tiles_stay_one_region() {
        let mut grid = TileGrid::new(100, 10);
        grid.mark_span(3, 0..100);
        assert_eq!(grid.regions(), vec![rect(0, 3, 100, 1)]);
    }

    #[test]
    fn isolated_tiles_merge_down_to_the_cap() {
        let mut grid = TileGrid::new(2048, 2048);
        let mut points = Vec::new();
        for ty in (0..64).step_by(2) {
            for tx in (0..64).step_by(2) {
                let (x, y) = (tx * TILE_SIZE + 7, ty * TILE_SIZE + 3);
                grid.mark_span(y, x..x + 1);
                points.push((x, y));
            }
        }
        assert_eq!(grid.components().len(), 1024);
        let regions = grid.regions();
        assert!(regions.len() <= MAX_REGIONS, "{}", regions.len());
        for (x, y) in points {
            assert!(
                regions.iter().any(|r| contains(r, x, y)),
                "({x}, {y}) uncovered"
            );
        }
    }

    #[test]
    fn empty_grid_has_no_regions() {
        let grid = TileGrid::new(50, 50);
        assert_eq!(grid.bbox(), None);
        assert!(grid.regions().is_empty());
    }
}
