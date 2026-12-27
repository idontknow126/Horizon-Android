use super::*;

#[test]
fn padded_reuse_resets_missing_neighbors_and_matches_chunk_reads_across_layouts() {
    let mut pad = Padded::default();
    let mut own = Box::new([u32::MAX; 4096]);
    for min_y in [MIN_Y, -256, 0, 256] {
        let layout = crate::chunk::ColumnLayout::new(min_y, 32).unwrap();
        let base_y = min_y + 16;
        let mut center = Chunk::with_layout(0, 0, layout);
        center.set(0, base_y, 0, 7);
        center.set(15, base_y + 15, 15, 9);
        let mut neighbor = Chunk::with_layout(1, 0, layout);
        neighbor.set(0, base_y + 2, 3, 11);
        let mut region = [[None; 3]; 3];
        region[1][1] = Some(&center);
        region[1][2] = Some(&neighbor);
        pad.fill(&region, 1, &mut own);
        let buffers = (pad.blocks.as_ptr(), pad.light.as_ptr());
        for current in [region, [[None; 3]; 3], region] {
            pad.fill(&current, 1, &mut own);
            for y in -B..16 + B {
                for z in -B..16 + B {
                    for x in -B..16 + B {
                        let chunk = current[((z + 16) >> 4) as usize][((x + 16) >> 4) as usize];
                        // A missing neighbour continues the centre's edge column.
                        let (block, light) = match (chunk, current[1][1]) {
                            (Some(c), _) => (
                                c.get(x & 15, base_y + y, z & 15),
                                c.light(x & 15, base_y + y, z & 15),
                            ),
                            (None, Some(c)) => {
                                let (ex, ez) = (x.clamp(0, 15), z.clamp(0, 15));
                                (c.get(ex, base_y + y, ez), c.light(ex, base_y + y, ez))
                            }
                            (None, None) => (0, 0xF0),
                        };
                        assert_eq!(pad.blocks[pi(x, y, z)], block);
                        assert_eq!(pad.light[pi(x, y, z)], light);
                    }
                }
            }
            assert_eq!(buffers, (pad.blocks.as_ptr(), pad.light.as_ptr()));
        }
    }
}

/// Run explicitly with prepared assets; never silently pass without exercising geometry.
/// With a shader pack lighting the faces, every face of a lone stone block has one colour; the
/// game's face shading (up 1.0, down 0.5, north/south 0.8, east/west 0.6) is left to the pack.
#[test]
#[ignore = "requires prepared 26.3 resources (HORIZON_MESH_TEST_RESOURCES or .local/horizon-client/26.3)"]
fn a_shader_pack_lights_the_faces_itself() {
    let root = std::env::var_os("HORIZON_MESH_TEST_RESOURCES")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../.local/horizon-client/26.3")
        });
    let assets = Assets::load(&root).unwrap();
    let facts = BlockFacts::load(&root, assets.registry).unwrap();
    let biomes = Biomes::load(&root).unwrap();
    let render = assets.reload(&root).unwrap();
    let visibility = crate::models::load_visibility(&root, assets.registry).unwrap();
    let tables = MeshTables::new(&assets, &render, &facts, visibility.clone()).unwrap();
    let stone = assets.registry.default_state("minecraft:stone").unwrap().0;
    let mut chunk = Chunk::empty(0, 0);
    chunk.set(8, MIN_Y + 8, 8, stone);
    let mut region = [[None; 3]; 3];
    region[1][1] = Some(&chunk);
    let colours = |shader_pack_lighting| {
        let mut mesher = Mesher {
            nether_shading: false,
            shader_pack_lighting,
            assets: &assets,
            render: &render,
            tables: &tables,
            biomes: &biomes,
            visibility: visibility.clone(),
            zoom: BiomeZoom::new(0),
            blend_radius: 0,
            smooth_lighting: false,
            cutout_leaves: true,
        };
        let mut colours: Vec<u32> = mesher
            .mesh(&region, 0)
            .solid
            .iter()
            .map(|v| v.color)
            .collect();
        colours.sort_unstable();
        colours.dedup();
        colours
    };
    assert_eq!(colours(false).len(), 4);
    assert_eq!(colours(true).len(), 1);
}

