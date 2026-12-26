//! Would-be-culled translucent-section counter (OD-4 wave 4, Tier 3
//! measure-only). Runs the game's existing section box test — the same
//! `cull.wgsl` shader the solid path uses, byte for byte, with the Vulkan
//! early-depth fragment `gfx/cull.rs` appends — over the translucent sections
//! of seeded scenes, with results counted and never applied: test entries
//! carry a zero draw count, so the test's own `see` writes nothing anywhere;
//! there is no draw-path change and no feedback into any renderer.
//!
//! Scene set per the wave-4 research (art_7fe40Gt6 §2b): ocean, swamp
//! (many small water), glass panes, underwater (translucent over the
//! camera), and a no-water control, each at render distance 16 and 32.
//! Solid occluder walls stand between the camera and the water with seeded
//! gaps, so some translucent boxes are provably hidden and others are not.
//!
//! The gate is a count, not a picture: the probe prints, per scene and
//! render distance, how many translucent sections and how many translucent
//! indices the existing box test would cull. The full golden-capture
//! pixel-exact proof (reference and candidate frame captures, per-frame
//! equality) is the future work order's protocol (art_7fe40Gt6 §2b); this
//! probe only sizes the win.
//!
//! cargo run --release -p horizon-client-render --example translucent_occlusion_probe

// The game's box test, byte for byte, plus the early-depth fragment the
// Vulkan path appends (gfx/cull.rs EARLY_TEST, private, copied verbatim).
const WGSL: &str = include_str!("../src/gfx/cull.wgsl");
const EARLY_TEST: &str = "
@fragment
@early_depth_test(force)
fn fs_box_early(in: Box) -> @location(0) vec4<f32> {
    see(in.test);
    return vec4(0.0);
}
";

// The probe's own solid pass: solid boxes with depth writes into the world
// pass's reversed depth, so the box test reads a depth that means what it
// means in the game (greater or equal passes; far clears to 0).
const SOLID_WGSL: &str = "
struct Globals { view_proj: mat4x4<f32> }
@group(0) @binding(0) var<uniform> globals: Globals;
@group(0) @binding(1) var<storage, read> boxes: array<vec4<f32>>;
struct Solid { @builtin(position) position: vec4<f32> }
const CUBE = array<u32, 36>(
    0u, 1u, 2u, 2u, 1u, 3u, 4u, 6u, 2u, 4u, 7u, 6u, 4u, 5u, 7u, 7u, 5u, 1u,
    0u, 2u, 6u, 6u, 1u, 7u, 0u, 6u, 4u, 1u, 6u, 7u, 1u, 3u, 5u, 0u, 1u, 2u,
);
@vertex
fn vs_solid(@builtin(vertex_index) v: u32, @builtin(instance_index) i: u32) -> Solid {
    let min_corner = boxes[i].xyz;
    let c = CUBE[v];
    let corner = min_corner + 8.0 * vec3(
        f32(c & 1u), f32((c >> 1u) & 1u), f32((c >> 2u) & 1u));
    var out: Solid;
    out.position = globals.view_proj * vec4(corner, 1.0);
    return out;
}
@fragment
fn fs_solid(in: Solid) -> @location(0) vec4<f32> { return vec4(0.0); }
";

/// One seeded scene: solid occluders (8-block cubes) and the translucent
/// sections in view (world-space section min corner, translucent indices).
struct Scene {
    name: &'static str,
    solids: Vec<[f32; 3]>,
    translucent: Vec<([f32; 3], u32)>,
}

fn rng(seed: &mut u64) -> f32 {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    ((*seed >> 33) as u32) as f32 / u32::MAX as f32
}

fn index_count(seed: &mut u64, lo: u32, hi: u32) -> u32 {
    lo + (rng(seed) * (hi - lo) as f32) as u32
}

