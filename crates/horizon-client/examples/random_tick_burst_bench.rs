//! Counted-alloc burst profile of the masked random-tick path (OD-4 wave 4,
//! Tier 3 measure-only; the gate for a conditional mask-prefetch PR).
//!
//! Teleport-into-fresh-chunks scenario: `N` chunks enter the simulation
//! distance at once, so every ticking section of every chunk builds its
//! [`RandomTickMask`] inside one tick's `random_ticks` span, through the
//! production build path (`RandomTickSections::masked`, whose
//! `get_or_insert_with` runs `RandomTickMask::of` over 4,096 states).
//!
//! What is real here: the section-list refresh (`PalettedContainer::has`
//! palette scan), the mask build (`RandomTickMask::of`), the mask consumers
//! (`may_tick`), the RNG draws (`Ticks::block_random_pos`), the revision-gated
//! re-read shape of `Game::tick_blocks` (game.rs:4559-4581), and the
//! `spans::time("random_ticks")` accounting. What is not: `Behaviours` needs
//! prepared vanilla resources (absent on this host), so a ticked position's
//! block behaviour is reduced to the level's block read (counted), and the
//! precipitation draw does the RNG draws without a weather lookup. Both
//! omissions shrink the draw-phase share of the span, which biases the
//! mask-build share UP, not down; the memo states this.
//!
//! cargo run --release -p horizon-client --example random_tick_burst_bench -- [chunks-per-side]
use horizon_client::mod_api::RandomSource;
use horizon_client::{
    blocks::{BlockFacts, Fluid, RenderShape, Sounds, StateFacts},
    chunk::{Chunk, ColumnLayout, Section},
    random_tick_sections::RandomTickSections,
    spans,
};
use horizon_core::{position::BlockPos, random::LegacyRandom};
use horizon_world::{
    level::{GameRules, LevelAccess, LevelEvent, RandomTickMask, Ticks},
    registry::BlockStateId,
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    time::Instant,
};

struct CountingAllocator;
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static ALLOCATED_BYTES: AtomicUsize = AtomicUsize::new(0);
// The same counts split by thread: true on the benchmark's main thread (the
// tick thread), false on every spawned thread (the prefetch's helpers), so
// the mask-build work that moved off the tick thread is visible as the gap
// between the two counters. Read inside the allocator: `alloc` cannot call
// a helper (the thread-local's own init would allocate, recursing).
static TICK_ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static TICK_ALLOCATED_BYTES: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static TICK_THREAD: Cell<bool> = const { Cell::new(false) };
}
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let tick = TICK_THREAD.get();
        ALLOCATIONS.fetch_add(1, Relaxed);
        ALLOCATED_BYTES.fetch_add(layout.size(), Relaxed);
        if tick {
            TICK_ALLOCATIONS.fetch_add(1, Relaxed);
            TICK_ALLOCATED_BYTES.fetch_add(layout.size(), Relaxed);
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        ALLOCATED_BYTES.fetch_sub(layout.size(), Relaxed);
        if TICK_THREAD.get() {
            TICK_ALLOCATED_BYTES.fetch_sub(layout.size(), Relaxed);
        }
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Relaxed);
        ALLOCATED_BYTES.fetch_sub(layout.size(), Relaxed);
        ALLOCATED_BYTES.fetch_add(new_size, Relaxed);
        if TICK_THREAD.get() {
            TICK_ALLOCATIONS.fetch_add(1, Relaxed);
            TICK_ALLOCATED_BYTES.fetch_sub(layout.size(), Relaxed);
            TICK_ALLOCATED_BYTES.fetch_add(new_size, Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}
#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn snapshot() -> (usize, usize) {
    (ALLOCATIONS.load(Relaxed), ALLOCATED_BYTES.load(Relaxed))
}
/// The tick thread's own allocation counts (helpers excluded).
fn tick_snapshot() -> (usize, usize) {
    (
        TICK_ALLOCATIONS.load(Relaxed),
        TICK_ALLOCATED_BYTES.load(Relaxed),
    )
}

