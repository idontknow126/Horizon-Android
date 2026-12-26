//! The tick's mob snapshot indexed by where the boxes are, so a box query
//! (`LivingEntity.pushEntities`) reads the mobs near it instead of every
//! mob, and still meets them in snapshot order.
use crate::fast_hash::FxHashMap;
use horizon_core::geometry::{Aabb, Axis};

/// Width of a grid column, in blocks.
const CELL: f64 = 4.0;

/// Idle per-cell lists kept by [`SeenGrid::rebuild`] for the next refill:
/// enough for a dense herd, capped so a pathological snapshot cannot grow
/// the pool without bound.
const SPARE_CAP: usize = 512;

/// Snapshot indices by the column holding each box's minimum corner.
#[derive(Default)]
pub struct SeenGrid {
    cells: FxHashMap<(i32, i32), Vec<u32>>,
    cell_of: Vec<(i32, i32)>,
    /// The widest box (along x or z) the grid has held: no box reaches
    /// further than this past its minimum corner.
    reach: f64,
    /// Idle per-cell lists from earlier [`SeenGrid::rebuild`]s, reused so a
    /// steady tick allocates nothing. Bounded by the largest cell count the
    /// grid has held.
    spare: Vec<Vec<u32>>,
}

fn column(x: f64, z: f64) -> (i32, i32) {
    ((x / CELL).floor() as i32, (z / CELL).floor() as i32)
}
fn corner(b: Aabb) -> (i32, i32) {
    column(b.min(Axis::X), b.min(Axis::Z))
}
fn width(b: Aabb) -> f64 {
    (b.max(Axis::X) - b.min(Axis::X)).max(b.max(Axis::Z) - b.min(Axis::Z))
}

impl SeenGrid {
    /// The boxes of the snapshot's entries, in order.
    pub fn new(boxes: impl Iterator<Item = Aabb>) -> Self {
        let mut grid = Self::default();
        grid.rebuild(boxes);
        grid
    }
    /// Refill an existing grid from a fresh snapshot, keeping every heap
    /// buffer: the map's table, `cell_of`, and the per-cell lists. The map
    /// is drained wholesale into the spare pool and refilled from it, so
    /// `cells.len()` again ends at exactly the non-empty columns of the new
    /// snapshot — the density predicate below sees the same inputs as a
    /// fresh [`SeenGrid::new`].
    pub fn rebuild(&mut self, boxes: impl Iterator<Item = Aabb>) {
        for (_, list) in self.cells.drain() {
            if self.spare.len() < SPARE_CAP {
                self.spare.push(list);
            }
        }
        self.cell_of.clear();
        self.reach = 0.0;
        for (i, b) in boxes.enumerate() {
            let at = corner(b);
            self.reach = self.reach.max(width(b));
            let list = match self.cells.entry(at) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    let mut list = self.spare.pop().unwrap_or_default();
                    list.clear();
                    e.insert(list)
                }
            };
            list.push(i as u32);
            self.cell_of.push(at);
        }
    }
    /// Entry `i`'s box is now `b` (the mob moved or resized).
    pub fn update(&mut self, i: usize, b: Aabb) {
        self.reach = self.reach.max(width(b));
        let at = corner(b);
        let old = std::mem::replace(&mut self.cell_of[i], at);
        if old == at {
            return;
        }
        if let Some(list) = self.cells.get_mut(&old)
            && let Some(k) = list.iter().position(|&j| j == i as u32)
        {
            list.swap_remove(k);
        }
        self.cells.entry(at).or_default().push(i as u32);
    }
    /// Zero-allocation stack-backed candidate indices for small local queries
    /// (<= 32 candidates), spilling to heap only when a dense cluster exceeds 32.
    pub fn candidates_small(&self, area: Aabb) -> Option<NearIndices> {
        let margin = self.reach + 1.0;
        let lo = column(area.min(Axis::X) - margin, area.min(Axis::Z) - margin);
        let hi = column(area.max(Axis::X), area.max(Axis::Z));
        let span = |a: i32, b: i32| i64::from(b) - i64::from(a) + 1;
        let (nx, nz) = (span(lo.0, hi.0), span(lo.1, hi.1));
        if nx < 1 || nz < 1 || nx.saturating_mul(nz) > self.cells.len() as i64 {
            return None;
        }
        let mut storage = NearStorage::Inline {
            buf: [0; NEAR_INLINE_CAP],
            len: 0,
            pos: 0,
        };
        for x in lo.0..=hi.0 {
            for z in lo.1..=hi.1 {
                if let Some(list) = self.cells.get(&(x, z)) {
                    storage.extend_from_slice(list);
                }
            }
        }
        storage.sort_unstable();
        Some(NearIndices { storage })
    }
    /// The indices, ascending, of every entry whose box can meet `area`
    /// (a superset: callers still test it). False when the area spans more
    /// columns than the grid holds (or is not finite): scan them all.
    pub fn candidates(&self, area: Aabb, out: &mut Vec<u32>) -> bool {
        out.clear();
        // A box meets `area` only if its minimum corner is below area.max
        // and within `reach` (plus a margin for rounding) of area.min.
        let margin = self.reach + 1.0;
        let lo = column(area.min(Axis::X) - margin, area.min(Axis::Z) - margin);
        let hi = column(area.max(Axis::X), area.max(Axis::Z));
        let span = |a: i32, b: i32| i64::from(b) - i64::from(a) + 1;
        let (nx, nz) = (span(lo.0, hi.0), span(lo.1, hi.1));
        if nx < 1 || nz < 1 || nx.saturating_mul(nz) > self.cells.len() as i64 {
            return false;
        }
        for x in lo.0..=hi.0 {
            for z in lo.1..=hi.1 {
                if let Some(list) = self.cells.get(&(x, z)) {
                    out.extend_from_slice(list);
                }
            }
        }
        out.sort_unstable();
        true
    }
}

