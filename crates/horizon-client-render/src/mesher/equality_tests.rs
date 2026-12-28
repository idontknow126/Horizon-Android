//! The section mesher against its previous version (`reference`): the whole
//! mesh of synthetic blocks, byte by byte, then the tints alone, and opt-in
//! A/B benchmarks. The blocks, models, textures and biomes are made up here, so
//! no prepared resources are needed.
use super::reference::{self, OldScratch};
use super::*;
use crate::blocks::{Fluid, Sounds, StateFacts};
use horizon_core::geometry::{Axis, VoxelShape};
use horizon_world::{
    block_render::{RenderDefinition, SkipRendering},
    chunk::BlockState,
    collision::CachedCollisionRegistry,
    nbt::Tag,
    registry::BlockRegistry,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Empty,
    Full,
    Slab,
}
struct Block {
    name: &'static str,
    /// One state per entry.
    states: Vec<Value>,
    schema: Value,
    solid: bool,
    shape: Shape,
    skip: SkipRendering,
    emission: u8,
    block_entity: bool,
    offset: bool,
    classes: &'static [&'static str],
    /// The blockstate file; none for blocks without a model.
    blockstate: Option<Value>,
}
fn block(name: &'static str, model: Option<Value>) -> Block {
    Block {
        name,
        states: vec![json!({})],
        schema: json!({}),
        solid: false,
        shape: Shape::Empty,
        skip: SkipRendering::Never,
        emission: 0,
        block_entity: false,
        offset: false,
        classes: &[],
        blockstate: model.map(|variants| json!({ "variants": { "": variants } })),
    }
}
fn solid(name: &'static str, model: Value) -> Block {
    Block {
        solid: true,
        shape: Shape::Full,
        ..block(name, Some(model))
    }
}
fn blocks() -> Vec<Block> {
    let model = |name: &str| json!({ "model": format!("minecraft:block/{name}") });
    let leaves = |name| Block {
        skip: SkipRendering::Leaves,
        classes: &["LeavesBlock"],
        ..block(name, Some(json!({ "model": "minecraft:block/leaves" })))
    };
    let liquid = |name, emission| Block {
        states: [0, 3, 7, 9]
            .map(|l: i32| json!({ "level": l.to_string() }))
            .into(),
        skip: SkipRendering::Liquid,
        emission,
        ..block(name, None)
    };
    vec![
        block("minecraft:air", None),
        solid("minecraft:stone", model("stone")),
        solid("minecraft:grass_block", model("grass_block")),
        solid(
            "minecraft:oak_log",
            json!([
                { "model": "minecraft:block/stone" },
                { "model": "minecraft:block/grass_block", "y": 90, "weight": 2 },
            ]),
        ),
        Block {
            emission: 15,
            ..solid("minecraft:glowstone", model("stone"))
        },
        Block {
            emission: 3,
            ..solid("minecraft:magma_block", model("magma"))
        },
        leaves("minecraft:oak_leaves"),
        leaves("minecraft:spruce_leaves"),
        Block {
            skip: SkipRendering::SameBlock,
            classes: &["TransparentBlock", "HalfTransparentBlock"],
            ..block("minecraft:glass", Some(model("leaves")))
        },
        Block {
            skip: SkipRendering::SameBlock,
            classes: &["IceBlock", "HalfTransparentBlock"],
            ..block("minecraft:ice", Some(model("ice")))
        },
        liquid("minecraft:water", 0),
        liquid("minecraft:lava", 15),
        Block {
            shape: Shape::Slab,
            states: vec![
                json!({ "waterlogged": "true" }),
                json!({ "waterlogged": "false" }),
            ],
            schema: json!({ "waterlogged": { "named": ["true", "false"] } }),
            ..block("minecraft:oak_slab", Some(model("slab")))
        },
        Block {
            offset: true,
            ..block("minecraft:short_grass", Some(model("cross")))
        },
        block("minecraft:wildflowers", Some(model("flowers"))),
        block("minecraft:leaf_litter", Some(model("flowers"))),
        Block {
            block_entity: true,
            ..block("minecraft:chest", None)
        },
        // Buried like stone, yet listed in the mesh.
        Block {
            block_entity: true,
            ..solid("minecraft:beehive", model("stone"))
        },
    ]
}
/// A model file: `boxes` of (from, to, texture, tint, cull the faces).
fn cuboids(ao: bool, boxes: &[([f32; 3], [f32; 3], &str, i32, bool)], extra: Value) -> Value {
    let elements: Vec<Value> = boxes
        .iter()
        .map(|&(from, to, texture, tint, cull)| {
            let faces: serde_json::Map<String, Value> =
                ["down", "up", "north", "south", "west", "east"]
                    .into_iter()
                    .map(|side| {
                        let mut face =
                            json!({ "texture": format!("#{texture}"), "tintindex": tint });
                        if cull {
                            face["cullface"] = json!(side);
                        }
                        (side.to_owned(), face)
                    })
                    .collect();
            let mut element = json!({ "from": from, "to": to, "faces": faces });
            for (key, value) in extra.as_object().unwrap() {
                element[key] = value.clone();
            }
            element
        })
        .collect();
    json!({
        "ambientocclusion": ao,
        "textures": {
            "solid": "minecraft:block/stone",
            "holes": "minecraft:block/leaves",
            "glassy": "minecraft:block/ice",
            "moving": "minecraft:block/magma",
        },
        "elements": elements,
    })
}
fn write_png(path: &Path, [width, height]: [u32; 2], pixel: impl Fn(u32, u32) -> [u8; 4]) {
    let mut png = png::Encoder::new(std::fs::File::create(path).unwrap(), width, height);
    png.set_color(png::ColorType::Rgba);
    let pixels: Vec<u8> = (0..width * height)
        .flat_map(|i| pixel(i % width, i / width))
        .collect();
    png.write_header()
        .unwrap()
        .write_image_data(&pixels)
        .unwrap();
}
fn write_resources(root: &Path, blocks: &[Block]) {
    let write = |path: String, value: &Value| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    };
    for block in blocks {
        if let Some(states) = &block.blockstate {
            let name = block.name.strip_prefix("minecraft:").unwrap();
            write(format!("assets/minecraft/blockstates/{name}.json"), states);
        }
    }
    let (low, high) = ([0.0; 3], [16.0; 3]);
    let diagonal = json!({ "rotation": { "origin": [8, 8, 8], "axis": "y", "angle": 45 } });
    let none = json!({});
    let glowing = json!({ "light_emission": 7 });
    for (name, model) in [
        (
            "stone",
            cuboids(true, &[(low, high, "solid", -1, true)], none.clone()),
        ),
        (
            "grass_block",
            cuboids(
                true,
                &[
                    (low, high, "solid", -1, true),
                    (low, high, "holes", 0, true),
                ],
                none.clone(),
            ),
        ),
        (
            "magma",
            cuboids(true, &[(low, high, "moving", -1, true)], glowing),
        ),
        (
            "leaves",
            cuboids(true, &[(low, high, "holes", 0, true)], none.clone()),
        ),
        (
            "ice",
            cuboids(true, &[(low, high, "glassy", -1, true)], none.clone()),
        ),
        (
            "slab",
            cuboids(
                true,
                &[(low, [16.0, 8.0, 16.0], "solid", -1, false)],
                none.clone(),
            ),
        ),
        (
            "cross",
            cuboids(
                false,
                &[([1.0, 0.0, 8.0], [15.0, 16.0, 8.0], "holes", 0, false)],
                diagonal,
            ),
        ),
        (
            "flowers",
            cuboids(
                true,
                &[
                    ([2.0, 3.0, 1.0], [9.0, 4.0, 14.0], "holes", 0, false),
                    ([4.0, 0.0, 4.0], [5.0, 3.0, 5.0], "solid", 1, false),
                ],
                none,
            ),
        ),
    ] {
        write(format!("assets/minecraft/models/block/{name}.json"), &model);
    }
    let textures = root.join("assets/minecraft/textures");
    std::fs::create_dir_all(textures.join("block")).unwrap();
    std::fs::create_dir_all(textures.join("colormap")).unwrap();
    write_png(&textures.join("block/stone.png"), [16, 16], |x, y| {
        [x as u8, y as u8, 9, 255]
    });
    write_png(&textures.join("block/leaves.png"), [16, 16], |x, y| {
        [90, 90, 90, if (x + y) % 3 == 0 { 0 } else { 255 }]
    });
    write_png(&textures.join("block/ice.png"), [16, 16], |_, _| {
        [120, 160, 255, 140]
    });
    write_png(&textures.join("block/magma.png"), [16, 32], |x, y| {
        [200, x as u8, y as u8, 255]
    });
    std::fs::write(
        textures.join("block/magma.png.mcmeta"),
        r#"{"animation":{}}"#,
    )
    .unwrap();
    for (i, name) in ["grass", "foliage", "dry_foliage"].into_iter().enumerate() {
        write_png(
            &textures.join(format!("colormap/{name}.png")),
            [256, 256],
            |x, y| [x as u8, y as u8, 70 * i as u8, 255],
        );
    }
    for (name, biome) in [
        ("desert", json!({ "temperature": 2.0, "downfall": 0.0 })),
        (
            "dark_forest",
            json!({ "effects": { "grass_color_modifier": "dark_forest" } }),
        ),
        ("jungle", json!({ "temperature": 0.95, "downfall": 0.9 })),
        ("plains", json!({ "temperature": 0.8, "downfall": 0.4 })),
        (
            "swamp",
            json!({ "effects": { "grass_color_modifier": "swamp", "water_color": "#617b64" } }),
        ),
    ] {
        write(format!("data/minecraft/worldgen/biome/{name}.json"), &biome);
    }
}
fn shape_tag(shape: &VoxelShape, canonical: i8) -> Tag {
    let coordinates = |axis| {
        let values = shape.coordinates(axis).iter();
        Tag::LongArray(values.map(|v| v.to_bits() as i64).collect())
    };
    let occupied: Vec<u8> = match canonical {
        1 => vec![],
        2 => vec![1],
        _ => vec![1, 0],
    };
    let axes = shape.cube_coordinate_axes();
    let filled = i32::from(canonical != 1);
    Tag::compound([
        ("canonical", Tag::Byte(canonical)),
        ("x", coordinates(Axis::X)),
        ("y", coordinates(Axis::Y)),
        ("z", coordinates(Axis::Z)),
        ("occupied", Tag::ByteArray(occupied)),
        (
            "cube_axes",
            Tag::Byte((0..3).map(|i| i8::from(axes[i]) << i).sum()),
        ),
        ("discrete_min", Tag::IntArray(vec![0; 3])),
        ("discrete_max", Tag::IntArray(vec![filled; 3])),
        ("cube", Tag::Byte(i8::from(shape.is_cube()))),
    ])
}
fn visibility_of(blocks: &[Block], registry: &BlockRegistry) -> FaceVisibility {
    let slab = VoxelShape::from_cube([1, 2, 1], &[true, false]).unwrap();
    let shapes = blocks
        .iter()
        .flat_map(|b| vec![b.shape as i32; b.states.len()]);
    let states = (0..registry.len() as u32)
        .map(|id| BlockState::to_nbt(registry.state(BlockStateId(id)).unwrap()));
    let tag = Tag::compound([
        ("DataVersion", Tag::Int(horizon_world::DATA_VERSION)),
        ("states", Tag::List(states.collect())),
        (
            "shapes",
            Tag::List(vec![
                shape_tag(&VoxelShape::empty(), 1),
                shape_tag(&VoxelShape::block(), 2),
                shape_tag(&slab, 0),
            ]),
        ),
        ("cached_shapes", Tag::IntArray(shapes.collect())),
    ]);
    let definitions: BTreeMap<String, RenderDefinition> = blocks
        .iter()
        .map(|b| {
            let definition = RenderDefinition {
                skip: b.skip,
                can_occlude: b.shape != Shape::Empty,
                bars_tag: false,
            };
            (b.name.to_owned(), definition)
        })
        .collect();
    let shapes = CachedCollisionRegistry::from_nbt(&tag, registry).unwrap();
    FaceVisibility::new(&shapes, &definitions).unwrap()
}
fn facts(block: &Block) -> StateFacts {
    let text = |s: &str| -> Arc<str> { Arc::from(s) };
    let full = block.shape == Shape::Full;
    StateFacts {
        name: text(block.name),
        emission: block.emission,
        dampening: if block.solid { 15 } else { 0 },
        skylight_down: !block.solid,
        shape_occlusion: block.shape == Shape::Slab,
        can_occlude: block.shape != Shape::Empty,
        solid_render: block.solid,
        hardness: 1.0,
        requires_tool: false,
        replaceable: false,
        random_ticks: false,
        block_entity: block.block_entity,
        render_shape: if block.blockstate.is_some() {
            RenderShape::Model
        } else {
            RenderShape::Invisible
        },
        full_collision: full || !block.classes.is_empty(),
        friction: 0.6,
        explosion_resistance: 1.0,
        item: text(""),
        sounds: Sounds {
            volume: 1.0,
            pitch: 1.0,
            break_sound: text(""),
            step: text(""),
            place: text(""),
            hit: text(""),
            fall: text(""),
        },
        fluid: Fluid::None,
        fluid_level: 0,
        fluid_falling: false,
        waterlogged: false,
        random_offset: block.offset,
        outline_offset: false,
        legacy_solid: block.shape != Shape::Empty,
        sturdy_full: if full { 63 } else { 0 },
        classes: block.classes.iter().map(|&c| text(c)).collect(),
        outline: Arc::from([]),
        outline_edges: Arc::from([]),
        map_color: 0,
    }
}
/// The synthetic game: its blocks' state ids by name, and all a `Mesher` needs.
struct World {
    assets: Assets,
    render: RenderAssets,
    tables: MeshTables,
    biomes: Biomes,
}
impl World {
    fn new(test: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("horizon-mesher-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let blocks = blocks();
        write_resources(&root, &blocks);
        let (mut rows, mut defaults) = (Vec::new(), serde_json::Map::new());
        for block in &blocks {
            defaults.insert(block.name.to_owned(), json!(rows.len()));
            for properties in &block.states {
                let state = json!({ "id": block.name, "properties": properties });
                rows.push(json!([block.name, rows.is_empty(), false, "", state]));
            }
        }
        let registry = json!({ "states": rows, "defaults": defaults }).to_string();
        let registry: &'static BlockRegistry = Box::leak(Box::new(
            BlockRegistry::from_facts_json(registry.as_bytes()).unwrap(),
        ));
        let modelled: Vec<&Block> = blocks.iter().filter(|b| b.blockstate.is_some()).collect();
        let schemas: BTreeMap<String, Value> = modelled
            .iter()
            .map(|b| {
                (
                    b.name.to_owned(),
                    json!({ "schema": b.schema, "states": b.states }),
                )
            })
            .collect();
        let names: Vec<&str> = modelled.iter().map(|b| b.name).collect();
        let mut sprites = crate::sprites::Sprites::default();
        let model_catalog =
            crate::models::StateModels::from_facts(&root, registry, &names, &mut sprites, &schemas)
                .unwrap();
        for name in [
            "water_still",
            "water_flow",
            "water_overlay",
            "lava_still",
            "lava_flow",
        ] {
            sprites
                .insert(&root, &format!("minecraft:block/{name}"))
                .unwrap();
        }
        sprites.finish();
        let assets = Assets {
            registry,
            properties: crate::assets::Properties::for_tests(&[]),
            material_states: [BlockStateId(0); 6],
            blocks_fluid_flow: Default::default(),
        };
        let render = RenderAssets {
            sprite_size: sprites.size,
            sprite_minimum_size: sprites.minimum_size,
            texture_layers: sprites.count() as u32,
            pixels: sprites.pixels,
            model_catalog,
            model_library: Err(String::new()),
            model_placements: Vec::new(),
            model_gallery: Vec::new(),
            animations: sprites.animations,
            sprite_layers: sprites.layers,
            translucent_layers: sprites.translucent,
            sprite_mips: sprites.mips,
            pbr_normals: Vec::new(),
            pbr_specular: Vec::new(),
            pbr_size: 0,
        };
        let block_facts = BlockFacts {
            states: blocks
                .iter()
                .flat_map(|b| vec![facts(b); b.states.len()])
                .collect(),
            air: BlockStateId(0),
        };
        let visibility = visibility_of(&blocks, registry);
        let tables = MeshTables::new(&assets, &render, &block_facts, visibility).unwrap();
        let biomes = Biomes::load(&root).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        Self {
            assets,
            render,
            tables,
            biomes,
        }
    }
    fn id(&self, name: &str) -> u32 {
        let name = format!("minecraft:{name}");
        self.assets.registry.default_state(&name).unwrap().0
    }
    fn mesher(&self, settings: u32, blend_radius: i32) -> Mesher<'_> {
        Mesher {
            cutout_leaves: settings & 1 == 0,
            smooth_lighting: settings & 2 == 0,
            nether_shading: settings & 4 != 0,
            shader_pack_lighting: settings & 8 != 0,
            assets: &self.assets,
            render: &self.render,
            tables: &self.tables,
            biomes: &self.biomes,
            visibility: self.tables.visibility.clone(),
            zoom: BiomeZoom::new(0x1234_5678_9ABC),
            blend_radius,
        }
    }
    /// 3x3 chunks of four sections around chunk (`cx`, `cz`).
    fn chunks(&self, scene: Scene, biomes: BiomeScene, [cx, cz]: [i32; 2]) -> Vec<Chunk> {
        let layout = crate::chunk::ColumnLayout::new(MIN_Y, SECTIONS * 16).unwrap();
        let mut seed = 0x9E37_79B9 ^ (scene as u32) << 8 ^ biomes as u32;
        let mut next = move |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed >> 4) % n
        };
        let states = self.assets.registry.len() as u32;
        let [
            stone,
            grass,
            log,
            glow,
            hive,
            oak,
            spruce,
            plant,
            water,
            ice,
        ] = [
            "stone",
            "grass_block",
            "oak_log",
            "glowstone",
            "beehive",
            "oak_leaves",
            "spruce_leaves",
            "short_grass",
            "water",
            "ice",
        ]
        .map(|name| self.id(name));
        (0..9)
            .map(|i| {
                let (cx, cz) = (cx + i % 3 - 1, cz + i / 3 - 1);
                let mut chunk = Chunk::with_layout(cx, cz, layout);
                for s in 0..SECTIONS as usize {
                    let blocks: Vec<u32> = (0..4096i32)
                        .map(|c| {
                            let x = f64::from(cx * 16 + (c & 15));
                            let z = f64::from(cz * 16 + (c >> 4 & 15));
                            let y = s as i32 * 16 + (c >> 8);
                            let height =
                                30 + ((x * 0.21).sin() * 6.0 + (z * 0.17).cos() * 7.0) as i32;
                            match scene {
                                Scene::Noise => next(states),
                                Scene::Solid => match next(400) {
                                    0 => glow,
                                    1 => hive,
                                    2 => 0,
                                    3 => next(states),
                                    _ => stone,
                                },
                                Scene::Canopy => match next(40) {
                                    0 => log,
                                    1 => next(states),
                                    2 | 3 => 0,
                                    4..=6 => stone,
                                    7..=12 => spruce,
                                    _ => oak,
                                },
                                Scene::Terrain if y < height => stone,
                                Scene::Terrain if y == height && height > 26 => grass,
                                Scene::Terrain if y <= 26 => {
                                    if y == 26 && next(8) == 0 {
                                        ice
                                    } else {
                                        water
                                    }
                                }
                                Scene::Terrain => {
                                    let near = |v: f64| (v.rem_euclid(11.0) - 5.0).abs();
                                    let trunk = near(x).max(near(z));
                                    match y - height {
                                        1..=6 if trunk < 1.0 => log,
                                        4..=8 if trunk < 4.0 => oak,
                                        1 if next(3) == 0 => plant,
                                        _ => 0,
                                    }
                                }
                            }
                        })
                        .collect();
                    let section = Arc::make_mut(&mut chunk.sections[s]);
                    section.blocks =
                        crate::chunk::Section::from_blocks(blocks.as_slice().try_into().unwrap());
                    section.light = if next(5) == 0 {
                        Light::Uniform(next(256) as u8)
                    } else {
                        Light::Full(Box::new(std::array::from_fn(|_| next(256) as u8)))
                    };
                }
                for cell in 0..SECTIONS * 64 {
                    let (qx, qz, qy) = (cell & 3, cell >> 2 & 3, cell >> 4);
                    let biome = match biomes {
                        BiomeScene::One => 3,
                        BiomeScene::Noise => next(5),
                        // A border through the middle, the swamp on one side.
                        BiomeScene::Border => {
                            if cx * 4 + qx > cz * 4 + qz + qy / 3 {
                                4
                            } else {
                                2
                            }
                        }
                    };
                    chunk.set_biome_cell(qx, qy, qz, biome as u16);
                }
                chunk
            })
            .collect()
    }
}
const SECTIONS: i32 = 4;
#[derive(Clone, Copy, Debug)]
enum Scene {
    Noise,
    Solid,
    Canopy,
    Terrain,
}
const SCENES: [Scene; 4] = [Scene::Noise, Scene::Solid, Scene::Canopy, Scene::Terrain];
#[derive(Clone, Copy, Debug)]
enum BiomeScene {
    One,
    Noise,
    Border,
}
const BIOME_SCENES: [BiomeScene; 3] = [BiomeScene::One, BiomeScene::Noise, BiomeScene::Border];