// Synthetic facts: the shapes `masked` and `random_tick_candidate` read.
// States: 0 air, 1 stone, 2 grass_block (random ticks), 3 dirt, 4 gold_ore,
// 5 lava (fluid), 6 oak_leaves (random ticks). Section densities are set in
// `fill_section`.
fn synthetic_facts() -> BlockFacts {
    let sound = |s: &str| Sounds {
        volume: 1.0,
        pitch: 1.0,
        break_sound: s.into(),
        step: s.into(),
        place: s.into(),
        hit: s.into(),
        fall: s.into(),
    };
    let base = StateFacts {
        name: "synthetic".into(),
        emission: 0,
        dampening: 0,
        skylight_down: true,
        shape_occlusion: true,
        can_occlude: true,
        solid_render: true,
        hardness: 1.5,
        requires_tool: false,
        replaceable: false,
        random_ticks: false,
        block_entity: false,
        render_shape: RenderShape::Model,
        full_collision: true,
        friction: 0.6,
        explosion_resistance: 6.0,
        item: "synthetic".into(),
        sounds: sound("stone"),
        fluid: Fluid::None,
        fluid_level: 0,
        fluid_falling: false,
        waterlogged: false,
        random_offset: false,
        outline_offset: false,
        legacy_solid: true,
        sturdy_full: 0,
        classes: ["SyntheticBlock".into()].into(),
        outline: Arc::new([]),
        outline_edges: Arc::new([]),
        map_color: 0,
    };
    let mut states = vec![base; 7];
    states[0].name = "minecraft:air".into();
    states[0].full_collision = false;
    states[1].name = "minecraft:stone".into();
    states[2].name = "minecraft:grass_block".into();
    states[2].random_ticks = true;
    states[3].name = "minecraft:dirt".into();
    states[4].name = "minecraft:gold_ore".into();
    states[5].name = "minecraft:lava".into();
    states[5].fluid = Fluid::Lava;
    states[5].fluid_level = 8;
    states[6].name = "minecraft:oak_leaves".into();
    states[6].random_ticks = true;
    BlockFacts {
        states,
        air: BlockStateId(0),
    }
}

/// `Behaviours::random_tick_candidate` on the synthetic facts.
fn candidate(id: u32, facts: &BlockFacts) -> bool {
    let facts = facts.get(BlockStateId(id));
    facts.random_ticks || facts.fluid == Fluid::Lava
}

const MIN_Y: i32 = -64;
const LAYOUT_HEIGHT: i32 = 384; // 24 sections, vanilla overworld shape
const SURFACE_SECTION: usize = 8; // y = 64

/// Fill one 4,096-state section with a deterministic terrain profile.
fn fill_section(profile: &str, seed: u64, out: &mut [u32; 4096]) {
    let mut random = LegacyRandom::new(seed as i64);
    match profile {
        // Below the surface: stone with sparse ore; some sections hold lava
        // pockets, which make the section tick through the fluid candidate.
        "underground" => {
            out.fill(1);
            for v in out.iter_mut() {
                if random.next_int_bound(1000).unwrap_or(1) == 0 {
                    *v = 4;
                }
            }
        }
        "lava" => {
            out.fill(1);
            for v in out.iter_mut() {
                if random.next_int_bound(200).unwrap_or(1) == 0 {
                    *v = 5;
                }
            }
        }
        // The surface section: grass over dirt over stone. Grass ticks.
        "surface" => {
            for (i, v) in out.iter_mut().enumerate() {
                let y = i >> 8;
                *v = match y {
                    15 => 2,
                    13..=14 => 3,
                    _ => {
                        if random.next_int_bound(50).unwrap_or(1) == 0 {
                            4
                        } else {
                            1
                        }
                    }
                };
            }
        }
        // Air: uniform, never ticks.
        "air" => out.fill(0),
        _ => unreachable!("unknown profile"),
    }
}

/// Which sections of a fresh chunk tick (the shape `refresh` computes).
fn ticking_sections(chunk: &Chunk, facts: &BlockFacts) -> Vec<usize> {
    chunk
        .sections
        .iter()
        .enumerate()
        .filter(|(_, s)| s.blocks.has(&mut |id| candidate(id, facts)))
        .map(|(i, _)| i)
        .collect()
}