/// A camera at (0, 40, 0) looking down -Z; solid occluder walls every ~24
/// blocks with seeded gaps; the water behind or around them.
fn seed_scene(name: &'static str, water: &str, distance: i32) -> Scene {
    let mut seed = 0xC0FFEE_u64;
    let mut solids = Vec::new();
    let mut translucent = Vec::new();
    let section = 16.0_f32;
    let span = distance as f32 * section;
    // Occluder walls from 24 blocks out.
    for wall in 0..(distance / 2) {
        let z = -(wall as f32 + 2.0) * 24.0;
        for x in -distance..=distance {
            let height = if rng(&mut seed) < 0.25 {
                0
            } else {
                2 + (rng(&mut seed) * 5.0).floor() as i32
            };
            for level in 0..height {
                solids.push([x as f32 * section, (level * 8) as f32, z]);
            }
        }
    }
    match water {
        // A broad plane of water sections under and ahead of the camera.
        "ocean" | "swamp" => {
            let step = if water == "ocean" { 1 } else { 3 };
            let mut z = -2.0 * section;
            while z > -span {
                let mut x = -span;
                while x < span {
                    if water != "swamp" || rng(&mut seed) < 0.3 {
                        translucent.push(([x, 8.0, z], index_count(&mut seed, 200, 3000)));
                    }
                    x += section * step as f32;
                }
                z -= section;
            }
        }
        // Tall panes ahead of the camera.
        "glass" => {
            for i in -distance..=distance {
                translucent.push((
                    [i as f32 * section, 8.0, -2.0 * section],
                    index_count(&mut seed, 100, 900),
                ));
            }
        }
        // A water ceiling over the camera: translucent behind nothing.
        "underwater" => {
            let mut z = -2.0 * section;
            while z > -span {
                let mut x = -span;
                while x < span {
                    translucent.push(([x, 48.0, z], index_count(&mut seed, 500, 5000)));
                    x += section;
                }
                z -= section;
            }
        }
        _ => {}
    }
    Scene {
        name,
        solids,
        translucent,
    }
}

