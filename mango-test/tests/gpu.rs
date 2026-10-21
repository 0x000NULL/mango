//! M3's gate: mango-gpu against mango-sw at every pinned checkpoint, at 1x, by PSNR
//! (thresholds set 2026-10-17; COMPAT): our programs at least 40 dB over
//! the whole frame and 30 dB in the worst 32x32 tile, the titles 35 and 25. A miss is
//! investigated, never answered by a lower threshold.
//!
//! Needs a GPU, so it runs only with MANGO_GPU=1 (the Windows runner's dispatch-only job,
//! or by hand); the titles also need MANGO_ROMS. Each check runs mango-sw and mango-gpu side by
//! side in one emulation (`boot_tee`).
//!
//! On the development PC (`exact`) every checkpoint must also be mango-sw's frame byte for byte (
//! 2026-10-18): the shader's arithmetic is mango-sw's f32 there. The PSNR thresholds stay the
//! gate on other machines (the Mac, phones). A driver update that breaks exactness fails here
//! and is investigated, never skipped.

use mango_test::{Frame, Press, Psnr, boot_tee, frame, frame_hash, gpu_frame, psnr, repo_root, roms_dir, run_field};
use std::path::Path;
use std::sync::OnceLock;

const OURS: (f64, f64) = (40.0, 30.0);
const TITLES: (f64, f64) = (35.0, 25.0);

fn gpu() -> bool {
    let on = std::env::var("MANGO_GPU").as_deref() == Ok("1");
    if !on {
        eprintln!("MANGO_GPU is not 1: skipping the GPU gate");
    }
    on
}

/// Whether mango-gpu must give mango-sw's frames byte for byte here: the development PC's RTX 5060 Ti
/// (10DE:2D04) on Vulkan. Prints the adapter and its driver once.
fn exact() -> bool {
    static EXACT: OnceLock<bool> = OnceLock::new();
    *EXACT.get_or_init(|| {
        let r = mango_gpu::GpuRenderer::new().unwrap();
        let a = r.adapter();
        let exact = a.vendor == 0x10DE && a.device == 0x2D04 && format!("{:?}", a.backend) == "Vulkan";
        println!("GPU: {a}; frames must be mango-sw's byte for byte: {exact}");
        exact
    })
}

/// The gate for one checkpoint: `(whole, tile)` dB everywhere, and on an `exact` adapter the
/// very same bytes.
fn gate(name: &str, sw: &Frame, gpu: &Frame, (whole, tile): (f64, f64)) -> Psnr {
    let p = psnr(sw, gpu).unwrap();
    println!("{name}: {p}");
    assert!(p.whole >= whole && p.worst_tile >= tile, "{name}: {p}; the gate is {whole} / {tile} dB");
    if exact() && sw.rgba != gpu.rgba {
        let n = sw.rgba.chunks(4).zip(gpu.rgba.chunks(4)).filter(|(a, b)| a != b).count();
        let i = sw.rgba.chunks(4).zip(gpu.rgba.chunks(4)).position(|(a, b)| a != b).unwrap();
        let (x, y) = (i as u32 % sw.width, i as u32 / sw.width);
        panic!(
            "{name}: {n} pixels differ from mango-sw on an exact adapter, the first at ({x}, {y}): {:?} against {:?}",
            &gpu.rgba[4 * i..4 * i + 4],
            &sw.rgba[4 * i..4 * i + 4]
        );
    }
    p
}

/// Runs `path` for `fields` with both renderers; checks mango-sw's frame is still its golden
/// and mango-gpu's passes the `gate`.
fn check(path: &Path, fields: u32, presses: &[&str], golden: &str, limits: (f64, f64)) -> Psnr {
    let presses: Vec<Press> = presses.iter().map(|p| p.parse().unwrap()).collect();
    let mut gc = boot_tee(path).unwrap();
    for _ in 0..fields {
        run_field(&mut gc, &presses).unwrap();
    }
    let sw = frame(&gc);
    assert_eq!(format!("{:016x}", frame_hash(&sw)), golden, "mango-sw's frame moved under the tee");
    gate(&path.display().to_string(), &sw, &gpu_frame(&mut gc), limits)
}

#[test]
fn our_programs_meet_the_threshold() {
    if !gpu() {
        return;
    }
    let bin = repo_root().join("tests/roms/bin");
    check(&bin.join("hello.iso"), 30, &[], "084b6ac0f305d218", OURS);
    check(&bin.join("gxtest.iso"), 30, &[], "bcb3f13e590fba3f", OURS);
    check(&bin.join("gxtest2.iso"), 30, &[], "dc9b75207061b34c", OURS);
    // The pixel engine's corners (the programmable path). Before the constant-alpha ordering fix
    // in b158517 this measured 31.99 / 22.22 dB, so that regression fails here.
    check(&bin.join("gxtest3.iso"), 30, &[], "f600839b196f2b92", OURS);
    check(&bin.join("gxtest4.iso"), 30, &[], "2e1c2c9ffa57961e", OURS);
    check(&bin.join("gxtest5.iso"), 30, &[], "75ae8d44c67cf3bf", OURS);
    check(&bin.join("gxtest6.iso"), 30, &[], "7168ef7f0fab8b0d", OURS);
}