fn build_world(side: usize, facts: &BlockFacts) -> (HashMap<(i32, i32), Arc<Chunk>>, usize) {
    let layout = ColumnLayout::new(MIN_Y, LAYOUT_HEIGHT).expect("a vanilla overworld layout");
    let mut chunks = HashMap::with_capacity(side * side);
    let mut ticking = 0;
    let mut seed = 0x5eed_cafe_f00d_u64;
    for x in 0..side as i32 {
        for z in 0..side as i32 {
            let mut chunk = Arc::new(Chunk::with_layout(x, z, layout));
            let inner = Arc::make_mut(&mut chunk);
            for section in 0..inner.sections.len() {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let profile = if section < SURFACE_SECTION {
                    // Roughly one underground section in six holds lava.
                    if seed.is_multiple_of(6) {
                        "lava"
                    } else {
                        "underground"
                    }
                } else if section == SURFACE_SECTION {
                    "surface"
                } else {
                    "air"
                };
                if profile != "air" {
                    let mut values = [0u32; 4096];
                    fill_section(profile, seed, &mut values);
                    Arc::make_mut(&mut inner.sections[section]).blocks =
                        Section::from_blocks(&values);
                }
            }
            ticking += ticking_sections(&chunk, facts).len();
            chunks.insert((x, z), chunk);
        }
    }
    (chunks, ticking)
}

/// The bench's `LevelAccess`: the level reads and rules the draw loop uses.
struct Level<'a> {
    chunks: HashMap<(i32, i32), Arc<Chunk>>,
    random: LegacyRandom,
    game_rules: GameRules,
    reads: std::cell::Cell<u64>,
    ticked: std::cell::Cell<u64>,
    facts: &'a BlockFacts,
}

impl Level<'_> {
    /// The `random_ticks` span of one chunk inside `tick_blocks`: the
    /// revision-gated `masked` read of game.rs:4559-4581 driving the draw loop
    /// of level/tick.rs:1777-1816. A ticked position runs the level's block
    /// read and is counted; its block behaviour needs `Behaviours`
    /// (unavailable on this host) and does not run.
    fn random_ticks_chunk(
        &mut self,
        x: i32,
        z: i32,
        ticks: &mut Ticks,
        cache: &mut RandomTickSections,
        scratch: &mut Vec<(i32, Arc<RandomTickMask>)>,
        read: &mut Option<u64>,
    ) {
        // Precipitation draws: the RNG part of tick.rs:1781-1788.
        let speed = self.game_rules.random_tick_speed;
        let (min_x, min_z) = (x * 16, z * 16);
        for _ in 0..speed {
            if self.random.next_int_bound(48).unwrap_or(1) == 0 {
                let _ = ticks.block_random_pos(min_x, 0, min_z, 15);
            }
        }
        let chunk = self.chunks.get(&(x, z)).cloned();
        let mut from = MIN_Y;
        while let Some((min_y, mut mask)) = self
            .next_ticking(x, z, chunk.as_ref(), cache, scratch, read, from)
            .filter(|&(y, _)| y < MIN_Y + LAYOUT_HEIGHT)
        {
            for _ in 0..speed {
                let pos = ticks.block_random_pos(min_x, min_y, min_z, 15);
                if mask.as_ref().is_none_or(|m| m.may_tick(pos)) {
                    // The level read a real random tick performs; the block's
                    // behaviour does not run (no Behaviours on this host).
                    let _ = self.block_state(pos);
                    self.ticked.set(self.ticked.get() + 1);
                    mask = self
                        .next_ticking(x, z, chunk.as_ref(), cache, scratch, read, min_y)
                        .filter(|&(y, _)| y == min_y)
                        .and_then(|(_, m)| m);
                }
            }
            from = min_y + 16;
        }
    }

    /// game.rs:4561-4575: the revision gate around `RandomTickSections::masked`.
    fn next_ticking(
        &mut self,
        x: i32,
        z: i32,
        chunk: Option<&Arc<Chunk>>,
        cache: &mut RandomTickSections,
        scratch: &mut Vec<(i32, Arc<RandomTickMask>)>,
        read: &mut Option<u64>,
        from: i32,
    ) -> Option<(i32, Option<Arc<RandomTickMask>>)> {
        let revision = 0u64; // no mid-tick edits in the profiled scenarios
        if *read != Some(revision) {
            *read = Some(revision);
            scratch.clear();
            if let Some(chunk) = chunk {
                let facts = self.facts;
                cache.masked((x, z), chunk, facts, |id| candidate(id, facts), scratch);
            }
        }
        scratch
            .iter()
            .find(|(y, _)| *y >= from)
            .map(|(y, mask)| (*y, Some(mask.clone())))
    }
}

