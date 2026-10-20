//! Choosing a GPU: the backends in our order of preference, hardware adapters only (a software
//! adapter such as WARP, Basic Render or llvmpipe is used only with MANGO_GPU_ALLOW_SOFTWARE=1),
//! and the device and queue. Our choices (M3-DESIGN): Vulkan first on Windows, Linux and Android,
//! then DX12 on Windows and GL on Linux and Android; Metal on Apple; a discrete GPU before an
//! integrated one. The device gets the adapter's own limits, and an adapter is used only if they
//! hold what mango-gpu uses (`missing_limit`); wgpu's default limits ask for more than some
//! phones have (PowerVR: 15 inter-stage variables, not 16), and mango-gpu needs far less.

use wgpu::{Backend, Backends, DeviceType};

/// One adapter as the listing shows it.
#[derive(Clone, Debug)]
pub struct AdapterSummary {
    pub name: String,
    pub backend: Backend,
    pub device_type: DeviceType,
    pub vendor: u32,
    pub device: u32,
    pub driver: String,
    pub driver_info: String,
    pub software: bool,
}

impl std::fmt::Display for AdapterSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?} {:?} \"{}\" vendor {:04x} device {:04x} driver \"{}\" ({}){}",
            self.backend,
            self.device_type,
            self.name,
            self.vendor,
            self.device,
            self.driver,
            self.driver_info,
            if self.software { " [software]" } else { "" }
        )
    }
}

/// The backends we try, best first.
pub fn backend_order() -> &'static [Backends] {
    if cfg!(any(target_os = "macos", target_os = "ios")) {
        &[Backends::METAL]
    } else if cfg!(windows) {
        &[Backends::VULKAN, Backends::DX12]
    } else {
        &[Backends::VULKAN, Backends::GL]
    }
}

/// Whether an adapter renders on the CPU: wgpu's own type, or the names of the software
/// rasterizers that some drivers report as other types.
pub fn is_software(info: &wgpu::AdapterInfo) -> bool {
    const MICROSOFT: u32 = 0x1414;
    let name = info.name.to_ascii_lowercase();
    info.device_type == DeviceType::Cpu
        || info.vendor == MICROSOFT
        || ["warp", "basic render", "llvmpipe", "lavapipe", "swiftshader", "softpipe"].iter().any(|s| name.contains(s))
}

fn summary(info: wgpu::AdapterInfo) -> AdapterSummary {
    let software = is_software(&info);
    AdapterSummary {
        name: info.name,
        backend: info.backend,
        device_type: info.device_type,
        vendor: info.vendor,
        device: info.device,
        driver: info.driver,
        driver_info: info.driver_info,
        software,
    }
}

fn instance(backends: Backends) -> wgpu::Instance {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = backends;
    wgpu::Instance::new(desc)
}

/// Every adapter on every backend we use, in our order.
pub fn list_adapters() -> Vec<AdapterSummary> {
    backend_order().iter().flat_map(|&b| pollster::block_on(instance(b).enumerate_adapters(b))).map(|a| summary(a.get_info())).collect()
}

pub fn allow_software() -> bool {
    std::env::var("MANGO_GPU_ALLOW_SOFTWARE").as_deref() == Ok("1")
}

/// An open GPU.
pub struct Gpu {
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub info: AdapterSummary,
    /// The largest render scale whose EFB fits its 2D textures (`max_scale`).
    pub max_scale: u32,
}

/// The EFB's size at 1x, the largest texture at 1x (a game's 1024x1024), and the plane buffer one
/// flush binds whole: measured (Times::planes_peak, 2026-10-19, RTX) at 32 MiB on Wind Waker's
/// title and 16 MiB in Melee's match, the same at every scale (planes are in 1x units, 576 bytes a
/// triangle). The flush's other buffers (uniforms, vertices) are smaller. A heavier title could
/// pass it: then the flush should split by the device's limit (owed, M9).
const EFB: (u32, u32) = (640, 528);
const GAME_TEXTURE: u32 = 1024;
pub(crate) const STORAGE_BINDING: u64 = 32 << 20;

/// The largest render scale (1-4) whose EFB, and the textures copied from it, fit in textures
/// `max_2d` texels across.
pub fn max_scale(max_2d: u32) -> u32 {
    (1..=4).rev().find(|s| EFB.0 * s <= max_2d).unwrap_or(0)
}