/// mango-gpu alone, as the frontend runs it: its own EFB-to-texture copies into RAM, and frames
/// from the deferred readback (a field late, never waiting), taken every field. Our programs'
/// pictures are still by field 30, so the last one must meet the gate against mango-sw's.
#[test]
fn gpu_alone_with_deferred_frames() {
    if !gpu() {
        return;
    }
    let bin = repo_root().join("tests/roms/bin");
    for name in ["gxtest2.iso", "gxtest3.iso"] {
        let path = bin.join(name);
        let sw = frame(&mango_test::run(&path, 30).unwrap());
        let mut gc = mango_test::boot(&path).unwrap();
        let r = mango_gpu::GpuRenderer::new().unwrap();
        let device = r.device_loss();
        gc.bus.gx.renderer = Box::new(r);
        let mut last = None;
        for _ in 0..30 {
            run_field(&mut gc, &[]).unwrap();
            last = Some(gpu_frame(&mut gc));
        }
        // Its fallback would pass this trivially.
        assert_eq!(device.why(), None, "{name}: mango-gpu gave up");
        gate(&format!("{name} alone, deferred"), &sw, &last.unwrap(), OURS);
    }
}

/// EFB-to-texture copies on the GPU (copy_tex.wgsl, then mango-sw's TexCopy::store) write RAM
/// byte for byte as mango-sw's copy of the same EFB does, for every copy our programs make.
#[test]
fn texture_copies_write_mango_sws_bytes() {
    if !gpu() {
        return;
    }
    let bin = repo_root().join("tests/roms/bin");
    for name in ["gxtest2.iso", "gxtest3.iso"] {
        let mut gc = mango_test::boot(&bin.join(name)).unwrap();
        let r = mango_gpu::GpuRenderer::new().unwrap();
        let check = r.copy_check.clone();
        check.lock().unwrap().enabled = true;
        gc.bus.gx.renderer = Box::new(r);
        for _ in 0..30 {
            run_field(&mut gc, &[]).unwrap();
        }
        let c = check.lock().unwrap().clone();
        println!("{name}: {} texture copies checked", c.checked);
        assert_eq!(c.mismatch, None, "{name}: a texture copy's bytes differ from mango-sw's");
        assert_eq!(c.expanded_mismatch, None, "{name}: a texture copy's texture differs from its bytes decoded");
        if name == "gxtest2.iso" {
            assert!(c.checked > 0, "gxtest2 makes a texture copy");
        }
    }
}

/// The same for every texture copy the titles make up to their checkpoints (many formats, the
/// box filter, z copies), with mango-gpu alone.
#[test]
fn title_texture_copies_write_mango_sws_bytes() {
    if !gpu() {
        return;
    }
    let Some(dir) = roms_dir() else {
        eprintln!("MANGO_ROMS is unset: skipping the titles");
        return;
    };
    let ww = "Legend of Zelda, The - The Wind Waker/Legend of Zelda, The - The Wind Waker.iso";
    let melee = "Super Smash Bros. Melee (v1.00)/Super Smash Bros. Melee (v1.00).iso";
    for (name, fields, presses) in [(ww, 1200, vec![]), (melee, 1900, vec!["400:A", "700:A", "1300:START"])] {
        let presses: Vec<Press> = presses.iter().map(|p| p.parse().unwrap()).collect();
        let mut gc = mango_test::boot(&dir.join(name)).unwrap();
        let r = mango_gpu::GpuRenderer::new().unwrap();
        let check = r.copy_check.clone();
        check.lock().unwrap().enabled = true;
        gc.bus.gx.renderer = Box::new(r);
        for _ in 0..fields {
            run_field(&mut gc, &presses).unwrap();
        }
        let c = check.lock().unwrap().clone();
        println!("{name}: {} texture copies checked", c.checked);
        assert_eq!(c.mismatch, None, "{name}: a texture copy's bytes differ from mango-sw's");
        assert_eq!(c.expanded_mismatch, None, "{name}: a texture copy's texture differs from its bytes decoded");
    }
}

/// A backend asked for is the backend opened, or the renderer says it is not available: Vulkan,
/// DX12, Metal and GL each on its own (GL on Windows too, where it is not in our order). Each
/// one that opens draws gxtest3's 30 fields.
#[test]
fn each_backend_asked_for_is_honoured() {
    if !gpu() {
        return;
    }
    let path = repo_root().join("tests/roms/bin/gxtest3.iso");
    let mut opened = 0;
    for b in [mango_gpu::Backends::VULKAN, mango_gpu::Backends::DX12, mango_gpu::Backends::METAL, mango_gpu::Backends::GL] {
        match mango_gpu::GpuRenderer::with_backends(1, None, b) {
            Ok(r) => {
                let a = r.adapter().clone();
                assert!(b.contains(mango_gpu::Backends::from(a.backend)), "asked for {b:?}, opened {a}");
                let loss = r.device_loss();
                let mut gc = mango_test::boot(&path).unwrap();
                gc.bus.gx.renderer = Box::new(r);
                for _ in 0..30 {
                    run_field(&mut gc, &[]).unwrap();
                }
                let f = gpu_frame(&mut gc);
                println!("{b:?}: {a}; gxtest3 at 30: {:016x}", frame_hash(&f));
                assert_eq!(loss.why(), None, "{b:?}: the GPU gave up for mango-sw");
                opened += 1;
            }
            Err(e) => {
                assert!(e.starts_with("GPU backend not available"), "{b:?}: an unclear error: {e}");
                println!("{b:?}: {}", e.lines().next().unwrap_or(""));
            }
        }
    }
    assert!(opened > 0, "no backend opened at all");
}

