//! Golden movement sequence and per-step clone accounting for
//! `resolve_world_movement`.
//!
//! The golden test pins movement results bit-for-bit (f64 bits compared) so a
//! refactor of the collider-collection pass cannot reorder or recompute them.
//! Record values with `HORIZON_GOLDEN_RECORD=1` against the pre-change tree;
//! the committed constants must keep matching afterwards.
//!
//! The `#[ignore]`d bench reports allocation counts and wall time for the same
//! scenarios: run it before and after a collection-pass change with
//! `cargo test -p horizon-world --release --test world_movement_steps -- --ignored --nocapture`.
use std::alloc::{GlobalAlloc, Layout, System};
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};

use horizon_core::{
    geometry::{Aabb, Vec3, VoxelShape},
    position::{BlockPos, ChunkPos},
};
use horizon_world::{
    block_collision_scan::{BlockCollisionWorld, CollisionBlock},
    collision_context::CollisionContext,
    entity_obstruction::EntityIdentity,
    registry::BlockStateId,
    world_movement::{MovementRequest, resolve_world_movement},
};

struct CountingAllocator;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static ALLOCATED_BYTES: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        ALLOCATED_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        ALLOCATED_BYTES.fetch_add(new_size, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

/// A flat floor one block under the feet plus one step block, with a fixed
/// row of entity colliders along the corridor. No world border.
struct StepWorld {
    entities: Vec<VoxelShape>,
}

impl BlockCollisionWorld for StepWorld {
    type Error = io::Error;
    type Chunk = ();
    fn collision_chunk(&mut self, _: ChunkPos) -> io::Result<Option<()>> {
        Ok(Some(()))
    }
    fn collision_block(&mut self, _: (), position: BlockPos) -> io::Result<CollisionBlock> {
        let solid = position.y == -1 || position == BlockPos::new(2, 0, 0);
        Ok(CollisionBlock {
            state: BlockStateId(0),
            large_collision_shape: true,
            moving_piston: true,
            empty_shape: !solid,
        })
    }
    fn is_suffocating(&mut self, _: (), _: CollisionBlock, _: BlockPos) -> io::Result<bool> {
        Ok(false)
    }
    fn context_shape(
        &mut self,
        _: CollisionBlock,
        position: BlockPos,
        _: &CollisionContext<'_>,
    ) -> io::Result<VoxelShape> {
        Ok(VoxelShape::from_box(Aabb::new(
            Vec3::new(
                f64::from(position.x),
                f64::from(position.y),
                f64::from(position.z),
            ),
            Vec3::new(
                f64::from(position.x) + 1.0,
                f64::from(position.y) + 1.0,
                f64::from(position.z) + 1.0,
            ),
        ))
        .expect("a unit cube"))
    }
}

/// EntityMovementWorld for the fixture, excluding the mover itself.
impl horizon_world::world_movement::EntityMovementWorld for StepWorld {
    type Error = io::Error;
    fn entity_collisions(
        &mut self,
        entity: EntityIdentity,
        bounds: Aabb,
    ) -> io::Result<Vec<VoxelShape>> {
        Ok(self
            .entities
            .iter()
            .enumerate()
            .filter(|(index, shape)| {
                index + 2 != entity.0 as usize
                    && shape.bounds().is_some_and(|b| b.intersects(bounds))
            })
            .map(|(_, shape)| shape.clone())
            .collect())
    }
    fn movement_border(&mut self, _: EntityIdentity, _: Aabb) -> io::Result<Option<VoxelShape>> {
        Ok(None)
    }
}

struct Scenario {
    name: &'static str,
    bounds: Aabb,
    movement: Vec3,
    max_step: f32,
    on_ground: bool,
}

/// The mover's body, feet at `y`, standing in the corridor.
fn body(y: f64) -> Aabb {
    Aabb::new(Vec3::new(0.0, y, 0.2), Vec3::new(0.6, y + 1.8, 0.8))
}

/// Eight entity colliders packed into the query box of the crowd scenario.
fn crowd_entities() -> Vec<VoxelShape> {
    (0..8)
        .map(|index| {
            let x = 0.7 + f64::from(index) * 0.05;
            VoxelShape::from_box(Aabb::new(
                Vec3::new(x, 0.0, 0.2),
                Vec3::new(x + 0.6, 1.8, 0.8),
            ))
            .expect("an entity box")
        })
        .collect()
}

/// Eight entity colliders spaced down the corridor for the walk scenario.
fn corridor_entities() -> Vec<VoxelShape> {
    (0..8)
        .map(|index| {
            let x = 8.0 + f64::from(index) * 4.0;
            VoxelShape::from_box(Aabb::new(
                Vec3::new(x, 0.0, 0.2),
                Vec3::new(x + 0.6, 1.8, 0.8),
            ))
            .expect("an entity box")
        })
        .collect()
}

fn scenarios() -> Vec<Scenario> {
    vec![
        // Walks into the packed row of entities: every query selects shapes.
        Scenario {
            name: "crowd_push",
            bounds: body(0.0),
            movement: Vec3::new(0.4, 0.0, 0.0),
            max_step: 0.6,
            on_ground: true,
        },
        // Blocked by the step block, so the step-up query re-collects.
        Scenario {
            name: "step_up",
            bounds: body(0.0),
            movement: Vec3::new(2.5, 0.0, 0.0),
            max_step: 0.6,
            on_ground: true,
        },
        // Long walk hitting a distant entity.
        Scenario {
            name: "corridor_walk",
            bounds: body(0.0),
            movement: Vec3::new(10.0, 0.0, 0.0),
            max_step: 0.6,
            on_ground: true,
        },
        // Falls onto the floor; the landing triggers the step-up query path.
        Scenario {
            name: "fall_and_land",
            bounds: body(5.0),
            movement: Vec3::new(0.0, -6.0, 0.0),
            max_step: 0.6,
            on_ground: false,
        },
        // Zero movement: collection is skipped, selection is not.
        Scenario {
            name: "zero_movement",
            bounds: body(0.0),
            movement: Vec3::ZERO,
            max_step: 0.6,
            on_ground: true,
        },
    ]
}

fn resolve(world: &mut StepWorld, scenario: &Scenario) -> Vec3 {
    resolve_world_movement(
        world,
        MovementRequest {
            entity: EntityIdentity(1),
            context: CollisionContext::empty(false),
            bounds: scenario.bounds,
            movement: scenario.movement,
            max_step: scenario.max_step,
            on_ground: scenario.on_ground,
            candidate_budget: 1_000_000,
        },
    )
    .expect("the fixture world never fails")
}

/// The recorded golden sequence: `name -> [x bits, y bits, z bits]`.
fn golden() -> Vec<(&'static str, [u64; 3])> {
    vec![
        ("crowd_push", [4_591_870_180_066_957_720, 0, 0]),
        ("step_up", [4_612_811_918_334_230_528, 0, 0]),
        ("corridor_walk", [4_614_838_538_166_547_251, 0, 0]),
        ("fall_and_land", [0, 13_841_813_454_723_219_456, 0]),
        ("zero_movement", [0, 0, 0]),
    ]
}

#[test]
fn movement_matches_the_recorded_golden_sequence() {
    for scenario in scenarios() {
        let mut world = StepWorld {
            entities: if scenario.name == "crowd_push" {
                crowd_entities()
            } else {
                corridor_entities()
            },
        };
        let resolved = resolve(&mut world, &scenario);
        let bits = [
            resolved.x.to_bits(),
            resolved.y.to_bits(),
            resolved.z.to_bits(),
        ];
        let recording = std::env::var("HORIZON_GOLDEN_RECORD").is_ok();
        if recording {
            println!("        (\"{}\", {:?}),", scenario.name, bits);
        }
        let expected = golden()
            .iter()
            .find(|(name, _)| *name == scenario.name)
            .unwrap_or_else(|| panic!("no golden entry for {}", scenario.name))
            .1;
        if recording {
            continue;
        }
        assert_eq!(
            bits, expected,
            "{} moved: got ({:?}), golden is ({:?})",
            scenario.name, bits, expected
        );
    }
}

#[test]
#[ignore = "allocation/time accounting for the collection pass; run with --release"]
fn movement_collection_pass_accounting() {
    const ITERATIONS: usize = 20_000;
    let scenario_worlds: Vec<(Scenario, Vec<VoxelShape>)> = scenarios()
        .into_iter()
        .map(|scenario| {
            let entities = if scenario.name == "crowd_push" {
                crowd_entities()
            } else {
                corridor_entities()
            };
            (scenario, entities)
        })
        .collect();
    // Warm up lazily-loaded machinery outside the measured window.
    for (scenario, entities) in &scenario_worlds {
        let mut world = StepWorld {
            entities: entities.clone(),
        };
        let _ = resolve(&mut world, scenario);
    }
    let allocations_before = ALLOCATIONS.load(Ordering::Relaxed);
    let bytes_before = ALLOCATED_BYTES.load(Ordering::Relaxed);
    let start = std::time::Instant::now();
    for _ in 0..ITERATIONS {
        for (scenario, entities) in &scenario_worlds {
            let mut world = StepWorld {
                entities: entities.clone(),
            };
            let _ = resolve(&mut world, scenario);
        }
    }
    let elapsed = start.elapsed();
    let allocations = ALLOCATIONS.load(Ordering::Relaxed) - allocations_before;
    let bytes = ALLOCATED_BYTES.load(Ordering::Relaxed) - bytes_before;
    println!(
        "movement_collection_pass_accounting: {ITERATIONS} rounds x {} scenarios: \
         {elapsed:?}, {allocations} allocations, {bytes} bytes",
        scenario_worlds.len(),
    );
}