/// The first of mango-gpu's needs that `l` and `flags` do not meet, by its wgpu name: what the
/// shaders bind (uber: a uniform, the planes storage buffer, nine sampled textures; the copies:
/// a storage buffer and a storage texture in compute), one inter-stage variable (the triangle
/// index) beside the position, 8x8 workgroups over the EFB at the largest scale that fits, and
/// textures of 1x's size (`max_scale` caps the rest).
pub fn missing_limit(l: &wgpu::Limits, flags: wgpu::DownlevelFlags, uniform_bytes: u64) -> Option<String> {
    let need = |name: &str, have: u64, want: u64| (have < want).then(|| format!("{name} is {have}, mango-gpu needs {want}"));
    let groups = (EFB.0 * max_scale(l.max_texture_dimension_2d).max(1)).div_ceil(8) as u64;
    if !flags.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS) {
        return Some("no compute shaders (mango-gpu's copies run in compute: GLES 3.1 or later)".into());
    }
    [
        need("max_texture_dimension_2d", l.max_texture_dimension_2d as u64, EFB.0.max(EFB.1).max(GAME_TEXTURE) as u64),
        need("max_bind_groups", l.max_bind_groups as u64, 2),
        need("max_sampled_textures_per_shader_stage", l.max_sampled_textures_per_shader_stage as u64, 9),
        need("max_storage_buffers_per_shader_stage", l.max_storage_buffers_per_shader_stage as u64, 1),
        need("max_storage_textures_per_shader_stage", l.max_storage_textures_per_shader_stage as u64, 1),
        need("max_uniform_buffers_per_shader_stage", l.max_uniform_buffers_per_shader_stage as u64, 1),
        need("max_dynamic_uniform_buffers_per_pipeline_layout", l.max_dynamic_uniform_buffers_per_pipeline_layout as u64, 1),
        need("max_uniform_buffer_binding_size", l.max_uniform_buffer_binding_size, uniform_bytes),
        need("max_storage_buffer_binding_size", l.max_storage_buffer_binding_size, STORAGE_BINDING),
        need("max_buffer_size", l.max_buffer_size, STORAGE_BINDING),
        need("max_vertex_buffers", l.max_vertex_buffers as u64, 1),
        need("max_vertex_attributes", l.max_vertex_attributes as u64, 2),
        need("max_inter_stage_shader_variables", l.max_inter_stage_shader_variables as u64, 1),
        need("max_color_attachments", l.max_color_attachments as u64, 1),
        need("max_compute_workgroup_size_x", l.max_compute_workgroup_size_x as u64, 8),
        need("max_compute_workgroup_size_y", l.max_compute_workgroup_size_y as u64, 8),
        need("max_compute_invocations_per_workgroup", l.max_compute_invocations_per_workgroup as u64, 64),
        need("max_compute_workgroups_per_dimension", l.max_compute_workgroups_per_dimension as u64, groups),
    ]
    .into_iter()
    .flatten()
    .next()
}

/// MANGO_GPU_TIMESTAMPS=1: time every EFB render pass on the GPU (Times::render_gpu).
pub fn timestamps_asked() -> bool {
    std::env::var("MANGO_GPU_TIMESTAMPS").as_deref() == Ok("1")
}

/// The backends a name list asks for: a comma list of vulkan, dx12, metal and gl (any case;
/// MANGO_GPU_BACKENDS). Unknown names are an error.
pub fn parse_backends(list: &str) -> Result<Backends, String> {
    let mut b = Backends::empty();
    for name in list.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        b |= match name.to_ascii_lowercase().as_str() {
            "vulkan" => Backends::VULKAN,
            "dx12" => Backends::DX12,
            "metal" => Backends::METAL,
            "gl" | "gles" => Backends::GL,
            other => return Err(format!("unknown GPU backend \"{other}\" (vulkan, dx12, metal, gl)")),
        };
    }
    if b.is_empty() {
        return Err("no GPU backend named".into());
    }
    Ok(b)
}

/// MANGO_GPU_BACKENDS, when set (desktop debugging: GL on the Linux box, say): None when unset.
pub fn backends_from_env() -> Result<Option<Backends>, String> {
    match std::env::var("MANGO_GPU_BACKENDS") {
        Ok(v) => parse_backends(&v).map(Some),
        Err(_) => Ok(None),
    }
}

/// Opens the best adapter: the first backend in our order that has a usable one, a discrete GPU
/// before an integrated one before anything else. `uniform_bytes`: the largest uniform binding.
pub fn open(uniform_bytes: u64) -> Result<Gpu, String> {
    open_with(uniform_bytes, None)
}