/// A plane buffer held under a limit (flushed early, a draw bigger than a whole buffer cut)
/// changes nothing: every frame and the RAM are those of the run without the limit. Our programs
/// with room for one triangle (every draw cut, so it must split) and 64 KiB, and Wind Waker's title (MANGO_ROMS) at the least limit a
/// device may have (32 MiB; its peak need is under it, so it may split nothing) and at half of
/// it, which must split.
#[test]
fn plane_buffer_limits_change_nothing() {
    if !gpu() {
        return;
    }
    let run = |path: &Path, fields: u64, cap: Option<u64>| -> (Vec<u64>, u64, u64) {
        let mut r = mango_gpu::GpuRenderer::with_scale(1).unwrap();
        r.sync_frames = true;
        r.sync_pipelines = true;
        if let Some(bytes) = cap {
            r.cap_planes(bytes);
        }
        let times = r.times.clone();
        let mut gc = mango_test::boot(path).unwrap();
        gc.bus.gx.renderer = Box::new(r);
        let mut frames = Vec::new();
        while gc.fields < fields {
            run_field(&mut gc, &[]).unwrap();
            frames.push(frame_hash(&gpu_frame(&mut gc)));
        }
        let ram = xxhash_rust::xxh3::xxh3_64(&gc.bus.ram);
        let splits = times.lock().unwrap().plane_splits;
        (frames, ram, splits)
    };
    let check = |path: &Path, fields: u64, caps: &[(u64, bool)]| {
        let name = path.file_name().unwrap().to_string_lossy();
        let (frames, ram, splits) = run(path, fields, None);
        assert_eq!(splits, 0, "{name}: split without a limit");
        for &(bytes, must_split) in caps {
            let (f, r, s) = run(path, fields, Some(bytes));
            assert!(s > 0 || !must_split, "{name}: nothing split at {bytes} bytes");
            assert!(f == frames, "{name}: a frame changed with planes held to {bytes} bytes");
            assert_eq!(r, ram, "{name}: RAM changed with planes held to {bytes} bytes");
            println!("{name}: {fields} fields equal with planes held to {bytes} bytes ({s} early flushes)");
        }
    };
    let bin = repo_root().join("tests/roms/bin");
    for name in ["gxtest.iso", "gxtest2.iso", "gxtest3.iso", "gxtest4.iso", "gxtest5.iso", "gxtest6.iso"] {
        check(&bin.join(name), 30, &[(1, true), (64 << 10, false)]);
    }
    if let Some(dir) = roms_dir() {
        let ww = "Legend of Zelda, The - The Wind Waker/Legend of Zelda, The - The Wind Waker.iso";
        check(&dir.join(ww), 1200, &[(32 << 20, false), (16 << 20, true)]);
    }
}

/// MANGO_GPU_TIMESTAMPS is diagnostics only: on each backend that opens here, the frames are the
/// same with it as without, Times::render_gpu is zero without it, and with it the render passes
/// are timed where the adapter has timestamp queries; where it has none, nothing is timed and
/// nothing fails.
#[test]
fn render_pass_timestamps_change_nothing_but_times() {
    if !gpu() {
        return;
    }
    let path = repo_root().join("tests/roms/bin/gxtest3.iso");
    for b in [mango_gpu::Backends::VULKAN, mango_gpu::Backends::DX12, mango_gpu::Backends::METAL, mango_gpu::Backends::GL] {
        let run = |timed: bool| {
            // SAFETY: read only when a renderer opens; a test opening one meanwhile is only timed too.
            unsafe { std::env::set_var("MANGO_GPU_TIMESTAMPS", if timed { "1" } else { "0" }) };
            let opened = mango_gpu::GpuRenderer::with_backends(1, None, b);
            unsafe { std::env::remove_var("MANGO_GPU_TIMESTAMPS") };
            let r = opened.ok()?;
            let (on, times, loss) = (r.timestamps(), r.times.clone(), r.device_loss());
            let mut gc = mango_test::boot(&path).unwrap();
            gc.bus.gx.renderer = Box::new(r);
            for _ in 0..30 {
                run_field(&mut gc, &[]).unwrap();
            }
            let hash = frame_hash(&gpu_frame(&mut gc));
            assert_eq!(loss.why(), None, "{b:?}: the GPU gave up for mango-sw");
            let t = times.lock().unwrap().render_gpu;
            Some((hash, on, t))
        };
        let Some((plain, off, untimed)) = run(false) else {
            continue;
        };
        assert!(!off && untimed.is_zero(), "{b:?}: timed without MANGO_GPU_TIMESTAMPS ({untimed:?})");
        let (timed, on, t) = run(true).unwrap();
        assert_eq!(timed, plain, "{b:?}: the frame changed with the timestamps");
        assert_eq!(on, !t.is_zero(), "{b:?}: timestamps {on}, render passes {t:?}");
        println!("{b:?}: timestamp queries {on}; gxtest3's 30 fields' render passes {t:?}");
    }
}