const NEAR_INLINE_CAP: usize = 32;

enum NearStorage {
    Inline {
        buf: [u32; NEAR_INLINE_CAP],
        len: usize,
        pos: usize,
    },
    Heap {
        vec: Vec<u32>,
        pos: usize,
    },
}

impl NearStorage {
    fn extend_from_slice(&mut self, slice: &[u32]) {
        if slice.is_empty() {
            return;
        }
        match self {
            Self::Inline { buf, len, .. } => {
                if *len + slice.len() <= NEAR_INLINE_CAP {
                    buf[*len..*len + slice.len()].copy_from_slice(slice);
                    *len += slice.len();
                } else {
                    let mut vec = Vec::with_capacity(*len + slice.len());
                    vec.extend_from_slice(&buf[..*len]);
                    vec.extend_from_slice(slice);
                    *self = Self::Heap { vec, pos: 0 };
                }
            }
            Self::Heap { vec, .. } => vec.extend_from_slice(slice),
        }
    }

    fn sort_unstable(&mut self) {
        match self {
            Self::Inline { buf, len, .. } => {
                if *len > 1 {
                    buf[..*len].sort_unstable();
                }
            }
            Self::Heap { vec, .. } => {
                if vec.len() > 1 {
                    vec.sort_unstable();
                }
            }
        }
    }
}

/// Ascending snapshot indices returned by [`SeenGrid::candidates_small`].
pub struct NearIndices {
    storage: NearStorage,
}