fn main() {
    // `--scenes`: print the seeded scene inventory without a device — the
    // counts and index totals are host-computable; only the box test needs
    // a GPU.
    if std::env::args().any(|a| a == "--scenes") {
        for distance in [16, 32] {
            for (name, water) in [
                ("ocean", "ocean"),
                ("swamp", "swamp"),
                ("glass", "glass"),
                ("underwater", "underwater"),
                ("no_water_control", "none"),
            ] {
                let scene = seed_scene(name, water, distance);
                let indices: u64 = scene.translucent.iter().map(|(_, i)| u64::from(*i)).sum();
                println!(
                    "scene={} rd={distance} solid_boxes={} sections={} translucent_indices={indices}",
                    scene.name,
                    scene.solids.len(),
                    scene.translucent.len()
                );
            }
        }
        return;
    }
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
        println!("adapter=none");
        println!(
            "result=blocked no GPU adapter on this host; the box test runs on a Vulkan host \
             with SHADER_EARLY_DEPTH_TEST (the backend gate of cull.rs Cull::supported)"
        );
        return;
    };
    let info = adapter.get_info();
    let Ok((device, queue)) = pollster::block_on(adapter.request_device(&Default::default()))
    else {
        println!("adapter={info:?} result=blocked device request failed");
        return;
    };
    let early = info.backend == wgpu::Backend::Vulkan
        && device
            .features()
            .contains(wgpu::Features::SHADER_EARLY_DEPTH_TEST);
    println!(
        "adapter={:?} backend={:?} early_depth_test={early}",
        info.name, info.backend
    );
    if !early {
        println!(
            "result=blocked the Vulkan box test needs SHADER_EARLY_DEPTH_TEST (cull.rs \
             DepthTest::Early); run on a Vulkan host with the feature"
        );
        return;
    }

    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("translucent probe box test"),
        source: wgpu::ShaderSource::Wgsl(format!("{WGSL}{EARLY_TEST}").into()),
    });
    let solid_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("translucent probe solid depth"),
        source: wgpu::ShaderSource::Wgsl(SOLID_WGSL.into()),
    });
    let buffer = |read_only| wgpu::BindingType::Buffer {
        ty: wgpu::BufferBindingType::Storage { read_only },
        has_dynamic_offset: false,
        min_binding_size: None,
    };
    let uniform = wgpu::BindingType::Buffer {
        ty: wgpu::BufferBindingType::Uniform,
        has_dynamic_offset: false,
        min_binding_size: None,
    };
    let vertex = wgpu::ShaderStages::VERTEX;
    let fragment = wgpu::ShaderStages::FRAGMENT;
    let both = wgpu::ShaderStages::VERTEX_FRAGMENT;
    let box_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("translucent probe tests"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: vertex,
                ty: buffer(true),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: fragment,
                ty: buffer(false),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: both,
                ty: buffer(false),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: vertex,
                ty: buffer(true),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: vertex,
                ty: uniform,
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 5,
                visibility: both,
                ty: uniform,
                count: None,
            },
        ],
    });
    let solid_bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("translucent probe solid"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: vertex,
                ty: uniform,
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: vertex,
                ty: buffer(true),
                count: None,
            },
        ],
    });
    let box_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("translucent probe box"),
        bind_group_layouts: &[Some(&box_layout)],
        ..Default::default()
    });
    let solid_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("translucent probe solid"),
        bind_group_layouts: &[Some(&solid_bind_layout)],
        ..Default::default()
    });
    let noop_color = || wgpu::ColorTargetState {
        format: wgpu::TextureFormat::Rgba8Unorm,
        blend: None,
        write_mask: wgpu::ColorWrites::empty(),
    };
    let box_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("translucent probe box test"),
        layout: Some(&box_pipeline_layout),
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs_box"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            cull_mode: Some(wgpu::Face::Back),
            ..Default::default()
        },
        // The world pass's reversed depth test, without writes (cull.rs).
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs_box_early"),
            compilation_options: Default::default(),
            targets: &[Some(noop_color())],
        }),
        multiview_mask: None,
        cache: None,
    });
    let solid_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("translucent probe solid depth"),
        layout: Some(&solid_pipeline_layout),
        vertex: wgpu::VertexState {
            module: &solid_module,
            entry_point: Some("vs_solid"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &solid_module,
            entry_point: Some("fs_solid"),
            compilation_options: Default::default(),
            targets: &[Some(noop_color())],
        }),
        multiview_mask: None,
        cache: None,
    });

    let size = wgpu::Extent3d {
        width: 1024,
        height: 1024,
        depth_or_array_layers: 1,
    };
    let color = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("translucent probe color"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let depth = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("translucent probe depth"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let (color_view, depth_view) = (
        color.create_view(&Default::default()),
        depth.create_view(&Default::default()),
    );

    // The scenes, at both render distances; buffers sized to the largest.
    let scenes: Vec<Scene> = [16, 32]
        .iter()
        .flat_map(|&rd| {
            [
                ("ocean", "ocean"),
                ("swamp", "swamp"),
                ("glass", "glass"),
                ("underwater", "underwater"),
                ("no_water_control", "none"),
            ]
            .iter()
            .map(move |&(name, water)| seed_scene(name, water, rd))
        })
        .collect();
    let capacity = scenes
        .iter()
        .map(|s| s.translucent.len())
        .max()
        .unwrap_or(1)
        .max(1) as u64;
    let solid_capacity = scenes
        .iter()
        .map(|s| s.solids.len())
        .max()
        .unwrap_or(1)
        .max(1) as u64;

    let tests = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("translucent probe tests"),
        size: capacity * 16,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let results = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("translucent probe results"),
        size: capacity * 4,
        usage: wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::COPY_DST
            | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let phase2 = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("translucent probe phase2"),
        size: 16,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let origins = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("translucent probe origins"),
        size: capacity * 16,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let globals = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("translucent probe globals"),
        size: 80,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let params = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("translucent probe params"),
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let solid_boxes = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("translucent probe solid boxes"),
        size: solid_capacity * 16,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("translucent probe readback"),
        size: capacity * 4,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    // The camera and its reversed-Z projection (near 0.1, 70 degrees).
    let (cam_y, near, far_inv) = (40.0_f32, 0.1_f32, 1.0_f32);
    let f = 1.0_f32 / (35.0_f32.to_radians()).tan();
    let view_proj: [f32; 16] = [
        f,
        0.0,
        0.0,
        0.0, //
        0.0,
        f,
        0.0,
        0.0, //
        0.0,
        0.0,
        -1.0,
        0.0, //
        0.0,
        0.0,
        near * far_inv,
        0.0, // z_ndc = near / -z
    ];
    queue.write_buffer(&globals, 0, bytemuck::cast_slice(&view_proj));
    // Params: the frame stamp and the big-box share (cull.rs BIG = 0.25).
    let params_data: [f32; 4] = [1.0, 0.25, 0.0, 0.0];
    queue.write_buffer(&params, 0, bytemuck::cast_slice(&params_data));
    queue.write_buffer(&phase2, 0, bytemuck::cast_slice(&[0u32; 4]));

    let box_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("translucent probe tests"),
        layout: &box_layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: tests.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: results.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: phase2.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: origins.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: globals.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: params.as_entire_binding(),
            },
        ],
    });
    let solid_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("translucent probe solid"),
        layout: &solid_bind_layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: globals.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: solid_boxes.as_entire_binding(),
            },
        ],
    });

    for scene in &scenes {
        let sections = scene.translucent.len();
        if sections == 0 {
            println!(
                "probe scene={} sections=0 translucent_indices=0 culled_sections=0 \
                 culled_indices=0 culled_share=0.0",
                scene.name
            );
            continue;
        }
        // Camera-relative section origins (the game stores origins the same
        // way) and the test entries: [origin index, 0 draws, 0, 0] — the
        // zero draw count is what keeps the results counted, never applied.
        let mut origin_data = Vec::with_capacity(sections * 4);
        let mut test_data = Vec::with_capacity(sections * 4);
        for (i, (min_corner, _)) in scene.translucent.iter().enumerate() {
            origin_data.extend_from_slice(&[
                min_corner[0],
                min_corner[1] - cam_y,
                min_corner[2],
                0.0,
            ]);
            test_data.extend_from_slice(&[i as u32, 0, 0, 0]);
        }
        let mut solid_data = Vec::with_capacity(scene.solids.len() * 4);
        for min_corner in &scene.solids {
            solid_data.extend_from_slice(min_corner);
            solid_data.push(0.0);
        }
        queue.write_buffer(&origins, 0, bytemuck::cast_slice(&origin_data));
        queue.write_buffer(&tests, 0, bytemuck::cast_slice(&test_data));
        queue.write_buffer(&solid_boxes, 0, bytemuck::cast_slice(&solid_data));
        // The results stamp clears to 0; this frame's stamp is 1.
        let zeros = vec![0u8; sections * 4];
        queue.write_buffer(&results, 0, &zeros);

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("translucent probe"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("translucent probe"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &color_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations::default(),
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0), // reversed-Z far
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_pipeline(&solid_pipeline);
            pass.set_bind_group(0, &solid_group, &[]);
            pass.draw(0..36, 0..scene.solids.len() as u32);
            // The box test, exactly the game's phase-1 test: the boxes of
            // this scene's translucent sections against the solid depth.
            pass.set_pipeline(&box_pipeline);
            pass.set_bind_group(0, &box_group, &[]);
            pass.draw(0..36, 0..sections as u32);
        }
        encoder.copy_buffer_to_buffer(&results, 0, &readback, 0, sections as u64 * 4);
        queue.submit(Some(encoder.finish()));
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(std::time::Duration::from_secs(10)),
            })
            .expect("poll after submit");
        let slice = readback.slice(..sections as u64 * 4);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| tx.send(result).unwrap());
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(std::time::Duration::from_secs(10)),
            })
            .expect("poll for map");
        if let Err(e) = rx.recv().unwrap() {
            println!("probe scene={} result=error map failed: {e:?}", scene.name);
            continue;
        }
        let data = slice.get_mapped_range().expect("the readback maps");
        // Decode without casting (the mapping is not guaranteed aligned).
        let mut culled_sections = 0u64;
        let mut culled_indices = 0u64;
        let mut total_indices = 0u64;
        for (i, (_, indices)) in scene.translucent.iter().enumerate() {
            let word =
                u32::from_ne_bytes(data[i * 4..i * 4 + 4].try_into().expect("a result word"));
            total_indices += u64::from(*indices);
            if word != 1 {
                culled_sections += 1;
                culled_indices += u64::from(*indices);
            }
        }
        drop(data);
        readback.unmap();
        println!(
            "probe scene={} sections={sections} translucent_indices={total_indices} \
             culled_sections={culled_sections} culled_indices={culled_indices} \
             culled_share={:.3}",
            scene.name,
            culled_indices as f64 / total_indices.max(1) as f64
        );
    }
    println!("result=counted_only no culling decision reached any draw path");
}