/// Nothing depends on when a GPU completes a map: with every map (copies, frames, synchronous
/// reads) held for a seeded random number of checks after its callback, as on a GPU that maps late
/// (PowerVR), each of the last fields' frames and the final state (RAM and the renderer's part)
/// are those of the undelayed run. Our programs at 1x and 4x; Wind Waker's title and Melee's
/// match at 4x when MANGO_ROMS is set.
#[test]
fn frames_do_not_depend_on_when_maps_complete() {
    if !gpu() {
        return;
    }
    let run = |path: &Path, to: u64, last: u64, scale: u32, presses: &[Press], delay: Option<u64>| -> (Vec<u64>, u64) {
        let mut gc = mango_test::boot(path).unwrap();
        let mut r = mango_gpu::GpuRenderer::with_scale(scale).unwrap();
        r.sync_frames = true;
        r.sync_pipelines = true;
        r.map_delay = delay;
        gc.bus.gx.renderer = Box::new(r);
        let mut frames = Vec::new();
        while gc.fields < to {
            run_field(&mut gc, presses).unwrap();
            let f = gpu_frame(&mut gc);
            if gc.fields > to - last {
                frames.push(frame_hash(&f));
            }
        }
        (frames, xxhash_rust::xxh3::xxh3_64(&gc.save_state().unwrap()))
    };
    let bin = repo_root().join("tests/roms/bin");
    let mut cases: Vec<(std::path::PathBuf, u64, u64, u32, Vec<Press>)> = Vec::new();
    for name in ["gxtest2.iso", "gxtest3.iso", "gxtest4.iso", "gxtest6.iso"] {
        for scale in [1, 4] {
            cases.push((bin.join(name), 30, 30, scale, vec![]));
        }
    }
    if let Some(dir) = roms_dir() {
        let melee: Vec<Press> = [
            "400:A", "700:A", "1300:START", "1950:START", "2250:START:12", "2500:START:12", "2750:A:12", "3050:A:12",
            "3310:SUP+SRIGHT:30", "3340:SUP:9", "3340:SRIGHT:5", "3370:A:8", "3420:START:8", "3760:SRIGHT:60",
        ]
        .iter()
        .map(|p| p.parse().unwrap())
        .collect();
        cases.push((dir.join("Legend of Zelda, The - The Wind Waker/Legend of Zelda, The - The Wind Waker.iso"), 1200, 50, 4, vec![]));
        cases.push((dir.join("Super Smash Bros. Melee (v1.00)/Super Smash Bros. Melee (v1.00).iso"), 3900, 50, 4, melee));
    } else {
        eprintln!("MANGO_ROMS is unset: our programs only");
    }
    for (path, to, last, scale, presses) in &cases {
        let plain = run(path, *to, *last, *scale, presses, None);
        for seed in [7, 0x2545_F491] {
            let held = run(path, *to, *last, *scale, presses, Some(seed));
            let name = path.file_name().unwrap().to_string_lossy();
            assert_eq!(held.0, plain.0, "{name} at {scale}x, seed {seed}: frames differ when maps complete late");
            assert_eq!(held.1, plain.1, "{name} at {scale}x, seed {seed}: the state differs when maps complete late");
        }
        println!("{} at {scale}x: {} frames and the state equal under delayed maps", path.display(), plain.0.len());
    }
}

/// What the tee cannot see: pending copies and their forced landing. gxtest4 reads a copy
/// straight back on the CPU, overwrites another before drawing with it, and makes two that
/// overlap. With mango-gpu alone its text (the CPU's checksums) and the buffers' RAM must be
/// mango-sw's byte for byte, and its picture must meet the gate.
#[test]
fn gpu_alone_cpu_sees_mango_sws_copies() {
    if !gpu() {
        return;
    }
    let path = repo_root().join("tests/roms/bin/gxtest4.iso");
    let sw = mango_test::run(&path, 30).unwrap();
    let mut gc = mango_test::boot(&path).unwrap();
    gc.bus.gx.renderer = Box::new(mango_gpu::GpuRenderer::new().unwrap());
    let mut last = None;
    for _ in 0..30 {
        run_field(&mut gc, &[]).unwrap();
        last = Some(gpu_frame(&mut gc));
    }
    gc.bus.land_all();
    let text = sw.tty();
    assert_eq!(gc.tty(), text, "the CPU's view of the copies");
    for (line, len) in text.lines().filter_map(|l| l.split_once(' ')).filter_map(|(k, r)| match k {
        "a" | "b" => Some((r, 0x2000)),
        "c" => Some((r, 0x3000)),
        _ => None,
    }) {
        let at = u32::from_str_radix(line.split(' ').next().unwrap(), 16).unwrap() as usize;
        assert!(gc.bus.ram[at..at + len] == sw.bus.ram[at..at + len], "RAM at {at:08x}");
    }
    gate("gxtest4 alone", &frame(&sw), &last.unwrap(), OURS);
}

/// A texture the CPU rewrites between two draws in one flush window (gxtest5): mango-gpu alone
/// must draw the second quad from the new bytes, as mango-sw does (its texture hash memo is
/// dropped for the pages Bus says were written).
#[test]
fn gpu_alone_sees_a_texture_the_cpu_rewrote() {
    if !gpu() {
        return;
    }
    let path = repo_root().join("tests/roms/bin/gxtest5.iso");
    let sw = mango_test::run(&path, 30).unwrap();
    let mut gc = mango_test::boot(&path).unwrap();
    gc.bus.gx.renderer = Box::new(mango_gpu::GpuRenderer::new().unwrap());
    let mut last = None;
    for _ in 0..30 {
        run_field(&mut gc, &[]).unwrap();
        last = Some(gpu_frame(&mut gc));
    }
    let last = last.unwrap();
    let o = ((80 * last.width + 224) * 4) as usize;
    let green = [last.rgba[o], last.rgba[o + 1], last.rgba[o + 2]];
    assert!(green[1] > 200 && green[0] < 60 && green[2] < 60, "the second quad: {green:?}");
    gate("gxtest5 alone", &frame(&sw), &last, OURS);
}

