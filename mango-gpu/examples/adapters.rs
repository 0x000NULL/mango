//! Lists every adapter on the backends mango-gpu uses, then the one it would open (the M3
//! runner probe: `cargo run -p mango-gpu --example adapters`). Always exits 0: it reports.

fn main() {
    let adapters = mango_gpu::device::list_adapters();
    println!("backends tried: {:?}", mango_gpu::device::backend_order());
    if adapters.is_empty() {
        println!("no adapters");
    }
    for a in &adapters {
        println!("adapter: {a}");
    }
    match mango_gpu::adapter_opens() {
        Ok(a) => println!("opens: {a}"),
        Err(e) => println!("opens nothing: {e}"),
    }
}
