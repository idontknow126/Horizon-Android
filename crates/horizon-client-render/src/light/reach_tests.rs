//! `light_chunk` skips light that cannot reach the centre chunk. These tests
//! hold it to the flood fill over the whole region it replaced.
use super::*;

/// The width of the whole 3x3 region the old code worked on.
const W: usize = 48;

const TYPES: usize = 8;
/// States after the basic types and the 15 emitters, all different ids.
const MANY: usize = 400;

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
    // Enough more states for a section to need the global palette.
    for i in 0..MANY {
        let emission = if i % 40 == 0 { (i / 40 + 3) as u8 } else { 0 };
        let faces = cells[i % TYPES].faces;
        cells.push(cell([0, 0, 1, 15][i % 4], emission, faces));
    }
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
fn terrain(rng: &mut Rng, cx: i32, cz: i32, lamps: usize, raise: i32) -> Chunk {
    let mut c = Chunk::with_layout(cx, cz, ColumnLayout::VANILLA);
    let base = rng.next(40) as i32 - 50 + raise;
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
        .map(|i| terrain(rng, i % 3 - 1, i / 3 - 1, lamps, 0))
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
    let mut scratch = OldScratch::new();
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
    let mut scratch = OldScratch::new();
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

/// `light_chunk` against both older versions of it.
fn assert_all_same(chunks: &[Chunk], missing: usize, t: &LightTables, what: &str) {
    let mut scratch = OldScratch::new();
    let region = borrow_region(chunks, missing);
    for sky in [true, false] {
        let what = format!("{what}, missing {missing:#b}, sky {sky}");
        let new = light_chunk(&region, t, sky);
        let whole = unpruned_light_chunk(&region, t, sky, &mut scratch);
        let pruned = pruned_light_chunk(&region, t, sky, &mut scratch);
        assert_same(&new, &whole, &what);
        assert_same(&new, &pruned, &what);
    }
}

/// Random blocks at every density in columns from one section to the vanilla
/// height: open and closed tops and bottoms, single-state sections, list
/// palettes with states no block uses any more, and the global palette. One
/// thread lights them all, so what one leaves in the scratch meets the next.
#[test]
fn random_columns_of_every_height_match_the_whole_region_fill() {
    let t = tables();
    let mut rng = Rng(0xC01_u64);
    let states = TYPES + 15 + MANY;
    let mut global = 0;
    for round in 0..90 {
        let height = [16, 32, 48, 128, 384][round % 5];
        let layout = ColumnLayout::new(-64, height).unwrap();
        let sections = height as usize / 16;
        let chunks: Vec<Chunk> = (0..9)
            .map(|i| {
                let mut c = Chunk::with_layout(i % 3 - 1, i / 3 - 1, layout);
                for s in 0..sections {
                    let low = -64 + s as i32 * 16;
                    let mut fill = |blocks: usize, pick: &mut dyn FnMut(&mut Rng) -> u32| {
                        for _ in 0..blocks {
                            let state = pick(&mut rng);
                            let i = rng.next(4096) as i32;
                            c.set(i & 15, low + (i >> 8), i >> 4 & 15, state);
                        }
                    };
                    let kind = fill_kind(round, s, i as usize);
                    match kind {
                        0 => {}
                        1 => fill(40, &mut |rng| rng.next(TYPES + 15) as u32),
                        2 => fill(900, &mut |rng| rng.next(TYPES) as u32),
                        3 => fill(6000, &mut |rng| rng.next(states) as u32),
                        // One state throughout: solid, dimming or glowing.
                        4 | 5 => {
                            let state = [1, 2, 3, 7, 12, 22][(round + s + i as usize) % 6];
                            for i in 0..4096 {
                                c.set(i & 15, low + (i >> 8), i >> 4 & 15, state);
                            }
                            if kind == 4 {
                                Arc::make_mut(&mut c.sections[s]).compact();
                            }
                        }
                        // A palette entry past the tables that no block uses.
                        _ => {
                            fill(200, &mut |rng| rng.next(TYPES + 15) as u32);
                            c.set(3, low + 3, 3, 20_000);
                            c.set(3, low + 3, 3, 0);
                        }
                    }
                    global += usize::from(c.sections[s].blocks.is_global());
                }
                c
            })
            .collect();
        let missing = if round % 3 == 0 { 0 } else { rng.next(512) };
        assert_all_same(
            &chunks,
            missing,
            &t,
            &format!("round {round}, height {height}"),
        );
    }
    assert!(global > 0, "no section used the global palette");
}

/// What a section of the random columns holds; more air towards the top.
fn fill_kind(round: usize, section: usize, chunk: usize) -> usize {
    let mix = (round * 31 + section * 17 + chunk * 7) ^ (round * section);
    if section > 6 && !round.is_multiple_of(4) {
        0
    } else {
        mix % 7
    }
}

/// Each neighbour missing or not, all 256 ways.
#[test]
fn every_set_of_missing_neighbours_matches_the_whole_region_fill() {
    let t = tables();
    let mut rng = Rng(0x9_1515);
    let chunks = region_of(&mut rng, 20);
    for missing in (0..512).filter(|missing| missing >> 4 & 1 == 0) {
        assert_all_same(&chunks, missing, &t, "one region");
    }
}

/// `apply_relighting` as it was, comparing cell by cell.
fn apply_relighting_by_cell(chunk: &mut Chunk, lights: Vec<Light>, changed: &mut LightChanges) {
    changed.keyed(chunk.layout());
    for (sy, (section, light)) in chunk.sections.iter_mut().zip(lights).enumerate() {
        let old = &section.light;
        if let (Light::Uniform(a), Light::Uniform(b)) = (old, &light)
            && a == b
        {
            continue;
        }
        let mut classes = 0;
        for i in 0..4096 {
            if old.get(i) != light.get(i) {
                let (x, y, z) = (i as i32 & 15, (i >> 8) as i32, (i >> 4) as i32 & 15);
                classes |= 1 << LightChanges::class(x, y, z);
            }
        }
        if classes != 0 {
            changed.add((chunk.x, sy as i32, chunk.z), classes);
            Arc::make_mut(section).light = light;
        }
    }
}

fn assert_relights_same(chunk: &Chunk, lights: &[Light], what: &str) {
    let (mut old, mut new) = (chunk.clone(), chunk.clone());
    let (mut old_changes, mut new_changes) = (LightChanges::default(), LightChanges::default());
    apply_relighting_by_cell(&mut old, lights.to_vec(), &mut old_changes);
    apply_relighting(&mut new, lights.to_vec(), &mut new_changes);
    assert_eq!(new_changes, old_changes, "{what}");
    let light = |c: &Chunk| {
        c.sections
            .iter()
            .map(|s| s.light.clone())
            .collect::<Vec<_>>()
    };
    assert_same(&light(&new), &light(&old), what);
    for (s, before) in chunk.sections.iter().enumerate() {
        assert_eq!(
            Arc::ptr_eq(before, &new.sections[s]),
            Arc::ptr_eq(before, &old.sections[s]),
            "{what}, section {s}: written"
        );
    }
}

#[test]
fn relighting_by_rows_reports_what_the_cell_scan_did() {
    let layout = ColumnLayout::new(-64, 32).unwrap();
    // Every single cell, either way round and against both storage forms.
    for i in 0..4096 {
        let mut one = Box::new([0x37u8; 4096]);
        one[i] ^= 1 << (i % 8);
        for same in [Light::Uniform(0x37), Light::Full(Box::new([0x37; 4096]))] {
            let one = Light::Full(one.clone());
            for (before, after) in [(&same, &one), (&one, &same)] {
                let mut chunk = Chunk::with_layout(3, -2, layout);
                Arc::make_mut(&mut chunk.sections[1]).light = before.clone();
                let lights = [Light::Uniform(0xF0), after.clone()];
                assert_relights_same(&chunk, &lights, &format!("cell {i}"));
            }
        }
    }
    let mut rng = Rng(0xD1FF);
    for round in 0..400 {
        let mut chunk = Chunk::with_layout(-1, 5, layout);
        let mut lights = Vec::new();
        for section in &mut chunk.sections {
            let level = [0x00, 0xF0, 0x37][rng.next(3)];
            let mut before = Box::new([level; 4096]);
            for _ in 0..[0, 1, 300][rng.next(3)] {
                before[rng.next(4096)] = rng.next(256) as u8;
            }
            let mut after = before.clone();
            for _ in 0..[0, 0, 1, 5, 2000][rng.next(5)] {
                after[rng.next(4096)] = rng.next(256) as u8;
            }
            // The same light may be stored either way.
            let mut store = |light: Box<[u8; 4096]>| {
                if light.iter().all(|v| *v == light[0]) && rng.next(2) == 0 {
                    Light::Uniform(light[0])
                } else {
                    Light::Full(light)
                }
            };
            Arc::make_mut(section).light = store(before);
            lights.push(store(after));
        }
        assert_relights_same(&chunk, &lights, &format!("round {round}"));
    }
}

/// Medians of alternating rounds, `old` against `new`.
fn compare(name: &str, per_round: usize, run: [&mut dyn FnMut(); 2]) {
    let mut times = [Vec::new(), Vec::new()];
    for round in 0..61 {
        for which in [round % 2, 1 - round % 2] {
            let start = std::time::Instant::now();
            run[which]();
            if round > 0 {
                times[which].push(start.elapsed().as_secs_f64() * 1e6 / per_round as f64);
            }
        }
    }
    times.iter_mut().for_each(|t| t.sort_by(f64::total_cmp));
    let [a, b] = [&times[0], &times[1]].map(|t| (t[t.len() / 2], t[0]));
    println!(
        "{name}: median {:.1} -> {:.1} us ({:.2}x); best {:.1} -> {:.1} ({:.2}x)",
        a.0,
        b.0,
        a.0 / b.0,
        a.1,
        b.1,
        a.1 / b.1
    );
}

#[test]
#[ignore = "benchmark"]
fn benchmark_narrow_region() {
    use std::hint::black_box;
    let t = tables();
    let mut scratch = OldScratch::new();
    for (name, lamps, raise, sky) in [
        ("low ground", 2, 0, true),
        ("ground near y 64", 2, 105, true),
        ("ground near y 64, no lights", 0, 105, true),
        ("ground near y 64, many lights", 40, 105, true),
        ("no sky, many lights", 40, 60, false),
    ] {
        let mut rng = Rng(77);
        let regions: Vec<Vec<Chunk>> = (0..8)
            .map(|_| {
                (0..9)
                    .map(|i| terrain(&mut rng, i % 3 - 1, i / 3 - 1, lamps, raise))
                    .collect()
            })
            .collect();
        compare(
            name,
            regions.len(),
            [
                &mut || {
                    for chunks in &regions {
                        let region = black_box(borrow_region(chunks, 0));
                        black_box(pruned_light_chunk(&region, &t, sky, &mut scratch));
                    }
                },
                &mut || {
                    for chunks in &regions {
                        let region = black_box(borrow_region(chunks, 0));
                        black_box(light_chunk(&region, &t, sky));
                    }
                },
            ],
        );
    }
}

#[test]
#[ignore = "benchmark"]
fn benchmark_apply_relighting() {
    use std::hint::black_box;
    let t = tables();
    let mut rng = Rng(78);
    let chunks: Vec<Chunk> = (0..9)
        .map(|i| terrain(&mut rng, i % 3 - 1, i / 3 - 1, 10, 105))
        .collect();
    let whole = light_chunk(&borrow_region(&chunks, 0), &t, true);
    let partial = light_chunk(&borrow_region(&chunks, 0b1), &t, true);
    let fresh = chunks[4].clone();
    let mut lit = fresh.clone();
    apply_lighting(&mut lit, whole.clone());
    // First lighting, the same light again, and after a neighbour loaded.
    for (name, chunk, lights) in [
        ("first light", &fresh, &whole),
        ("unchanged", &lit, &whole),
        ("neighbour loaded", &lit, &partial),
    ] {
        let jobs = || -> Vec<_> { (0..10).map(|_| (chunk.clone(), lights.clone())).collect() };
        // Cloning the input is outside the timing: take prepared jobs.
        let mut ready: [Vec<_>; 2] = std::array::from_fn(|_| (0..61).map(|_| jobs()).collect());
        let [old, new] = &mut ready;
        compare(
            name,
            10,
            [
                &mut || {
                    for (chunk, lights) in old.last_mut().unwrap() {
                        let mut changed = LightChanges::default();
                        let lights = std::mem::take(lights);
                        apply_relighting_by_cell(chunk, lights, &mut changed);
                        black_box(changed);
                    }
                    std::mem::forget(old.pop());
                },
                &mut || {
                    for (chunk, lights) in new.last_mut().unwrap() {
                        let mut changed = LightChanges::default();
                        let lights = std::mem::take(lights);
                        apply_relighting(chunk, lights, &mut changed);
                        black_box(changed);
                    }
                    std::mem::forget(new.pop());
                },
            ],
        );
    }
}

#[test]
#[ignore = "benchmark"]
fn benchmark_reach_pruning() {
    use std::{hint::black_box, time::Instant};
    let t = tables();
    let mut scratch = OldScratch::new();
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
    scratch: &mut OldScratch,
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
    let result = old_pack_lighting(sections, h, sky, block, sky_light);
    scratch.clear_queues();
    result
}

/// Per column of the region, the highest level that can no longer matter: its
/// horizontal distance in blocks from the centre chunk, and at least 1 (level 1
/// lights nothing further). Each step costs one level or more, so a cell at or
/// below this cannot brighten any centre cell and is not propagated. Every cell
/// of a path that does light the centre is above it, so the centre's fixed
/// point is unchanged; only the discarded border differs.
static SPENT: [u8; W * W] = {
    const fn outside(v: usize) -> usize {
        if v < 16 {
            16 - v
        } else {
            v.saturating_sub(31)
        }
    }
    let mut table = [1; W * W];
    let mut col = 0;
    while col < W * W {
        let distance = outside(col % W) + outside(col / W);
        if distance > 1 {
            table[col] = distance as u8;
        }
        col += 1;
    }
    table
};

/// The chunk-local x range of region row `z` whose light can reach the centre
/// (`SPENT < 15`), for the chunk starting at `x_base`.
fn reachable_x(x_base: usize, z: usize) -> Range<usize> {
    let near = |lx: &usize| SPENT[z * W + x_base + lx] < 15;
    let start = (0..16).find(near).unwrap_or(16);
    let end = (start..16).rfind(near).map_or(start, |lx| lx + 1);
    start..end
}

struct OldScratch {
    states: Vec<u16>,
    sky: Vec<u8>,
    block: Vec<u8>,
    queue: Vec<u32>,
    sky_queue: Vec<u32>,
    present: Vec<bool>,
    lowest: Vec<i32>,
    ids: Box<[u32; 4096]>,
}

impl OldScratch {
    fn new() -> Self {
        Self {
            states: Vec::new(),
            sky: Vec::new(),
            block: Vec::new(),
            queue: Vec::new(),
            sky_queue: Vec::new(),
            present: vec![false; W * W],
            lowest: vec![0; W * W],
            ids: Box::new([0u32; 4096]),
        }
    }

    /// Clear queues and shrink them if capacity exceeds the retention cap.
    fn clear_queues(&mut self) {
        const MAX_QUEUE_CAPACITY: usize = 65_536;
        self.queue.clear();
        if self.queue.capacity() > MAX_QUEUE_CAPACITY {
            self.queue.shrink_to(MAX_QUEUE_CAPACITY);
        }
        self.sky_queue.clear();
        if self.sky_queue.capacity() > MAX_QUEUE_CAPACITY {
            self.sky_queue.shrink_to(MAX_QUEUE_CAPACITY);
        }
    }
}

/// `light_chunk` on the full 48-wide region, before it was narrowed.
fn pruned_light_chunk(
    region: &[[Option<&Chunk>; 3]; 3],
    tables: &LightTables,
    sky_light: bool,
    scratch: &mut OldScratch,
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
            let reachable: [Range<usize>; 16] =
                std::array::from_fn(|lz| reachable_x(x_base, z_base + lz));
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
                            let row = (z_base + lz) * W + x_base;
                            let p_row = y_offset + row;
                            let near = &reachable[lz];
                            states[p_row + near.start..p_row + near.end].fill(packed);
                            if emission > 0 {
                                block[p_row + near.start..p_row + near.end].fill(emission);
                                for lx in near.clone() {
                                    if emission > SPENT[row + lx] {
                                        queue.push((p_row + lx) as u32);
                                    }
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
                        let row = z * W + x_base;
                        let p_row = y_offset + row;
                        let i_row = (ly << 8) | (lz << 4);
                        for lx in reachable[lz].clone() {
                            let id = ids[i_row + lx];
                            if id == 0 {
                                continue;
                            }
                            let p = p_row + lx;
                            let info = tables.info[id as usize];
                            states[p] = info as u16;
                            let emission = (info >> 16) as u8;
                            if emission > 0 {
                                block[p] = emission;
                                if emission > SPENT[row + lx] {
                                    queue.push(p as u32);
                                }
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
            if SPENT[col] >= 15 {
                // Not even full sky light gets from here to the centre; 0
                // keeps the column out of its neighbours' `deepest`.
                lowest[col] = 0;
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
                if !present[col] || SPENT[col] >= 15 {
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
                ($d:expr, $q:expr, $col:expr) => {{
                    let q = $q;
                    if light[q] < min_threshold {
                        let to = states[q];
                        let damp = (to & 0xF).max(1) as u8;
                        if level > light[q] + damp {
                            if block_masks[from_row + (to >> 4) as usize] & (1 << $d) == 0 {
                                let next = level - damp;
                                light[q] = next;
                                if next > SPENT[$col] {
                                    queue.push(q as u32);
                                }
                            }
                        }
                    }
                }};
            }
            if y > 0 {
                step_neighbour!(0, p - W * W, col);
            }
            if y + 1 < h {
                step_neighbour!(1, p + W * W, col);
            }
            if z > 0 && present[col - W] {
                step_neighbour!(2, p - W, col - W);
            }
            if z + 1 < W && present[col + W] {
                step_neighbour!(3, p + W, col + W);
            }
            if x > 0 && present[col - 1] {
                step_neighbour!(4, p - 1, col - 1);
            }
            if x + 1 < W && present[col + 1] {
                step_neighbour!(5, p + 1, col + 1);
            }
        }
    };
    spread(sky, sky_queue);
    spread(block, queue);
    let result = old_pack_lighting(sections, h, sky, block, sky_light);
    scratch.clear_queues();
    result
}

/// Extract just the centre column's light (`sections` of it); never copy
/// worker snapshot sections.
fn old_pack_lighting(
    sections: usize,
    h: usize,
    sky: &[u8],
    block: &[u8],
    sky_light: bool,
) -> Vec<Light> {
    let open = if sky_light { 0xF0 } else { 0x00 };
    (0..sections)
        .map(|si| {
            if si * 16 >= h {
                return Light::Uniform(open);
            }
            let mut data = [open; 4096];
            for ly in 0..16 {
                let y = si * 16 + ly;
                if y >= h {
                    continue;
                }
                let y_offset = y * (W * W);
                for lz in 0..16 {
                    let p_row = y_offset + (16 + lz) * W + 16;
                    let out_row = (ly << 8) | (lz << 4);
                    for lx in 0..16 {
                        let p = p_row + lx;
                        data[out_row + lx] = sky[p] << 4 | block[p];
                    }
                }
            }
            let first = data[0];
            if data.iter().all(|&v| v == first) {
                Light::Uniform(first)
            } else {
                Light::Full(Box::new(data))
            }
        })
        .collect()
}
