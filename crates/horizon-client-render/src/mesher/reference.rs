//! The section mesher as it was before row masks, kept tint layers, tints by
//! biome cell and range reads: what `equality_tests` hold the mesher to.
use super::*;

#[derive(Default)]
pub(super) struct OldScratch {
    padded: Padded,
    own: Option<Box<[u32; 4096]>>,
    visibility: Vec<usize>,
    models: Vec<u32>,
}
pub(super) fn old_visibility(pad: &Padded, info: &[Info], stack: &mut Vec<usize>) -> u64 {
    // The all-visible shortcut can leave a partially filled stack behind.
    stack.clear();
    // Opaque cells are already visited: resolve each state's opacity once,
    // then reuse this map for the flood fill and the uniform-section shortcuts.
    let mut seen = [false; 4096];
    let mut opaque_count = 0;
    for y in 0..16 {
        for z in 0..16 {
            let row = pi(0, y, z);
            for x in 0..16 {
                let opaque = info[pad.blocks[row + x] as usize].solid;
                seen[(y as usize) << 8 | (z as usize) << 4 | x] = opaque;
                opaque_count += usize::from(opaque);
            }
        }
    }
    if opaque_count == 0 {
        return ALL_VISIBLE;
    }
    if opaque_count == 4096 {
        return 0;
    }
    let mut result = 0u64;
    for start in 0..4096usize {
        if seen[start] {
            continue;
        }
        let mut faces = 0u8;
        seen[start] = true;
        stack.push(start);
        while let Some(c) = stack.pop() {
            let (x, y, z) = ((c & 15) as i32, (c >> 8) as i32, ((c >> 4) & 15) as i32);
            if y == 0 {
                faces |= 1 << 0;
            }
            if y == 15 {
                faces |= 1 << 1;
            }
            if z == 0 {
                faces |= 1 << 2;
            }
            if z == 15 {
                faces |= 1 << 3;
            }
            if x == 0 {
                faces |= 1 << 4;
            }
            if x == 15 {
                faces |= 1 << 5;
            }
            // A single connected region touching all six faces sets every
            // pair (including the diagonal); unvisited cavities cannot add more.
            if faces == 0b11_1111 {
                return ALL_VISIBLE;
            }
            for (dx, dy, dz) in [
                (1, 0, 0),
                (-1, 0, 0),
                (0, 1, 0),
                (0, -1, 0),
                (0, 0, 1),
                (0, 0, -1),
            ] {
                let (nx, ny, nz) = (x + dx, y + dy, z + dz);
                if !(0..16).contains(&nx) || !(0..16).contains(&ny) || !(0..16).contains(&nz) {
                    continue;
                }
                let n = (ny << 8 | nz << 4 | nx) as usize;
                if !seen[n] {
                    seen[n] = true;
                    stack.push(n);
                }
            }
        }
        for a in 0..6 {
            if faces & (1 << a) != 0 {
                for b in 0..6 {
                    if faces & (1 << b) != 0 {
                        result |= 1 << (a * 6 + b);
                    }
                }
            }
        }
        if result == ALL_VISIBLE {
            return result;
        }
    }
    result
}
/// Biome tints of one block layer: the zoomed biome of every block of the
/// layer plus the blend radius around it, and the blended colours per column.
struct Layer {
    zoomed: Vec<u16>,
    colors: [[u32; 256]; 4],
}
/// `ClientLevel.calculateBlockTint` behind a per-layer `BlockTintCache`: each
/// block averages the colours of the biomes `BiomeManager.getBiome` picks (the
/// eight-corner zoom) over a `(2r+1)^2` square at the block's own height.
/// Layers and columns are only computed when a tinted block asks for them.
pub(super) struct Tints<'a> {
    region: &'a [[Option<&'a Chunk>; 3]; 3],
    biomes: &'a Biomes,
    zoom: BiomeZoom,
    radius: i32,
    plains: u16,
    /// Chunk x, chunk z and the section's lowest block y.
    origin: [i32; 3],
    layers: [Option<Box<Layer>>; 16],
}
impl<'a> Tints<'a> {
    pub(super) fn new(
        region: &'a [[Option<&'a Chunk>; 3]; 3],
        biomes: &'a Biomes,
        zoom: BiomeZoom,
        radius: i32,
        origin: [i32; 3],
    ) -> Self {
        Self {
            region,
            biomes,
            zoom,
            radius: radius.clamp(0, 7),
            plains: biomes.id("minecraft:plains"),
            origin,
            layers: Default::default(),
        }
    }
    /// The blended tint of block `(x, y, z)` (section-local x/z, y in 0..16).
    pub(super) fn get(&mut self, resolver: Resolver, x: i32, y: i32, z: i32) -> u32 {
        let r = self.radius;
        let dim = (16 + 2 * r) as usize;
        let layer = self.layers[y as usize].get_or_insert_with(|| {
            Box::new(Layer {
                zoomed: vec![NO_BIOME; dim * dim],
                colors: [[UNSET; 256]; 4],
            })
        });
        let slot = (z * 16 + x) as usize;
        let cached = layer.colors[resolver as usize][slot];
        if cached != UNSET {
            return cached;
        }
        let [cx, cz, base_y] = self.origin;
        let (bx, by, bz) = (cx * 16, base_y + y, cz * 16);
        let (mut red, mut green, mut blue) = (0, 0, 0);
        for dz in -r..=r {
            for dx in -r..=r {
                let cell = ((z + dz + r) as usize) * dim + (x + dx + r) as usize;
                let mut biome = layer.zoomed[cell];
                if biome == NO_BIOME {
                    // BiomeManager.getBiome over the loaded chunks (plains
                    // where there is none).
                    let q = self
                        .zoom
                        .quart_at_block(BlockPos::new(bx + x + dx, by, bz + z + dz));
                    let (rx, rz) = ((q[0] >> 2) - cx + 1, (q[2] >> 2) - cz + 1);
                    biome = if (0..3).contains(&rx) && (0..3).contains(&rz) {
                        self.region[rz as usize][rx as usize].map_or(self.plains, |c| {
                            c.biome((q[0] & 3) * 4, q[1] * 4, (q[2] & 3) * 4)
                        })
                    } else {
                        self.plains
                    };
                    layer.zoomed[cell] = biome;
                }
                let c = match resolver {
                    Resolver::Grass => {
                        self.biomes
                            .grass(biome, f64::from(bx + x + dx), f64::from(bz + z + dz))
                    }
                    Resolver::Foliage => self.biomes.get(biome).foliage,
                    Resolver::Dry => self.biomes.get(biome).dry_foliage,
                    Resolver::Water => self.biomes.get(biome).water,
                };
                red += c >> 16 & 255;
                green += c >> 8 & 255;
                blue += c & 255;
            }
        }
        let n = ((2 * r + 1) * (2 * r + 1)) as u32;
        let color = (red / n) << 16 | (green / n) << 8 | (blue / n);
        layer.colors[resolver as usize][slot] = color;
        color
    }
}
impl Padded {
    pub(super) fn old_fill(
        &mut self,
        region: &[[Option<&Chunk>; 3]; 3],
        sy: i32,
        own: &mut [u32; 4096],
    ) {
        self.blocks.resize(P * P * P, 0);
        self.light.resize(P * P * P, 0);
        let (blocks, light) = (&mut self.blocks, &mut self.light);
        let center_chunk = region[1][1];
        let base_y = center_chunk.map_or(MIN_Y, Chunk::min_y) + sy * 16;
        // The section itself is unpacked in one pass; the border cells of the
        // neighbouring sections are read one by one.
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
                let row = &region[((z + 16) >> 4) as usize];
                let row_idx = (y_base + (z + B) as usize) * P;
                // The row crosses three chunks: `B` cells, 16 and `B` again.
                for (cx, from, to) in [(0, -B, 0), (1, 0, 16), (2, 16, 16 + B)] {
                    let cells = row_idx + (from + B) as usize..row_idx + (to + B) as usize;
                    let (blocks, light) = (&mut blocks[cells.clone()], &mut light[cells]);
                    // A neighbour not loaded continues this chunk's edge
                    // column. As lit air, the outermost chunks' water drew
                    // a wall toward it (fluids show both sides), a light
                    // sheet in the water where far terrain carries on.
                    // Vanilla draws no chunk without its neighbours.
                    let (chunk, lz, edge) = match (row[cx], center_chunk) {
                        (Some(c), _) => (c, z & 15, None),
                        (None, Some(c)) => {
                            let edge = [Some(0), None, Some(15)][cx];
                            (c, z.clamp(0, 15), edge)
                        }
                        (None, None) => {
                            blocks.fill(0);
                            light.fill(0xF0);
                            continue;
                        }
                    };
                    let Some(section) = chunk.section_index(wy).map(|s| &chunk.sections[s]) else {
                        // Outside the build height: air, dark below, open sky above.
                        blocks.fill(0);
                        light.fill(if wy < chunk.min_y() { 0 } else { 0xF0 });
                        continue;
                    };
                    if let Some(x) = edge {
                        let i = index(x, wy, lz);
                        blocks.fill(section.get(i));
                        light.fill(section.light(i));
                        continue;
                    }
                    let start = index(from & 15, wy, lz);
                    let run = start..start + blocks.len();
                    if in_y && center_chunk.is_some_and(|c| std::ptr::eq(c, chunk)) {
                        blocks.copy_from_slice(&own[run.clone()]);
                    } else {
                        for (block, i) in blocks.iter_mut().zip(run.clone()) {
                            *block = section.get(i);
                        }
                    }
                    match &section.light {
                        Light::Uniform(value) => light.fill(*value),
                        Light::Full(values) => light.copy_from_slice(&values[run]),
                    }
                }
            }
        }
    }
}
impl Mesher<'_> {
    pub(super) fn old_mesh(
        &mut self,
        region: &[[Option<&Chunk>; 3]; 3],
        sy: i32,
        mut out: SectionMesh,
        scratch: &mut OldScratch,
    ) -> SectionMesh {
        out.clear();
        let center = region[1][1].expect("centre chunk");
        let section = &center.sections[sy as usize];
        if section.is_uniform(0) {
            return out;
        }
        let own = scratch.own.get_or_insert_with(|| Box::new([0; 4096]));
        scratch.padded.old_fill(region, sy, own);
        let pad = &scratch.padded;
        out.visibility = old_visibility(pad, &self.tables.info, &mut scratch.visibility);
        let base_y = center.min_y() + sy * 16;
        let mut tints = Tints::new(
            region,
            self.biomes,
            self.zoom,
            self.blend_radius,
            [center.x, center.z, base_y],
        );
        let info = &self.tables.info;
        let catalog = &self.render.model_catalog;
        for y in 0..16 {
            for z in 0..16 {
                for x in 0..16 {
                    let id = pad.blocks[pi(x, y, z)];
                    if id == 0 {
                        continue;
                    }
                    let state = &info[id as usize];
                    if state.block_entity {
                        out.block_entities
                            .push(([center.x * 16 + x, base_y + y, center.z * 16 + z], id));
                    }
                    if state.emission > 0 {
                        out.lights
                            .push(([center.x * 16 + x, base_y + y, center.z * 16 + z], id));
                    }
                    let block_opaque = |s: &Info| s.solid || (!self.cutout_leaves && s.leaves);
                    if block_opaque(state)
                        && Direction::ALL.iter().all(|d| {
                            let [dx, dy, dz] = d.normal();
                            block_opaque(&info[pad.blocks[pi(x + dx, y + dy, z + dz)] as usize])
                        })
                    {
                        continue;
                    }
                    // Cull buried interior leaf blocks surrounded on all 6 sides by leaves or
                    // solid blocks so dense tree canopies do not emit thousands of hidden layers.
                    if self.cutout_leaves
                        && state.leaves
                        && Direction::ALL.iter().all(|d| {
                            let [dx, dy, dz] = d.normal();
                            let ni = &info[pad.blocks[pi(x + dx, y + dy, z + dz)] as usize];
                            ni.solid || ni.leaves
                        })
                    {
                        continue;
                    }
                    if state.fluid.kind() != FluidKind::Empty {
                        let water = tints.get(Resolver::Water, x, y, z);
                        let shade = (self.nether_shading, self.shader_pack_lighting);
                        fluid::tesselate(self.tables, shade, pad, water, &mut out, [x, y, z]);
                    }
                    if !state.model {
                        continue;
                    }
                    let world = BlockPos::new(center.x * 16 + x, base_y + y, center.z * 16 + z);
                    if catalog
                        .models_at(BlockStateId(id), world, &mut scratch.models)
                        .is_err()
                    {
                        continue;
                    }
                    // ModelBlockRenderer: the first part decides smooth lighting
                    // for all; light-emitting blocks are always lit flat.
                    let Some(first) = scratch.models.first() else {
                        continue;
                    };
                    let ao = self.smooth_lighting
                        && state.emission == 0
                        && catalog.model(*first).ambient_occlusion;
                    let origin = match offset(state, world.x, world.z) {
                        Some(o) => [
                            x as f32 + o[0] as f32,
                            y as f32 + o[1] as f32,
                            z as f32 + o[2] as f32,
                        ],
                        None => [x as f32, y as f32, z as f32],
                    };
                    let mut visible = [false; 6];
                    let mut force_opaque_face = [false; 6];
                    for d in Direction::ALL {
                        let [dx, dy, dz] = d.normal();
                        let neighbor = pad.blocks[pi(x + dx, y + dy, z + dz)];
                        let other = &info[neighbor as usize];
                        if state.leaves && other.leaves {
                            if !self.cutout_leaves {
                                visible[d as usize] = false;
                                continue;
                            }
                            let other_surrounded = Direction::ALL.iter().all(|nd| {
                                let [nx, ny, nz] = nd.normal();
                                let ni = &info[pad.blocks[pi(x + dx + nx, y + dy + ny, z + dz + nz)]
                                    as usize];
                                ni.solid || ni.leaves
                            });
                            if other_surrounded {
                                // Boundary between the outer cutout leaf shell and the buried
                                // canopy core: render as opaque so looking through outer leaf
                                // holes shows tinted foliage while Early-Z/FPK kills overdraw.
                                visible[d as usize] = true;
                                force_opaque_face[d as usize] = true;
                            } else {
                                // Shared seam between two outer-shell leaf blocks: cull internal
                                // double-faces while keeping all outer air-facing sides cutout.
                                visible[d as usize] = false;
                            }
                            continue;
                        }
                        visible[d as usize] = self
                            .visibility
                            .should_render_face(BlockStateId(id), BlockStateId(neighbor), d, true)
                            .unwrap_or(true);
                    }
                    for &model_index in &scratch.models {
                        for face in &catalog.model(model_index).faces {
                            if face.quad.cull.is_some_and(|d| !visible[d as usize]) {
                                continue;
                            }
                            let force_opaque = (!self.cutout_leaves && state.leaves)
                                || face
                                    .quad
                                    .cull
                                    .is_some_and(|d| force_opaque_face[d as usize]);
                            self.old_face(
                                pad,
                                &mut tints,
                                &mut out,
                                [x, y, z],
                                origin,
                                face,
                                ao,
                                state,
                                force_opaque,
                            );
                        }
                    }
                }
            }
        }
        out.finish_sprite_layers();
        out
    }
    /// `BlockColors` tint source `index`, or `None` for an untinted (-1) layer.
    fn old_tint(state: &Info, index: i32, tints: &mut Tints, [x, y, z]: [i32; 3]) -> Option<u32> {
        if index < 0 || index >= i32::from(state.tint_count) {
            return None;
        }
        Some(match state.tints[(index as usize).min(1)] {
            Tint::None => return None,
            Tint::Grass | Tint::GrassBlock | Tint::SugarCane => tints.get(Resolver::Grass, x, y, z),
            Tint::TallGrassUpper => tints.get(Resolver::Grass, x, y, z),
            Tint::Foliage => tints.get(Resolver::Foliage, x, y, z),
            Tint::DryFoliage => tints.get(Resolver::Dry, x, y, z),
            Tint::Water => tints.get(Resolver::Water, x, y, z),
            Tint::Constant(c) => c,
            Tint::LilyPad => 0x20_8030,
            Tint::Redstone(p) => redstone_color(p),
            Tint::Stem(age) => stem_color(age),
        })
    }
    #[allow(clippy::too_many_arguments)]
    fn old_face(
        &self,
        pad: &Padded,
        tints: &mut Tints,
        out: &mut SectionMesh,
        pos: [i32; 3],
        origin: [f32; 3],
        face: &BakedFace,
        ao: bool,
        state: &Info,
        force_opaque: bool,
    ) {
        let q = &face.quad;
        // A quad's own light (a model's glowing part) may raise the tier; whether it
        // shines all over stays the block's.
        let tier = (state.tier & !WHOLE).max(hdr_tier("", q.light_emission)) | state.tier & WHOLE;
        let shade_face = q.shade_direction_override.unwrap_or(q.facing);
        let directional = if self.shader_pack_lighting {
            1.0
        } else {
            lighting::cardinal(self.nether_shading, shade_face)
        };
        // Grey level per vertex before tinting, and vanilla light coords.
        let (gray, coords) = if ao {
            let info = &self.tables.info;
            let (brightness, coords) =
                lighting::ambient_occlusion(pad, info, state, pos, &q.positions, q.facing);
            let gray = brightness.map(|b| lighting::scale(lighting::gray(b), directional));
            (gray, coords)
        } else {
            let coords = match q.cull {
                Some(d) => lighting::coords(pad, state, lighting::step(pos, d)),
                None => lighting::flat(pad, state, pos, &q.positions, q.facing),
            };
            ([lighting::gray(directional); 4], [coords; 4])
        };
        let tint = Self::old_tint(state, q.tint_index, tints, pos);
        if self.tables.is_animated(face.layer as u16) {
            out.note_sprite_layer(face.layer as u16);
        }
        let target = if face.translucent {
            &mut out.translucent
        } else {
            &mut out.solid
        };
        for i in 0..4 {
            let g = gray[i] as u32;
            let rgb = match tint {
                Some(t) => [16, 8, 0].map(|shift| g * (t >> shift & 255) / 255),
                None => [g; 3],
            };
            let p = q.positions[i];
            target.push(TerrainVertex::new(
                [p[0] + origin[0], p[1] + origin[1], p[2] + origin[2]],
                q.uv[i],
                // Opaque leaves (forceOpaque) and quads over opaque texels draw in the
                // solid layer: no alpha cutout (a dirt path's side skips its clear top row).
                if (face.opaque && !face.translucent) || force_opaque {
                    face.layer as u16 | OPAQUE_LAYER
                } else {
                    face.layer as u16
                },
                (emitting(pack_rgb(rgb), tier) & !FLUID_FACE_BITS)
                    | (((q.facing as u32) & 0x7) << 28),
                pack_coords(lighting::with_emission(coords[i], q.light_emission)),
            ));
        }
    }
}
