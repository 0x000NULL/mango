//! Where opening the device goes, per backend in our order: the instance, adapter enumeration,
//! device creation (cumulative times). M3-DESIGN's start-up measurement.

use std::time::Instant;

fn main() {
    for &b in mango_gpu::device::backend_order() {
        let t = Instant::now();
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = b;
        let inst = wgpu::Instance::new(desc);
        let t_inst = t.elapsed();
        let adapters = pollster::block_on(inst.enumerate_adapters(b));
        let t_enum = t.elapsed();
        let mut t_dev = None;
        if let Some(a) = adapters.iter().find(|a| !mango_gpu::device::is_software(&a.get_info())) {
            let _ = pollster::block_on(a.request_device(&wgpu::DeviceDescriptor::default()));
            t_dev = Some(t.elapsed());
        }
        println!("{b:?}: instance {t_inst:?}, enumerate {t_enum:?}, device {t_dev:?}");
    }
}
