//! Choosing a GPU: the backends in our order of preference, hardware adapters only (a software
//! adapter such as WARP, Basic Render or llvmpipe is used only with MANGO_GPU_ALLOW_SOFTWARE=1),
//! and the device and queue. Our choices (M3-DESIGN): Vulkan first on Windows, Linux and Android,
//! then DX12 on Windows and GL on Linux and Android; Metal on Apple; a discrete GPU before an
//! integrated one.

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
}

/// Opens the best adapter: the first backend in our order that has a usable one, a discrete GPU
/// before an integrated one before anything else.
pub fn open() -> Result<Gpu, String> {
    let rank = |t: DeviceType| match t {
        DeviceType::DiscreteGpu => 0,
        DeviceType::IntegratedGpu => 1,
        DeviceType::VirtualGpu => 2,
        DeviceType::Other => 3,
        DeviceType::Cpu => 4,
    };
    let mut seen = Vec::new();
    for &b in backend_order() {
        let mut adapters = pollster::block_on(instance(b).enumerate_adapters(b));
        adapters.retain(|a| {
            let info = a.get_info();
            seen.push(summary(info.clone()).to_string());
            allow_software() || !is_software(&info)
        });
        adapters.sort_by_key(|a| rank(a.get_info().device_type));
        for adapter in adapters {
            // The driver's pipeline cache where the adapter has one (Vulkan).
            let required_features = adapter.features() & wgpu::Features::PIPELINE_CACHE;
            let desc = wgpu::DeviceDescriptor { label: Some("mango-gpu"), required_features, ..Default::default() };
            match pollster::block_on(adapter.request_device(&desc)) {
                Ok((device, queue)) => {
                    let info = summary(adapter.get_info());
                    return Ok(Gpu { adapter, device, queue, info });
                }
                Err(e) => seen.push(format!("  (could not open it: {e})")),
            }
        }
    }
    Err(if seen.is_empty() { "no GPU adapters".to_string() } else { format!("no usable hardware adapter among:\n  {}", seen.join("\n  ")) })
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
    fn software_adapters_are_recognised() {
        assert!(is_software(&info("Microsoft Basic Render Driver", 0x1414, DeviceType::IntegratedGpu)));
        assert!(is_software(&info("llvmpipe (LLVM 19.1.7, 256 bits)", 0x10005, DeviceType::Cpu)));
        assert!(is_software(&info("SwiftShader Device (Subzero)", 0x1AE0, DeviceType::Other)));
        assert!(!is_software(&info("NVIDIA GeForce RTX 5060 Ti", 0x10DE, DeviceType::DiscreteGpu)));
        assert!(!is_software(&info("Apple M4", 0x106B, DeviceType::IntegratedGpu)));
    }
}