/// Save states under mango-gpu (M4): one taken at field 20 and loaded again gives the same
/// frames over the next 10, and a state crosses renderers either way: a mango-gpu state loaded
/// under mango-sw, and a mango-sw state loaded under mango-gpu, both reach mango-sw's own frame
/// at field 30 (the gate). Frames are synchronous here, so timing cannot move them.
#[test]
fn save_states_round_trip_and_cross_renderers() {
    if !gpu() {
        return;
    }
    let bin = repo_root().join("tests/roms/bin");
    let gpu_machine = |path: &Path| {
        let mut gc = mango_test::boot(path).unwrap();
        let mut r = mango_gpu::GpuRenderer::new().unwrap();
        r.sync_frames = true;
        r.sync_pipelines = true;
        gc.bus.gx.renderer = Box::new(r);
        gc
    };
    let fields = |gc: &mut mango_core::Gamecube, n: u32| -> Vec<u64> {
        (0..n)
            .map(|_| {
                run_field(gc, &[]).unwrap();
                frame_hash(&gpu_frame(gc))
            })
            .collect()
    };
    for name in ["gxtest2.iso", "gxtest3.iso", "gxtest4.iso", "gxtest6.iso"] {
        let path = bin.join(name);
        let sw_30 = frame(&mango_test::run(&path, 30).unwrap());
        // Round trip under mango-gpu.
        let mut gc = gpu_machine(&path);
        fields(&mut gc, 20);
        let state = gc.save_state().unwrap();
        let first = fields(&mut gc, 10);
        gc.load_state(&state).unwrap();
        assert_eq!(fields(&mut gc, 10), first, "{name}: mango-gpu's fields after loading its own state");
        // mango-gpu's state under mango-sw (its XFB copies are in RAM).
        let mut sw = mango_test::boot(&path).unwrap();
        sw.load_state(&state).unwrap();
        fields(&mut sw, 10);
        gate(&format!("{name}: mango-gpu's state under mango-sw"), &sw_30, &frame(&sw), OURS);
        // mango-sw's state under mango-gpu.
        let mut sw20 = mango_test::run(&path, 20).unwrap();
        let sw_state = sw20.save_state().unwrap();
        let mut g = gpu_machine(&path);
        g.load_state(&sw_state).unwrap();
        fields(&mut g, 10);
        gate(&format!("{name}: mango-sw's state under mango-gpu"), &sw_30, &gpu_frame(&mut g), OURS);
    }
}

/// A readback that fails to map refuses the state: no state with a zeroed EFB or XFB picture
/// (one would load "fine" and be wrong). The machine plays on and saves again once maps work.
#[test]
fn a_failed_readback_refuses_the_state() {
    if !gpu() {
        return;
    }
    let path = repo_root().join("tests/roms/bin/gxtest3.iso");
    let mut gc = mango_test::boot(&path).unwrap();
    let mut r = mango_gpu::GpuRenderer::new().unwrap();
    r.sync_frames = true;
    r.fail_maps = true;
    gc.bus.gx.renderer = Box::new(r);
    for _ in 0..20 {
        run_field(&mut gc, &[]).unwrap();
    }
    match gc.save_state() {
        Err(mango_core::state::StateError::Renderer(why)) => println!("refused: {why}"),
        other => panic!("a state with a failed readback: {:?}", other.map(|s| s.len())),
    }
    run_field(&mut gc, &[]).unwrap();
}

/// CORE-ABI v1.7 rule (j): after `suspend`, saves and loads never touch the GPU. With the device
/// destroyed right after suspending, a save is still the pre-suspend save byte for byte, and a
/// state loaded meanwhile saves back as itself (the machine as it now is, not the suspended
/// copy). Without the destroy, a state loaded while suspended reaches the GPU when the next field
/// runs: the fields after it are those of the same state loaded normally, and the GPU never gave
/// up.
#[test]
fn suspended_saves_and_loads_never_touch_the_gpu() {
    if !gpu() {
        return;
    }
    let path = repo_root().join("tests/roms/bin/gxtest3.iso");
    let open = || {
        let mut r = mango_gpu::GpuRenderer::new().unwrap();
        r.sync_frames = true;
        r.sync_pipelines = true;
        let loss = r.device_loss();
        let mut gc = mango_test::boot(&path).unwrap();
        gc.bus.gx.renderer = Box::new(r);
        (gc, loss)
    };
    let fields = |gc: &mut mango_core::Gamecube, n: u32| -> Vec<u64> {
        (0..n)
            .map(|_| {
                run_field(gc, &[]).unwrap();
                frame_hash(&gpu_frame(gc))
            })
            .collect()
    };
    // No device at all after the suspend.
    let (mut gc, loss) = open();
    fields(&mut gc, 10);
    let at10 = gc.save_state().unwrap();
    fields(&mut gc, 10);
    let at20 = gc.save_state().unwrap();
    gc.suspend().unwrap();
    loss.trigger();
    assert!(gc.save_state().unwrap() == at20, "a suspended save is not the pre-suspend save");
    gc.load_state(&at10).unwrap();
    assert!(gc.save_state().unwrap() == at10, "a save after a suspended load is not the loaded machine");
    // The load reaches the GPU when the machine runs again.
    let (mut gc, loss) = open();
    fields(&mut gc, 20);
    gc.suspend().unwrap();
    gc.load_state(&at10).unwrap();
    let resumed = fields(&mut gc, 10);
    assert_eq!(loss.why(), None, "the GPU gave up after a suspend");
    let (mut fresh, fresh_loss) = open();
    fresh.load_state(&at10).unwrap();
    assert_eq!(resumed, fields(&mut fresh, 10), "the fields after a suspended load");
    assert_eq!(fresh_loss.why(), None);
}