/// The chunks as a region, without those set in `missing` (bit `z * 3 + x`).
fn region(chunks: &[Chunk], missing: usize) -> [[Option<&Chunk>; 3]; 3] {
    std::array::from_fn(|z| {
        std::array::from_fn(|x| (missing >> (z * 3 + x) & 1 == 0).then(|| &chunks[z * 3 + x]))
    })
}
fn assert_same(old: &SectionMesh, new: &SectionMesh, what: &str) {
    let bytes = |v: &[TerrainVertex]| bytemuck::cast_slice::<TerrainVertex, u8>(v).to_vec();
    assert!(bytes(&old.solid) == bytes(&new.solid), "solid, {what}");
    assert!(
        bytes(&old.translucent) == bytes(&new.translucent),
        "translucent, {what}"
    );
    assert_eq!(old.visibility, new.visibility, "{what}");
    assert_eq!(old.block_entities, new.block_entities, "{what}");
    assert_eq!(old.lights, new.lights, "{what}");
    assert_eq!(old.sprite_layers, new.sprite_layers, "{what}");
    assert_eq!(old.keep, new.keep, "{what}");
    assert_eq!(old.bounds, new.bounds, "{what}");
    assert_eq!(old.sides, new.sides, "{what}");
}

#[test]
fn meshes_match_the_previous_mesher() {
    let world = World::new("equality");
    // Both scratches live through every section, setting and radius.
    let (mut old_scratch, mut scratch) = (OldScratch::default(), MeshScratch::default());
    let (mut old, mut new) = (SectionMesh::default(), SectionMesh::default());
    let (mut solid, mut opaque_leaves, mut translucent, mut listed) = (0, 0, 0, 0);
    let mut visibilities = std::collections::BTreeSet::new();
    let leaves = world.render.sprite_layers["minecraft:block/leaves"] as u16;
    for (i, scene) in SCENES.into_iter().enumerate() {
        for (j, biomes) in BIOME_SCENES.into_iter().enumerate() {
            let chunks = world.chunks(scene, biomes, [[0, 0], [-7, 12], [900, -4000]][j]);
            for settings in 0..16 {
                let radius = [0, 1, 2, 7][(settings as usize / 2 + i + j) % 4];
                // Everything loaded, then each side and corner missing in turn.
                let missing = [0, 1 << 1 | 1 << 3, 1 << 5 | 1 << 8, 0b111_101_111];
                let region = region(&chunks, missing[(settings as usize + j) % 4]);
                let mut before = world.mesher(settings, radius);
                let mut after = world.mesher(settings, radius);
                for sy in 0..SECTIONS {
                    old = before.old_mesh(&region, sy, old, &mut old_scratch);
                    new = after.mesh_reusing(&region, sy, new, &mut scratch);
                    let what = format!("{scene:?} {biomes:?} {settings} {radius} {sy}");
                    assert_same(&old, &new, &what);
                    old.sort_solid();
                    new.sort_solid();
                    assert_same(&old, &new, &what);
                    solid += new.solid.len();
                    translucent += new.translucent.len();
                    listed += new.block_entities.len() * new.lights.len();
                    opaque_leaves += new
                        .solid
                        .iter()
                        .filter(|v| settings & 1 == 0 && v.layer == leaves | OPAQUE_LAYER)
                        .count();
                    visibilities.insert(new.visibility);
                }
            }
        }
    }
    // The scenes reach what they are there for.
    assert!(solid > 100_000 && translucent > 10_000 && listed > 1_000);
    assert!(opaque_leaves > 1_000, "canopy cores behind cutout leaves");
    assert!(visibilities.len() > 2);
}