impl LevelAccess for Level<'_> {
    fn block_state(&self, pos: BlockPos) -> BlockStateId {
        self.reads.set(self.reads.get() + 1);
        self.chunks
            .get(&(pos.x >> 4, pos.z >> 4))
            .map_or(BlockStateId(0), |c| {
                BlockStateId(c.block(pos.x, pos.y, pos.z).0)
            })
    }
    fn set_raw(&mut self, _: BlockPos, _: BlockStateId) -> Option<BlockStateId> {
        None
    }
    fn is_loaded(&self, _: BlockPos) -> bool {
        true
    }
    fn random(&mut self) -> &mut LegacyRandom {
        &mut self.random
    }
    fn game_time(&self) -> i64 {
        0
    }
    fn game_rules(&self) -> GameRules {
        self.game_rules
    }
    fn emit(&mut self, _: LevelEvent) {}
}

fn main() {
    TICK_THREAD.set(true);
    let side: usize = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(17); // 17 x 17 = 289 chunks, a vanilla-shaped simulation volume
    let facts = synthetic_facts();
    let (chunks, ticking_sections) = build_world(side, &facts);
    let ticking: Vec<(i32, i32)> = chunks.keys().copied().collect();
    let sections_per_chunk = ticking_sections as f64 / chunks.len() as f64;
    println!(
        "world chunks={} ticking_sections={ticking_sections} sections_per_chunk={sections_per_chunk:.2}",
        chunks.len()
    );

    let mut level = Level {
        chunks,
        random: LegacyRandom::new(42),
        game_rules: GameRules::default(), // random_tick_speed = 3
        reads: Default::default(),
        ticked: Default::default(),
        facts: &facts,
    };
    let mut ticks = Ticks::new(0);

    // A. Mask-build cost on the real path, per section profile: the first
    // `masked` over a fresh chunk builds every ticking section's mask.
    for (name, key) in [("surface", (0, 0)), ("lava_pocket", (1, 0))] {
        let chunk = level.chunks.get(&key).expect("chunk").clone();
        let mut cache = RandomTickSections::default();
        let mut out = Vec::new();
        let (a0, b0) = snapshot();
        let start = Instant::now();
        cache.masked(key, &chunk, &facts, |id| candidate(id, &facts), &mut out);
        let cold = start.elapsed();
        let (a1, b1) = snapshot();
        let built = out.len();
        println!(
            "mask_build_cold profile={name} key={key:?} sections_built={built} ns={} \
             ns_per_mask={} allocs={} bytes={} bytes_per_mask={}",
            cold.as_nanos(),
            cold.as_nanos() / built.max(1) as u128,
            a1 - a0,
            b1 - b0,
            (b1 - b0) / built.max(1)
        );
    }

    // B. Fresh-cache scan only (`get`): the section-list cost without builds.
    // The last snapshot reads before the cache drops, so retained bytes are real.
    let (a0, b0) = snapshot();
    let start = Instant::now();
    let (scan, a1, b1) = {
        let mut cache = RandomTickSections::default();
        for &(x, z) in &ticking {
            let chunk = level.chunks.get(&(x, z)).expect("chunk").clone();
            let sections = cache.get((x, z), &chunk, &facts);
            std::hint::black_box(sections.count());
        }
        let (a, b) = snapshot();
        (start.elapsed(), a - a0, b - b0)
    };
    println!(
        "refresh_scan_only chunks={} ns={} allocs={} bytes={} ns_per_chunk={}",
        ticking.len(),
        scan.as_nanos(),
        a1,
        b1,
        scan.as_nanos() / ticking.len() as u128
    );

    // C. Burst: the first masked pass over a fresh cache (scans + all builds),
    // the teleport-into-fresh-chunks tick. Snapshot before the cache drops.
    spans::enable(true);
    let (a0, b0) = snapshot();
    let start = Instant::now();
    let (burst, a1, b1) = {
        let mut cache = RandomTickSections::default();
        let mut scratch = Vec::new();
        spans::time("random_ticks", || {
            for &(x, z) in &ticking {
                let mut read = None;
                level.random_ticks_chunk(x, z, &mut ticks, &mut cache, &mut scratch, &mut read);
            }
        });
        let (a, b) = snapshot();
        (start.elapsed(), a - a0, b - b0)
    };
    let burst_spans = spans::take();
    println!(
        "burst_tick chunks={} ns={} ns_per_chunk={} allocs={} bytes={} span_ms={:.3}",
        ticking.len(),
        burst.as_nanos(),
        burst.as_nanos() / ticking.len() as u128,
        a1,
        b1,
        burst_spans
            .iter()
            .find(|s| s.name == "random_ticks")
            .map(|s| s.ms)
            .unwrap_or(0.0)
    );

    // C2. The same burst behind `prefetch`: the missing masks build in
    // scoped helpers (the save-path share_out shape) before the reads, so
    // the tick thread's own allocation count drops by the mask-build share
    // and the helpers' builds overlap. Reported with both counters.
    // C2a isolates the prefetch call itself on a fresh cache: every helper
    // allocation there is a mask build (the walk's refresh allocations stay
    // on the tick thread, exactly where they are today).
    let (a0, b0) = snapshot();
    let (t0, u0) = tick_snapshot();
    let start = Instant::now();
    let (prefetch_only, a1, b1, tick_a, tick_b) = {
        let mut cache = RandomTickSections::default();
        let chunks = &level.chunks;
        cache.prefetch(&ticking, &|key| chunks.get(key), &|id| {
            candidate(id, &facts)
        });
        let (a, b) = snapshot();
        let (t, u) = tick_snapshot();
        (start.elapsed(), a - a0, b - b0, t - t0, u - u0)
    };
    println!(
        "prefetch_only chunks={} ns={} allocs={} bytes={} tick_allocs={tick_a} \
         tick_bytes={tick_b} helper_allocs={} helper_bytes={}",
        ticking.len(),
        prefetch_only.as_nanos(),
        a1,
        b1,
        a1 - tick_a,
        b1 - tick_b
    );
    let (a0, b0) = snapshot();
    let (t0, u0) = tick_snapshot();
    let start = Instant::now();
    let (burst_prefetch, a1, b1, tick_a, tick_b) = {
        let mut cache = RandomTickSections::default();
        let mut scratch = Vec::new();
        spans::time("random_ticks", || {
            {
                // The chunk lookup borrows `level.chunks` only for the
                // prefetch call; the draws below need `level` mutably.
                let chunks = &level.chunks;
                cache.prefetch(&ticking, &|key| chunks.get(key), &|id| {
                    candidate(id, &facts)
                });
            }
            for &(x, z) in &ticking {
                let mut read = None;
                level.random_ticks_chunk(x, z, &mut ticks, &mut cache, &mut scratch, &mut read);
            }
        });
        let (a, b) = snapshot();
        let (t, u) = tick_snapshot();
        (start.elapsed(), a - a0, b - b0, t - t0, u - u0)
    };
    let burst_prefetch_spans = spans::take();
    println!(
        "burst_prefetch chunks={} ns={} ns_per_chunk={} allocs={} bytes={} \
         tick_allocs={tick_a} tick_bytes={tick_b} span_ms={:.3}",
        ticking.len(),
        burst_prefetch.as_nanos(),
        burst_prefetch.as_nanos() / ticking.len() as u128,
        a1,
        b1,
        burst_prefetch_spans
            .iter()
            .find(|s| s.name == "random_ticks")
            .map(|s| s.ms)
            .unwrap_or(0.0)
    );

    // D. Steady state: warm cache, draws only, averaged over 50 ticks.
    let mut cache = RandomTickSections::default();
    let mut scratch = Vec::new();
    // Warm every chunk's masks so the measured window is truly steady.
    for &(x, z) in &ticking {
        let chunk = level.chunks.get(&(x, z)).expect("chunk").clone();
        cache.masked(
            (x, z),
            &chunk,
            &facts,
            |id| candidate(id, &facts),
            &mut scratch,
        );
    }
    const TICKS: usize = 50;
    let (a0, b0) = snapshot();
    let start = Instant::now();
    for _ in 0..TICKS {
        spans::time("random_ticks", || {
            for &(x, z) in &ticking {
                let mut read = None;
                level.random_ticks_chunk(x, z, &mut ticks, &mut cache, &mut scratch, &mut read);
            }
        });
    }
    let steady = start.elapsed();
    let (a1, b1) = snapshot();
    let steady_spans = spans::take();
    println!(
        "steady_tick ticks={TICKS} ns_per_tick={} allocs_per_tick={} bytes_per_tick={} \
         span_ms_per_tick={:.3}",
        steady.as_nanos() / TICKS as u128,
        (a1 - a0) / TICKS,
        (b1 - b0) / TICKS,
        steady_spans
            .iter()
            .find(|s| s.name == "random_ticks")
            .map(|s| s.ms / TICKS as f32)
            .unwrap_or(0.0)
    );

    // E. Steady state with one edited section per tick: the edit replaces the
    // chunk's Arc, so the next pass rebuilds exactly that section's mask.
    let mut edit_seed = 0x1234_5678_u64;
    let (a0, b0) = snapshot();
    let start = Instant::now();
    for _ in 0..TICKS {
        edit_seed = edit_seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let key = (
            (edit_seed % side as u64) as i32,
            ((edit_seed >> 16) % side as u64) as i32,
        );
        let mut chunk = level.chunks.get(&key).expect("chunk").clone();
        Arc::make_mut(&mut chunk).set(0, 64, 0, 2);
        level.chunks.insert(key, chunk);
        spans::time("random_ticks", || {
            for &(x, z) in &ticking {
                let mut read = None;
                level.random_ticks_chunk(x, z, &mut ticks, &mut cache, &mut scratch, &mut read);
            }
        });
    }
    let edited = start.elapsed();
    let (a1, b1) = snapshot();
    println!(
        "steady_tick_one_edit ticks={TICKS} ns_per_tick={} allocs_per_tick={} bytes_per_tick={}",
        edited.as_nanos() / TICKS as u128,
        (a1 - a0) / TICKS,
        (b1 - b0) / TICKS
    );

    // D2. Steady state with the prefetch in the path: warm cache, so the
    // gate holds it below the helper threshold and the walk degenerates to
    // a pointer compare per chunk — the cost of calling it every tick.
    let (a0, b0) = snapshot();
    let (t0, u0) = tick_snapshot();
    let start = Instant::now();
    for _ in 0..TICKS {
        spans::time("random_ticks", || {
            {
                let chunks = &level.chunks;
                cache.prefetch(&ticking, &|key| chunks.get(key), &|id| {
                    candidate(id, &facts)
                });
            }
            for &(x, z) in &ticking {
                let mut read = None;
                level.random_ticks_chunk(x, z, &mut ticks, &mut cache, &mut scratch, &mut read);
            }
        });
    }
    let steady_prefetch = start.elapsed();
    let (a1, b1) = snapshot();
    let (t1, u1) = tick_snapshot();
    println!(
        "steady_tick_with_prefetch ticks={TICKS} ns_per_tick={} allocs_per_tick={} \
         bytes_per_tick={} tick_allocs_per_tick={} tick_bytes_per_tick={}",
        steady_prefetch.as_nanos() / TICKS as u128,
        (a1 - a0) / TICKS,
        (b1 - b0) / TICKS,
        (t1 - t0) / TICKS,
        (u1 - u0) / TICKS
    );

    println!(
        "level_reads={} ticked_positions={}",
        level.reads.get(),
        level.ticked.get()
    );
    println!(
        "budgets tick_20tps_ms=50 frame_120fps_ms={:.2}",
        1000.0 / 120.0
    );
}