#[test]
#[ignore = "requires prepared 26.3 resources (HORIZON_MESH_TEST_RESOURCES or .local/horizon-client/26.3)"]
fn reused_mesh_matches_fresh_geometry_across_sections_and_resource_reload() {
    let root = std::env::var_os("HORIZON_MESH_TEST_RESOURCES")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../.local/horizon-client/26.3")
        });
    let assets = Assets::load(&root).unwrap();
    let facts = BlockFacts::load(&root, assets.registry).unwrap();
    let biomes = Biomes::load(&root).unwrap();
    let state = |name| assets.registry.default_state(name).unwrap().0;
    let names = [
        "minecraft:stone",
        "minecraft:glass",
        "minecraft:grass_block",
        "minecraft:oak_leaves",
        "minecraft:water",
        "minecraft:chest",
    ];
    let mut dense = Chunk::empty(0, 0);
    for z in 0..16 {
        for x in 0..16 {
            dense.set(
                x,
                MIN_Y + 4,
                z,
                state(names[((x + z) as usize) % names.len()]),
            );
        }
    }
    let mut sparse = Chunk::empty(-3, 5);
    sparse.set(0, MIN_Y + 15, 0, state("minecraft:short_grass"));
    sparse.set(15, MIN_Y + 1, 15, state("minecraft:lava"));
    let empty = Chunk::empty(0, 0);
    let mut neighbor = Chunk::empty(1, 0);
    neighbor.set(0, MIN_Y + 4, 0, state("minecraft:stone"));
    let mut custom = Chunk::with_layout(2, -4, crate::chunk::ColumnLayout::new(-256, 64).unwrap());
    custom.set(1, -252, 2, state("minecraft:chest"));
    let mut scratch = MeshScratch::default();
    let mut recycled = SectionMesh::default();
    let mut models_buffer = None;
    // The same scratch and output buffers survive a resource reload. They must
    // contain no references into the previous RenderAssets or MeshTables.
    for reload in 0..2 {
        let render = assets.reload(&root).unwrap();
        let visibility = crate::models::load_visibility(&root, assets.registry).unwrap();
        let tables = MeshTables::new(&assets, &render, &facts, visibility.clone()).unwrap();
        let mut mesher = Mesher {
            nether_shading: false,
            shader_pack_lighting: false,
            assets: &assets,
            render: &render,
            tables: &tables,
            biomes: &biomes,
            visibility,
            zoom: BiomeZoom::new(42),
            blend_radius: 2,
            smooth_lighting: reload == 0,
            cutout_leaves: reload == 0,
        };
        for (case, (center, east)) in [
            (&empty, None),
            (&dense, Some(&neighbor)),
            (&sparse, None),
            (&empty, None),
            (&dense, None),
            (&custom, None),
        ]
        .into_iter()
        .enumerate()
        {
            let mut region = [[None; 3]; 3];
            region[1][1] = Some(center);
            region[1][2] = east;
            let mut fresh = mesher.mesh(&region, 0);
            recycled = mesher.mesh_reusing(&region, 0, recycled, &mut scratch);
            if reload == 0 && case == 0 {
                assert!(scratch.own.is_none());
                assert_eq!(scratch.padded.blocks.capacity(), 0);
                assert_eq!(scratch.padded.light.capacity(), 0);
                assert_eq!(scratch.visibility.capacity(), 0);
                assert_eq!(scratch.models.capacity(), 0);
            }
            // The models list's capacity survives every section: once a dense
            // section has grown it, no later section reallocates or moves it.
            if std::ptr::eq(center, &dense) {
                let models = (scratch.models.as_ptr(), scratch.models.capacity());
                if let Some(previous) = models_buffer {
                    assert_eq!(models, previous);
                }
                models_buffer = Some(models);
            }
            fresh.sort_solid();
            recycled.sort_solid();
            assert_eq!(
                bytemuck::cast_slice::<TerrainVertex, u8>(&fresh.solid),
                bytemuck::cast_slice::<TerrainVertex, u8>(&recycled.solid)
            );
            assert_eq!(
                bytemuck::cast_slice::<TerrainVertex, u8>(&fresh.translucent),
                bytemuck::cast_slice::<TerrainVertex, u8>(&recycled.translucent)
            );
            assert_eq!(fresh.block_entities, recycled.block_entities);
            assert_eq!(fresh.visibility, recycled.visibility);
            assert_eq!(fresh.sides, recycled.sides);
            assert_eq!(fresh.bounds, recycled.bounds);
            if std::ptr::eq(center, &dense) {
                assert!(!fresh.solid.is_empty());
                assert!(!fresh.translucent.is_empty());
                assert!(!fresh.block_entities.is_empty());
            }
            if std::ptr::eq(center, &custom) {
                assert_eq!(
                    fresh.block_entities,
                    [([33, -252, -62], state("minecraft:chest"))]
                );
            }
        }
    }
}