#[test]
fn tints_match_the_previous_tints_at_every_block() {
    let world = World::new("tints");
    let mut colors = std::collections::BTreeSet::new();
    for (j, biomes) in BIOME_SCENES.into_iter().enumerate() {
        let [cx, cz] = [[0, 0], [-7, 12], [900, -4000]][j];
        let chunks = world.chunks(Scene::Solid, biomes, [cx, cz]);
        for radius in 0..=7 {
            for missing in [0, 0b010_001_100, 0b111_101_111, 0b111_111_111] {
                let region = region(&chunks, missing);
                // The first, a middle and the last section; -1 and 4 clamp to them.
                for sy in [-1, 0, 2, 3, 4] {
                    let origin = [cx, cz, MIN_Y + sy * 16];
                    let zoom = BiomeZoom::new(i64::from(sy) * 0x5851_F42D_4C95_7F2D);
                    let biomes = &world.biomes;
                    let mut old = reference::Tints::new(&region, biomes, zoom, radius, origin);
                    let mut new = Tints::new(&region, biomes, zoom, radius, origin);
                    // Blocks in a scattered order, more of them for small radii.
                    for i in 0..4096 / (1 + radius * radius) {
                        let c = (i * 2731) & 4095;
                        let (x, y, z) = (c & 15, c >> 8, c >> 4 & 15);
                        for resolver in [
                            Resolver::Grass,
                            Resolver::Foliage,
                            Resolver::Dry,
                            Resolver::Water,
                        ] {
                            // Some tables of a layer stay unused in a section.
                            if (c >> 8 ^ sy) & 3 == resolver as i32 {
                                continue;
                            }
                            let color = new.get(resolver, x, y, z);
                            assert_eq!(color, old.get(resolver, x, y, z));
                            colors.insert(color);
                        }
                    }
                }
            }
        }
    }
    assert!(colors.len() > 1_000);
}