/// mango-gpu alone writes RAM as mango-sw does: once its pending copies land (texture and XFB
/// copies alike), every byte of RAM is mango-sw's after 30 fields of each program, on an
/// `exact` adapter. Elsewhere a copy carries the GPU's own pixels into RAM, so bytes may differ
/// there, and only there (COMPAT): every differing byte must lie inside a copy's destination,
/// and the count is printed. The copied pictures are held to the PSNR gate by the frame checks.
#[test]
fn gpu_alone_leaves_mango_sws_ram() {
    if !gpu() {
        return;
    }
    let bin = repo_root().join("tests/roms/bin");
    for name in ["hello.iso", "gxtest.iso", "gxtest2.iso", "gxtest3.iso", "gxtest4.iso", "gxtest5.iso", "gxtest6.iso"] {
        let path = bin.join(name);
        let sw = mango_test::run(&path, 30).unwrap();
        let mut gc = mango_test::boot(&path).unwrap();
        let log = mango_test::CopyLog { gpu: mango_gpu::GpuRenderer::new().unwrap(), ranges: Default::default() };
        let ranges = log.ranges.clone();
        gc.bus.gx.renderer = Box::new(log);
        for _ in 0..30 {
            run_field(&mut gc, &[]).unwrap();
            gpu_frame(&mut gc);
        }
        gc.bus.land_all();
        let copies = ranges.lock().unwrap().clone();
        let copied: u64 = copies.iter().map(|&(_, n)| n as u64).sum();
        let (n, outside, first_out, first) = mango_test::ram_diff(&gc.bus.ram, &sw.bus.ram, &copies);
        println!("{name}: {n} bytes of RAM differ from mango-sw's, all inside {} copies ({copied} bytes): {}", copies.len(), outside == 0);
        assert!(outside == 0, "{name}: {outside} bytes of RAM differ outside every copy, the first at {:08x}", first_out.unwrap());
        if exact() {
            assert!(n == 0, "{name}: RAM differs from mango-sw's first at {:08x} on an exact adapter", first.unwrap());
        }
    }
}