/// An isolated scratch-stage comparison, not a whole-mesher or FPS benchmark.
/// Output each sample so the caller can retain the observations and spread.
#[test]
#[ignore = "opt-in scratch microbenchmark; run with --nocapture --test-threads=1"]
fn benchmark_padded_reuse() {
    const ITERATIONS: usize = 4096;
    let mut chunk = Chunk::empty(0, 0);
    for y in 0..16 {
        for z in 0..16 {
            for x in 0..16 {
                chunk.set(x, MIN_Y + y, z, 1 + ((x + y + z) % 7) as u32);
            }
        }
    }
    let mut region = [[None; 3]; 3];
    region[1][1] = Some(&chunk);
    let mut pad = Padded::new(&region, 0);
    let mut own = Box::new([0; 4096]);
    let pointers = (pad.blocks.as_ptr(), pad.light.as_ptr(), own.as_ptr());
    let bytes = pad.blocks.capacity() * 4 + pad.light.capacity() + 4096 * 4;
    // Warm both code paths and the process allocator before recording samples.
    for _ in 0..1024 {
        std::hint::black_box(Padded::new(std::hint::black_box(&region), 0));
        pad.fill(std::hint::black_box(&region), 0, &mut own);
        std::hint::black_box(&pad);
    }
    for sample in 0..9 {
        // Alternate execution order to expose, rather than hide, order effects.
        for reused in [sample % 2 == 0, sample % 2 != 0] {
            let start = std::time::Instant::now();
            for _ in 0..ITERATIONS {
                if reused {
                    pad.fill(std::hint::black_box(&region), 0, &mut own);
                    std::hint::black_box(&pad);
                } else {
                    std::hint::black_box(Padded::new(std::hint::black_box(&region), 0));
                }
            }
            println!(
                "{{\"sample\":{sample},\"reused\":{reused},\"iterations\":{ITERATIONS},\"elapsed_ms\":{:.6},\"scratch_bytes\":{bytes}}}",
                start.elapsed().as_secs_f64() * 1000.0
            );
            assert_eq!(
                pointers,
                (pad.blocks.as_ptr(), pad.light.as_ptr(), own.as_ptr())
            );
        }
    }
}

/// `Padded::fill` reading every cell through its chunk, as it did before rows.
fn fill_by_cell(
    pad: &mut Padded,
    region: &[[Option<&Chunk>; 3]; 3],
    sy: i32,
    own: &mut [u32; 4096],
) {
    pad.blocks.resize(P * P * P, 0);
    pad.light.resize(P * P * P, 0);
    let (blocks, light) = (&mut pad.blocks, &mut pad.light);
    let center_chunk = region[1][1];
    let base_y = center_chunk.map_or(MIN_Y, Chunk::min_y) + sy * 16;
    if let Some(section) = center_chunk.map(|c| &c.sections[sy as usize]) {
        section.unpack(own);
    } else {
        own.fill(0);
    }
    for y in -B..16 + B {
        let wy = base_y + y;
        let in_y = (0..16).contains(&y);
        let y_base = ((y + B) as usize) * P;
        for z in -B..16 + B {
            let in_yz = in_y && (0..16).contains(&z);
            let row = &region[((z + 16) >> 4) as usize];
            let lz = z & 15;
            let row_idx = (y_base + (z + B) as usize) * P;
            for x in -B..16 + B {
                let i = row_idx + (x + B) as usize;
                if let Some(c) = row[((x + 16) >> 4) as usize] {
                    let lx = x & 15;
                    blocks[i] = if in_yz && (0..16).contains(&x) {
                        own[(y << 8 | z << 4 | x) as usize]
                    } else {
                        c.get(lx, wy, lz)
                    };
                    light[i] = c.light(lx, wy, lz);
                } else if let Some(c) = center_chunk {
                    // A neighbour not loaded continues this chunk's edge
                    // column. As lit air, the outermost chunks' water drew
                    // a wall toward it (fluids show both sides), a light
                    // sheet in the water where far terrain carries on.
                    // Vanilla draws no chunk without its neighbours.
                    let (ex, ez) = (x.clamp(0, 15), z.clamp(0, 15));
                    blocks[i] = c.get(ex, wy, ez);
                    light[i] = c.light(ex, wy, ez);
                } else {
                    blocks[i] = 0;
                    light[i] = 0xF0;
                }
            }
        }
    }
}

