//! `light_chunk` skips light that cannot reach the centre chunk. These tests
//! hold it to the flood fill over the whole region it replaced.
use super::*;

const TYPES: usize = 8;

/// Air, stone, water-like and leaf-like dampening, a slab, a stair-like shape,
/// and emitters of every strength from 1 to 15.
fn tables() -> LightTables {
    let cell = |dampening, emission, faces: [u16; 6]| Cell {
        dampening,
        emission,
        shaped: faces.iter().any(|f| *f != EMPTY),
        faces,
    };
    let mut cells = vec![
        cell(0, 0, [EMPTY; 6]),
        cell(15, 0, [FULL; 6]),
        cell(1, 0, [EMPTY; 6]),
        cell(2, 0, [EMPTY; 6]),
        cell(0, 0, [FULL, EMPTY, 2, 2, 2, 2]),
        cell(0, 0, [FULL, EMPTY, FULL, 2, 2, 2]),
        cell(0, 0, [EMPTY, FULL, 2, 2, 2, 2]),
        cell(15, 15, [FULL; 6]),
    ];
    assert_eq!(cells.len(), TYPES);
    cells.extend((1..=15).map(|emission| cell(0, emission, [EMPTY; 6])));
    LightTables::from_parts(
        cells,
        vec![false, true, false, true, true, true, false, true, false],
        3,
    )
}

struct Rng(u64);
impl Rng {
    fn next(&mut self, max: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        ((self.0 >> 32) as usize) % max
    }
}

/// Hilly ground with caves, ponds, canopies and scattered emitters, busiest
/// around the chunk borders the pruning works on.
fn terrain(rng: &mut Rng, cx: i32, cz: i32, lamps: usize) -> Chunk {
    let mut c = Chunk::with_layout(cx, cz, ColumnLayout::VANILLA);
    let base = rng.next(40) as i32 - 50;
    let ground = |x: i32, z: i32| {
        let (wx, wz) = ((cx * 16 + x) as f32, (cz * 16 + z) as f32);
        base + 12 + ((wx * 0.21).sin() * 5.0 + (wz * 0.17).cos() * 5.0) as i32
    };
    for z in 0..16 {
        for x in 0..16 {
            for y in -64..ground(x, z) {
                c.set(x, y, z, 1);
            }
            if rng.next(6) == 0 {
                c.set(x, ground(x, z) + 6, z, 3);
            }
        }
    }
    for _ in 0..6 {
        let (x, y, z) = (
            rng.next(16) as i32,
            base + rng.next(12) as i32,
            rng.next(16) as i32,
        );
        for i in 0..64 {
            let (dx, dy, dz) = (i & 3, (i >> 2) & 3, i >> 4);
            if x + dx < 16 && z + dz < 16 && y + dy >= -64 {
                c.set(x + dx, y + dy, z + dz, if i & 7 == 0 { 2 } else { 0 });
            }
        }
    }
    for _ in 0..60 {
        let state = rng.next(TYPES - 1) as u32;
        c.set(
            rng.next(16) as i32,
            base + rng.next(36) as i32,
            rng.next(16) as i32,
            state,
        );
    }
    for _ in 0..lamps {
        let state = (TYPES + rng.next(15)) as u32;
        c.set(
            rng.next(16) as i32,
            base + rng.next(36) as i32,
            rng.next(16) as i32,
            state,
        );
    }
    c
}

fn borrow_region(chunks: &[Chunk], missing: usize) -> [[Option<&Chunk>; 3]; 3] {
    std::array::from_fn(|dz| {
        std::array::from_fn(|dx| {
            let i = dz * 3 + dx;
            (i == 4 || missing >> i & 1 == 0).then(|| &chunks[i])
        })
    })
}

fn region_of(rng: &mut Rng, lamps: usize) -> Vec<Chunk> {
    (0..9)
        .map(|i| terrain(rng, i % 3 - 1, i / 3 - 1, lamps))
        .collect()
}

fn assert_same(new: &[Light], old: &[Light], what: &str) {
    assert_eq!(new.len(), old.len(), "{what}");
    for (s, (new, old)) in new.iter().zip(old).enumerate() {
        for i in 0..4096 {
            assert_eq!(new.get(i), old.get(i), "{what}, section {s}, cell {i}");
        }
        assert_eq!(
            matches!(new, Light::Uniform(_)),
            matches!(old, Light::Uniform(_)),
            "{what}, section {s}: storage form"
        );
    }
}

#[test]
fn pruned_light_matches_the_whole_region_fill() {
    let t = tables();
    let mut rng = Rng(0x5EED_1234);
    let mut scratch = LightScratch::new();
    for round in 0..60 {
        let chunks = region_of(&mut rng, [0, 4, 40][round % 3]);
        let missing = if round % 2 == 0 { 0 } else { rng.next(512) };
        let region = borrow_region(&chunks, missing);
        for sky in [true, false] {
            assert_same(
                &light_chunk(&region, &t, sky),
                &unpruned_light_chunk(&region, &t, sky, &mut scratch),
                &format!("round {round}, missing {missing:#b}, sky {sky}"),
            );
        }
    }
}