fn compare(name: &str, per_round: f64, mut run: impl FnMut(bool)) {
    let (mut old, mut new) = (Vec::new(), Vec::new());
    for round in 0..62 {
        for after in [round % 2 == 0, round % 2 != 0] {
            let start = std::time::Instant::now();
            run(after);
            let us = start.elapsed().as_secs_f64() * 1e6 / per_round;
            // The first rounds warm both up.
            if round > 1 {
                if after { &mut new } else { &mut old }.push(us);
            }
        }
    }
    for samples in [&mut old, &mut new] {
        samples.sort_by(f64::total_cmp);
    }
    let (a, b) = (old[old.len() / 2], new[new.len() / 2]);
    println!(
        "{name}: median {a:.1} -> {b:.1} us/section ({:.2}x); best {:.1} -> {:.1}",
        a / b,
        old[0],
        new[0]
    );
}

#[test]
#[ignore = "benchmark"]
fn benchmark_mesher_stages_and_whole() {
    use std::hint::black_box;
    let world = World::new("benchmark");
    let info = &world.tables.info;
    for (scene, biomes) in [
        (Scene::Terrain, BiomeScene::One),
        (Scene::Terrain, BiomeScene::Border),
        (Scene::Canopy, BiomeScene::One),
        (Scene::Solid, BiomeScene::One),
        (Scene::Noise, BiomeScene::Noise),
    ] {
        let chunks = world.chunks(scene, biomes, [0, 0]);
        let region = region(&chunks, 0);
        let name = format!("{scene:?}/{biomes:?}");
        let sections = f64::from(SECTIONS);
        let (mut old_scratch, mut scratch) = (OldScratch::default(), MeshScratch::default());
        let mut out = SectionMesh::default();
        let (mut before, mut after) = (world.mesher(0, 2), world.mesher(0, 2));
        compare(&format!("{name} whole mesh"), sections, |new| {
            for sy in 0..SECTIONS {
                let mesh = std::mem::take(&mut out);
                out = if new {
                    after.mesh_reusing(black_box(&region), sy, mesh, &mut scratch)
                } else {
                    before.old_mesh(black_box(&region), sy, mesh, &mut old_scratch)
                };
                black_box(&out);
            }
        });
        let (mut pad, mut own) = (Padded::default(), Box::new([0; 4096]));
        compare(&format!("{name}   fill"), sections * 10.0, |new| {
            for sy in (0..SECTIONS).cycle().take(SECTIONS as usize * 10) {
                if new {
                    pad.fill(black_box(&region), sy, &mut own);
                } else {
                    pad.old_fill(black_box(&region), sy, &mut own);
                }
                black_box(&pad);
            }
        });
        // Grass on six layers, as on a slope.
        let grass = |get: &mut dyn FnMut(i32, i32, i32) -> u32| {
            for i in 0..6 * 256 {
                black_box(get(i & 15, i >> 8, i >> 4 & 15));
            }
        };
        let (biomes, zoom, origin) = (&world.biomes, BiomeZoom::new(7), [0, 0, MIN_Y + 16]);
        compare(&format!("{name}   tints"), 4.0, |new| {
            for _ in 0..4 {
                if new {
                    let mut tints = Tints::new(&region, biomes, zoom, 2, origin);
                    grass(&mut |x, y, z| tints.get(Resolver::Grass, x, y, z));
                } else {
                    let mut tints = reference::Tints::new(&region, biomes, zoom, 2, origin);
                    grass(&mut |x, y, z| tints.get(Resolver::Grass, x, y, z));
                }
            }
        });
        let pads: Vec<Padded> = (0..SECTIONS).map(|sy| Padded::new(&region, sy)).collect();
        let mut stack = Vec::new();
        // The rows also serve the buried-block tests: their whole cost counts here.
        compare(
            &format!("{name}   rows and flood"),
            sections * 10.0,
            |new| {
                for pad in pads.iter().cycle().take(pads.len() * 10) {
                    black_box(if new {
                        let rows = Rows::new(black_box(pad), &world.tables.classes);
                        visibility_of_rows(&mut rows.open(), &mut stack)
                    } else {
                        reference::old_visibility(black_box(pad), info, &mut stack)
                    });
                }
            },
        );
        // The flood alone, over rows the buried-block tests need anyway.
        let open: Vec<[u16; 256]> = pads
            .iter()
            .map(|pad| Rows::new(pad, &world.tables.classes).open())
            .collect();
        compare(&format!("{name}   flood"), sections * 50.0, |new| {
            for i in (0..pads.len()).cycle().take(pads.len() * 50) {
                black_box(if new {
                    visibility_of_rows(&mut black_box(&open[i]).clone(), &mut stack)
                } else {
                    reference::old_visibility(black_box(&pads[i]), info, &mut stack)
                });
            }
        });
    }
}
