//! One of Horizon's own shader packs while it runs (docs/shaders.md): the frame its stages
//! read, its sky, material and post stages, and the timer of their passes.

use horizon_shader_api::{Report, StageKind};

use super::native_material::{NativeMaterial, TerrainShape};
use super::native_post::{NativeFrame, NativePost};
use super::native_shadow::NativeShadow;
use super::native_sky::NativeSky;
use super::pack_timing::PassTiming;

pub struct NativePack {
    pub frame: NativeFrame,
    pub sky: Option<NativeSky>,
    pub material: Option<NativeMaterial>,
    pub post: Option<NativePost>,
    /// With a sky stage, what of Minecraft's sky still draws over it (`[sky]`).
    pub vanilla_clouds: bool,
    pub vanilla_sun: bool,
    pub vanilla_stars: bool,
    pub weather: Option<wgpu::RenderPipeline>,
    /// The draw of the shadow map the stages read, if the pack asks for one.
    pub shadow: Option<NativeShadow>,
    /// GPU time of each pass, while the renderer asks for it (`pack_timing.rs`).
    pub timing: Option<PassTiming>,
}

impl NativePack {
    /// The pack of the checked stages `report` with the option values `constants`, drawing
    /// onto the world's targets as `terrain` describes; the sky reads the terrain's group 0.
    /// Also returns its stages' labels, in the order they draw. Errors name the stage wgpu
    /// refused.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        terrain: &TerrainShape<'_>,
        report: Report,
        constants: &[(String, f64)],
        lights: super::block_light::LightTable,
    ) -> Result<(Self, Vec<String>), String> {
        let (globals, format) = (terrain.globals, terrain.format);
        let textures = super::native_post::pack_textures(device, queue, &report);
        let settings = report
            .shadow
            .as_ref()
            .map(|settings| super::native_shadow::fitted(device, settings));
        let mut frame = NativeFrame::new(device, settings.as_ref(), textures, lights, terrain.pbr);
        let shadow = report
            .shadow
            .as_ref()
            .map(|s| NativeShadow::new(device, terrain, &frame, &s.solid_materials))
            .transpose()?;
        // The mirror is drawn for a material that reads it, while `[reflection] option` is on.
        let option = report.reflection.as_ref().and_then(|r| r.option.as_ref());
        frame.reflects = report
            .stages
            .iter()
            .find(|s| s.kind == StageKind::Material)
            .is_some_and(|s| s.reads("reflection"))
            && option.is_none_or(|id| {
                constants
                    .iter()
                    .find(|(k, _)| k == id)
                    .is_none_or(|(_, v)| *v != 0.0)
            });
        let fog = report.material_fog;
        let keeps = |key: fn(&horizon_shader_api::Stage) -> Option<bool>| {
            report.sky.as_ref().and_then(key).unwrap_or(true)
        };
        let vanilla_clouds = keeps(|s| s.clouds);
        let vanilla_sun = keeps(|s| s.sun);
        let vanilla_stars = keeps(|s| s.stars);
        let weather = report
            .stages
            .iter()
            .find(|s| s.kind == StageKind::Weather)
            .map(|stage| {
                super::weather::native_pipeline(
                    device,
                    format,
                    terrain.weather_groups[0],
                    terrain.weather_groups[1],
                    &frame,
                    stage,
                    constants,
                )
            })
            .transpose()?;
        let weather_label = report
            .stages
            .iter()
            .find(|s| s.kind == StageKind::Weather)
            .map(|s| s.label.clone());
        let (post, others): (Vec<_>, Vec<_>) = report
            .stages
            .into_iter()
            .partition(|s| s.kind == StageKind::Post);
        let sky = others
            .iter()
            .find(|s| s.kind == StageKind::Sky)
            .map(|stage| NativeSky::new(device, globals, &frame, stage, constants, format))
            .transpose()?;
        let vertex_stage = others.iter().find(|s| s.kind == StageKind::Vertex);
        let material = others
            .iter()
            .find(|s| s.kind == StageKind::Material)
            .map(|stage| NativeMaterial::new(device, terrain, &frame, stage, vertex_stage, constants, fog))
            .transpose()?;
        let post = (!post.is_empty())
            .then(|| NativePost::new(device, post, &report.manifest, constants, format, &frame))
            .transpose()?;
        let mut labels: Vec<String> = sky.iter().map(|s| s.label.clone()).collect();
        labels.extend(
            others
                .iter()
                .filter(|s| material.is_some() && s.kind == StageKind::Material)
                .map(|s| s.label.clone()),
        );
        labels.extend(weather_label);
        if let Some(post) = &post {
            labels.extend(post.labels().into_iter().map(str::to_owned));
        }
        let pack = Self {
            frame,
            sky,
            material,
            post,
            vanilla_clouds,
            vanilla_sun,
            vanilla_stars,
            weather,
            shadow,
            timing: None,
        };
        Ok((pack, labels))
    }

    /// Whether the pack draws anything the game runs today.
    pub fn draws(&self) -> bool {
        self.sky.is_some()
            || self.material.is_some()
            || self.weather.is_some()
            || self.post.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_shader_api::{check, package};

    /// Every pack of the in-game shader store, built as `set_native_shader_pack` builds it,
    /// with its options at their defaults: wgpu and the driver take each of its pipelines.
    #[test]
    fn every_store_pack_builds_its_pipelines_on_the_gpu() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
            return;
        };
        // As `create_device` asks: the adapter's own limits.
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                required_limits: adapter.limits(),
                ..Default::default()
            }))
            .unwrap();
        let layout = |bindings: &[wgpu::BindingType]| {
            let entries: Vec<_> = (0..)
                .zip(bindings)
                .map(|(binding, &ty)| wgpu::BindGroupLayoutEntry {
                    binding,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty,
                    count: None,
                })
                .collect();
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: None,
                entries: &entries,
            })
        };
        let uniform = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let texture = |view_dimension| wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension,
            multisampled: false,
        };
        let (flat, array) = (
            texture(wgpu::TextureViewDimension::D2),
            texture(wgpu::TextureViewDimension::D2Array),
        );
        let sampler = wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering);
        // The renderer's terrain, entity and weather layouts (gfx.rs, weather.rs).
        let globals = layout(&[
            uniform, array, sampler, flat, sampler, array, array, array, array, array, array,
            array, flat,
        ]);
        let entities = layout(&[uniform, flat, sampler, flat, sampler, flat, sampler, flat]);
        let time = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: uniform,
                count: None,
            }],
        });
        let (mut built, mut failed) = (0, Vec::new());
        let packs = package::all_horizon_shader_packs();
        for (id, ..) in &packs {
            let report = match check(&package::builtin_shader_pack(id).expect(id)) {
                Ok(report) => report,
                Err(problems) => {
                    failed.push(format!("{id}: {}", problems[0]));
                    continue;
                }
            };
            let options = &report.manifest.options;
            let constants: Vec<_> = options
                .iter()
                .map(|o| (o.id.clone(), o.kind.default_constant()))
                .collect();
            let has_material = report.stages.iter().any(|s| s.kind == StageKind::Material);
            let terrain = TerrainShape {
                globals: &globals,
                flat: None,
                sprites: [1.0, 2048.0],
                format: wgpu::TextureFormat::Rgba8Unorm,
                sprite_tags: &[(3, 1), (7, 1)],
                sprite_materials: &[(5, 1000)],
                entities: &entities,
                weather_groups: [&entities, &time],
                pbr: None,
            };
            let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let pack = NativePack::new(
                &device,
                &queue,
                &terrain,
                report,
                &constants,
                Default::default(),
            );
            let uncaught = pollster::block_on(scope.pop());
            match (pack, uncaught) {
                (Err(e), _) => failed.push(format!("{id}: {e}")),
                (Ok(_), Some(e)) => failed.push(format!("{id}: {e}")),
                (Ok((pack, _)), None) => {
                    assert!(pack.draws(), "{id}");
                    assert_eq!(pack.material.is_some(), has_material, "{id}");
                    built += 1;
                }
            }
        }
        assert!(failed.is_empty(), "{built} built, {} failed: {failed:#?}", failed.len());
        assert_eq!(built, packs.len());
    }
}