/// One emitter of each strength at every column around the centre: the exact
/// distance at which its light stops mattering.
#[test]
fn every_emitter_distance_matches_the_whole_region_fill() {
    let t = tables();
    let mut scratch = LightScratch::new();
    for level in 1..=15usize {
        // Diagonals and rows through the centre's edge and corner.
        for (x, z) in (0..W).flat_map(|v| [(v, 16), (v, 24), (31, v), (v, v), (v, W - 1 - v)]) {
            let mut chunks: Vec<_> = (0..9)
                .map(|i| Chunk::with_layout(i % 3 - 1, i / 3 - 1, ColumnLayout::VANILLA))
                .collect();
            let state = (TYPES + level - 1) as u32;
            chunks[z / 16 * 3 + x / 16].set(x as i32 & 15, -60, z as i32 & 15, state);
            let region = borrow_region(&chunks, 0);
            assert_same(
                &light_chunk(&region, &t, false),
                &unpruned_light_chunk(&region, &t, false, &mut scratch),
                &format!("level {level} at {x}, {z}"),
            );
        }
    }
}

#[test]
#[ignore = "benchmark"]
fn benchmark_reach_pruning() {
    use std::{hint::black_box, time::Instant};
    let t = tables();
    let mut scratch = LightScratch::new();
    for (name, lamps, sky) in [
        ("overworld", 2, true),
        ("overworld, many lights", 40, true),
        ("no sky, many lights", 40, false),
    ] {
        let mut rng = Rng(77);
        let regions: Vec<_> = (0..8).map(|_| region_of(&mut rng, lamps)).collect();
        let (mut old, mut new) = (Vec::new(), Vec::new());
        for round in 0..41 {
            for which in [round % 2, 1 - round % 2] {
                let start = Instant::now();
                for chunks in &regions {
                    let region = black_box(borrow_region(chunks, 0));
                    if which == 0 {
                        black_box(unpruned_light_chunk(&region, &t, sky, &mut scratch));
                    } else {
                        black_box(light_chunk(&region, &t, sky));
                    }
                }
                let us = start.elapsed().as_secs_f64() * 1e6 / regions.len() as f64;
                if round > 0 {
                    [&mut old, &mut new][which].push(us);
                }
            }
        }
        old.sort_by(f64::total_cmp);
        new.sort_by(f64::total_cmp);
        let (a, b) = (old[old.len() / 2], new[new.len() / 2]);
        println!(
            "{name}: median {a:.0} -> {b:.0} us/chunk ({:.2}x); best {:.0} -> {:.0} ({:.2}x)",
            a / b,
            old[0],
            new[0],
            old[0] / new[0]
        );
    }
}