/// Chunks whose every cell differs from its neighbours, in block and light.
fn noisy_region(sections: usize) -> Vec<Chunk> {
    let layout = crate::chunk::ColumnLayout::new(MIN_Y, sections as i32 * 16).unwrap();
    let mut seed = 9u32;
    let mut next = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        seed >> 16
    };
    (0..9)
        .map(|i| {
            let mut chunk = Chunk::with_layout(i % 3 - 1, i / 3 - 1, layout);
            for (s, section) in chunk.sections.iter_mut().enumerate() {
                let section = std::sync::Arc::make_mut(section);
                // Every palette form: 16, 200 and 1000 states, and one state.
                let states = [16, 200, 1000, 1][(s + i as usize) % 4];
                let blocks: [u32; 4096] = std::array::from_fn(|_| next() % states);
                section.blocks = crate::chunk::Section::from_blocks(&blocks);
                section.light = if (s + i as usize) % 5 == 0 {
                    Light::Uniform(next() as u8)
                } else {
                    Light::Full(Box::new(std::array::from_fn(|_| next() as u8)))
                };
            }
            chunk
        })
        .collect()
}

#[test]
fn row_fill_matches_cell_reads_for_every_missing_neighbour_set() {
    let chunks = noisy_region(4);
    let (mut rows, mut cells) = (Padded::default(), Padded::default());
    let mut own = Box::new([0; 4096]);
    for missing in 0..512usize {
        let region: [[Option<&Chunk>; 3]; 3] = std::array::from_fn(|z| {
            std::array::from_fn(|x| (missing >> (z * 3 + x) & 1 == 0).then(|| &chunks[z * 3 + x]))
        });
        // The bottom and top sections reach outside the build height.
        for sy in 0..4 {
            rows.fill(&region, sy, &mut own);
            fill_by_cell(&mut cells, &region, sy, &mut own);
            assert!(rows.blocks == cells.blocks, "blocks, {missing:#b}, {sy}");
            assert!(rows.light == cells.light, "light, {missing:#b}, {sy}");
        }
    }
}

#[test]
#[ignore = "benchmark"]
fn benchmark_padded_fill() {
    use std::{hint::black_box, time::Instant};
    let chunks = noisy_region(24);
    let region: [[Option<&Chunk>; 3]; 3] =
        std::array::from_fn(|z| std::array::from_fn(|x| Some(&chunks[z * 3 + x])));
    let mut pad = Padded::default();
    let mut own = Box::new([0; 4096]);
    let (mut old, mut new) = (Vec::new(), Vec::new());
    for round in 0..201 {
        for which in [round % 2, 1 - round % 2] {
            let start = Instant::now();
            for sy in 0..24 {
                if which == 0 {
                    fill_by_cell(&mut pad, black_box(&region), sy, &mut own);
                } else {
                    pad.fill(black_box(&region), sy, &mut own);
                }
                black_box(&pad);
            }
            let us = start.elapsed().as_secs_f64() * 1e6 / 24.0;
            if round > 0 {
                [&mut old, &mut new][which].push(us);
            }
        }
    }
    old.sort_by(f64::total_cmp);
    new.sort_by(f64::total_cmp);
    let (a, b) = (old[old.len() / 2], new[new.len() / 2]);
    println!(
        "padded fill: median {a:.1} -> {b:.1} us/section ({:.2}x); best {:.1} -> {:.1} ({:.2}x)",
        a / b,
        old[0],
        new[0],
        old[0] / new[0]
    );
}