/// `open` on the backends asked for only (each one tried, in our order of preference among them,
/// whatever platform: GL on Windows too), or our order when None. When none of the asked-for
/// backends has a usable adapter, the error starts "GPU backend not available".
pub fn open_with(uniform_bytes: u64, asked: Option<Backends>) -> Result<Gpu, String> {
    let rank = |t: DeviceType| match t {
        DeviceType::DiscreteGpu => 0,
        DeviceType::IntegratedGpu => 1,
        DeviceType::VirtualGpu => 2,
        DeviceType::Other => 3,
        DeviceType::Cpu => 4,
    };
    let mut seen = Vec::new();
    let all = [Backends::VULKAN, Backends::DX12, Backends::METAL, Backends::GL];
    let order: Vec<Backends> = match asked {
        None => backend_order().to_vec(),
        Some(a) => all.into_iter().filter(|&b| a.contains(b)).collect(),
    };
    for b in order {
        let mut adapters = pollster::block_on(instance(b).enumerate_adapters(b));
        adapters.retain(|a| {
            let info = a.get_info();
            seen.push(summary(info.clone()).to_string());
            allow_software() || !is_software(&info)
        });
        adapters.sort_by_key(|a| rank(a.get_info().device_type));
        for adapter in adapters {
            // The driver's pipeline cache where the adapter has one (Vulkan); timestamp queries
            // when MANGO_GPU_TIMESTAMPS is set and the adapter has them (diagnostics:
            // Times::render_gpu), else nothing changes.
            let timestamps = if timestamps_asked() { wgpu::Features::TIMESTAMP_QUERY } else { wgpu::Features::empty() };
            let required_features = adapter.features() & (wgpu::Features::PIPELINE_CACHE | timestamps);
            let limits = adapter.limits();
            if let Some(why) = missing_limit(&limits, adapter.get_downlevel_capabilities().flags, uniform_bytes) {
                seen.push(format!("  (not enough for mango-gpu: {why})"));
                continue;
            }
            let max_scale = max_scale(limits.max_texture_dimension_2d);
            let desc = wgpu::DeviceDescriptor { label: Some("mango-gpu"), required_features, required_limits: limits, ..Default::default() };
            match pollster::block_on(adapter.request_device(&desc)) {
                Ok((device, queue)) => {
                    let info = summary(adapter.get_info());
                    return Ok(Gpu { adapter, device, queue, info, max_scale });
                }
                Err(e) => seen.push(format!("  (could not open it: {e})")),
            }
        }
    }
    let found = if seen.is_empty() { "no adapters".to_string() } else { format!("among:\n  {}", seen.join("\n  ")) };
    Err(match asked {
        Some(a) => format!("GPU backend not available: no usable {a:?} adapter, {found}"),
        None if seen.is_empty() => "no GPU adapters".to_string(),
        None => format!("no usable hardware adapter {found}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, vendor: u32, device_type: DeviceType) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo {
            name: name.into(),
            vendor,
            device: 0,
            device_type,
            device_pci_bus_id: String::new(),
            driver: String::new(),
            driver_info: String::new(),
            backend: Backend::Vulkan,
            subgroup_min_size: 4,
            subgroup_max_size: 128,
            transient_saves_memory: None,
            limit_bucket: None,
        }
    }

    #[test]
    fn backend_names() {
        assert_eq!(parse_backends("gl").unwrap(), Backends::GL);
        assert_eq!(parse_backends(" Vulkan , GL ").unwrap(), Backends::VULKAN | Backends::GL);
        assert_eq!(parse_backends("metal,dx12").unwrap(), Backends::METAL | Backends::DX12);
        assert!(parse_backends("webgpu").unwrap_err().contains("unknown GPU backend"));
        assert!(parse_backends(" , ").is_err());
    }

    #[test]
    fn the_limits_mango_gpu_needs() {
        let all = wgpu::DownlevelFlags::all();
        // WebGL2-class limits are short (no compute, storage); GLES 3.1-class ones are enough,
        // with 2048-texel textures capping the scale at 3x.
        let gl = wgpu::Limits::downlevel_defaults();
        assert_eq!(missing_limit(&gl, all, 1392), None);
        assert_eq!(max_scale(gl.max_texture_dimension_2d), 3);
        assert!(missing_limit(&gl, wgpu::DownlevelFlags::empty(), 1392).unwrap().contains("compute"));
        let webgl = wgpu::Limits::downlevel_webgl2_defaults();
        assert!(missing_limit(&webgl, all, 1392).unwrap().contains("max_storage_buffers_per_shader_stage"));
        // PowerVR's 15 inter-stage variables are plenty; 0 is not.
        let pvr = wgpu::Limits { max_inter_stage_shader_variables: 15, ..wgpu::Limits::default() };
        assert_eq!(missing_limit(&pvr, all, 1392), None);
        let none = wgpu::Limits { max_inter_stage_shader_variables: 0, ..wgpu::Limits::default() };
        assert_eq!(missing_limit(&none, all, 1392).unwrap(), "max_inter_stage_shader_variables is 0, mango-gpu needs 1");
        assert_eq!(max_scale(wgpu::Limits::default().max_texture_dimension_2d), 4);
        assert_eq!(max_scale(1024), 1);
    }

    #[test]
    fn software_adapters_are_recognised() {
        assert!(is_software(&info("Microsoft Basic Render Driver", 0x1414, DeviceType::IntegratedGpu)));
        assert!(is_software(&info("llvmpipe (LLVM 19.1.7, 256 bits)", 0x10005, DeviceType::Cpu)));
        assert!(is_software(&info("SwiftShader Device (Subzero)", 0x1AE0, DeviceType::Other)));
        assert!(!is_software(&info("NVIDIA GeForce RTX 5060 Ti", 0x10DE, DeviceType::DiscreteGpu)));
        assert!(!is_software(&info("Apple M4", 0x106B, DeviceType::IntegratedGpu)));
    }
}
