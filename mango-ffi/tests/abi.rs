//! mango-ffi through its C ABI, on our own programs (tests/roms/bin), as an app drives it: discs
//! through `FbFile` callbacks, states through the buffers, the renderer through v1.7's calls.
//! mango-sw always; a GPU when MANGO_GPU=1 (`gpu_suspend_makes_no_gpu_call`).

use std::ffi::c_void;
use std::path::PathBuf;

use mango_ffi::*;

fn program(name: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tests/roms/bin").join(name);
    std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// An image the app holds, read through the callback: `fail_from` makes every read at or past
/// that offset an I/O error.
struct Image {
    bytes: Vec<u8>,
    fail_from: u64,
}

unsafe extern "C" fn read_image(ctx: *mut c_void, offset: u64, buf: *mut u8, len: usize) -> i64 {
    let img = unsafe { &*(ctx as *const Image) };
    if offset + len as u64 > img.fail_from {
        return -1;
    }
    let from = (offset as usize).min(img.bytes.len());
    let n = len.min(img.bytes.len() - from);
    unsafe { std::ptr::copy_nonoverlapping(img.bytes[from..].as_ptr(), buf, n) };
    n as i64
}

fn file(img: &Image) -> FbFile {
    FbFile { name: c"disc.iso".as_ptr(), size: img.bytes.len() as u64, ctx: img as *const Image as *mut c_void, read: Some(read_image) }
}

fn image(name: &str) -> Box<Image> {
    Box::new(Image { bytes: program(name), fail_from: u64::MAX })
}

fn create(img: &Image) -> *mut FbCore {
    let mut st = FbStatus::ErrPanic;
    let core = unsafe { fb_mango_create_disc(&file(img), 1, &mut st) };
    assert_eq!(st, FbStatus::Ok);
    assert!(!core.is_null());
    core
}

fn run(core: *mut FbCore, fields: u32) {
    for _ in 0..fields {
        assert_eq!(unsafe { fb_mango_run_frame(core) }, FbStatus::Ok);
    }
}

fn picture(core: *mut FbCore) -> (u32, u32, Vec<u8>) {
    let (mut w, mut h) = (0, 0);
    unsafe { fb_mango_frame_size(core, &mut w, &mut h) };
    let p = unsafe { fb_mango_framebuffer(core) };
    assert!(!p.is_null());
    (w, h, unsafe { std::slice::from_raw_parts(p, (w * h * 4) as usize) }.to_vec())
}

fn save(core: *mut FbCore) -> Vec<u8> {
    let (mut ptr, mut len) = (std::ptr::null_mut(), 0);
    assert_eq!(unsafe { fb_mango_state_save(core, &mut ptr, &mut len) }, FbStatus::Ok);
    let v = unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec();
    unsafe { fb_mango_buffer_free(ptr, len) };
    v
}

fn status(core: *mut FbCore) -> FbMangoRendererStatus {
    let mut s = FbMangoRendererStatus::default();
    assert_eq!(unsafe { fb_mango_renderer_status(core, &mut s) }, FbStatus::Ok);
    s
}

fn note(core: *mut FbCore) -> String {
    let mut buf = [0u8; 512];
    let n = unsafe { fb_mango_renderer_note(core, buf.as_mut_ptr().cast(), buf.len()) };
    String::from_utf8_lossy(&buf[..n.min(511)]).into_owned()
}

/// A state split at its last section, RNDR (the renderer's part): the machine before it, and the
/// renderer's state parsed.
fn split(state: &[u8]) -> (&[u8], mango_core::gx::rstate::RendererState) {
    let at = (0..state.len().saturating_sub(8))
        .rev()
        .find(|&i| &state[i..i + 4] == b"RNDR" && u32::from_le_bytes(state[i + 4..i + 8].try_into().unwrap()) as usize == state.len() - i - 8)
        .expect("a RNDR section ends the state");
    let r = mango_core::gx::rstate::RendererState::from_bytes(&state[at + 8..], 640, 528).expect("the renderer's state parses");
    (&state[..at], r)
}

fn software(core: *mut FbCore) {
    assert_eq!(unsafe { fb_mango_set_renderer(core, FB_MANGO_RENDERER_SOFTWARE) }, FbStatus::Ok);
}

#[test]
fn versions() {
    assert_eq!((fb_mango_abi_version(), fb_mango_abi_minor()), (1, 7));
    let v = unsafe { std::ffi::CStr::from_ptr(fb_mango_version()) };
    assert_eq!(v.to_str().unwrap(), env!("CARGO_PKG_VERSION"));
}

#[test]
fn null_and_bad_arguments() {
    let mut st = FbStatus::Ok;
    assert!(unsafe { fb_mango_create_disc(std::ptr::null(), 1, &mut st) }.is_null());
    assert_eq!(st, FbStatus::ErrArg);
    assert!(unsafe { fb_mango_create(std::ptr::null(), 0, std::ptr::null(), 0, &mut st) }.is_null());
    assert_eq!(st, FbStatus::ErrArg);
    let null = std::ptr::null_mut();
    assert_eq!(unsafe { fb_mango_run_frame(null) }, FbStatus::ErrArg);
    assert_eq!(unsafe { fb_mango_suspend(null) }, FbStatus::ErrArg);
    assert_eq!(unsafe { fb_mango_set_renderer(null, 0) }, FbStatus::ErrArg);
    assert_eq!(unsafe { fb_mango_renderer_status(null, &mut FbMangoRendererStatus::default()) }, FbStatus::ErrArg);
    assert_eq!(unsafe { fb_mango_state_load(null, [0u8].as_ptr(), 1) }, FbStatus::ErrArg);
    assert!(unsafe { fb_mango_framebuffer(null) }.is_null());
    assert_eq!(unsafe { fb_mango_info(null) }, FbInfo::default());
    unsafe { fb_mango_destroy(null) };

    let img = image("hello.iso");
    let core = create(&img);
    assert_eq!(unsafe { fb_mango_set_renderer(core, 5) }, FbStatus::ErrArg, "an unknown renderer");
    assert_eq!(unsafe { fb_mango_renderer_status(core, std::ptr::null_mut()) }, FbStatus::ErrArg);
    assert_eq!(unsafe { fb_mango_state_save(core, std::ptr::null_mut(), std::ptr::null_mut()) }, FbStatus::ErrArg);
    unsafe { fb_mango_destroy(core) };
}

#[test]
fn images_that_do_not_boot() {
    let mut st = FbStatus::Ok;
    let junk = Image { bytes: vec![0x5A; 64 << 10], fail_from: u64::MAX };
    assert!(unsafe { fb_mango_create_disc(&file(&junk), 1, &mut st) }.is_null());
    assert_eq!(st, FbStatus::ErrRom, "no DVD magic word");

    let mut unreadable = image("hello.iso");
    unreadable.fail_from = 0x2440;
    assert!(unsafe { fb_mango_create_disc(&file(&unreadable), 1, &mut st) }.is_null());
    assert_eq!(st, FbStatus::ErrIo, "the apploader cannot be read");

    let dol = program("hello.dol");
    assert!(unsafe { fb_mango_create(junk.bytes.as_ptr(), junk.bytes.len(), std::ptr::null(), 0, &mut st) }.is_null());
    assert_eq!(st, FbStatus::ErrRom);
    let core = unsafe { fb_mango_create(dol.as_ptr(), dol.len(), std::ptr::null(), 0, &mut st) };
    assert_eq!(st, FbStatus::Ok);
    unsafe { fb_mango_destroy(core) };
}

#[test]
fn a_disc_runs_on_mango_sw() {
    let img = image("gxtest3.iso");
    let core = create(&img);
    let info = unsafe { fb_mango_info(core) };
    assert_eq!((info.width, info.height, info.sample_rate, info.ports), (640, 480, 48_000, 4));
    let fps = info.fps_num as f64 / info.fps_den as f64;
    assert!((fps - 59.94).abs() < 0.01, "NTSC's field rate: {}/{} = {fps}", info.fps_num, info.fps_den);
    let d = unsafe { fb_mango_display(core) };
    assert_eq!((d.base_width, d.base_height, d.max_width, d.max_height), (640, 480, 2560, 2304));
    assert_eq!(d.flags, FB_DISPLAY_VARIABLE_SIZE | FB_DISPLAY_ASPECT_4_3);

    software(core);
    run(core, 30);
    let s = status(core);
    assert_eq!((s.asked, s.active, s.fell_back, s.scale, s.max_scale), (FB_MANGO_RENDERER_SOFTWARE, FB_MANGO_RENDERER_SOFTWARE, 0, 1, 1));
    let (w, h, rgba) = picture(core);
    assert_eq!((w, h), (640, 480));
    assert!(rgba.chunks(4).all(|p| p[3] == 255));
    assert!(rgba.chunks(4).any(|p| p[..3] != rgba[..3]), "gxtest3 draws something");
    let mut audio = vec![0i16; 2 * 48_000];
    let n = unsafe { fb_mango_audio_read(core, audio.as_mut_ptr(), 48_000) };
    assert_eq!(n, AUDIO_CAP, "30 fields' sound, of which the last 200 ms are kept");
    unsafe { fb_mango_destroy(core) };
}

/// A state saved and loaded through the ABI gives the same machine and pictures; another
/// program's state or garbage is FB_ERR_STATE and changes nothing; suspend on mango-sw does
/// nothing.
#[test]
fn states_round_trip_on_mango_sw() {
    let img = image("gxtest3.iso");
    let core = create(&img);
    software(core);
    run(core, 20);
    assert_eq!(unsafe { fb_mango_suspend(core) }, FbStatus::Ok);
    assert_eq!(unsafe { fb_mango_suspend(core) }, FbStatus::Ok, "idempotent");
    let at20 = save(core);
    run(core, 10);
    let want = picture(core);
    let at30 = save(core);

    assert_eq!(unsafe { fb_mango_state_load(core, at20.as_ptr(), at20.len()) }, FbStatus::Ok);
    assert_eq!(save(core), at20, "a save right after a load gives the loaded state back");
    run(core, 10);
    assert_eq!(picture(core), want);
    assert_eq!(save(core), at30);

    let garbage = vec![0xA5u8; 4096];
    assert_eq!(unsafe { fb_mango_state_load(core, garbage.as_ptr(), garbage.len()) }, FbStatus::ErrState);
    // Our discs share one game code; a DOL's state is another game's (no disc, zero ID).
    let dol = program("gxtest3.dol");
    let mut st = FbStatus::ErrPanic;
    let o = unsafe { fb_mango_create(dol.as_ptr(), dol.len(), std::ptr::null(), 0, &mut st) };
    assert_eq!(st, FbStatus::Ok);
    software(o);
    run(o, 5);
    let theirs = save(o);
    unsafe { fb_mango_destroy(o) };
    let ours = save(core);
    assert_eq!(unsafe { fb_mango_state_load(core, theirs.as_ptr(), theirs.len()) }, FbStatus::ErrState);
    assert_eq!(save(core), ours, "a refused load changes nothing");

    assert_eq!(unsafe { fb_mango_reset(core) }, FbStatus::Ok);
    run(core, 30);
    assert_eq!(picture(core), want, "a reset boots the same program afresh");
    unsafe { fb_mango_destroy(core) };
}

/// AUTO with no hardware adapter (the CI runner has none): mango-sw draws, fell_back is 1 and
/// the note says why. With one (MANGO_GPU=1), the GPU draws.
#[test]
fn auto_opens_at_the_first_frame() {
    let img = image("gxtest3.iso");
    let core = create(&img);
    let before = status(core);
    assert_eq!((before.asked, before.active, before.fell_back), (FB_MANGO_RENDERER_AUTO, FB_MANGO_RENDERER_SOFTWARE, 0));
    run(core, 1);
    let s = status(core);
    let n = note(core);
    eprintln!("AUTO: {s:?} {n}");
    if mango_gpu::available() {
        assert_ne!(s.active, FB_MANGO_RENDERER_SOFTWARE, "{n}");
        assert_eq!(s.fell_back, 0);
    } else {
        assert_eq!((s.active, s.fell_back), (FB_MANGO_RENDERER_SOFTWARE, 1));
        assert!(!n.is_empty(), "the note says why");
    }
    unsafe { fb_mango_destroy(core) };
}

/// v1.7 rule (j) through the ABI: after fb_mango_suspend, saves and loads make no GPU call (the
/// device is destroyed to prove it), and the status stays on the GPU. Then, on a live device, a
/// state loaded while suspended reaches the GPU at the next run_frame: the pictures equal a
/// load in the foreground.
#[test]
fn gpu_suspend_makes_no_gpu_call() {
    if std::env::var("MANGO_GPU").as_deref() != Ok("1") {
        eprintln!("skipped: MANGO_GPU=1 runs it on a GPU");
        return;
    }
    let img = image("gxtest3.iso");

    let core = create(&img);
    run(core, 10);
    let at10 = save(core);
    run(core, 10);
    let at20 = save(core);
    assert_eq!(unsafe { fb_mango_suspend(core) }, FbStatus::Ok);
    let loss = mango_ffi::device_loss(unsafe { &*core }).expect("a GPU draws");
    loss.trigger();
    assert_eq!(save(core), at20, "suspended: the copy suspend took");
    assert_eq!(unsafe { fb_mango_state_load(core, at10.as_ptr(), at10.len()) }, FbStatus::Ok);
    assert_eq!(save(core), at10, "suspended: the loaded state");
    let s = status(core);
    assert_eq!(s.fell_back, 0, "nothing while suspended is a fallback");
    assert_ne!(s.active, FB_MANGO_RENDERER_SOFTWARE);
    unsafe { fb_mango_destroy(core) };

    let fresh = create(&img);
    run(fresh, 1);
    assert_eq!(unsafe { fb_mango_state_load(fresh, at10.as_ptr(), at10.len()) }, FbStatus::Ok);
    run(fresh, 10);
    let want = picture(fresh);
    unsafe { fb_mango_destroy(fresh) };

    let core = create(&img);
    run(core, 25);
    assert_eq!(unsafe { fb_mango_suspend(core) }, FbStatus::Ok);
    assert_eq!(unsafe { fb_mango_state_load(core, at10.as_ptr(), at10.len()) }, FbStatus::Ok);
    run(core, 10);
    assert_eq!(picture(core), want, "the state loaded while suspended, drawn on the GPU");
    let s = status(core);
    assert_ne!(s.active, FB_MANGO_RENDERER_SOFTWARE, "{}", note(core));
    assert_eq!(s.fell_back, 0);
    unsafe { fb_mango_destroy(core) };
}

/// A state saved on the GPU, loaded on mango-sw and saved again at once: the machine (every
/// section before RNDR) comes back byte for byte, and so does the renderer's part except the XFB
/// pictures the GPU holds itself (mango-sw keeps the XFB in RAM: it has none to save). On the GPU
/// the whole state comes back. android-a6's probe row at d5e8e1e (saveBackIdentical).
#[test]
fn gpu_states_save_back_on_either_renderer() {
    if std::env::var("MANGO_GPU").as_deref() != Ok("1") {
        eprintln!("skipped: MANGO_GPU=1 runs it on a GPU");
        return;
    }
    let img = image("gxtest3.iso");
    let gpu = create(&img);
    run(gpu, 10);
    let on_gpu = save(gpu);
    unsafe { fb_mango_destroy(gpu) };

    let again = create(&img);
    run(again, 1);
    assert_eq!(unsafe { fb_mango_state_load(again, on_gpu.as_ptr(), on_gpu.len()) }, FbStatus::Ok);
    assert_eq!(save(again), on_gpu, "GPU to GPU: the whole state");
    unsafe { fb_mango_destroy(again) };

    let sw = create(&img);
    software(sw);
    run(sw, 1);
    assert_eq!(unsafe { fb_mango_state_load(sw, on_gpu.as_ptr(), on_gpu.len()) }, FbStatus::Ok);
    let back = save(sw);
    let ((machine, mut want), (machine_back, got)) = (split(&on_gpu), split(&back));
    assert!(machine == machine_back, "GPU to mango-sw: the machine byte for byte ({} and {} bytes)", machine.len(), machine_back.len());
    eprintln!("the GPU state's XFB pictures: {}; mango-sw's: {}", want.xfb.len(), got.xfb.len());
    assert!(got.xfb.is_empty());
    want.xfb.clear();
    assert!(want == got, "GPU to mango-sw: the renderer's part but the XFB pictures");
    unsafe { fb_mango_destroy(sw) };
}