impl Iterator for NearIndices {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<u32> {
        match &mut self.storage {
            NearStorage::Inline { buf, len, pos } => {
                if *pos < *len {
                    let v = buf[*pos];
                    *pos += 1;
                    Some(v)
                } else {
                    None
                }
            }
            NearStorage::Heap { vec, pos } => {
                if *pos < vec.len() {
                    let v = vec[*pos];
                    *pos += 1;
                    Some(v)
                } else {
                    None
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_core::geometry::Vec3;

    fn boxed(x: f64, y: f64, z: f64, w: f64) -> Aabb {
        Aabb::new(Vec3::new(x, y, z), Vec3::new(x + w, y + 1.8, z + w))
    }

    #[test]
    fn candidates_hold_every_meeting_box_in_order() {
        // A small LCG keeps the test free of dependencies.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |range: f64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 11) as f64 / (1u64 << 53) as f64 * range
        };
        let mut boxes: Vec<Aabb> = (0..300)
            .map(|_| {
                boxed(
                    next(64.0) - 32.0,
                    next(8.0),
                    next(64.0) - 32.0,
                    0.3 + next(1.2),
                )
            })
            .collect();
        let mut grid = SeenGrid::new(boxes.iter().copied());
        let mut out = Vec::new();
        let mut indexed = 0;
        for round in 0..2000 {
            // Move one box, sometimes far and wider, as mobs do between queries.
            let i = round % boxes.len();
            let w = if round % 97 == 0 { 3.9 } else { 0.6 };
            boxes[i] = boxed(next(80.0) - 40.0, next(8.0), next(80.0) - 40.0, w);
            grid.update(i, boxes[i]);
            let area = boxed(next(70.0) - 35.0, next(8.0), next(70.0) - 35.0, next(2.0));
            let expected: Vec<u32> = (0..boxes.len() as u32)
                .filter(|&j| boxes[j as usize].intersects(area))
                .collect();
            if grid.candidates(area, &mut out) {
                indexed += 1;
                assert!(out.windows(2).all(|p| p[0] < p[1]), "ascending, no repeats");
                let met: Vec<u32> = out
                    .iter()
                    .copied()
                    .filter(|&j| boxes[j as usize].intersects(area))
                    .collect();
                assert_eq!(met, expected);
            }
        }
        assert!(indexed > 1900, "the grid answered {indexed} of 2000");
    }

    #[test]
    fn unbounded_areas_fall_back_to_a_full_scan() {
        let grid = SeenGrid::new([boxed(0.0, 0.0, 0.0, 0.6)].into_iter());
        let mut out = Vec::new();
        let huge = Aabb::new(
            Vec3::new(f64::NEG_INFINITY, 0.0, 0.0),
            Vec3::new(f64::INFINITY, 1.0, 1.0),
        );
        assert!(!grid.candidates(huge, &mut out));
    }

    #[test]
    fn rebuild_matches_new_on_randomized_box_sequences() {
        // A small LCG keeps the test free of dependencies.
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |range: f64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 11) as f64 / (1u64 << 53) as f64 * range
        };
        for _ in 0..200 {
            // Populations shrink and grow across rebuilds, so a stale
            // `reach` or a leftover cell would show up as a wrong answer.
            let len = (next(120.0) as usize) + 1;
            let boxes: Vec<Aabb> = (0..len)
                .map(|_| {
                    boxed(
                        next(96.0) - 48.0,
                        next(8.0),
                        next(96.0) - 48.0,
                        0.3 + next(3.6),
                    )
                })
                .collect();
            let fresh = SeenGrid::new(boxes.iter().copied());
            let mut reused = SeenGrid::default();
            reused.rebuild(boxes.iter().copied());
            for _ in 0..20 {
                let area = boxed(next(100.0) - 50.0, next(8.0), next(100.0) - 50.0, next(4.0));
                assert_eq!(
                    fresh
                        .candidates_small(area)
                        .map(|near| near.collect::<Vec<_>>()),
                    reused
                        .candidates_small(area)
                        .map(|near| near.collect::<Vec<_>>())
                );
                let mut a = Vec::new();
                let mut b = Vec::new();
                assert_eq!(
                    fresh.candidates(area, &mut a),
                    reused.candidates(area, &mut b)
                );
                assert_eq!(a, b);
            }
        }
    }
}