/// `light_chunk` before the pruning: the flood fill over the whole region.
fn unpruned_light_chunk(
    region: &[[Option<&Chunk>; 3]; 3],
    tables: &LightTables,
    sky_light: bool,
    scratch: &mut LightScratch,
) -> Vec<Light> {
    let sections = region[1][1].expect("centre chunk").sections.len();
    // Highest occupied section in the region bounds the work.
    let mut top_section = 0;
    for chunk in region.iter().flatten().flatten() {
        for (i, s) in chunk.sections.iter().enumerate().rev() {
            if !s.is_uniform(0) {
                top_section = top_section.max(i + 1);
                break;
            }
        }
    }
    // One extra section above the highest occupied one: block light rises
    // up to 14 blocks into it (sky light there is always 15).
    let h = ((top_section + 1) * 16).min(sections * 16);
    let total = W * W * h;

    scratch.states.clear();
    scratch.states.resize(total, 0);
    scratch.sky.clear();
    scratch.sky.resize(total, 0);
    scratch.block.clear();
    scratch.block.resize(total, 0);
    scratch.clear_queues();

    let states = &mut scratch.states[..total];
    let sky = &mut scratch.sky[..total];
    let block = &mut scratch.block[..total];
    let queue = &mut scratch.queue;
    let sky_queue = &mut scratch.sky_queue;
    let ids = &mut scratch.ids;

    for (dz, row) in region.iter().enumerate() {
        let z_base = dz * 16;
        for (dx, chunk) in row.iter().enumerate() {
            let Some(chunk) = chunk else { continue };
            let x_base = dx * 16;
            for (si, section) in chunk.sections.iter().enumerate().take(top_section) {
                if section.is_uniform(0) {
                    continue;
                }
                let y_base = si * 16;
                if section.blocks.bits() == 0 {
                    let id = section.get(0);
                    if id == 0 {
                        continue;
                    }
                    let info = tables.info[id as usize];
                    let packed = info as u16;
                    let emission = (info >> 16) as u8;
                    for ly in 0..16 {
                        let y_offset = (y_base + ly) * (W * W);
                        for lz in 0..16 {
                            let p_row = y_offset + (z_base + lz) * W + x_base;
                            states[p_row..p_row + 16].fill(packed);
                            if emission > 0 {
                                block[p_row..p_row + 16].fill(emission);
                                for lx in 0..16 {
                                    queue.push((p_row + lx) as u32);
                                }
                            }
                        }
                    }
                    continue;
                }
                section.unpack(ids);
                for ly in 0..16 {
                    let y = y_base + ly;
                    let y_offset = y * (W * W);
                    for lz in 0..16 {
                        let z = z_base + lz;
                        let p_row = y_offset + z * W + x_base;
                        let i_row = (ly << 8) | (lz << 4);
                        for lx in 0..16 {
                            let id = ids[i_row + lx];
                            if id == 0 {
                                continue;
                            }
                            let p = p_row + lx;
                            let info = tables.info[id as usize];
                            states[p] = info as u16;
                            let emission = info >> 16;
                            if emission > 0 {
                                block[p] = emission as u8;
                                queue.push(p as u32);
                            }
                        }
                    }
                }
            }
        }
    }

    // Columns of missing neighbour chunks neither hold nor pass light.
    scratch.present.resize(W * W, false);
    for z in 0..W {
        for x in 0..W {
            scratch.present[z * W + x] = region[z / 16][x / 16].is_some();
        }
    }
    let present = &scratch.present[..W * W];

    scratch.lowest.resize(W * W, h as i32);
    let lowest = &mut scratch.lowest[..W * W];

    for z in 0..W {
        for x in 0..W {
            let col = z * W + x;
            if !present[col] || !sky_light {
                lowest[col] = h as i32;
                continue;
            }
            // The top layer (above the occupied range) is always open sky.
            let mut y = h as i32 - 1;
            let mut p = (h - 1) * (W * W) + col;
            sky[p] = 15;
            while y > 0 {
                let next_p = p - (W * W);
                if tables.packed_edge_occluded(states[p], states[next_p]) {
                    break;
                }
                y -= 1;
                p = next_p;
                sky[p] = 15;
            }
            lowest[col] = y;
        }
    }

    if sky_light {
        for z in 0..W {
            for x in 0..W {
                let col = z * W + x;
                if !present[col] {
                    continue;
                }
                let own = lowest[col];
                let mut deepest = own;
                for (nx, nz) in [
                    (x.wrapping_sub(1), z),
                    (x + 1, z),
                    (x, z.wrapping_sub(1)),
                    (x, z + 1),
                ] {
                    if nx < W && nz < W && present[nz * W + nx] {
                        deepest = deepest.max(lowest[nz * W + nx]);
                    }
                }
                // Seed propagation from the source cells that border darker cells.
                let from = own.max(0) as usize;
                let to = (deepest as usize).min(h.saturating_sub(1));
                if from <= to {
                    let mut p = from * (W * W) + col;
                    for _ in from..=to {
                        if sky[p] == 15 {
                            sky_queue.push(p as u32);
                        }
                        p += W * W;
                    }
                }
            }
        }
    }

    let block_masks = &tables.block_masks;
    let types = tables.types;

    let spread = |light: &mut [u8], queue: &mut Vec<u32>| {
        let mut head = 0;
        while head < queue.len() {
            let p = queue[head] as usize;
            head += 1;
            let level = light[p];
            if level <= 1 {
                continue;
            }
            let min_threshold = level - 1;
            let y = p / (W * W);
            let col = p % (W * W);
            let z = col / W;
            let x = col % W;
            let from = states[p];
            let from_row = (from >> 4) as usize * types;

            // Neighbours by linear offset; `present` only depends on the
            // column, and the axis bounds rule out wrapping.
            macro_rules! step_neighbour {
                ($d:expr, $q:expr) => {{
                    let q = $q;
                    if light[q] < min_threshold {
                        let to = states[q];
                        let damp = (to & 0xF).max(1) as u8;
                        if level > light[q] + damp {
                            if block_masks[from_row + (to >> 4) as usize] & (1 << $d) == 0 {
                                light[q] = level - damp;
                                queue.push(q as u32);
                            }
                        }
                    }
                }};
            }
            if y > 0 {
                step_neighbour!(0, p - W * W);
            }
            if y + 1 < h {
                step_neighbour!(1, p + W * W);
            }
            if z > 0 && present[col - W] {
                step_neighbour!(2, p - W);
            }
            if z + 1 < W && present[col + W] {
                step_neighbour!(3, p + W);
            }
            if x > 0 && present[col - 1] {
                step_neighbour!(4, p - 1);
            }
            if x + 1 < W && present[col + 1] {
                step_neighbour!(5, p + 1);
            }
        }
    };
    spread(sky, sky_queue);
    spread(block, queue);
    let result = pack_lighting(sections, h, sky, block, sky_light);
    scratch.clear_queues();
    result
}