/// The pipeline cache only changes timing: gxtest3 (seven pipelines) with no cache file, with
/// the file it saved, and with that file replaced by garbage, gives the same picture each time,
/// and the garbage is rewritten as a cache file. On backends without a cache (no file), the
/// first run's picture is all there is to compare.
#[test]
fn the_pipeline_cache_only_changes_timing() {
    if !gpu() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("mango-pipecache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = repo_root().join("tests/roms/bin/gxtest3.iso");
    let frame_with = |dir: &Path| {
        let mut gc = mango_test::boot(&path).unwrap();
        let mut r = mango_gpu::GpuRenderer::with_options(1, Some(dir)).unwrap();
        r.sync_pipelines = true;
        r.sync_frames = true;
        gc.bus.gx.renderer = Box::new(r);
        for _ in 0..30 {
            run_field(&mut gc, &[]).unwrap();
        }
        let f = frame_hash(&gpu_frame(&mut gc));
        drop(gc);
        f
    };
    let files = || -> Vec<std::path::PathBuf> {
        std::fs::read_dir(&dir).map(|d| d.filter_map(|e| e.ok()).map(|e| e.path()).collect()).unwrap_or_default()
    };
    let first = frame_with(&dir);
    let saved = files();
    if saved.is_empty() {
        eprintln!("no pipeline cache on this backend");
        return;
    }
    assert_eq!(frame_with(&dir), first, "with the saved cache");
    for f in &saved {
        std::fs::write(f, b"garbage, not a pipeline cache").unwrap();
    }
    assert_eq!(frame_with(&dir), first, "with a garbage cache file");
    for f in &saved {
        assert_eq!(&std::fs::read(f).unwrap()[..8], b"MNGOPC01", "the garbage is rewritten");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A GX state for an RGBA8 EFB-to-texture copy of the 64x32 at (0, 0) to `dest`, then a clear
/// of the EFB to `clear` (RGBA).
fn copy_state(dest: u32, clear: [u8; 4]) -> mango_core::gx::GxState {
    let mut st = mango_core::gx::GxState::default();
    st.bp[0x49] = 0;
    st.bp[0x4A] = 63 | 31 << 10;
    st.bp[0x4B] = dest >> 5;
    // RGBA8: 64 / 4 tiles a row, 64 bytes each.
    st.bp[0x4D] = 16 * 64 / 32;
    st.bp[0x4F] = (clear[3] as u32) << 8 | clear[0] as u32;
    st.bp[0x50] = (clear[1] as u32) << 8 | clear[2] as u32;
    st.bp[0x51] = 0x00FF_FFFF;
    // The vertical filter: the middle line only (two coefficients of 32).
    st.bp[0x53] = 32 << 12 | 32 << 18;
    // Copy format RGBA8 (6) in bits 4-6, clear (bit 11); BP 43h's pixel format RGBA6 keeps alpha.
    st.bp[0x52] = 6 << 4 | 1 << 11;
    st.bp[0x43] = 1;
    st
}

/// Pending copies land in recording order: two overlapping copies (the second 2 KB further on,
/// with different contents), then a forced landing of the overlap. RAM must hold the newer
/// bytes there, and both copies' bytes must be mango-sw's.
#[test]
fn overlapping_pending_copies_land_in_order() {
    if !gpu() {
        return;
    }
    use mango_core::gx::Renderer;
    let (a, b) = (0x10000u32, 0x10800u32);
    let mut sw = mango_sw::SwRenderer::new();
    let mut gpu = mango_gpu::GpuRenderer::new().unwrap();
    let mut ram_sw = vec![0u8; 0x40000];
    let mut ram_gpu = ram_sw.clone();
    // The first copy reads the EFB as made (clears to red), the second the red.
    for (dest, clear) in [(a, [255, 0, 0, 255]), (b, [0, 255, 0, 128])] {
        let st = copy_state(dest, clear);
        sw.efb_copy(&st, &mut ram_sw);
        gpu.efb_copy(&st, &mut ram_gpu);
    }
    assert_eq!(gpu.pending().len(), 2, "both copies pending");
    // The overlap: b..a + 8 KB (64 x 32 RGBA8 is 8 KB).
    gpu.land(&mut ram_gpu, b, 0x100);
    assert!(gpu.pending().is_empty(), "the overlap's newest copy and everything before it landed");
    assert!(ram_gpu[b as usize..b as usize + 0x2000] == ram_sw[b as usize..b as usize + 0x2000], "the newer copy's bytes");
    assert!(ram_gpu[..] == ram_sw[..], "RAM is mango-sw's");
    assert!(
        ram_gpu[b as usize..b as usize + 4] != ram_gpu[a as usize..a as usize + 4],
        "the two copies differ: {:02x?} {:02x?}",
        &ram_gpu[a as usize..a as usize + 8],
        &ram_gpu[b as usize..b as usize + 8]
    );
}

/// Two programmable-path draws in a row whose blocks are equal and whose triangles do not
/// overlap, but whose scissors differ (left half, right half): mango-gpu must not join them into
/// one draw call (the second would be cut by the first's scissor). The EFB, copied to RAM, must
/// be mango-sw's, and the right half drawn.
#[test]
fn draws_with_other_state_are_never_joined() {
    if !gpu() {
        return;
    }
    use mango_core::gx::{Primitive, Renderer, vertex::Vertex};
    let mut sw = mango_sw::SwRenderer::new();
    let mut gpu = mango_gpu::GpuRenderer::new().unwrap();
    let mut ram_sw = vec![0u8; 0x40000];
    let mut ram_gpu = ram_sw.clone();
    // Clear the EFB to black (a copy to scratch RAM).
    let clear = copy_state(0x20000, [0, 0, 0, 255]);
    sw.efb_copy(&clear, &mut ram_sw);
    gpu.efb_copy(&clear, &mut ram_gpu);
    // Positions in EFB pixels: identity position matrix, an orthographic identity projection,
    // the viewport only adding the 342 bias that BP 59h's scissor offset takes away.
    let mut st = mango_core::gx::GxState::default();
    for r in 0..3 {
        st.xf[r * 4 + r] = 1.0f32.to_bits();
    }
    let xf = |st: &mut mango_core::gx::GxState, reg: usize, v: u32| st.xf[0x1000 + reg] = v;
    for (i, v) in [1.0f32, 0.0, 1.0, 0.0, 0.0, 0.5].iter().enumerate() {
        xf(&mut st, 0x20 + i, v.to_bits());
    }
    xf(&mut st, 0x26, 1);
    for (i, v) in [1.0f32, 1.0, 0.0, 342.0, 342.0, 0.0].iter().enumerate() {
        xf(&mut st, 0x1A + i, v.to_bits());
    }
    st.bp[0x59] = 171 | 171 << 10;
    // One color channel, material from the vertex; one TEV stage passing the rasterized color.
    xf(&mut st, 0x09, 1);
    xf(&mut st, 0x0E, 1);
    xf(&mut st, 0x10, 1);
    st.bp[0xC0] = 0xA | 0xF << 4 | 0xF << 8 | 0xF << 12;
    st.bp[0xC1] = 5 << 4 | 7 << 7 | 7 << 10 | 7 << 13;
    st.bp[0xF3] = 7 << 16 | 7 << 19;
    st.bp[0xF6] = 4;
    st.bp[0xF7] = 0xE;
    // A logic op (OR) with color and alpha updates: the programmable path.
    st.bp[0x41] = 1 << 1 | 1 << 3 | 1 << 4 | 7 << 12;
    st.bp[0x43] = 1;
    let vertex = |x: f32, y: f32, color: [u8; 4]| Vertex {
        pos_mtx: 0,
        tex_mtx: [0; 8],
        pos: [x, y, 0.0],
        nrm: [[0.0; 3]; 3],
        color: [color, color],
        tex: [[0.0; 2]; 8],
        has: Default::default(),
    };
    // SU_SCIS0/1: x in bits 12-22, y in 0-10, both biased by 342.
    let scissor = |x0: u32, x1: u32| ((x0 + 342) << 12 | 342, (x1 + 342) << 12 | (31 + 342));
    for (x0, color) in [(0u32, [255, 0, 0, 255]), (32, [0, 255, 0, 255])] {
        (st.bp[0x20], st.bp[0x21]) = scissor(x0, x0 + 31);
        let (l, r) = (x0 as f32, x0 as f32 + 32.0);
        let quad = [vertex(l, 0.0, color), vertex(r, 0.0, color), vertex(r, 32.0, color), vertex(l, 32.0, color)];
        sw.draw(&st, &mut ram_sw, Primitive::Quads, &quad);
        gpu.draw(&st, &mut ram_gpu, Primitive::Quads, &quad);
    }
    let copy = copy_state(0x10000, [0, 0, 0, 255]);
    sw.efb_copy(&copy, &mut ram_sw);
    gpu.efb_copy(&copy, &mut ram_gpu);
    let len = ram_gpu.len() as u32;
    gpu.land(&mut ram_gpu, 0, len);
    assert!(gpu.pending().is_empty());
    assert_eq!(gpu.lost(), None, "mango-gpu gave up");
    // RGBA8 tiles are 4x4, AR then GB halves: the first tile at x 32 starts 8 tiles (512 bytes) in.
    let right = &ram_sw[0x10000 + 8 * 64..0x10000 + 8 * 64 + 64];
    assert!(right[32..].chunks(2).any(|gb| gb[0] != 0), "mango-sw drew the right half green: {right:02x?}");
    assert!(ram_gpu[..] == ram_sw[..], "RAM is mango-sw's");
}

/// A device lost with a copy pending whose bytes never arrive (forced): landing it must neither
/// hang nor panic, and the copy is dropped and logged, RAM keeping what it held.
#[test]
fn a_lost_device_settles_pending_copies() {
    if !gpu() {
        return;
    }
    use mango_core::gx::Renderer;
    let mut sw = mango_sw::SwRenderer::new();
    let mut gpu = mango_gpu::GpuRenderer::new().unwrap();
    let device = gpu.device_loss();
    let dropped = gpu.dropped.clone();
    let mut ram_sw = vec![0u8; 0x40000];
    let mut ram_gpu = ram_sw.clone();
    // A first copy (landed) leaves the EFB cleared to a color, so the second copies texels that
    // are not zero.
    let st = copy_state(0x20000, [0x40, 0x80, 0xC0, 0xFF]);
    sw.efb_copy(&st, &mut ram_sw);
    gpu.efb_copy(&st, &mut ram_gpu);
    gpu.land(&mut ram_gpu, 0x20000, 0x2000);
    let st = copy_state(0x10000, [1, 2, 3, 4]);
    sw.efb_copy(&st, &mut ram_sw);
    gpu.hold_copy_bytes = true;
    gpu.efb_copy(&st, &mut ram_gpu);
    assert_eq!(gpu.pending().len(), 1);
    assert!(ram_sw[0x10000..0x12000].iter().any(|&b| b != 0));
    device.trigger();
    gpu.land(&mut ram_gpu, 0x10000, 0x2000);
    assert!(gpu.pending().is_empty(), "settled");
    let d = dropped.lock().unwrap().clone();
    assert_eq!(d, vec![(0x10000, 0x2000)], "dropped and logged");
    assert!(ram_gpu[0x10000..0x12000].iter().all(|&b| b == 0), "a dropped copy leaves RAM as it was");
    assert!(ram_gpu[0x20000..0x22000] == ram_sw[0x20000..0x22000], "the landed copy stays");
}

/// The device-lost path, forced: from the loss on, mango-sw draws, so the pictures are its
/// goldens exactly. gxtest2 loses the device before it draws anything (every draw, copy and BP
/// write then goes to the fallback); hello loses it halfway, while its XFB is on the CPU.
#[test]
fn a_lost_device_falls_back_to_mango_sw() {
    if !gpu() {
        return;
    }
    let bin = repo_root().join("tests/roms/bin");
    for (name, lose_at, golden) in [("gxtest2.iso", 0, "dc9b75207061b34c"), ("hello.iso", 15, "084b6ac0f305d218")] {
        let mut gc = mango_test::boot(&bin.join(name)).unwrap();
        let r = mango_gpu::GpuRenderer::new().unwrap();
        let device = r.device_loss();
        gc.bus.gx.renderer = Box::new(r);
        for f in 0..30 {
            if f == lose_at {
                device.trigger();
            }
            run_field(&mut gc, &[]).unwrap();
            gpu_frame(&mut gc);
        }
        assert!(device.why().is_some(), "{name}: the loss was not seen");
        assert_eq!(format!("{:016x}", frame_hash(&gpu_frame(&mut gc))), golden, "{name} after a lost device");
    }
}

#[test]
fn the_titles_meet_the_threshold() {
    if !gpu() {
        return;
    }
    let Some(dir) = roms_dir() else {
        eprintln!("MANGO_ROMS is unset: skipping the titles");
        return;
    };
    let ww = "Legend of Zelda, The - The Wind Waker/Legend of Zelda, The - The Wind Waker.iso";
    check(&dir.join(ww), 1200, &[], "2a97ac2d4269dd82", TITLES);
    let melee = "Super Smash Bros. Melee (v1.00)/Super Smash Bros. Melee (v1.00).iso";
    check(&dir.join(melee), 1900, &["400:A", "700:A", "1300:START"], "0a1e3736f7c51258", TITLES);
}

/// A title that loses the device a hundred fields before its checkpoint draws every field, so by
/// then mango-sw (handed the GPU's BP side state) shows the golden exactly.
#[test]
fn a_title_survives_a_lost_device() {
    if !gpu() {
        return;
    }
    let Some(dir) = roms_dir() else {
        eprintln!("MANGO_ROMS is unset: skipping the titles");
        return;
    };
    let ww = "Legend of Zelda, The - The Wind Waker/Legend of Zelda, The - The Wind Waker.iso";
    let mut gc = mango_test::boot(&dir.join(ww)).unwrap();
    let r = mango_gpu::GpuRenderer::new().unwrap();
    let device = r.device_loss();
    gc.bus.gx.renderer = Box::new(r);
    for f in 0..1200 {
        if f == 1100 {
            assert_eq!(device.why(), None, "mango-gpu gave up before the forced loss");
            device.trigger();
        }
        run_field(&mut gc, &[]).unwrap();
        gpu_frame(&mut gc);
    }
    assert_eq!(format!("{:016x}", frame_hash(&gpu_frame(&mut gc))), "2a97ac2d4269dd82", "Wind Waker after a lost device");
}
