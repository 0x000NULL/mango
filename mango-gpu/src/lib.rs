//! Mango's GPU renderer (M3), on wgpu: see docs/M3-DESIGN.md.
//!
//! Without a hardware adapter `install` fails and the frontend keeps mango-sw. A device lost (or
//! any GPU error) later hands the rest of the session to mango-sw: `lost` says why, and the
//! renderer forwards everything to a mango-sw it builds from its own BP side state. The EFB's
//! contents at that moment are gone, so the picture comes back with the next field drawn.
//!
//! The geometry and the BP side state come from mango-sw (`geom`, `Shadow`), so the two renderers
//! differ only in rasterization, the shader's arithmetic and the pixel engine. Draws are batched
//! and submitted at each EFB copy. An EFB-to-XFB copy goes into an XFB pool on the GPU, keyed by
//! its destination; `frame` takes the VI's scan-out of RAM and replaces the lines the pool holds,
//! so a game that draws its XFB on the CPU still shows (and a pool entry whose RAM has since been
//! written by the CPU is dropped).

mod cache;
pub mod device;

pub use cache::{clear as clear_cache, user_dir as cache_dir};
/// The backends `GpuRenderer::with_backends` takes (wgpu's), for callers without wgpu.
pub use wgpu::Backends;

use mango_core::gx::vertex::Vertex;
use mango_core::gx::{GxState, Primitive, Renderer};
use mango_core::vi::ScanLayout;
use mango_sw::geom;
use mango_sw::tex::TexMap;
use mango_sw::{EFB_HEIGHT, EFB_WIDTH, Fog, Shadow};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Whether the GPU renderer can be used here: a hardware adapter opens.
pub fn available() -> bool {
    adapter_opens().is_ok()
}

/// A handle on the renderer's device after it is installed: whether it is lost, and a way to
/// lose it on purpose (tests of the device-lost path).
#[derive(Clone)]
pub struct DeviceLoss {
    device: wgpu::Device,
    lost: Arc<Mutex<Option<String>>>,
}

impl DeviceLoss {
    pub fn why(&self) -> Option<String> {
        self.lost.lock().unwrap().clone()
    }

    pub fn trigger(&self) {
        self.lost.lock().unwrap().get_or_insert_with(|| "the device was destroyed (forced)".to_string());
        self.device.destroy();
    }
}

/// Whether a hardware adapter opens here (or a software one, with MANGO_GPU_ALLOW_SOFTWARE=1),
/// with the reason when it does not.
pub fn adapter_opens() -> Result<String, String> {
    device::open(DRAW_BYTES).map(|g| g.info.to_string())
}

const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// Words per vertex: x, y (EFB pixels, f32) and the triangle's index in the plane buffer.
const VERTEX_WORDS: usize = 3;
/// Vec4s per triangle in the plane buffer: screen z's and geom's interpolants' planes (a, b, c,
/// unused), then the vertices and the top-left mask (uber.wgsl's `covered`).
const PLANES: usize = 1 + geom::N_ATTR + 2;
/// The uber shader's `Draw` block in bytes, and the stride between blocks (the dynamic-offset
/// alignment).
const DRAW_BYTES: u64 = 1392;
const CLEAR_BYTES: u64 = 32;
/// The initial and maximum z: 0xFFFFFF over 2^24.
const Z_FAR: f32 = 16_777_215.0 / 16_777_216.0;

macro_rules! timed {
    ($self:ident.$field:ident, $e:expr) => {{
        let t = std::time::Instant::now();
        let r = $e;
        $self.times.lock().unwrap().$field += t.elapsed();
        r
    }};
}

/// Mark the output pixels triangle `t` covers in `rect` (1x, inclusive) as run `run`'s
/// (`cover` holds each output pixel's last run, at the render scale), and say whether any was
/// already `run`'s: an overlap within the run.
///
/// Coverage is the shader's (`covered` at the output pixel's centre: uber.wgsl's edge() of f32
/// differences), taken a little generously: a centre whose edge value is within rounding of zero
/// counts as covered whatever the top-left rule says, so whatever a GPU's own evaluation order
/// makes of it, no overlap is missed (a false one only costs a snapshot). The margin is the f32
/// rounding of the products, constant along a row (its largest there), so each edge's test is
/// monotone along the row and the covered pixels are one span: found from the edges, its ends
/// settled by the test itself.
fn mark_run(cover: &mut [u32], run: u32, scale: u32, t: &[geom::ScreenVertex; 3], rect: [u32; 4]) -> bool {
    let s = scale as usize;
    let w = EFB_WIDTH * s;
    let sf = s as f32;
    let edges = [(1, 2), (2, 0), (0, 1)].map(|(a, b): (usize, usize)| {
        let (ax, ay, bx, by) = (t[a].x, t[a].y, t[b].x, t[b].y);
        (ax, ay, bx - ax, by - ay)
    });
    let (x0, x1) = (rect[0] as usize * s, (rect[2] as usize + 1) * s - 1);
    let fx_of = |px: usize| (px as f32 + 0.5) / sf;
    let mut overlap = false;
    for py in rect[1] as usize * s..(rect[3] as usize + 1) * s {
        let fy = (py as f32 + 0.5) / sf;
        // Per edge: p (the y half of the edge value) and the row's margin.
        let rows = edges.map(|(ax, ay, dx, dy)| {
            let p = dx as f64 * (fy - ay) as f64;
            let qmax = (dy as f64).abs() * ((fx_of(x0) - ax).abs().max((fx_of(x1) - ax).abs()) as f64);
            (ax, dy as f64, p, (p.abs() + qmax) * 2.0f64.powi(-22))
        });
        let inside = |px: usize| {
            let fx = fx_of(px);
            rows.iter().all(|&(ax, dy, p, m)| p - dy * (fx - ax) as f64 >= -m)
        };
        // The span from the edges (each p - dy (fx - ax) >= -m bounds fx on one side).
        let (mut lo_f, mut hi_f) = (f64::NEG_INFINITY, f64::INFINITY);
        for &(ax, dy, p, m) in &rows {
            if dy > 0.0 {
                hi_f = hi_f.min(ax as f64 + (p + m) / dy);
            } else if dy < 0.0 {
                lo_f = lo_f.max(ax as f64 + (p + m) / dy);
            } else if p < -m {
                lo_f = f64::INFINITY;
            }
        }
        if lo_f > hi_f {
            continue;
        }
        let px_of = |f: f64| (f * s as f64 - 0.5).clamp(x0 as f64 - 1.0, x1 as f64 + 1.0);
        let mut lo = (px_of(lo_f).ceil().max(x0 as f64)) as usize;
        let mut hi = (px_of(hi_f).floor().min(x1 as f64)).max(x0 as f64 - 1.0) as isize;
        // Settle the ends by the test itself.
        while lo > x0 && inside(lo - 1) {
            lo -= 1;
        }
        while lo <= x1 && (lo as isize) <= hi && !inside(lo) {
            lo += 1;
        }
        while (hi as usize) < x1 && hi >= lo as isize - 1 && inside((hi + 1) as usize) {
            hi += 1;
        }
        while hi >= lo as isize && !inside(hi as usize) {
            hi -= 1;
        }
        if hi < lo as isize {
            continue;
        }
        for c in &mut cover[py * w + lo..=py * w + hi as usize] {
            overlap |= *c == run;
            *c = run;
        }
    }
    overlap
}

/// A draw pipeline for `key`: the ubershader with the pixel engine's fixed-function state. Each
/// is a full compile of the ubershader, so they are built on worker threads (`PipeSlot`).
fn build_pipeline(
    dev: &wgpu::Device,
    module: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    cache: Option<&wgpu::PipelineCache>,
    key: PipeKey,
) -> wgpu::RenderPipeline {
    let factor = |f: u8| match f {
        0 => wgpu::BlendFactor::Zero,
        1 => wgpu::BlendFactor::One,
        2 => wgpu::BlendFactor::Src,
        3 => wgpu::BlendFactor::OneMinusSrc,
        4 => wgpu::BlendFactor::SrcAlpha,
        5 => wgpu::BlendFactor::OneMinusSrcAlpha,
        6 => wgpu::BlendFactor::DstAlpha,
        7 => wgpu::BlendFactor::OneMinusDstAlpha,
        8 => wgpu::BlendFactor::Dst,
        9 => wgpu::BlendFactor::OneMinusDst,
        _ => wgpu::BlendFactor::Constant,
    };
    let component = |(s, d, op): (u8, u8, u8)| wgpu::BlendComponent {
        src_factor: factor(s),
        dst_factor: factor(d),
        operation: if op == 1 { wgpu::BlendOperation::ReverseSubtract } else { wgpu::BlendOperation::Add },
    };
    let compare = |c: u32| match c {
        0 => wgpu::CompareFunction::Never,
        1 => wgpu::CompareFunction::Less,
        2 => wgpu::CompareFunction::Equal,
        3 => wgpu::CompareFunction::LessEqual,
        4 => wgpu::CompareFunction::Greater,
        5 => wgpu::CompareFunction::NotEqual,
        6 => wgpu::CompareFunction::GreaterEqual,
        _ => wgpu::CompareFunction::Always,
    };
    let attrs = [
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 0, shader_location: 0 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Uint32, offset: 8, shader_location: 1 },
    ];
    dev.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("uber"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: (VERTEX_WORDS * 4) as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &attrs,
            })],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(key.depth_write),
            depth_compare: Some(key.depth_compare.map(compare).unwrap_or(wgpu::CompareFunction::Always)),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: COLOR_FORMAT,
                blend: key.blend.map(|b| wgpu::BlendState { color: component(b.color), alpha: component(b.alpha) }),
                write_mask: wgpu::ColorWrites::from_bits_truncate(key.write_mask),
            })],
        }),
        multiview_mask: None,
        cache,
    })
}

/// A draw pipeline on its way: the worker fills it in and wakes whoever waits.
#[derive(Default)]
struct PipeSlot {
    done: Mutex<Option<(wgpu::RenderPipeline, std::time::Duration)>>,
    ready: std::sync::Condvar,
}

impl PipeSlot {
    fn fill(&self, p: wgpu::RenderPipeline, took: std::time::Duration) {
        *self.done.lock().unwrap() = Some((p, took));
        self.ready.notify_all();
    }
}

/// What builds a pipeline: the device, the ubershader, its layout and the driver's cache.
#[derive(Clone)]
struct PipeSource {
    dev: wgpu::Device,
    module: wgpu::ShaderModule,
    layout: wgpu::PipelineLayout,
    cache: Option<wgpu::PipelineCache>,
}

impl PipeSource {
    fn build(&self, key: PipeKey, slot: &PipeSlot) {
        let t = std::time::Instant::now();
        let p = build_pipeline(&self.dev, &self.module, &self.layout, self.cache.as_ref(), key);
        slot.fill(p, t.elapsed());
    }
}

#[derive(Default)]
struct BuildQueue {
    jobs: std::collections::VecDeque<(PipeKey, Arc<PipeSlot>)>,
    stop: bool,
}

/// A few worker threads that build pipelines from a queue, oldest first. A pipeline someone has
/// to wait for that no worker has taken yet is built by the waiter itself, so the one a draw
/// needs never queues behind the others. With no workers (the GL backend, whose one context
/// cannot be used from two threads at once: wgpu-hal times out "Could not lock adapter context"),
/// the queue only holds what was asked for, and each pipeline is built when a draw first needs
/// it (`pipeline_ready`), never all at once at start-up.
/// On Apple platforms the pipeline workers run at QoS user-interactive, as the emulation thread
/// does (CORE-ABI v1.7 rule (b)); elsewhere at the default priority.
#[cfg(target_vendor = "apple")]
fn qos_user_interactive() {
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
    }
    const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
    // SAFETY: changes only the calling thread's scheduling class.
    unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
}

struct Builder {
    queue: Arc<(Mutex<BuildQueue>, std::sync::Condvar)>,
    source: PipeSource,
    workers: usize,
}

impl Builder {
    const WORKERS: usize = 2;

    fn new(source: PipeSource, workers: usize) -> Builder {
        let queue: Arc<(Mutex<BuildQueue>, std::sync::Condvar)> = Arc::default();
        for _ in 0..workers {
            let (q, src) = (queue.clone(), source.clone());
            std::thread::spawn(move || {
                #[cfg(target_vendor = "apple")]
                qos_user_interactive();
                loop {
                    let job = {
                        let mut g = q.0.lock().unwrap();
                        while g.jobs.is_empty() && !g.stop {
                            g = q.1.wait(g).unwrap();
                        }
                        if g.stop {
                            return;
                        }
                        g.jobs.pop_front().unwrap()
                    };
                    src.build(job.0, &job.1);
                }
            });
        }
        Builder { queue, source, workers }
    }

    fn push(&self, key: PipeKey, slot: Arc<PipeSlot>) {
        self.queue.0.lock().unwrap().jobs.push_back((key, slot));
        self.queue.1.notify_one();
    }

    /// Build `key` here and now if no worker has taken it yet.
    fn take_over(&self, key: PipeKey) {
        let job = {
            let mut g = self.queue.0.lock().unwrap();
            g.jobs.iter().position(|j| j.0 == key).and_then(|i| g.jobs.remove(i))
        };
        if let Some((k, slot)) = job {
            self.source.build(k, &slot);
        }
    }
}

impl Drop for Builder {
    fn drop(&mut self) {
        self.queue.0.lock().unwrap().stop = true;
        self.queue.1.notify_all();
    }
}

/// What a pipeline is built for: the pixel engine's fixed-function state.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct PipeKey {
    blend: Option<BlendKey>,
    write_mask: u32,
    /// The z compare (0-7), or None for no test.
    depth_compare: Option<u32>,
    depth_write: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct BlendKey {
    color: (u8, u8, u8),
    alpha: (u8, u8, u8),
}

/// uber.wgsl's `pe.x` bits.
const PE_SKIP_ALPHA_TEST: u32 = 1;
const PE_PROGRAMMABLE: u32 = 2;

/// The last draw block built (`draw_uniform`) and its inputs; empty bytes before the first.
struct BlockMemo {
    bp: [u32; 256],
    tev_regs: [[i32; 4]; 4],
    konst: [[i32; 4]; 4],
    tops: [u32; 8],
    scales: [u32; 8],
    pe: u32,
    bytes: Vec<u8>,
}

impl Default for BlockMemo {
    fn default() -> Self {
        BlockMemo { bp: [0; 256], tev_regs: [[0; 4]; 4], konst: [[0; 4]; 4], tops: [0; 8], scales: [0; 8], pe: 0, bytes: Vec::new() }
    }
}

enum Cmd {
    /// Copy this EFB rectangle (1x pixels, inclusive) to `dst` for the programmable path.
    Snapshot {
        rect: [u32; 4],
    },
    Draw {
        key: PipeKey,
        first: u32,
        count: u32,
        uniform: u32,
        scissor: [u32; 4],
        blend_constant: f64,
        textures: [u32; 8],
    },
    Clear {
        uniform: u32,
        scissor: [u32; 4],
    },
}

/// A decoded texture: what it was decoded from, and its levels on the GPU.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct TexKey {
    base: usize,
    fmt: u32,
    width: u32,
    height: u32,
    top: u32,
    tlut_fmt: u32,
    /// A hash of the RAM bytes of every level, and of the TLUT entries a palette format reads.
    hash: u64,
}

struct TexEntry {
    view: wgpu::TextureView,
    /// The flush that last used it.
    used: u64,
    /// Texels per texel of the texture as GX sees it: the render scale for an EFB copy made on
    /// the GPU, 1 for everything decoded from RAM.
    scale: u32,
}

/// An EFB-to-texture copy recorded on the GPU whose texels are not in RAM yet (M3-DESIGN,
/// GPU-resident copies). Its texture is already in `textures` under `id`, and draws that read its
/// destination as its texture format use it at once.
struct PendingCopy {
    copy: Target,
    /// The texture entry a texture copy made (none for an XFB copy).
    id: u32,
    /// The 1x texels on their way back, and their map.
    back: wgpu::Buffer,
    done: MapFlag,
}

/// A buffer's map for reading, as its callback reports it: waiting, mapped or failed. A map is
/// done only when its callback says so (a backend may map well after the queue's work: PowerVR's
/// Vulkan did), so readers check this, never a poll's return.
/// `hold` makes a completed map read as waiting for that many more checks (`map_delay`).
#[derive(Clone)]
struct MapFlag {
    state: Arc<AtomicU8>,
    hold: Arc<AtomicU32>,
}

impl MapFlag {
    const WAITING: u8 = 0;
    const MAPPED: u8 = 1;
    const FAILED: u8 = 2;

    /// Start mapping `buf`; once done it still reads as waiting for `hold` checks.
    fn map(buf: &wgpu::Buffer, hold: u32) -> MapFlag {
        let f = MapFlag { state: Arc::new(AtomicU8::new(Self::WAITING)), hold: Arc::new(AtomicU32::new(hold)) };
        let g = f.state.clone();
        buf.slice(..).map_async(wgpu::MapMode::Read, move |r| g.store(if r.is_ok() { Self::MAPPED } else { Self::FAILED }, Ordering::Release));
        f
    }

    /// A map that will never complete (the device-lost tests' held copies, `fail_maps`).
    fn failed() -> MapFlag {
        MapFlag { state: Arc::new(AtomicU8::new(Self::FAILED)), hold: Arc::default() }
    }

    /// None while waiting (or held), else whether it mapped.
    fn mapped(&self) -> Option<bool> {
        match self.state.load(Ordering::Acquire) {
            Self::WAITING => None,
            _ if self.hold.load(Ordering::Relaxed) > 0 => {
                self.hold.fetch_sub(1, Ordering::Relaxed);
                None
            }
            v => Some(v == Self::MAPPED),
        }
    }
}

/// Where a pending copy's bytes go: a texture copy's tiles, or an XFB copy's YCbYCr rows
/// (`pairs` words a row, `height` rows `stride` bytes apart).
enum Target {
    Tex(mango_sw::TexCopy),
    Xfb { dest: u32, stride: u32, pairs: u32, height: u32 },
}

impl Target {
    fn span(&self) -> (u32, u32) {
        match self {
            Target::Tex(c) => c.span(),
            Target::Xfb { dest, stride, pairs, height } => (*dest, (height - 1) * stride + pairs * 4),
        }
    }

    /// Write the staged words (as RAM holds them: four bytes each) into RAM.
    fn store(&self, ram: &mut [u8], words: &[[u8; 4]]) {
        match self {
            Target::Tex(c) => c.store(ram, words),
            Target::Xfb { dest, stride, pairs, height } => {
                for y in 0..*height {
                    for i in 0..*pairs {
                        let a = (dest + y * stride + i * 4) as usize;
                        if let Some(b) = ram.get_mut(a..a + 4) {
                            b.copy_from_slice(&words[(y * pairs + i) as usize]);
                        }
                    }
                }
            }
        }
    }
}

fn overlaps((a, n): (u32, u32), (b, m): (u32, u32)) -> bool {
    n > 0 && m > 0 && a < b.saturating_add(m) && b < a.saturating_add(n)
}

/// One EFB-to-XFB copy held on the GPU.
struct XfbEntry {
    dest: u32,
    stride: u32,
    width: u32,
    height: u32,
    texture: wgpu::Texture,
    /// Its pixels on the way back to the CPU (shared with the frame jobs that show it).
    back: Arc<Mutex<Readback>>,
    /// A hash of the RAM the copy covers, at the time of the copy.
    ram_hash: u64,
}

/// An XFB entry's readback: not started, in flight (its staging buffer, row pitch and done
/// flag), or done (RGBA at the render scale, rows packed).
#[derive(Default)]
enum Readback {
    #[default]
    Idle,
    Flight(wgpu::Buffer, u64, u32, u32, MapFlag),
    Done(Vec<u8>),
}

/// What one call of `frame` asked for: the picture's size and, per picture line, where it
/// comes from. Shown once every entry it names is back.
struct FrameJob {
    width: u32,
    height: u32,
    lines: Vec<LineSource>,
}

enum LineSource {
    /// Row `row` (at 1x) of an XFB entry `width` pixels wide (at 1x).
    Pool(Arc<Mutex<Readback>>, u32, u32),
    /// The line's YCbYCr bytes from RAM, captured when the job was made.
    Ram(Vec<u8>),
}

pub struct GpuRenderer {
    gpu: device::Gpu,
    /// Why the device is gone (set by wgpu's device-lost and uncaptured-error callbacks), and
    /// the mango-sw that draws from then on.
    lost: Arc<Mutex<Option<String>>>,
    fallback: Option<mango_sw::SwRenderer>,
    shadow: Shadow,
    scale: u32,
    efb: wgpu::Texture,
    efb_view: wgpu::TextureView,
    /// The programmable path's destination snapshot (EFB-sized).
    dst: wgpu::Texture,
    dst_view: wgpu::TextureView,
    efb_depth: wgpu::Texture,
    depth_view: wgpu::TextureView,
    uniform_layout: wgpu::BindGroupLayout,
    clear_layout: wgpu::BindGroupLayout,
    pipelines: HashMap<PipeKey, wgpu::RenderPipeline>,
    /// Pipelines being built on worker threads.
    building: HashMap<PipeKey, Arc<PipeSlot>>,
    builder: Builder,
    /// Wait for every pipeline a draw asks for (the harness: deterministic output), instead of
    /// drawing through the programmable path while it builds (the frontend: no stalls).
    pub sync_pipelines: bool,
    /// The driver's pipeline cache (where the backend has one), and its file.
    pipeline_cache: Option<wgpu::PipelineCache>,
    pipeline_cache_file: Option<std::path::PathBuf>,
    pipeline_cache_dirty: bool,
    clear_pipeline: wgpu::RenderPipeline,
    copy_layout: wgpu::BindGroupLayout,
    copy_pipeline: wgpu::ComputePipeline,
    /// copy.wgsl's `stage_xfb`: an XFB copy's 1x YCbYCr words, for RAM.
    xfb_stage_pipeline: wgpu::ComputePipeline,
    /// EFB-to-texture copies (copy_tex.wgsl): `stage` gives the 1x texels for RAM, `expand` the
    /// texture at scale.
    tex_copy_layout: wgpu::BindGroupLayout,
    stage_pipeline: wgpu::ComputePipeline,
    expand_pipeline: wgpu::ComputePipeline,
    /// Checks EFB-to-texture copies against mango-sw (tests; slow). Shared, so a test keeps a
    /// handle after installing the renderer.
    pub copy_check: Arc<Mutex<CopyCheck>>,
    /// Vertex words (f32 x and y, u32 triangle) and the triangles' planes.
    verts: Vec<u32>,
    planes: Vec<f32>,
    /// The most triangles one flush's plane buffer may hold: the device's storage binding
    /// limit (32 MiB at least), or less for tests (`cap_planes`).
    plane_cap: usize,
    /// A draw's triangles, the buffer kept between draws.
    tris: Vec<[geom::ScreenVertex; 3]>,
    /// Where the last block pushed to `uniforms` starts.
    last_uniform: u32,
    /// The pass that puts a save state's EFB back (restore.wgsl), built on first use.
    restore: Option<(wgpu::RenderPipeline, wgpu::BindGroupLayout)>,
    block_memo: BlockMemo,
    uniforms: Vec<u8>,
    cmds: Vec<Cmd>,
    vbuf: Option<wgpu::Buffer>,
    pbuf: Option<wgpu::Buffer>,
    ubuf: Option<wgpu::Buffer>,
    xfb: Vec<XfbEntry>,
    tex_layout: wgpu::BindGroupLayout,
    /// Texture ids by key; the views by id (id 0 is a white 1x1 texture for unused maps).
    tex_ids: HashMap<TexKey, u32>,
    textures: HashMap<u32, TexEntry>,
    next_tex: u32,
    /// RAM hashes already taken this flush, by (address, length).
    hash_memo: HashMap<(usize, usize), u64>,
    tex_groups: HashMap<[u32; 8], wgpu::BindGroup>,
    flushes: u64,
    /// The programmable path's open run of triangles that share one destination snapshot: the
    /// index of its `Cmd::Snapshot`. Each output pixel's entry in `cover` is the run that last
    /// covered it (`cover_run` is the open one), so a triangle that would read a pixel its own
    /// run wrote starts a new run.
    segment: Option<usize>,
    cover: Vec<u32>,
    cover_run: u32,
    /// Whether EFB-to-texture copies write RAM (on by default). The tee harness turns it off:
    /// there mango-sw's copies are RAM's, and the GPU decodes them as any texture.
    pub writes_ram: bool,
    /// Whether `frame` waits for the GPU and returns this field's picture (the harness), instead
    /// of returning the newest picture already back and never blocking (the frontend; a field
    /// late, which the frame queue absorbs).
    pub sync_frames: bool,
    jobs: Vec<FrameJob>,
    last_frame: Option<(u32, u32, Vec<u8>)>,
    /// Suspended (`Renderer::suspend`): the renderer's state in CPU memory, as `gpu_save_state`
    /// wrote it, until the GP next runs; and whether a load replaced it (then the device takes
    /// it when the GP runs again).
    suspended: Option<Vec<u8>>,
    reload: bool,
    /// Diagnostics.
    pub draws: u64,
    pub texture_uploads: u64,
    pub copies: u64,
    /// Shared, so a caller keeps a handle after installing the renderer.
    pub times: Arc<Mutex<Times>>,
    /// EFB-to-texture copies whose bytes are not in RAM yet, in recording order.
    pending: std::collections::VecDeque<PendingCopy>,
    /// Ranges of pending copies dropped at a device loss (diagnostics, tests).
    pub dropped: Arc<Mutex<Vec<(u32, u32)>>>,
    /// Tests of the device-lost path: the texels of copies recorded from now on never come
    /// back, as when the device is lost mid-copy.
    pub hold_copy_bytes: bool,
    /// Tests of a failed readback: every synchronous map fails, as a map that errs or never
    /// completes does.
    pub fail_maps: bool,
    /// Tests of determinism: with a seed, every map (copies, frames, synchronous reads) still
    /// reads as waiting for a seeded random 0-8 checks after its callback, as on a GPU that maps
    /// late (PowerVR). Nothing the machine computes may change.
    pub map_delay: Option<u64>,
    delay_rng: AtomicU64,
}

/// Whether a texture of the copy's size in its texture format reads the copy's tiles as the copy
/// laid them out (the same row of tiles stride).
fn texture_reads_copy(copy: &mango_sw::TexCopy) -> bool {
    let (tw, _, tb) = copy.tile();
    copy.stride == copy.width.div_ceil(tw) * tb
}

/// The texture format whose tiles hold an EFB copy format's bytes the same way (copy_tex.wgsl's
/// `expand_texel` decodes as this): R4 as I4; R8, A8, R8, G8, B8 as I8; RA4 as IA4; RA8, RG8,
/// GB8 as IA8; RGB565, RGB5A3, RGBA8 as themselves.
fn copy_texture_format(copy_fmt: u32) -> u32 {
    match copy_fmt {
        0 => 0,
        1 | 7..=10 => 1,
        2 => 2,
        3 | 11 | 12 => 3,
        f => f,
    }
}

/// How long a synchronous readback waits for its maps' callbacks, by the clock.
const MAP_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Call `poll` until `done`, a millisecond apart, for at most `limit` of wall time (not a count
/// of polls: a driver's poll may return at once, PowerVR's with Timeout). True if `done`.
fn wait_until(limit: std::time::Duration, done: impl Fn() -> bool, mut poll: impl FnMut()) -> bool {
    let start = std::time::Instant::now();
    loop {
        if done() {
            return true;
        }
        if start.elapsed() >= limit {
            return false;
        }
        poll();
        if !done() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

fn align(n: u64, to: u64) -> u64 {
    n.div_ceil(to) * to
}

/// Bytes of planes one triangle takes.
const TRI_PLANE_BYTES: u64 = 16 * PLANES as u64;

/// The largest plane buffer a device can bind: its storage binding limit, within its buffer limit.
fn plane_limit(l: &wgpu::Limits) -> u64 {
    l.max_storage_buffer_binding_size.min(l.max_buffer_size)
}

/// The triangles whose planes fit in `bytes` (at least one).
fn plane_cap(bytes: u64) -> usize {
    (bytes / TRI_PLANE_BYTES).max(1) as usize
}

/// A buffer for `need` bytes: grown in powers of two (64 KiB at least) so it is rarely made
/// again, but never past `most` (a binding limit), which `need` never passes.
fn buffer_size(need: u64, most: u64) -> u64 {
    debug_assert!(need <= most);
    align(need.max(1 << 16), 1 << 16).next_power_of_two().min(most)
}

/// How a draw of `n` triangles goes into plane buffers of `cap` triangles when `used` are taken
/// in the open one: whether to flush first (it does not fit in what is left, and something is
/// there), then the pieces it is drawn in, a flush between each two. A draw is cut only when it
/// alone is more than a whole buffer: otherwise it stays one draw (its early-z depth pass then
/// its color pass, as without the limit).
fn plane_pieces(used: usize, n: usize, cap: usize) -> (bool, Vec<std::ops::Range<usize>>) {
    let flush = used > 0 && used + n > cap;
    let pieces = (0..n).step_by(cap).map(|at| at..(at + cap).min(n)).collect();
    (flush, pieces)
}

fn words(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// A fast hash of RAM bytes (FNV-1a over 64-bit words): only to notice CPU writes.
fn ram_hash(ram: &[u8], from: u32, len: u32) -> u64 {
    let (a, b) = (from as usize, (from as usize + len as usize).min(ram.len()));
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    if a >= b {
        return h;
    }
    let bytes = &ram[a..b];
    let mut chunks = bytes.chunks_exact(8);
    for c in &mut chunks {
        h = (h ^ u64::from_le_bytes(c.try_into().unwrap())).wrapping_mul(0x100_0000_01B3);
    }
    for &x in chunks.remainder() {
        h = (h ^ x as u64).wrapping_mul(0x100_0000_01B3);
    }
    h
}

impl GpuRenderer {
    /// Opens the GPU and builds the EFB at 1x.
    pub fn new() -> Result<GpuRenderer, String> {
        Self::with_scale(1)
    }

    /// Opens the GPU and builds the EFB at an internal resolution scale (1-4): the EFB, copies
    /// and frames are `scale` times as large; copies to RAM stay 1x (box-downsampled).
    pub fn with_scale(scale: u32) -> Result<GpuRenderer, String> {
        Self::with_options(scale, None)
    }

    /// `with_scale`, keeping the driver's pipeline cache in `cache_dir` (the frontend's per-user
    /// cache directory) where the backend has one (Vulkan). Deleting it changes only how long
    /// pipelines take to build. The backends are MANGO_GPU_BACKENDS's when it is set (a comma
    /// list: vulkan, dx12, metal, gl), else our order (`device::backend_order`).
    pub fn with_options(scale: u32, cache_dir: Option<&std::path::Path>) -> Result<GpuRenderer, String> {
        Self::open(scale, cache_dir, device::backends_from_env()?)
    }

    /// `with_options` on the given backends only (the apps' choice, CORE-ABI v1.7: GL where a
    /// phone's Vulkan falls short). Fails, starting "GPU backend not available", when none of them
    /// has a usable adapter.
    pub fn with_backends(scale: u32, cache_dir: Option<&std::path::Path>, backends: wgpu::Backends) -> Result<GpuRenderer, String> {
        Self::open(scale, cache_dir, Some(backends))
    }

    fn open(scale: u32, cache_dir: Option<&std::path::Path>, backends: Option<wgpu::Backends>) -> Result<GpuRenderer, String> {
        if !(1..=4).contains(&scale) {
            return Err(format!("render scale {scale}: 1 to 4"));
        }
        let t_open = std::time::Instant::now();
        let gpu = device::open_with(DRAW_BYTES, backends)?;
        let plane_cap = plane_cap(plane_limit(&gpu.device.limits()));
        // A scale whose EFB the adapter's textures cannot hold: the largest that fits.
        let wanted = scale;
        let scale = scale.min(gpu.max_scale);
        if scale < wanted {
            eprintln!("mango-gpu: {wanted}x needs {}-texel textures, this GPU has {}: drawing at {scale}x", 640 * wanted, gpu.adapter.limits().max_texture_dimension_2d);
        }
        let open = t_open.elapsed();
        let t_setup = std::time::Instant::now();
        let lost: Arc<Mutex<Option<String>>> = Arc::default();
        let l = lost.clone();
        gpu.device.set_device_lost_callback(move |reason, msg| {
            l.lock().unwrap().get_or_insert_with(|| format!("the device was lost ({reason:?}): {msg}"));
        });
        let l = lost.clone();
        gpu.device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| {
            l.lock().unwrap().get_or_insert_with(|| format!("a GPU error: {e}"));
        }));
        let (pipeline_cache, pipeline_cache_file) = match cache_dir {
            Some(dir) if gpu.device.features().contains(wgpu::Features::PIPELINE_CACHE) => cache::open(&gpu, dir),
            _ => (None, None),
        };
        let dev = &gpu.device;
        let size = wgpu::Extent3d { width: EFB_WIDTH as u32 * scale, height: EFB_HEIGHT as u32 * scale, depth_or_array_layers: 1 };
        let efb = dev.create_texture(&wgpu::TextureDescriptor {
            label: Some("efb"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: COLOR_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let efb_depth = dev.create_texture(&wgpu::TextureDescriptor {
            label: Some("efb depth"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let efb_view = efb.create_view(&Default::default());
        let dst = dev.create_texture(&wgpu::TextureDescriptor {
            label: Some("efb snapshot"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: COLOR_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let dst_view = dst.create_view(&Default::default());
        let depth_view = efb_depth.create_view(&Default::default());

        let uber = dev.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("uber"),
            source: wgpu::ShaderSource::Wgsl(include_str!("uber.wgsl").into()),
        });
        let clear = dev.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("clear"),
            source: wgpu::ShaderSource::Wgsl(include_str!("clear.wgsl").into()),
        });
        let copy = dev.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("copy"),
            source: wgpu::ShaderSource::Wgsl(include_str!("copy.wgsl").into()),
        });

        let uniform_entry = |size: u64, vis: wgpu::ShaderStages| wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: vis,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: wgpu::BufferSize::new(size),
            },
            count: None,
        };
        let uniform_layout = dev.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("draw uniforms"),
            entries: &[
                uniform_entry(DRAW_BYTES, wgpu::ShaderStages::VERTEX_FRAGMENT),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let clear_layout = dev.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("clear uniforms"),
            entries: &[uniform_entry(CLEAR_BYTES, wgpu::ShaderStages::FRAGMENT)],
        });
        let tex_entries: Vec<wgpu::BindGroupLayoutEntry> = (0..9)
            .map(|i| wgpu::BindGroupLayoutEntry {
                binding: i,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            })
            .collect();
        let tex_layout = dev.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("textures"), entries: &tex_entries });
        let draw_layout = dev.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("draw"),
            bind_group_layouts: &[Some(&uniform_layout), Some(&tex_layout)],
            immediate_size: 0,
        });
        let clear_pl = dev.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("clear"),
            bind_group_layouts: &[Some(&clear_layout)],
            immediate_size: 0,
        });
        let clear_pipeline = dev.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("clear"),
            layout: Some(&clear_pl),
            vertex: wgpu::VertexState {
                module: &clear,
                entry_point: Some("vs_clear"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &clear,
                entry_point: Some("fs_clear"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: COLOR_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });

        let copy_layout = dev.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("copy"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: COLOR_FORMAT,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let copy_pl = dev.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("copy"),
            bind_group_layouts: &[Some(&copy_layout)],
            immediate_size: 0,
        });
        let copy_pipeline = dev.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("copy"),
            layout: Some(&copy_pl),
            module: &copy,
            entry_point: Some("cs"),
            compilation_options: Default::default(),
            cache: None,
        });
        let xfb_stage_pipeline = dev.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("copy stage_xfb"),
            layout: Some(&copy_pl),
            module: &copy,
            entry_point: Some("stage_xfb"),
            compilation_options: Default::default(),
            cache: None,
        });
        let copy_tex = dev.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("copy_tex"),
            source: wgpu::ShaderSource::Wgsl(include_str!("copy_tex.wgsl").into()),
        });
        let compute = |binding: u32, ty: wgpu::BindingType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty,
            count: None,
        };
        let tex_copy_layout = dev.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("copy_tex"),
            entries: &[
                compute(
                    0,
                    wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                ),
                compute(
                    1,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                compute(
                    2,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                compute(
                    3,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
                compute(
                    4,
                    wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: COLOR_FORMAT,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                ),
            ],
        });
        let tex_copy_pl = dev.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("copy_tex"),
            bind_group_layouts: &[Some(&tex_copy_layout)],
            immediate_size: 0,
        });
        let tex_copy_pipeline = |entry: &str| {
            dev.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("copy_tex"),
                layout: Some(&tex_copy_pl),
                module: &copy_tex,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let (stage_pipeline, expand_pipeline) = (tex_copy_pipeline("stage"), tex_copy_pipeline("expand"));

        let workers = if gpu.info.backend == wgpu::Backend::Gl { 0 } else { Builder::WORKERS };
        let builder = Builder::new(
            PipeSource { dev: gpu.device.clone(), module: uber.clone(), layout: draw_layout.clone(), cache: pipeline_cache.clone() },
            workers,
        );
        let mut r = GpuRenderer {
            gpu,
            lost,
            fallback: None,
            shadow: Shadow::default(),
            scale,
            efb,
            efb_view,
            dst,
            dst_view,
            efb_depth,
            depth_view,
            uniform_layout,
            clear_layout,
            pipelines: HashMap::new(),
            building: HashMap::new(),
            builder,
            sync_pipelines: false,
            pipeline_cache,
            pipeline_cache_file,
            pipeline_cache_dirty: false,
            clear_pipeline,
            copy_layout,
            copy_pipeline,
            xfb_stage_pipeline,
            tex_copy_layout,
            stage_pipeline,
            expand_pipeline,
            copy_check: Arc::default(),
            verts: Vec::new(),
            planes: Vec::new(),
            plane_cap,
            tris: Vec::new(),
            last_uniform: 0,
            restore: None,
            block_memo: BlockMemo::default(),
            uniforms: Vec::new(),
            cmds: Vec::new(),
            vbuf: None,
            pbuf: None,
            ubuf: None,
            xfb: Vec::new(),
            tex_layout,
            tex_ids: HashMap::new(),
            textures: HashMap::new(),
            next_tex: 1,
            hash_memo: HashMap::new(),
            tex_groups: HashMap::new(),
            flushes: 0,
            segment: None,
            cover: vec![0; EFB_WIDTH * EFB_HEIGHT * (scale * scale) as usize],
            cover_run: 0,
            writes_ram: true,
            sync_frames: false,
            jobs: Vec::new(),
            last_frame: None,
            suspended: None,
            reload: false,
            draws: 0,
            texture_uploads: 0,
            copies: 0,
            times: Arc::default(),
            pending: std::collections::VecDeque::new(),
            dropped: Arc::default(),
            hold_copy_bytes: false,
            fail_maps: false,
            map_delay: None,
            delay_rng: AtomicU64::new(0),
        };
        // Id 0: what an unused map binds (never sampled).
        let white = r.upload(1, 1, &[vec![255; 4]]);
        r.textures.insert(0, TexEntry { view: white, used: u64::MAX, scale: 1 });
        // mango-sw's initial EFB: color 0, z at the far end.
        let full = [0, 0, EFB_WIDTH as u32 - 1, EFB_HEIGHT as u32 - 1];
        r.push_clear([0.0; 4], Z_FAR, full);
        r.flush(None);
        // The programmable path's pipelines, one per depth state: the stand-ins for everything.
        for depth_compare in std::iter::once(None).chain((0..8).map(Some)) {
            for depth_write in [false, true] {
                r.start_pipeline(PipeKey { blend: None, write_mask: 0b1111, depth_compare, depth_write });
            }
        }
        {
            let mut t = r.times.lock().unwrap();
            t.open = open;
            t.setup = t_setup.elapsed();
        }
        Ok(r)
    }

    /// The adapter this renderer uses.
    pub fn adapter(&self) -> &device::AdapterSummary {
        &self.gpu.info
    }

    /// The largest render scale this adapter's textures fit (1-4): the scales to offer.
    pub fn max_scale(&self) -> u32 {
        self.gpu.max_scale
    }

    /// Holds each flush's plane buffer to at most `bytes`, but room for one triangle at least
    /// (tests: the split path at any size; the device's own limit stays the most).
    pub fn cap_planes(&mut self, bytes: u64) {
        self.flush(None);
        self.plane_cap = plane_cap(bytes.min(plane_limit(&self.gpu.device.limits())));
    }

    /// Whether the EFB render passes are timed on the GPU (MANGO_GPU_TIMESTAMPS=1 and an adapter
    /// with timestamp queries): Times::render_gpu.
    pub fn timestamps(&self) -> bool {
        self.gpu.device.features().contains(wgpu::Features::TIMESTAMP_QUERY)
    }

    /// The render passes the recorded commands make: one per run of draws and clears between
    /// snapshots.
    fn render_passes(&self) -> u32 {
        self.cmds
            .iter()
            .enumerate()
            .filter(|&(i, c)| !matches!(c, Cmd::Snapshot { .. }) && (i == 0 || matches!(self.cmds[i - 1], Cmd::Snapshot { .. })))
            .count() as u32
    }

    /// Adds a flush's resolved timestamp pairs to Times::render_gpu, waiting for them (by the
    /// clock, as every readback). A pair that does not map is left out, with a note.
    fn add_render_times(&self, read: &wgpu::Buffer) {
        let flag = MapFlag::map(read, 0);
        if !self.wait_maps(&[&flag]) {
            eprintln!("mango-gpu: the render pass times did not map; left out");
            return;
        }
        let ticks: u64 = {
            let view = read.slice(..).get_mapped_range().unwrap();
            let stamps: Vec<u64> = view.chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
            stamps.chunks(2).map(|p| p[1].saturating_sub(p[0])).sum()
        };
        read.unmap();
        let ns = ticks as f64 * self.gpu.queue.get_timestamp_period() as f64;
        self.times.lock().unwrap().render_gpu += std::time::Duration::from_nanos(ns as u64);
    }

    /// Why the GPU was given up for mango-sw, once it has been.
    pub fn lost(&self) -> Option<String> {
        self.lost.lock().unwrap().clone()
    }

    pub fn device_loss(&self) -> DeviceLoss {
        DeviceLoss { device: self.gpu.device.clone(), lost: self.lost.clone() }
    }

    /// mango-sw, once the device is gone: built on first need from our BP side state (TLUT, TEV
    /// registers, konst colors), so the next draws come out as mango-sw's would. The GPU is not
    /// touched again.
    fn fallen_back(&mut self) -> Option<&mut mango_sw::SwRenderer> {
        if self.fallback.is_none() {
            let why = self.lost.lock().unwrap().clone()?;
            eprintln!("mango-gpu: {why}; the software renderer draws from here on");
            self.fallback = Some(mango_sw::SwRenderer::with_shadow(self.shadow.clone()));
        }
        self.fallback.as_mut()
    }

    /// A texture with these RGBA8 levels.
    fn upload(&mut self, width: u32, height: u32, levels: &[Vec<u8>]) -> wgpu::TextureView {
        let t = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("texture"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: levels.len() as u32,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: COLOR_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        for (l, px) in levels.iter().enumerate() {
            let (w, h) = ((width >> l).max(1), (height >> l).max(1));
            self.gpu.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &t,
                    mip_level: l as u32,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                px,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: Some(h) },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
        }
        t.create_view(&Default::default())
    }

    /// The texture map `m` reads for this draw: from the cache, or decoded (mango-sw's texel
    /// decoding) and uploaded. Returns its id and the deepest level uploaded.
    fn texture(&mut self, state: &GxState, ram: &mut [u8], m: usize) -> (u32, u32, u32) {
        timed!(self.textures, self.texture_untimed(state, ram, m))
    }

    /// The map's id, its deepest level, and its scale (`TexEntry::scale`).
    fn texture_untimed(&mut self, state: &GxState, ram: &mut [u8], m: usize) -> (u32, u32, u32) {
        let map = TexMap::new(state, m);
        let top = map.top_level();
        let len = map.bytes(top);
        let pal = map.palette_entries();
        // The newest pending copy over these bytes stands in for them when the draw reads them
        // as that copy's texture; anything else lands them (`hash_ram`).
        if let Some(p) = self.pending.iter().rev().find(|p| overlaps(p.copy.span(), (map.base as u32, len as u32)))
            && let Target::Tex(c) = &p.copy
        {
            if c.dest as usize == map.base
                && copy_texture_format(c.fmt) == map.fmt
                && (c.width, c.height) == (map.width, map.height)
                && top == 0
                && texture_reads_copy(c)
            {
                let id = p.id;
                let e = self.textures.get_mut(&id).unwrap();
                e.used = self.flushes;
                return (id, 0, e.scale);
            }
        }
        let mut hash = self.hash_ram(ram, map.base, len);
        if pal > 0 {
            // The TLUT entries it can index (the TLUT memory wraps).
            let tl = &self.shadow.tlut;
            let mut h = 0xCBF2_9CE4_8422_2325u64 ^ map.tlut_at as u64;
            for i in 0..2 * pal {
                h = (h ^ tl[(map.tlut_at + i) % tl.len()] as u64).wrapping_mul(0x100_0000_01B3);
            }
            hash ^= h.rotate_left(17);
        }
        // The TLUT format matters only to the palette formats.
        let tlut_fmt = if pal > 0 { map.tlut_fmt } else { 0 };
        let key = TexKey { base: map.base, fmt: map.fmt, width: map.width, height: map.height, top, tlut_fmt, hash };
        let flush = self.flushes;
        if let Some(&id) = self.tex_ids.get(&key) {
            let e = self.textures.get_mut(&id).unwrap();
            e.used = flush;
            return (id, top, e.scale);
        }
        let levels: Vec<Vec<u8>> = (0..=top).map(|l| map.decode_level(ram, &self.shadow.tlut, l)).collect();
        let view = self.upload(map.width, map.height, &levels);
        let id = self.next_tex;
        self.next_tex += 1;
        self.texture_uploads += 1;
        self.tex_ids.insert(key, id);
        self.textures.insert(id, TexEntry { view, used: flush, scale: 1 });
        (id, top, 1)
    }

    /// An EFB-to-texture copy's texture, made on the GPU at scale, entered in the cache under the
    /// key a draw reading those RAM bytes in the matching texture format will look up (after the
    /// bytes are in RAM). A copy whose tile rows a texture cannot read the same way (another
    /// stride) is left to the RAM path.
    fn enter_copy(&mut self, ram: &[u8], copy: &mango_sw::TexCopy, id: u32) {
        let fmt = copy_texture_format(copy.fmt);
        if !texture_reads_copy(copy) {
            self.textures.remove(&id);
            return;
        }
        let len = mango_sw::tex::level_bytes(fmt, copy.width, copy.height) as usize;
        // Not memoised: the CPU may write these bytes before the next flush clears the memo.
        let hash = ram_hash(ram, copy.dest, len as u32);
        let key = TexKey { base: copy.dest as usize, fmt, width: copy.width, height: copy.height, top: 0, tlut_fmt: 0, hash };
        if let Some(old) = self.tex_ids.insert(key, id) {
            if old != id {
                self.textures.remove(&old);
                self.tex_groups.retain(|ids, _| !ids.contains(&old));
            }
        }
    }

    /// Drop textures no draw has used for a while (and the bind groups that name them).
    fn evict(&mut self) {
        const KEEP_FLUSHES: u64 = 600;
        if self.textures.len() < 2048 {
            return;
        }
        let now = self.flushes;
        let old: Vec<u32> = self
            .textures
            .iter()
            .filter(|(_, e)| e.used != u64::MAX && now.saturating_sub(e.used) > KEEP_FLUSHES)
            .map(|(&id, _)| id)
            .collect();
        for id in &old {
            self.textures.remove(id);
        }
        self.tex_ids.retain(|_, id| !old.contains(id));
        self.tex_groups.retain(|ids, _| !ids.iter().any(|i| old.contains(i)));
    }

    fn uniform_stride(&self) -> u64 {
        self.gpu.device.limits().min_uniform_buffer_offset_alignment as u64
    }

    fn push_uniform(&mut self, bytes: &[u8]) -> u32 {
        // The same block as the last one pushed (draws in a row mostly differ only in their
        // vertices): use it again.
        let last = self.last_uniform as usize;
        if self.uniforms.len() == last + bytes.len() && self.uniforms[last..] == *bytes {
            return self.last_uniform;
        }
        let at = align(self.uniforms.len() as u64, self.uniform_stride());
        self.uniforms.resize(at as usize, 0);
        self.uniforms.extend_from_slice(bytes);
        self.last_uniform = at as u32;
        at as u32
    }

    fn push_clear(&mut self, color: [f32; 4], z: f32, scissor: [u32; 4]) {
        let mut b: Vec<u8> = color.iter().flat_map(|c| c.to_le_bytes()).collect();
        b.extend([z, 0.0, 0.0, 0.0].iter().flat_map(|c| c.to_le_bytes()));
        let uniform = self.push_uniform(&b);
        self.segment = None;
        self.cmds.push(Cmd::Clear { uniform, scissor });
    }

    /// The draw's block in `uniforms`: built as `draw_block`, unless it would be built from the
    /// same inputs as the last (every BP register, the shadow's TEV registers and konst colors,
    /// the textures' tops and scales, the PE flags), then the last one's bytes.
    fn draw_uniform(&mut self, state: &GxState, tops: &[u32; 8], scales: &[u32; 8], pe: u32) -> u32 {
        let m = &self.block_memo;
        let hit = !m.bytes.is_empty()
            && m.pe == pe
            && m.tops == *tops
            && m.scales == *scales
            && m.bp == state.bp
            && m.tev_regs == self.shadow.tev_regs
            && m.konst == self.shadow.konst;
        if !hit {
            self.block_memo = BlockMemo {
                bp: state.bp,
                tev_regs: self.shadow.tev_regs,
                konst: self.shadow.konst,
                tops: *tops,
                scales: *scales,
                pe,
                bytes: self.draw_block(state, tops, scales, pe),
            };
        }
        let bytes = std::mem::take(&mut self.block_memo.bytes);
        let uniform = self.push_uniform(&bytes);
        self.block_memo.bytes = bytes;
        uniform
    }

    /// The `Draw` block for this draw (uber.wgsl's layout).
    fn draw_block(&self, state: &GxState, tops: &[u32; 8], scales: &[u32; 8], pe: u32) -> Vec<u8> {
        let bp = &state.bp;
        let mut w = vec![0u32; (DRAW_BYTES / 4) as usize];
        let n = ((bp[0x00] >> 10) & 15) + 1;
        for s in 0..16usize {
            let tref = (bp[0x28 + s / 2] >> (12 * (s & 1))) & 0xFFF;
            let ksel = bp[0xF6 + s / 2] >> (10 * (s & 1));
            w[4 * s] = bp[0xC0 + 2 * s];
            w[4 * s + 1] = bp[0xC1 + 2 * s];
            w[4 * s + 2] = tref;
            w[4 * s + 3] = ((ksel >> 4) & 31) | ((ksel >> 9) & 31) << 5;
        }
        for t in 0..4usize {
            let (lo, hi) = (bp[0xF6 + 2 * t], bp[0xF7 + 2 * t]);
            w[64 + 4 * t..68 + 4 * t].copy_from_slice(&[lo & 3, (lo >> 2) & 3, hi & 3, (hi >> 2) & 3]);
        }
        for i in 0..4 {
            for c in 0..4 {
                w[80 + 4 * i + c] = self.shadow.tev_regs[i][c] as u32;
                w[96 + 4 * i + c] = self.shadow.konst[i][c] as u32;
            }
        }
        let const_alpha = if bp[0x42] & 0x100 != 0 { 0x100 | (bp[0x42] & 0xFF) } else { 0 };
        w[112..116].copy_from_slice(&[n, bp[0xF3], bp[0x43] & 7, const_alpha]);
        let fog = Fog::new(state);
        let (center, samples) = fog.range.unwrap_or((0.0, [0.0; 10]));
        w[116..120].copy_from_slice(&[fog.sel, fog.ortho as u32, fog.b_shf, fog.range.is_some() as u32]);
        w[120..124].copy_from_slice(&[fog.a.to_bits(), fog.b_mag.to_bits(), fog.c.to_bits(), center.to_bits()]);
        w[124..128].copy_from_slice(&[fog.color[0].to_bits(), fog.color[1].to_bits(), fog.color[2].to_bits(), 0]);
        for (i, k) in samples.iter().enumerate() {
            w[128 + i] = k.to_bits();
        }
        // The last word stays zero: uber.wgsl's `rnd` XORs with it to keep products unfused.
        w[140..144].copy_from_slice(&[(EFB_WIDTH as f32).to_bits(), (EFB_HEIGHT as f32).to_bits(), (self.scale as f32).to_bits(), 0]);
        for m in 0..8 {
            let t = TexMap::new(state, m);
            w[144 + 8 * m..152 + 8 * m].copy_from_slice(&[
                t.wrap_s,
                t.wrap_t,
                t.mag_linear as u32,
                t.min_filter,
                t.width,
                t.height,
                tops[m],
                scales[m].max(1),
            ]);
            w[208 + 4 * m..212 + 4 * m].copy_from_slice(&[t.lod_bias.to_bits(), t.min_lod.to_bits(), t.max_lod.to_bits(), 0]);
        }
        for c in 0..8 {
            let (ss, ts) = (((bp[0x30 + 2 * c] & 0xFFFF) + 1) as f32, ((bp[0x31 + 2 * c] & 0xFFFF) + 1) as f32);
            w[240 + 4 * c..244 + 4 * c].copy_from_slice(&[ss.to_bits(), ts.to_bits(), 0, 0]);
        }
        let ind = mango_sw::ind::Indirect::new(state);
        w[272..288].copy_from_slice(&ind.cmd);
        for (m, k) in ind.mtx.iter().enumerate() {
            w[288 + 8 * m..296 + 8 * m].copy_from_slice(&[
                k[0].to_bits(),
                k[1].to_bits(),
                k[2].to_bits(),
                k[3].to_bits(),
                k[4].to_bits(),
                k[5].to_bits(),
                ind.scale[m].to_bits(),
                0,
            ]);
        }
        for (i, &(map, coord, ks, kt)) in ind.ind.iter().enumerate() {
            w[312 + 4 * i..316 + 4 * i].copy_from_slice(&[map as u32, coord as u32, if i == 0 { ind.stages as u32 } else { 0 }, 0]);
            w[328 + 4 * i..332 + 4 * i].copy_from_slice(&[ks.to_bits(), kt.to_bits(), 0, 0]);
        }
        w[344..348].copy_from_slice(&[pe, bp[0x41], bp[0x42], 0]);
        words(&w)
    }

    /// Whether a draw's pixel engine needs the programmable path: what wgpu's blending cannot
    /// do exactly (logic ops other than clear, copy and no-op; RGBA6/RGB565's quantization after a
    /// blend; a blend by source alpha while PE_CMODE1's constant alpha replaces it).
    fn needs_programmable(state: &GxState) -> bool {
        let (cm0, cm1, fmt) = (state.bp[0x41], state.bp[0x42], state.bp[0x43] & 7);
        let blending = cm0 & 1 != 0;
        let logic = !blending && cm0 & 2 != 0 && !matches!((cm0 >> 12) & 15, 0 | 3 | 5);
        let post_quantize = blending && matches!(fmt, 1 | 2);
        let (sf, df) = ((cm0 >> 8) & 7, (cm0 >> 5) & 7);
        let src_alpha = blending && cm0 & (1 << 11) == 0 && (matches!(sf, 4 | 5) || matches!(df, 4 | 5));
        logic || post_quantize || (cm1 & 0x100 != 0 && src_alpha)
    }

    /// Early z that writes z, under an alpha compare that can fail: mango-sw writes z before
    /// the alpha test, which a discard cannot express, so it takes a depth pass and a color pass.
    fn early_z_split(&self, state: &GxState) -> bool {
        let zmode = state.bp[0x40];
        if state.bp[0x43] & 0x40 == 0 || zmode & 1 == 0 || zmode & 0x10 == 0 {
            return false;
        }
        let tev = mango_sw::tev::Tev::new(state, self.shadow.tev_regs, self.shadow.konst);
        (0..=255u8).any(|a| !tev.alpha_pass(a))
    }

    /// The pixel engine's state for a draw: blending (or what of the logic ops a blend can do),
    /// the write mask, z.
    fn pipe_key(state: &GxState) -> (PipeKey, f64) {
        let (zmode, cmode0, cmode1, fmt) = (state.bp[0x40], state.bp[0x41], state.bp[0x42], state.bp[0x43] & 7);
        // Factors: 0 zero, 1 one, 2 src, 3 1-src, 4 src alpha, 5 1-src alpha, 6 dst alpha,
        // 7 1-dst alpha, 8 dst, 9 1-dst, 10 constant. Ops: 0 add, 1 reverse subtract.
        let gx = |f: u32, source: bool| -> u8 {
            match f {
                0 => 0,
                1 => 1,
                // "The other side's color".
                2 => {
                    if source {
                        8
                    } else {
                        2
                    }
                }
                3 => {
                    if source {
                        9
                    } else {
                        3
                    }
                }
                4 => 4,
                5 => 5,
                6 => 6,
                _ => 7,
            }
        };
        let mut blend = None;
        let mut write_mask = 0;
        if cmode0 & 0x08 != 0 {
            write_mask |= 0b0111;
        }
        let alpha_kept = fmt == 1;
        let const_alpha = cmode1 & 0x100 != 0;
        if alpha_kept && (cmode0 & 0x10 != 0 || const_alpha) {
            write_mask |= 0b1000;
        }
        if cmode0 & 1 != 0 {
            let c = if cmode0 & (1 << 11) != 0 { (1, 1, 1) } else { (gx((cmode0 >> 8) & 7, true), gx((cmode0 >> 5) & 7, false), 0) };
            blend = Some(BlendKey { color: c, alpha: c });
        } else if cmode0 & 2 != 0 {
            // Logic ops: wgpu has none; the ones a blend can express (the rest take the
            // programmable path, a later step, and draw as a copy until then).
            let c = match (cmode0 >> 12) & 15 {
                0 => Some((0, 0, 0)),
                5 => Some((0, 1, 0)),
                _ => None,
            };
            blend = c.map(|c| BlendKey { color: c, alpha: c });
        }
        // PE_CMODE1's constant alpha replaces the blended alpha: the shader writes it (misc.w),
        // and the alpha component is a plain write. A color blend by source alpha then sees the
        // constant, not the TEV's alpha: the programmable path's case (a later step).
        if const_alpha && let Some(b) = blend.as_mut() {
            b.alpha = (1, 0, 0);
        }
        let blend_constant = 0.0;
        let _ = cmode1;
        let ztest = zmode & 1 != 0;
        let key = PipeKey { blend, write_mask, depth_compare: ztest.then_some((zmode >> 1) & 7), depth_write: ztest && zmode & 0x10 != 0 };
        (key, blend_constant)
    }

    /// Start building `key`'s pipeline on a worker thread, unless it is built or on its way.
    fn start_pipeline(&mut self, key: PipeKey) {
        if self.pipelines.contains_key(&key) || self.building.contains_key(&key) {
            return;
        }
        let slot = Arc::new(PipeSlot::default());
        self.builder.push(key, slot.clone());
        self.building.insert(key, slot);
    }

    /// Whether `key`'s pipeline is built (starting it if not). With `sync_pipelines`, or with no
    /// workers to build it meanwhile (GL: a stand-in would be built on this thread too), it waits.
    fn pipeline_ready(&mut self, key: PipeKey) -> bool {
        if self.pipelines.contains_key(&key) {
            return true;
        }
        if self.sync_pipelines || self.builder.workers == 0 {
            self.wait_pipeline(key);
            return true;
        }
        self.start_pipeline(key);
        self.collect_pipeline(key, false)
    }

    /// Move a finished pipeline in from its slot, waiting for it if `wait`.
    fn collect_pipeline(&mut self, key: PipeKey, wait: bool) -> bool {
        let Some(slot) = self.building.get(&key).cloned() else { return self.pipelines.contains_key(&key) };
        let t = std::time::Instant::now();
        let mut done = slot.done.lock().unwrap();
        while wait && done.is_none() {
            done = slot.ready.wait(done).unwrap();
        }
        let Some((p, took)) = done.take() else { return false };
        drop(done);
        self.building.remove(&key);
        self.pipelines.insert(key, p);
        self.pipeline_cache_dirty = true;
        let mut times = self.times.lock().unwrap();
        times.pipelines += took;
        times.pipeline_count += 1;
        if wait {
            times.pipeline_waits += t.elapsed();
        }
        true
    }

    /// `key`'s pipeline, built now if it must be.
    fn wait_pipeline(&mut self, key: PipeKey) {
        if self.pipelines.contains_key(&key) {
            return;
        }
        self.start_pipeline(key);
        let t = std::time::Instant::now();
        self.builder.take_over(key);
        self.times.lock().unwrap().pipeline_waits += t.elapsed();
        self.collect_pipeline(key, true);
    }

    /// Upload the batch and record it (and `then`, a copy, after it) in one submission.
    fn flush(&mut self, then: Option<&dyn Fn(&GpuRenderer, &mut wgpu::CommandEncoder)>) {
        timed!(self.flush, self.flush_untimed(then))
    }

    fn flush_untimed(&mut self, then: Option<&dyn Fn(&GpuRenderer, &mut wgpu::CommandEncoder)>) {
        let dev = self.gpu.device.clone();
        let queue = self.gpu.queue.clone();
        let plane_bytes = self.plane_cap as u64 * TRI_PLANE_BYTES;
        let grow = |buf: &mut Option<wgpu::Buffer>, need: u64, most: u64, usage: wgpu::BufferUsages, label: &str| {
            if buf.as_ref().is_none_or(|b| b.size() < need) {
                *buf = Some(dev.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size: buffer_size(need, most),
                    usage: usage | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
            }
        };
        if !self.cmds.is_empty() {
            let vbytes: Vec<u8> = self.verts.iter().flat_map(|w| w.to_le_bytes()).collect();
            let pbytes: Vec<u8> = self.planes.iter().flat_map(|f| f.to_le_bytes()).collect();
            // Room for one more block past the last offset, as the binding size demands.
            self.uniforms.resize(self.uniforms.len() + DRAW_BYTES as usize, 0);
            grow(&mut self.vbuf, vbytes.len() as u64, u64::MAX, wgpu::BufferUsages::VERTEX, "vertices");
            grow(&mut self.ubuf, self.uniforms.len() as u64, u64::MAX, wgpu::BufferUsages::UNIFORM, "uniforms");
            // Bound whole, so never past the binding limit (`plane_pieces` keeps the planes within).
            grow(&mut self.pbuf, pbytes.len().max(16) as u64, plane_bytes.max(16), wgpu::BufferUsages::STORAGE, "planes");
            {
                let mut t = self.times.lock().unwrap();
                t.planes_peak = t.planes_peak.max(self.pbuf.as_ref().unwrap().size());
            }
            if !vbytes.is_empty() {
                queue.write_buffer(self.vbuf.as_ref().unwrap(), 0, &vbytes);
                queue.write_buffer(self.pbuf.as_ref().unwrap(), 0, &pbytes);
            }
            queue.write_buffer(self.ubuf.as_ref().unwrap(), 0, &self.uniforms);
        }
        let keys: Vec<PipeKey> = self.cmds.iter().filter_map(|c| if let Cmd::Draw { key, .. } = c { Some(*key) } else { None }).collect();
        for k in keys {
            self.wait_pipeline(k);
        }
        let sets: Vec<[u32; 8]> =
            self.cmds.iter().filter_map(|c| if let Cmd::Draw { textures, .. } = c { Some(*textures) } else { None }).collect();
        for ids in sets {
            if !self.tex_groups.contains_key(&ids) {
                let mut entries: Vec<wgpu::BindGroupEntry> = ids
                    .iter()
                    .enumerate()
                    .map(|(i, id)| wgpu::BindGroupEntry {
                        binding: i as u32,
                        resource: wgpu::BindingResource::TextureView(&self.textures[id].view),
                    })
                    .collect();
                entries.push(wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(&self.dst_view) });
                let g = dev.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("textures"),
                    layout: &self.tex_layout,
                    entries: &entries,
                });
                self.tex_groups.insert(ids, g);
            }
        }
        // Diagnostics (MANGO_GPU_TIMESTAMPS): a query pair around each render pass.
        let ts = self.timestamps().then(|| self.render_passes()).filter(|&n| n > 0).map(|n| {
            (dev.create_query_set(&wgpu::QuerySetDescriptor { label: Some("render passes"), ty: wgpu::QueryType::Timestamp, count: 2 * n }), n)
        });
        let mut qi = 0u32;
        let mut enc = dev.create_command_encoder(&Default::default());
        if !self.cmds.is_empty() {
            let ubuf = self.ubuf.as_ref().unwrap();
            let binding = |size: u64| {
                wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: ubuf, offset: 0, size: wgpu::BufferSize::new(size) })
            };
            let draw_bg = dev.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("draw uniforms"),
                layout: &self.uniform_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: binding(DRAW_BYTES) },
                    wgpu::BindGroupEntry { binding: 1, resource: self.pbuf.as_ref().unwrap().as_entire_binding() },
                ],
            });
            let clear_bg = dev.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("clear uniforms"),
                layout: &self.clear_layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: binding(CLEAR_BYTES) }],
            });
            let groups = &self.tex_groups;
            let s = self.scale;
            let mut at = 0;
            while at < self.cmds.len() {
                if let Cmd::Snapshot { rect } = self.cmds[at] {
                    let origin = wgpu::Origin3d { x: rect[0] * s, y: rect[1] * s, z: 0 };
                    enc.copy_texture_to_texture(
                        wgpu::TexelCopyTextureInfo { texture: &self.efb, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
                        wgpu::TexelCopyTextureInfo { texture: &self.dst, mip_level: 0, origin, aspect: wgpu::TextureAspect::All },
                        wgpu::Extent3d {
                            width: (rect[2] - rect[0] + 1) * s,
                            height: (rect[3] - rect[1] + 1) * s,
                            depth_or_array_layers: 1,
                        },
                    );
                    at += 1;
                    continue;
                }
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("efb"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.efb_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &self.depth_view,
                        depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: ts.as_ref().map(|(q, _)| wgpu::RenderPassTimestampWrites {
                        query_set: q,
                        beginning_of_pass_write_index: Some(qi),
                        end_of_pass_write_index: Some(qi + 1),
                    }),
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                qi += 2;
                if let Some(v) = self.vbuf.as_ref() {
                    pass.set_vertex_buffer(0, v.slice(..));
                }
                while at < self.cmds.len() {
                    match &self.cmds[at] {
                        Cmd::Snapshot { .. } => break,
                        Cmd::Draw { key, first, count, uniform, scissor, blend_constant, textures } => {
                            pass.set_pipeline(&self.pipelines[key]);
                            pass.set_bind_group(0, &draw_bg, &[*uniform]);
                            pass.set_bind_group(1, &groups[textures], &[]);
                            pass.set_scissor_rect(
                                scissor[0] * s,
                                scissor[1] * s,
                                (scissor[2] - scissor[0] + 1) * s,
                                (scissor[3] - scissor[1] + 1) * s,
                            );
                            pass.set_blend_constant(wgpu::Color {
                                r: *blend_constant,
                                g: *blend_constant,
                                b: *blend_constant,
                                a: *blend_constant,
                            });
                            pass.draw(*first..*first + *count, 0..1);
                        }
                        Cmd::Clear { uniform, scissor } => {
                            pass.set_pipeline(&self.clear_pipeline);
                            pass.set_bind_group(0, &clear_bg, &[*uniform]);
                            pass.set_scissor_rect(
                                scissor[0] * s,
                                scissor[1] * s,
                                (scissor[2] - scissor[0] + 1) * s,
                                (scissor[3] - scissor[1] + 1) * s,
                            );
                            pass.draw(0..3, 0..1);
                        }
                    }
                    at += 1;
                }
            }
        }
        if let Some(f) = then {
            f(self, &mut enc);
        }
        {
            let mut t = self.times.lock().unwrap();
            for c in &self.cmds {
                match c {
                    Cmd::Snapshot { .. } => t.snapshots += 1,
                    _ => t.draw_calls += 1,
                }
            }
            t.passes += self.render_passes() as u64;
        }
        let ts_read = ts.as_ref().map(|(q, n)| {
            let bytes = 2 * *n as u64 * 8;
            let buffer = |usage| dev.create_buffer(&wgpu::BufferDescriptor { label: Some("render pass times"), size: bytes, usage, mapped_at_creation: false });
            let resolved = buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC);
            let read = buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
            enc.resolve_query_set(q, 0..2 * n, &resolved, 0);
            enc.copy_buffer_to_buffer(&resolved, 0, &read, 0, bytes);
            read
        });
        timed!(self.submit, queue.submit([enc.finish()]));
        if let Some(read) = ts_read {
            self.add_render_times(&read);
        }
        self.verts.clear();
        self.planes.clear();
        self.uniforms.clear();
        self.cmds.clear();
        self.segment = None;
        self.hash_memo.clear();
        self.flushes += 1;
        self.evict();
    }

    /// An EFB-to-XFB copy into the pool (mango-sw's display copy).
    fn xfb_copy(&mut self, state: &GxState, ram: &[u8]) {
        // Its 1x words go to RAM as a pending copy, unless mango-sw writes RAM (the tee).
        let to_ram = self.writes_ram;
        let cmd = state.bp[0x52];
        let (sx, sy) = (state.bp[0x49] & 0x3FF, (state.bp[0x49] >> 10) & 0x3FF);
        let (w, h) = ((state.bp[0x4A] & 0x3FF) + 1, ((state.bp[0x4A] >> 10) & 0x3FF) + 1);
        let dest = ((state.bp[0x4B] & 0x00FF_FFFF) << 5) & 0x01FF_FFFF;
        let stride = (state.bp[0x4D] & 0x3FF) * 32;
        let scale = if cmd & (1 << 10) != 0 { (state.bp[0x4E] & 0x1FF).max(1) as f32 } else { 256.0 };
        let out_h = ((h as f32) * 256.0 / scale) as u32;
        let pair_w = w & !1;
        if pair_w == 0 || out_h == 0 {
            return;
        }
        let gamma = (cmd >> 7) & 3;
        let (f0, f1) = (state.bp[0x53], state.bp[0x54]);
        let c = |v: u32, k: u32| (v >> (6 * k)) & 0x3F;
        let weights = [c(f0, 0) + c(f0, 1), c(f0, 2) + c(f0, 3) + c(f1, 0), c(f1, 1) + c(f1, 2)];
        let mut k = vec![0u32; 16 + 256];
        k[0..4].copy_from_slice(&[sx, sy, pair_w, out_h]);
        k[4..8].copy_from_slice(&[cmd & 1, (cmd >> 1) & 1, (state.bp[0x43] & 7 == 3) as u32, h]);
        k[8..12].copy_from_slice(&[weights[0], weights[1], weights[2], (gamma != 0) as u32]);
        k[12] = (scale / 256.0).to_bits();
        k[13] = (self.scale as f32).to_bits();
        let g = if gamma == 1 { 1.7f32 } else { 2.2 };
        for v in 0..256u32 {
            // mango-sw's gamma, the same expression.
            k[16 + v as usize] = if gamma != 0 { (255.0 * (v as f32 / 255.0).powf(1.0 / g) + 0.5) as u8 as u32 } else { v };
        }
        let dev = self.gpu.device.clone();
        let texture = dev.create_texture(&wgpu::TextureDescriptor {
            label: Some("xfb"),
            size: wgpu::Extent3d { width: pair_w * self.scale, height: out_h * self.scale, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: COLOR_FORMAT,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let kbuf = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("copy params"),
            size: (k.len() * 4) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.gpu.queue.write_buffer(&kbuf, 0, &words(&k));
        let out_view = texture.create_view(&Default::default());
        let pairs = pair_w / 2;
        let bytes = if to_ram { (pairs * out_h * 4) as u64 } else { 4 };
        let staged = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("xfb staged"),
            size: bytes,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let back = to_ram.then(|| {
            dev.create_buffer(&wgpu::BufferDescriptor {
                label: Some("xfb readback"),
                size: bytes,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let bg = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("copy"),
            layout: &self.copy_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: kbuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&self.efb_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&self.depth_view) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&out_view) },
                wgpu::BindGroupEntry { binding: 4, resource: staged.as_entire_binding() },
            ],
        });
        let groups = (pair_w * self.scale / 2).div_ceil(8);
        let rows = (out_h * self.scale).div_ceil(8);
        self.flush(Some(&|r: &GpuRenderer, enc: &mut wgpu::CommandEncoder| {
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_bind_group(0, &bg, &[]);
                pass.set_pipeline(&r.copy_pipeline);
                pass.dispatch_workgroups(groups, rows, 1);
                if back.is_some() {
                    pass.set_pipeline(&r.xfb_stage_pipeline);
                    pass.dispatch_workgroups(pairs.div_ceil(8), out_h.div_ceil(8), 1);
                }
            }
            if let Some(b) = &back {
                enc.copy_buffer_to_buffer(&staged, 0, b, 0, bytes);
            }
        }));
        if let Some(back) = back {
            let done = if self.hold_copy_bytes { MapFlag::failed() } else { self.map_flag(&back) };
            self.pending.push_back(PendingCopy { copy: Target::Xfb { dest, stride, pairs, height: out_h }, id: 0, back, done });
            self.times.lock().unwrap().copies_recorded += 1;
        }
        let entry = XfbEntry {
            dest,
            stride,
            width: pair_w,
            height: out_h,
            texture,
            back: Arc::default(),
            ram_hash: ram_hash(ram, dest, out_h * stride),
        };
        // A copy to the same place replaces the old one; overlapping ones are dropped.
        let end = dest + out_h * stride;
        self.xfb.retain(|e| e.dest + e.height * e.stride <= dest || e.dest >= end);
        self.xfb.push(entry);
    }

    /// copy_tex.wgsl's parameters for this copy.
    fn tex_copy_params(&self, state: &GxState, copy: &mango_sw::TexCopy) -> Vec<u32> {
        let cmd = state.bp[0x52];
        let (sx, sy) = (state.bp[0x49] & 0x3FF, (state.bp[0x49] >> 10) & 0x3FF);
        let (w, h) = ((state.bp[0x4A] & 0x3FF) + 1, ((state.bp[0x4A] >> 10) & 0x3FF) + 1);
        let gamma = (cmd >> 7) & 3;
        let (f0, f1) = (state.bp[0x53], state.bp[0x54]);
        let c = |v: u32, k: u32| (v >> (6 * k)) & 0x3F;
        let mut k = vec![0u32; 16 + 256];
        k[0..4].copy_from_slice(&[sx, sy, w, h]);
        k[4..8].copy_from_slice(&[cmd & 1, (cmd >> 1) & 1, (state.bp[0x43] & 7 == 3) as u32, (gamma != 0) as u32]);
        k[8..12].copy_from_slice(&[c(f0, 0) + c(f0, 1), c(f0, 2) + c(f0, 3) + c(f1, 0), c(f1, 1) + c(f1, 2), self.scale]);
        k[12..16].copy_from_slice(&[copy.fmt, copy.mip as u32, copy.to_y as u32, copy.width]);
        let g = if gamma == 1 { 1.7f32 } else { 2.2 };
        for v in 0..256u32 {
            // mango-sw's gamma, the same expression.
            k[16 + v as usize] = if gamma != 0 { (255.0 * (v as f32 / 255.0).powf(1.0 / g) + 0.5) as u8 as u32 } else { v };
        }
        k
    }

    /// Record the copy on the GPU after the draws before it, and submit: its 1x texels (row-major,
    /// as they enter the format) on their way back into a mappable buffer (the flag says when
    /// they have arrived), and its texture at the render scale, as a draw reads it. None when it
    /// has no texels.
    fn record_copy(&mut self, state: &GxState, copy: &mango_sw::TexCopy) -> Option<(wgpu::Buffer, MapFlag, wgpu::TextureView)> {
        let n = (copy.width * copy.height) as u64;
        if n == 0 {
            return None;
        }
        let k = self.tex_copy_params(state, copy);
        let dev = self.gpu.device.clone();
        let kbuf = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("copy_tex params"),
            size: (k.len() * 4) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.gpu.queue.write_buffer(&kbuf, 0, &words(&k));
        let staged = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("copy_tex staged"),
            size: n * 4,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let back = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("copy_tex readback"),
            size: n * 4,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let s = self.scale;
        let texture = dev.create_texture(&wgpu::TextureDescriptor {
            label: Some("efb copy"),
            size: wgpu::Extent3d { width: copy.width * s, height: copy.height * s, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: COLOR_FORMAT,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let out_view = texture.create_view(&Default::default());
        let bg = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("copy_tex"),
            layout: &self.tex_copy_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: kbuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&self.efb_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&self.depth_view) },
                wgpu::BindGroupEntry { binding: 3, resource: staged.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&out_view) },
            ],
        });
        let (gx, gy) = (copy.width.div_ceil(8), copy.height.div_ceil(8));
        self.flush(Some(&|r: &GpuRenderer, enc: &mut wgpu::CommandEncoder| {
            {
                let mut pass = enc.begin_compute_pass(&Default::default());
                pass.set_bind_group(0, &bg, &[]);
                pass.set_pipeline(&r.stage_pipeline);
                pass.dispatch_workgroups(gx, gy, 1);
                pass.set_pipeline(&r.expand_pipeline);
                pass.dispatch_workgroups((copy.width * s).div_ceil(8), (copy.height * s).div_ceil(8), 1);
            }
            enc.copy_buffer_to_buffer(&staged, 0, &back, 0, n * 4);
        }));
        let done = if self.hold_copy_bytes { MapFlag::failed() } else { self.map_flag(&back) };
        Some((back, done, out_view))
    }

    /// A recorded copy's texels, waiting for its map's callback if `wait` (`wait_maps`). None if
    /// they have not arrived (or never will).
    fn copy_texels(&self, back: &wgpu::Buffer, done: &MapFlag, wait: bool) -> Option<Vec<[u8; 4]>> {
        if wait {
            self.wait_maps(&[done]);
        }
        if done.mapped() != Some(true) {
            return None;
        }
        let mapped = back.slice(..).get_mapped_range().ok()?;
        let texels = mapped.chunks_exact(4).map(|b| [b[0], b[1], b[2], b[3]]).collect();
        drop(mapped);
        back.unmap();
        Some(texels)
    }

    /// Write the oldest pending copy into RAM (waiting for it if `wait`), and keep its texture in
    /// the cache under the bytes it wrote. One whose texels cannot come (the device is lost) is
    /// dropped and logged; RAM keeps what it held. Returns false if it was not ready and not
    /// waited for.
    fn land_front(&mut self, ram: &mut [u8], wait: bool) -> bool {
        let t = std::time::Instant::now();
        let r = self.land_front_untimed(ram, wait);
        let mut times = self.times.lock().unwrap();
        times.landing += t.elapsed();
        if r && wait {
            times.copies_forced += 1;
        }
        r
    }

    fn land_front_untimed(&mut self, ram: &mut [u8], wait: bool) -> bool {
        let Some(front) = self.pending.front() else { return true };
        let texels = self.copy_texels(&front.back, &front.done, wait);
        if texels.is_none() && !wait && self.lost().is_none() {
            return false;
        }
        let p = self.pending.pop_front().unwrap();
        self.times.lock().unwrap().copies_landed += 1;
        match texels {
            Some(t) => {
                p.copy.store(ram, &t);
                // Hashes taken before these bytes are stale.
                self.hash_memo.clear();
                match &p.copy {
                    Target::Tex(c) => self.enter_copy(ram, c, p.id),
                    // The pool's entry for these lines now matches RAM: what it hashed then
                    // was RAM before the copy reached it.
                    Target::Xfb { dest, .. } => {
                        for e in self.xfb.iter_mut().filter(|e| e.dest == *dest) {
                            e.ram_hash = ram_hash(ram, e.dest, e.height * e.stride);
                        }
                    }
                }
            }
            None => {
                let (a, n) = p.copy.span();
                eprintln!("mango-gpu: device lost, the EFB copy to {a:08x} ({n} bytes) is dropped");
                self.dropped.lock().unwrap().push((a, n));
                if let Target::Tex(_) = p.copy {
                    self.textures.remove(&p.id);
                }
            }
        }
        true
    }

    /// Land every pending copy up to the newest one overlapping `range` (oldest first, so an
    /// older copy never lands over a newer one), waiting as needed.
    fn land_range(&mut self, ram: &mut [u8], range: (u32, u32)) {
        if let Some(last) = self.pending.iter().rposition(|p| overlaps(p.copy.span(), range)) {
            for _ in 0..=last {
                self.land_front(ram, true);
            }
        }
    }

    /// RAM the renderer is about to read itself, hashed: pending copies there land first, so no
    /// read of RAM in mango-gpu can see it before they do.
    fn hash_ram(&mut self, ram: &mut [u8], from: usize, len: usize) -> u64 {
        if !self.pending.is_empty() {
            self.land_range(ram, (from as u32, len as u32));
        }
        *self.hash_memo.entry((from, len)).or_insert_with(|| ram_hash(ram, from as u32, len as u32))
    }

    /// `copy_check`: mango-sw's copy of the same EFB (read back) into a scratch RAM, against
    /// what `texels` store.
    fn check_copy(&mut self, state: &GxState, ram: &[u8], copy: &mango_sw::TexCopy, texels: &[[u8; 4]]) {
        let (mut color, mut depth) = self.read_efb(state);
        let mut theirs = ram.to_vec();
        let mut st = state.clone();
        st.bp[0x52] &= !(1 << 11);
        mango_sw::efb_copy(&st, &mut theirs, &mut color, &mut depth);
        let mut ours = ram.to_vec();
        copy.store(&mut ours, texels);
        let (a, n) = copy.span();
        let r = a as usize..(a as usize + n as usize).min(ram.len());
        let mut c = self.copy_check.lock().unwrap();
        c.checked += 1;
        if ours[r.clone()] != theirs[r] && c.mismatch.is_none() {
            c.mismatch = Some((copy.dest, copy.fmt));
        }
    }

    /// `copy_check`, at 1x: the copy's texture against mango-sw's decode of the bytes it stored.
    fn check_expanded(&mut self, ram: &[u8], copy: &mango_sw::TexCopy, view: &wgpu::TextureView) {
        if self.scale != 1 || !texture_reads_copy(copy) {
            return;
        }
        let map = TexMap {
            fmt: copy_texture_format(copy.fmt),
            width: copy.width,
            height: copy.height,
            base: copy.dest as usize,
            wrap_s: 0,
            wrap_t: 0,
            mag_linear: false,
            min_filter: 0,
            lod_bias: 0.0,
            min_lod: 0.0,
            max_lod: 0.0,
            tlut_fmt: 0,
            tlut_at: 0,
        };
        let want = map.decode_level(ram, &self.shadow.tlut, 0);
        let got = self.read_texture(view.texture(), wgpu::TextureAspect::All, copy.width, copy.height, 4).unwrap_or_else(|e| {
            eprintln!("mango-gpu: {e}; the check reads zeros");
            vec![0; (copy.width * copy.height * 4) as usize]
        });
        if let Some(i) = (0..want.len() / 4).find(|&i| want[4 * i..4 * i + 4] != got[4 * i..4 * i + 4]) {
            let mut c = self.copy_check.lock().unwrap();
            if c.expanded_mismatch.is_none() {
                c.expanded_mismatch = Some(format!(
                    "copy to {:08x} fmt {} {}x{} mip {} y {}: texel {} is {:?}, the decode {:?}",
                    copy.dest,
                    copy.fmt,
                    copy.width,
                    copy.height,
                    copy.mip,
                    copy.to_y,
                    i,
                    &got[4 * i..4 * i + 4],
                    &want[4 * i..4 * i + 4]
                ));
            }
        }
    }

    /// Start mapping `buf` (held per `map_delay`).
    fn map_flag(&self, buf: &wgpu::Buffer) -> MapFlag {
        let hold = match self.map_delay {
            None => 0,
            Some(seed) => {
                let mut x = self.delay_rng.load(Ordering::Relaxed);
                if x == 0 {
                    x = seed | 1;
                }
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.delay_rng.store(x, Ordering::Relaxed);
                (x % 9) as u32
            }
        };
        MapFlag::map(buf, hold)
    }

    /// Wait until each of `flags` has reported (mapped or failed): a blocking poll, then polls
    /// a millisecond apart for up to two seconds, since a callback may come after the queue's
    /// work is done. True when all mapped; a failure, a lost device or a callback that never
    /// comes gives false.
    fn wait_maps(&self, flags: &[&MapFlag]) -> bool {
        let dev = &self.gpu.device;
        let mut first = true;
        wait_until(
            MAP_WAIT,
            || flags.iter().all(|f| f.mapped().is_some()) || self.lost().is_some(),
            || {
                // A poll's own result says nothing: PowerVR's returns Timeout at once.
                let _ = dev.poll(if std::mem::take(&mut first) { wgpu::PollType::wait_indefinitely() } else { wgpu::PollType::Poll });
            },
        );
        flags.iter().all(|f| f.mapped() == Some(true))
    }

    /// Map `bufs` for reading and wait for them (`wait_maps`); true when all mapped.
    fn map_all(&self, bufs: &[&wgpu::Buffer]) -> bool {
        let flags: Vec<MapFlag> = bufs.iter().map(|b| if self.fail_maps { MapFlag::failed() } else { self.map_flag(b) }).collect();
        self.wait_maps(&flags.iter().collect::<Vec<_>>())
    }

    /// A texture's level 0 read back (synchronously), `bpp` bytes a texel, rows packed; an error
    /// if the map failed (`map_all`).
    fn read_texture(&self, texture: &wgpu::Texture, aspect: wgpu::TextureAspect, w: u32, h: u32, bpp: u32) -> Result<Vec<u8>, String> {
        let row = align((w * bpp) as u64, wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as u64);
        let dev = &self.gpu.device;
        let buf = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: row * h as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut enc = dev.create_command_encoder(&Default::default());
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row as u32), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.gpu.queue.submit([enc.finish()]);
        let failed = || format!("a {w}x{h} texture's readback did not map");
        if !self.map_all(&[&buf]) {
            return Err(failed());
        }
        let mapped = buf.slice(..).get_mapped_range().map_err(|_| failed())?;
        let mut px = Vec::with_capacity((w * h * bpp) as usize);
        for y in 0..h as usize {
            px.extend_from_slice(&mapped[y * row as usize..y * row as usize + (w * bpp) as usize]);
        }
        drop(mapped);
        buf.unmap();
        Ok(px)
    }

    /// Rows `y0..y1` (at the render scale) of the EFB's color and, when asked, all of its depth
    /// (wgpu copies a depth texture only whole), read back in one submission: tightly packed, 4
    /// bytes a pixel; an error if a map failed (`map_all`).
    fn read_efb_rows(&self, y0: u32, y1: u32, with_depth: bool) -> Result<(Vec<u8>, Vec<u8>), String> {
        let w = EFB_WIDTH as u32 * self.scale;
        let row = align(w as u64 * 4, wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as u64);
        let dev = &self.gpu.device;
        let planes: Vec<(&wgpu::Texture, wgpu::TextureAspect)> = [(&self.efb, wgpu::TextureAspect::All)]
            .into_iter()
            .chain(with_depth.then_some((&self.efb_depth, wgpu::TextureAspect::DepthOnly)))
            .collect();
        let mut enc = dev.create_command_encoder(&Default::default());
        let bufs: Vec<wgpu::Buffer> = planes
            .iter()
            .map(|&(texture, aspect)| {
                let (y0, h) = if aspect == wgpu::TextureAspect::DepthOnly { (0, EFB_HEIGHT as u32 * self.scale) } else { (y0, y1 - y0) };
                let buf = dev.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("efb readback"),
                    size: row * h as u64,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                enc.copy_texture_to_buffer(
                    wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d { x: 0, y: y0, z: 0 }, aspect },
                    wgpu::TexelCopyBufferInfo {
                        buffer: &buf,
                        layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row as u32), rows_per_image: Some(h) },
                    },
                    wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                );
                buf
            })
            .collect();
        self.gpu.queue.submit([enc.finish()]);
        let failed = || "the EFB's readback did not map".to_string();
        if !self.map_all(&bufs.iter().collect::<Vec<_>>()) {
            return Err(failed());
        }
        let mut out = Vec::new();
        for b in &bufs {
            let h = (b.size() / row) as usize;
            let mapped = b.slice(..).get_mapped_range().map_err(|_| failed())?;
            let mut px = Vec::with_capacity(w as usize * h * 4);
            for y in 0..h {
                px.extend_from_slice(&mapped[y * row as usize..y * row as usize + (w * 4) as usize]);
            }
            drop(mapped);
            b.unmap();
            out.push(px);
        }
        let mut out = out.into_iter();
        Ok((out.next().unwrap(), out.next().unwrap_or_default()))
    }

    /// Start an XFB entry's readback (once): a copy to a staging buffer and an async map.
    fn start_readback(&self, i: usize) {
        let e = &self.xfb[i];
        let mut back = e.back.lock().unwrap();
        if !matches!(*back, Readback::Idle) {
            return;
        }
        let (w, h) = (e.width * self.scale, e.height * self.scale);
        let row = align(w as u64 * 4, wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as u64);
        let dev = &self.gpu.device;
        let buf = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("xfb readback"),
            size: row * h as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut enc = dev.create_command_encoder(&Default::default());
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &e.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row as u32), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.gpu.queue.submit([enc.finish()]);
        let done = self.map_flag(&buf);
        *back = Readback::Flight(buf, row, w, h, done);
    }

    /// Whether a readback is done, collecting its pixels if it just finished.
    fn readback_done(back: &Mutex<Readback>) -> bool {
        let mut b = back.lock().unwrap();
        let px = match &*b {
            Readback::Done(_) => return true,
            Readback::Idle => return false,
            Readback::Flight(buf, row, w, h, done) => {
                let mapped = match done.mapped() {
                    None => return false,
                    Some(true) => buf.slice(..).get_mapped_range().ok(),
                    Some(false) => None,
                };
                let Some(mapped) = mapped else {
                    // A failed map (a lost device): the picture is black, as a lost device's are.
                    eprintln!("mango-gpu: an XFB readback failed to map; the picture is black");
                    *b = Readback::Done(vec![0; (w * h * 4) as usize]);
                    return true;
                };
                let mut px = Vec::with_capacity((w * h * 4) as usize);
                for y in 0..*h as usize {
                    px.extend_from_slice(&mapped[y * *row as usize..y * *row as usize + (w * 4) as usize]);
                }
                drop(mapped);
                buf.unmap();
                px
            }
        };
        *b = Readback::Done(px);
        true
    }

    /// Assemble a job whose entries are all back: the pool's rows (s each) and the RAM lines'
    /// scan-out (each pixel s x s).
    fn assemble(&self, job: &FrameJob) -> (u32, u32, Vec<u8>) {
        let s = self.scale;
        let (ow, oh) = (job.width * s, job.height * s);
        let mut out = vec![0u8; (ow * oh * 4) as usize];
        for p in out.chunks_exact_mut(4) {
            p[3] = 0xFF;
        }
        for (y, src) in job.lines.iter().enumerate() {
            let y = y as u32;
            match src {
                LineSource::Pool(back, row, ew1) => {
                    let b = back.lock().unwrap();
                    let Readback::Done(px) = &*b else { continue };
                    let (ew, n) = (ew1 * s, (job.width.min(*ew1) * s) as usize * 4);
                    for j in 0..s {
                        let src = &px[((row * s + j) * ew * 4) as usize..][..n];
                        let o = ((y * s + j) * ow * 4) as usize;
                        out[o..o + n].copy_from_slice(src);
                    }
                }
                LineSource::Ram(bytes) => {
                    for x in (0..job.width).step_by(2) {
                        let a = (x * 2) as usize;
                        if a + 4 > bytes.len() {
                            continue;
                        }
                        let (y1, cb, y2, cr) = (bytes[a], bytes[a + 1], bytes[a + 2], bytes[a + 3]);
                        for (k, yv) in [(0, y1), (1, y2)] {
                            let rgb = mango_core::vi::ycbcr_to_rgb(yv, cb, cr);
                            for j in 0..s {
                                for i in 0..s {
                                    let o = (((y * s + j) * ow + (x + k) * s + i) * 4) as usize;
                                    out[o..o + 3].copy_from_slice(&rgb);
                                }
                            }
                        }
                    }
                }
            }
        }
        (ow, oh, out)
    }

    /// The EFB read back at 1x as mango-sw holds it: RGBA8 and 24-bit z.
    /// The EFB at 1x as mango-sw holds it, for an EFB-to-texture copy: only the lines the copy
    /// can read (its source rectangle and the vertical filter's line on each side; the rest stay
    /// zero), and depth only when the copy reads z. At a render scale each EFB pixel is the
    /// rounded mean of its s x s samples (z: the top-left one), so RAM looks the same at every
    /// scale.
    /// A failed readback reads as zeros, logged, as a lost device's reads do.
    fn read_efb(&self, state: &GxState) -> (Vec<[u8; 4]>, Vec<u32>) {
        let (sy, h) = ((state.bp[0x49] >> 10) & 0x3FF, ((state.bp[0x4A] >> 10) & 0x3FF) + 1);
        let (ly0, ly1) = (sy.saturating_sub(2).min(EFB_HEIGHT as u32 - 1), (sy + h + 2).min(EFB_HEIGHT as u32));
        let with_depth = state.bp[0x43] & 7 == 3;
        self.efb_at_1x(ly0, ly1, with_depth).unwrap_or_else(|e| {
            eprintln!("mango-gpu: {e}; the EFB reads as zeros");
            (vec![[0; 4]; EFB_WIDTH * EFB_HEIGHT], vec![0; if with_depth { EFB_WIDTH * EFB_HEIGHT } else { 0 }])
        })
    }

    /// EFB lines `ly0..ly1` (at 1x) as mango-sw holds them, the rest zero, depth when asked
    /// (`read_efb`'s averaging at a render scale).
    fn efb_at_1x(&self, ly0: u32, ly1: u32, with_depth: bool) -> Result<(Vec<[u8; 4]>, Vec<u32>), String> {
        let s = self.scale as usize;
        let w = EFB_WIDTH * s;
        let (c, z) = self.read_efb_rows(ly0 * s as u32, ly1 * s as u32, with_depth)?;
        let mut color = vec![[0u8; 4]; EFB_WIDTH * EFB_HEIGHT];
        let mut depth = vec![0u32; if with_depth { EFB_WIDTH * EFB_HEIGHT } else { 0 }];
        for y in ly0 as usize..ly1 as usize {
            let by = (y - ly0 as usize) * s;
            for x in 0..EFB_WIDTH {
                let px = &mut color[y * EFB_WIDTH + x];
                if s == 1 {
                    let o = (by * w + x) * 4;
                    px.copy_from_slice(&c[o..o + 4]);
                } else {
                    let mut acc = [0u32; 4];
                    for dy in 0..s {
                        for dx in 0..s {
                            let o = ((by + dy) * w + x * s + dx) * 4;
                            for i in 0..4 {
                                acc[i] += c[o + i] as u32;
                            }
                        }
                    }
                    let n = (s * s) as u32;
                    *px = acc.map(|v| ((v + n / 2) / n) as u8);
                }
                if with_depth {
                    let o = (y * s * w + x * s) * 4;
                    let d = f32::from_le_bytes([z[o], z[o + 1], z[o + 2], z[o + 3]]);
                    depth[y * EFB_WIDTH + x] = (d * 16_777_216.0).round() as u32;
                }
            }
        }
        Ok((color, depth))
    }
}

impl GpuRenderer {
    /// The renderer's part of a save state (mango-core gx::rstate): the EFB at 1x, the side
    /// state, and the XFB pool's pictures at the render scale. Everything recorded is submitted
    /// and read back first. A readback that fails is an error (no state with zeroed pictures).
    fn gpu_save_state(&mut self) -> Result<Vec<u8>, String> {
        use mango_core::gx::rstate::{RendererState, XfbImage};
        self.flush(None);
        let (color, depth) = self.efb_at_1x(0, EFB_HEIGHT as u32, true)?;
        let s = self.scale;
        let xfb = self
            .xfb
            .iter()
            .map(|e| {
                Ok(XfbImage {
                    dest: e.dest,
                    stride: e.stride,
                    width: e.width,
                    height: e.height,
                    scale: s,
                    rgba: self.read_texture(&e.texture, wgpu::TextureAspect::All, e.width * s, e.height * s, 4)?,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(RendererState {
            width: EFB_WIDTH as u32,
            height: EFB_HEIGHT as u32,
            color,
            depth,
            tlut: self.shadow.tlut.clone(),
            tev_regs: self.shadow.tev_regs,
            konst: self.shadow.konst,
            xfb,
        }
        .to_bytes())
    }

    /// Whether the renderer is suspended (`Renderer::suspend`): no call touches the device
    /// until the GP next runs.
    pub fn is_suspended(&self) -> bool {
        self.suspended.is_some()
    }

    /// The GP runs again after `suspend`: the device takes a state loaded meanwhile (its upload
    /// was deferred); otherwise the device still holds what it had. A load the device cannot
    /// take is reported and leaves the device's own state.
    fn wake(&mut self, ram: &[u8]) {
        let Some(state) = self.suspended.take() else { return };
        if std::mem::take(&mut self.reload)
            && let Err(e) = self.gpu_load_state(&state, ram)
        {
            eprintln!("mango-gpu: the state loaded while suspended did not reach the device: {e}");
        }
    }

    /// `gpu_save_state`'s bytes back: the EFB drawn from them at the render scale, the side
    /// state, and the XFB pool rebuilt from the pictures (resampled to this scale), each entry
    /// checked against the loaded RAM as a copy is. Nothing recorded before survives.
    fn gpu_load_state(&mut self, data: &[u8], ram: &[u8]) -> Result<(), String> {
        use mango_core::gx::rstate::RendererState;
        let st = if data.is_empty() {
            RendererState {
                width: EFB_WIDTH as u32,
                height: EFB_HEIGHT as u32,
                color: vec![[0; 4]; EFB_WIDTH * EFB_HEIGHT],
                depth: vec![0x00FF_FFFF; EFB_WIDTH * EFB_HEIGHT],
                tlut: Shadow::default().tlut,
                ..Default::default()
            }
        } else {
            RendererState::from_bytes(data, EFB_WIDTH as u32, EFB_HEIGHT as u32).map_err(|e| e.to_string())?
        };
        if st.tlut.len() != Shadow::default().tlut.len() {
            return Err("the TLUT is the wrong size".into());
        }
        // What was recorded belongs to the machine before the load.
        self.flush(None);
        self.pending.clear();
        self.jobs.clear();
        self.last_frame = None;
        self.hash_memo.clear();
        self.shadow = Shadow { tlut: st.tlut, tev_regs: st.tev_regs, konst: st.konst };
        self.restore_efb(&st.color, &st.depth);
        let s = self.scale;
        self.xfb.clear();
        for x in &st.xfb {
            let (w, h) = (x.width * s, x.height * s);
            let mut px = vec![0u8; (w * h * 4) as usize];
            for y in 0..h {
                for i in 0..w {
                    let (sx, sy) = (i * x.scale / s, y * x.scale / s);
                    let from = ((sy * x.width * x.scale + sx) * 4) as usize;
                    let to = ((y * w + i) * 4) as usize;
                    px[to..to + 4].copy_from_slice(&x.rgba[from..from + 4]);
                }
            }
            let texture = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("xfb"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: COLOR_FORMAT,
                usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            self.write_rgba(&texture, w, h, &px);
            let ram_hash = ram_hash(ram, x.dest, x.height * x.stride);
            self.xfb.push(XfbEntry {
                dest: x.dest,
                stride: x.stride,
                width: x.width,
                height: x.height,
                texture,
                back: Arc::default(),
                ram_hash,
            });
        }
        Ok(())
    }

    /// Four bytes a texel into `texture`, whole.
    fn write_rgba(&self, texture: &wgpu::Texture, w: u32, h: u32, px: &[u8]) {
        self.gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            px,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }

    /// The EFB from 1x color and depth: a pass over the whole EFB (restore.wgsl), since depth
    /// cannot be copied into a depth texture. Its pipeline is built on first use.
    fn restore_efb(&mut self, color: &[[u8; 4]], depth: &[u32]) {
        let dev = self.gpu.device.clone();
        if self.restore.is_none() {
            let module = dev.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("restore"),
                source: wgpu::ShaderSource::Wgsl(include_str!("restore.wgsl").into()),
            });
            let tex = |binding: u32, sample_type: wgpu::TextureSampleType| wgpu::BindGroupLayoutEntry {
                binding,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture { sample_type, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                count: None,
            };
            let layout = dev.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("restore"),
                entries: &[
                    tex(0, wgpu::TextureSampleType::Float { filterable: false }),
                    tex(1, wgpu::TextureSampleType::Uint),
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                ],
            });
            let pl = dev.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("restore"),
                bind_group_layouts: &[Some(&layout)],
                immediate_size: 0,
            });
            let pipeline = dev.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("restore"),
                layout: Some(&pl),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_restore"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::Always),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs_restore"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format: COLOR_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            });
            self.restore = Some((pipeline, layout));
        }
        let (w, h) = (EFB_WIDTH as u32, EFB_HEIGHT as u32);
        let make = |label, format| {
            dev.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let (ct, dt) = (make("restore color", COLOR_FORMAT), make("restore depth", wgpu::TextureFormat::R32Uint));
        let cbytes: Vec<u8> = color.iter().flatten().copied().collect();
        self.write_rgba(&ct, w, h, &cbytes);
        self.write_rgba(&dt, w, h, &words(depth));
        let kbuf = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some("restore params"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        self.gpu.queue.write_buffer(&kbuf, 0, &words(&[self.scale, 0, 0, 0]));
        let (pipeline, layout) = self.restore.as_ref().unwrap();
        let (cv, dv) = (ct.create_view(&Default::default()), dt.create_view(&Default::default()));
        let bg = dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("restore"),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&cv) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&dv) },
                wgpu::BindGroupEntry { binding: 2, resource: kbuf.as_entire_binding() },
            ],
        });
        let mut enc = dev.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("restore"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.efb_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.draw(0..3, 0..1);
        }
        self.gpu.queue.submit([enc.finish()]);
    }

    fn gpu_draw(&mut self, state: &GxState, ram: &mut [u8], prim: Primitive, vertices: &[Vertex]) {
        let mut tris = std::mem::take(&mut self.tris);
        geom::triangles_into(state, prim, vertices, &mut tris);
        if !tris.is_empty() {
            self.gpu_draw_triangles(state, ram, &tris);
        }
        self.tris = tris;
    }

    /// A draw's triangles, within the plane buffer's limit (`plane_pieces`).
    fn gpu_draw_triangles(&mut self, state: &GxState, ram: &mut [u8], tris: &[[geom::ScreenVertex; 3]]) {
        let (flush, pieces) = plane_pieces(self.planes.len() / (4 * PLANES), tris.len(), self.plane_cap);
        if flush {
            self.times.lock().unwrap().plane_splits += 1;
            self.flush(None);
        }
        for (i, r) in pieces.into_iter().enumerate() {
            if i > 0 {
                self.times.lock().unwrap().plane_splits += 1;
                self.flush(None);
            }
            self.gpu_draw_piece(state, ram, &tris[r]);
        }
    }

    fn gpu_draw_piece(&mut self, state: &GxState, ram: &mut [u8], tris: &[[geom::ScreenVertex; 3]]) {
        let (s0, s1) = (state.bp[0x20], state.bp[0x21]);
        let sc =
            [((s0 >> 12) & 0x7FF) as i32 - 342, (s0 & 0x7FF) as i32 - 342, ((s1 >> 12) & 0x7FF) as i32 - 342, (s1 & 0x7FF) as i32 - 342];
        let (x0, y0) = (sc[0].max(0), sc[1].max(0));
        let (x1, y1) = (sc[2].min(EFB_WIDTH as i32 - 1), sc[3].min(EFB_HEIGHT as i32 - 1));
        if x0 > x1 || y0 > y1 {
            return;
        }
        self.draws += 1;
        let first = (self.verts.len() / VERTEX_WORDS) as u32;
        for t in tris {
            let tri = (self.planes.len() / (4 * PLANES)) as u32;
            let (zp, ap) = geom::planes(t);
            for p in std::iter::once(&zp).chain(ap.iter()) {
                self.planes.extend_from_slice(&[p[0], p[1], p[2], 0.0]);
            }
            let tl = geom::top_left(t);
            let mask = (tl[0] as u32 | (tl[1] as u32) << 1 | (tl[2] as u32) << 2) as f32;
            self.planes.extend_from_slice(&[t[0].x, t[0].y, t[1].x, t[1].y, t[2].x, t[2].y, mask, 0.0]);
            // The pixel bounding box, as two triangles; the shader keeps what mango-sw covers.
            let (x0, x1) = (t.iter().map(|v| v.x).fold(f32::MAX, f32::min).floor(), t.iter().map(|v| v.x).fold(f32::MIN, f32::max).ceil());
            let (y0, y1) = (t.iter().map(|v| v.y).fold(f32::MAX, f32::min).floor(), t.iter().map(|v| v.y).fold(f32::MIN, f32::max).ceil());
            for (x, y) in [(x0, y0), (x1, y0), (x1, y1), (x0, y0), (x1, y1), (x0, y1)] {
                self.verts.extend_from_slice(&[x.to_bits(), y.to_bits(), tri]);
            }
        }
        let mut textures = [0u32; 8];
        let mut tops = [0u32; 8];
        let mut scales = [1u32; 8];
        let stages = (((state.bp[0x00] >> 10) & 15) + 1) as usize;
        for s in 0..stages {
            let tref = state.bp[0x28 + s / 2] >> (12 * (s & 1));
            let m = (tref & 7) as usize;
            if tref & 0x40 != 0 && textures[m] == 0 {
                (textures[m], tops[m], scales[m]) = self.texture(state, ram, m);
            }
        }
        let ind_stages = ((state.bp[0x00] >> 16) & 7) as usize;
        for i in 0..ind_stages.min(4) {
            let m = ((state.bp[0x27] >> (6 * i)) & 7) as usize;
            if textures[m] == 0 {
                (textures[m], tops[m], scales[m]) = self.texture(state, ram, m);
            }
        }
        let (key, blend_constant) = Self::pipe_key(state);
        let scissor = [x0 as u32, y0 as u32, x1 as u32, y1 as u32];
        let programmable = Self::needs_programmable(state);
        let split = self.early_z_split(state);
        let count = 6 * tris.len() as u32;
        let mut color_key = key;
        if split {
            // The depth pass: z as the draw asks, no alpha compare, no color. Then the color
            // pass where z now equals the pixel's (it passed and was written), z untouched.
            let uniform = self.draw_uniform(state, &tops, &scales, PE_SKIP_ALPHA_TEST);
            let depth_key = PipeKey { blend: None, write_mask: 0, ..key };
            self.segment = None;
            self.cmds.push(Cmd::Draw { key: depth_key, first, count, uniform, scissor, blend_constant, textures });
            color_key = PipeKey { depth_compare: Some(2), depth_write: false, ..key };
        }
        // Its fixed-function pipeline still building: the programmable path stands in (mango-sw's
        // blend in the shader, one pipeline per depth state, built at start-up).
        let stand_in = !programmable && !self.pipeline_ready(color_key);
        if stand_in {
            self.times.lock().unwrap().stand_ins += 1;
        }
        if !programmable && !stand_in {
            let uniform = self.draw_uniform(state, &tops, &scales, 0);
            self.segment = None;
            // Straight after a draw with the same everything: one call (the same primitives in
            // the same order).
            if let Some(Cmd::Draw { key: k, first: f, count: c, uniform: u, scissor: sc, blend_constant: b, textures: tx }) =
                self.cmds.last_mut()
                && *k == color_key
                && *u == uniform
                && *sc == scissor
                && *b == blend_constant
                && *tx == textures
                && *f + *c == first
            {
                *c += count;
            } else {
                self.cmds.push(Cmd::Draw { key: color_key, first, count, uniform, scissor, blend_constant, textures });
            }
            return;
        }
        // The programmable path: each triangle must see the ones before it in its destination.
        // Triangles whose pixels do not overlap share one snapshot (taken before the first, over
        // all of their boxes) and one draw call; an overlap starts a new run.
        let uniform = self.draw_uniform(state, &tops, &scales, PE_PROGRAMMABLE);
        let prog_key = PipeKey { blend: None, write_mask: 0b1111, ..color_key };
        for (i, t) in tris.iter().enumerate() {
            let bx0 = (t.iter().map(|v| v.x).fold(f32::MAX, f32::min).floor() as i32).max(x0);
            let bx1 = ((t.iter().map(|v| v.x).fold(f32::MIN, f32::max).ceil() as i32) - 1).min(x1);
            let by0 = (t.iter().map(|v| v.y).fold(f32::MAX, f32::min).floor() as i32).max(y0);
            let by1 = ((t.iter().map(|v| v.y).fold(f32::MIN, f32::max).ceil() as i32) - 1).min(y1);
            if bx0 > bx1 || by0 > by1 {
                continue;
            }
            let rect = [bx0 as u32, by0 as u32, bx1 as u32, by1 as u32];
            // Join the open run unless the triangle overlaps it (then it starts its own: its
            // marks under the closed run are never read again).
            let joined = self.segment.is_some() && !mark_run(&mut self.cover, self.cover_run, self.scale, t, rect);
            if joined {
                let Some(at) = self.segment else { unreachable!() };
                let Cmd::Snapshot { rect: r } = &mut self.cmds[at] else { unreachable!() };
                *r = [r[0].min(rect[0]), r[1].min(rect[1]), r[2].max(rect[2]), r[3].max(rect[3])];
            } else {
                self.cover_run += 1;
                self.segment = Some(self.cmds.len());
                self.cmds.push(Cmd::Snapshot { rect });
                mark_run(&mut self.cover, self.cover_run, self.scale, t, rect);
            }
            let tri_first = first + 6 * i as u32;
            if let Some(Cmd::Draw { key, first: f, count: c, uniform: u, scissor: sc, blend_constant: b, textures: tx }) =
                self.cmds.last_mut()
                && *key == prog_key
                && *u == uniform
                && *sc == scissor
                && *b == blend_constant
                && *tx == textures
                && *f + *c == tri_first
            {
                *c += 6;
            } else {
                self.cmds.push(Cmd::Draw { key: prog_key, first: tri_first, count: 6, uniform, scissor, blend_constant, textures });
            }
        }
    }

    fn gpu_efb_copy(&mut self, state: &GxState, ram: &mut [u8]) {
        self.copies += 1;
        let cmd = state.bp[0x52];
        if cmd & (1 << 14) != 0 {
            self.xfb_copy(state, ram);
        } else {
            // An EFB-to-texture copy: its 1x texels from copy_tex.wgsl, written into RAM by
            // mango-sw's TexCopy, and its texture at scale entered in the cache for draws that
            // read those bytes (its clear is done here, below). In the tee mango-sw has already
            // written RAM, and the cache entry is keyed by its bytes.
            let copy = mango_sw::TexCopy::new(state);
            if let Some((back, done, view)) = self.record_copy(state, &copy) {
                let id = self.next_tex;
                self.next_tex += 1;
                self.textures.insert(id, TexEntry { view, used: self.flushes, scale: self.scale });
                let checking = self.copy_check.lock().unwrap().enabled;
                if !self.writes_ram {
                    // The tee: mango-sw's bytes are in RAM already.
                    self.enter_copy(ram, &copy, id);
                } else if checking {
                    // Synchronous, against mango-sw's copy of the same EFB.
                    if let Some(texels) = self.copy_texels(&back, &done, true) {
                        self.check_copy(state, ram, &copy, &texels);
                        copy.store(ram, &texels);
                        let view = self.textures[&id].view.clone();
                        self.check_expanded(ram, &copy, &view);
                        self.hash_memo.clear();
                        self.enter_copy(ram, &copy, id);
                    }
                } else {
                    self.pending.push_back(PendingCopy { copy: Target::Tex(copy), id, back, done });
                    self.times.lock().unwrap().copies_recorded += 1;
                }
            }
        }
        if cmd & (1 << 11) != 0 {
            let (sx, sy) = (state.bp[0x49] & 0x3FF, (state.bp[0x49] >> 10) & 0x3FF);
            let (w, h) = ((state.bp[0x4A] & 0x3FF) + 1, ((state.bp[0x4A] >> 10) & 0x3FF) + 1);
            let (x1, y1) = ((sx + w).min(EFB_WIDTH as u32), (sy + h).min(EFB_HEIGHT as u32));
            if sx < x1 && sy < y1 {
                let (ar, gb, zc) = (state.bp[0x4F], state.bp[0x50], state.bp[0x51] & 0x00FF_FFFF);
                let c = mango_sw::quantize(state.bp[0x43] & 7, [ar as u8, (gb >> 8) as u8, gb as u8, (ar >> 8) as u8]);
                self.push_clear(c.map(|v| v as f32), zc as f32 / 16_777_216.0, [sx, sy, x1 - 1, y1 - 1]);
            }
        }
        self.flush(None);
    }

    fn gpu_bp_written(&mut self, state: &GxState, ram: &mut [u8], reg: u8) {
        if reg == 0x65 && !self.pending.is_empty() {
            // TX_LOADTLUT reads (BP 64h) from RAM: what is pending there lands first.
            let src = ((state.bp[0x64] & 0x1F_FFFF) << 5) & 0x01FF_FFFF;
            let n = ((state.bp[0x65] >> 10) & 0x7FF) * 32;
            self.land_range(ram, (src, n));
        }
        self.shadow.bp_written(state, ram, reg);
    }

    fn gpu_frame(&mut self, layout: &ScanLayout, ram: &mut [u8]) -> Option<(u32, u32, Vec<u8>)> {
        if !layout.enabled {
            return None;
        }
        // The lines the pool does not hold come from RAM: land what is pending over them first.
        if !self.pending.is_empty() {
            let held = |line: u32| {
                self.xfb.iter().any(|e| line >= e.dest && line < e.dest + e.height * e.stride && (line - e.dest) % e.stride.max(1) == 0)
            };
            let (mut lo, mut hi) = (u32::MAX, 0);
            for y in 0..layout.height {
                let line = layout.line_address(y);
                if !held(line) {
                    (lo, hi) = (lo.min(line), hi.max(line + layout.width * 2));
                }
            }
            if lo < hi {
                self.land_range(ram, (lo, hi - lo));
            }
        }
        // Drop the entries the CPU has written over since their copy.
        self.xfb.retain(|e| ram_hash(ram, e.dest, e.height * e.stride) == e.ram_hash);
        if self.xfb.is_empty() && self.jobs.is_empty() {
            // Nothing on the GPU: the VI scans RAM, and no old GPU picture may come back later.
            self.last_frame = None;
            return None;
        }
        if !self.xfb.is_empty() {
            // This field's job: per line, the pool entry that holds it or the RAM it scans.
            let mut lines = Vec::with_capacity(layout.height as usize);
            for y in 0..layout.height {
                let line = layout.line_address(y);
                let held = self
                    .xfb
                    .iter()
                    .position(|e| line >= e.dest && line < e.dest + e.height * e.stride && (line - e.dest) % e.stride.max(1) == 0);
                lines.push(match held {
                    Some(i) => {
                        self.start_readback(i);
                        let e = &self.xfb[i];
                        LineSource::Pool(e.back.clone(), (line - e.dest) / e.stride.max(1), e.width)
                    }
                    None => {
                        let (a, n) = (line as usize, layout.width as usize * 2);
                        LineSource::Ram(ram.get(a..(a + n).min(ram.len())).unwrap_or(&[]).to_vec())
                    }
                });
            }
            self.jobs.push(FrameJob { width: layout.width, height: layout.height, lines });
        }
        if self.sync_frames {
            // Synced: wait for every readback's callback (one blocking poll is not enough where
            // maps come late), so the picture is this field's.
            let flags: Vec<MapFlag> = self
                .jobs
                .iter()
                .flat_map(|j| j.lines.iter())
                .filter_map(|l| match l {
                    LineSource::Pool(back, ..) => match &*back.lock().unwrap() {
                        Readback::Flight(.., done) => Some(done.clone()),
                        _ => None,
                    },
                    LineSource::Ram(_) => None,
                })
                .collect();
            self.wait_maps(&flags.iter().collect::<Vec<_>>());
        } else {
            let _ = self.gpu.device.poll(wgpu::PollType::Poll);
        }
        // The newest job whose entries are all back is the picture; older ones are dropped.
        let ready = self.jobs.iter().rposition(|j| {
            j.lines.iter().all(|l| match l {
                LineSource::Pool(back, ..) => Self::readback_done(back),
                LineSource::Ram(_) => true,
            })
        });
        if let Some(n) = ready {
            let job = self.jobs.remove(n);
            self.jobs.drain(..n);
            self.last_frame = Some(self.assemble(&job));
        }
        // A frame queue sizes itself by the picture, so a late one keeps the old size.
        self.last_frame.clone()
    }
}

/// When enabled, every EFB-to-texture copy is also run through mango-sw's copy of the same EFB
/// (read back), and RAM must come out byte-identical.
#[derive(Clone, Debug, Default)]
pub struct CopyCheck {
    pub enabled: bool,
    pub checked: u64,
    /// The first copy that differed: (destination, copy format).
    pub mismatch: Option<(u32, u32)>,
    /// The first copy whose texture (at 1x) differs from mango-sw's decode of its bytes.
    pub expanded_mismatch: Option<String>,
}

/// The emulation thread's time in each part, since the renderer was made (diagnostics:
/// `perf/gpucost.rs` in mango-test).
#[derive(Clone, Copy, Debug, Default)]
pub struct Times {
    pub draw: std::time::Duration,
    pub textures: std::time::Duration,
    pub flush: std::time::Duration,
    pub xfb_copy: std::time::Duration,
    pub texture_copy: std::time::Duration,
    pub frame: std::time::Duration,
    /// Within flush: the queue's submit, and the counts of what it encoded.
    pub submit: std::time::Duration,
    pub passes: u64,
    /// Flushes made early so a plane buffer stays within its limit (`plane_pieces`).
    pub plane_splits: u64,
    /// The GPU's own time in the EFB render passes, from timestamp queries: only with
    /// MANGO_GPU_TIMESTAMPS=1 on an adapter that has them (`GpuRenderer::timestamps`), else zero.
    pub render_gpu: std::time::Duration,
    pub draw_calls: u64,
    pub snapshots: u64,
    /// Start-up: opening the device, the rest of `new` (shader modules, fixed pipelines,
    /// targets), and building draw pipelines (each its own compile of the ubershader).
    pub open: std::time::Duration,
    pub setup: std::time::Duration,
    pub pipelines: std::time::Duration,
    pub pipeline_count: u64,
    /// The emulation thread's time blocked on pipelines being built.
    pub pipeline_waits: std::time::Duration,
    /// Draws that went through the programmable path while their pipeline was built.
    pub stand_ins: u64,
    /// EFB-to-texture copies: recorded, landed (in all), landed by force (waiting for the GPU),
    /// and the time spent landing.
    pub copies_recorded: u64,
    pub copies_landed: u64,
    pub copies_forced: u64,
    pub landing: std::time::Duration,
    /// The largest plane buffer one flush bound, in bytes (the storage binding it needs:
    /// `device::missing_limit`).
    pub planes_peak: u64,
}

impl Drop for GpuRenderer {
    fn drop(&mut self) {
        self.save_pipeline_cache();
    }
}

impl GpuRenderer {
    /// Write the pipeline cache's file if pipelines were added since (atomically; at most every
    /// few seconds of fields would do, but adds are rare after start-up).
    fn save_pipeline_cache(&mut self) {
        if !self.pipeline_cache_dirty || self.lost().is_some() {
            return;
        }
        self.pipeline_cache_dirty = false;
        if let (Some(c), Some(f)) = (&self.pipeline_cache, &self.pipeline_cache_file)
            && let Some(data) = c.get_data()
        {
            cache::save(f, &data);
        }
    }

    /// After a device loss: land what arrived, drop (and log) the rest, so nothing waits on a
    /// GPU that is gone.
    fn settle(&mut self, ram: &mut [u8]) {
        while !self.pending.is_empty() {
            self.land_front(ram, false);
        }
    }
}

impl Renderer for GpuRenderer {
    fn pending(&self) -> Vec<(u32, u32)> {
        self.pending.iter().map(|p| p.copy.span()).collect()
    }

    fn land(&mut self, ram: &mut [u8], from: u32, len: u32) {
        self.wake(ram);
        if self.lost().is_some() {
            return self.settle(ram);
        }
        self.land_range(ram, (from, len));
    }

    fn end_field(&mut self, ram: &mut [u8]) {
        self.wake(ram);
        if self.lost().is_some() {
            return self.settle(ram);
        }
        self.save_pipeline_cache();
        let _ = self.gpu.device.poll(wgpu::PollType::Poll);
        while !self.pending.is_empty() && self.land_front(ram, false) {}
    }

    fn draw(&mut self, state: &GxState, ram: &mut [u8], prim: Primitive, vertices: &[Vertex]) {
        self.wake(ram);
        if self.lost().is_some() && !self.pending.is_empty() {
            self.settle(ram);
        }
        if let Some(sw) = self.fallen_back() {
            return sw.draw(state, ram, prim, vertices);
        }
        timed!(self.draw, self.gpu_draw(state, ram, prim, vertices))
    }

    fn efb_copy(&mut self, state: &GxState, ram: &mut [u8]) {
        self.wake(ram);
        if self.lost().is_some() && !self.pending.is_empty() {
            self.settle(ram);
        }
        if let Some(sw) = self.fallen_back() {
            return sw.efb_copy(state, ram);
        }
        if state.bp[0x52] & (1 << 14) != 0 {
            timed!(self.xfb_copy, self.gpu_efb_copy(state, ram))
        } else {
            timed!(self.texture_copy, self.gpu_efb_copy(state, ram))
        }
    }

    fn save_state(&mut self) -> Result<Vec<u8>, String> {
        if let Some(s) = &self.suspended {
            return Ok(s.clone());
        }
        if let Some(sw) = self.fallen_back() {
            return sw.save_state();
        }
        self.gpu_save_state()
    }

    fn load_state(&mut self, data: &[u8], ram: &[u8]) -> Result<(), String> {
        if self.suspended.is_some() {
            // Checked now, taken by the device when the GP runs again (`wake`).
            if !data.is_empty() {
                mango_core::gx::rstate::RendererState::from_bytes(data, EFB_WIDTH as u32, EFB_HEIGHT as u32).map_err(|e| e.to_string())?;
            }
            self.suspended = Some(data.to_vec());
            self.reload = true;
            return Ok(());
        }
        if let Some(sw) = self.fallen_back() {
            return sw.load_state(data, ram);
        }
        self.gpu_load_state(data, ram)
    }

    fn suspend(&mut self) -> Result<(), String> {
        if self.suspended.is_some() || self.fallen_back().is_some() {
            return Ok(());
        }
        let state = self.gpu_save_state()?;
        self.suspended = Some(state);
        self.reload = false;
        Ok(())
    }

    fn ram_written(&mut self, pages: &[u32]) {
        // The hashes memoised over those pages are stale (the CPU or a DMA wrote them since).
        if self.hash_memo.is_empty() {
            return;
        }
        // Each page and the next (a write starting at a page's end runs into it).
        let mut hit = [0u64; 128];
        for &p in pages {
            for q in [p, p + 1] {
                hit[(q as usize >> 6) & 127] |= 1 << (q & 63);
            }
        }
        self.hash_memo.retain(|&(from, len), _| {
            let last = (from + len.max(1) - 1) >> 12;
            !(from >> 12..=last).any(|p| hit[(p >> 6) & 127] & (1 << (p & 63)) != 0)
        });
    }

    fn bp_written(&mut self, state: &GxState, ram: &mut [u8], reg: u8) {
        self.wake(ram);
        if self.lost().is_some() && !self.pending.is_empty() {
            self.settle(ram);
        }
        if let Some(sw) = self.fallen_back() {
            return sw.bp_written(state, ram, reg);
        }
        self.gpu_bp_written(state, ram, reg)
    }

    fn frame(&mut self, layout: &ScanLayout, ram: &mut [u8]) -> Option<(u32, u32, Vec<u8>)> {
        self.wake(ram);
        if let Some(sw) = self.fallen_back() {
            return sw.frame(layout, ram);
        }
        timed!(self.frame, self.gpu_frame(layout, ram))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The plane buffer's split, as `gpu_draw_triangles` and `flush` use it, over a stream of
    /// draws like a title's (mostly small, some large, a few larger than a whole buffer), at the
    /// least limit a device may have (STORAGE_BINDING) and at half of it, and at a tiny one: every
    /// flush's planes fit the limit and its buffer, every draw's triangles go in once and in
    /// order, and a draw is cut only when it alone is more than a buffer.
    #[test]
    fn plane_buffers_split_within_the_limit() {
        assert_eq!(plane_pieces(0, 10, 4), (false, vec![0..4, 4..8, 8..10]));
        assert_eq!(plane_pieces(3, 1, 4), (false, vec![0..1]));
        assert_eq!(plane_pieces(3, 2, 4), (true, vec![0..2]));
        assert_eq!(plane_pieces(0, 0, 4), (false, vec![]));
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for bytes in [device::STORAGE_BINDING, device::STORAGE_BINDING / 2, 64 << 10] {
            let cap = plane_cap(bytes);
            let most = cap as u64 * TRI_PLANE_BYTES;
            assert!(most <= bytes && most + TRI_PLANE_BYTES > bytes);
            let draws: Vec<usize> = (0..4000)
                .map(|i| match i % 500 {
                    0 => cap + 1 + rnd(2 * cap as u64) as usize,
                    1..=20 => rnd(cap as u64 / 2 + 1) as usize,
                    _ => rnd(300) as usize,
                })
                .collect();
            // Each flush's triangles, as (draw, first triangle) in the order recorded.
            let (mut flushes, mut open): (Vec<Vec<(usize, usize)>>, Vec<(usize, usize)>) = (Vec::new(), Vec::new());
            for (d, &n) in draws.iter().enumerate() {
                let (flush, pieces) = plane_pieces(open.len(), n, cap);
                if flush {
                    flushes.push(std::mem::take(&mut open));
                }
                assert!(pieces.len() <= 1 || n > cap, "draw {d} of {n} cut under a cap of {cap}");
                for (i, r) in pieces.into_iter().enumerate() {
                    if i > 0 {
                        flushes.push(std::mem::take(&mut open));
                    }
                    open.extend(r.map(|t| (d, t)));
                }
            }
            flushes.push(open);
            let mut all = Vec::new();
            for f in &flushes {
                assert!(f.len() <= cap, "a flush of {} triangles past a cap of {cap}", f.len());
                let need = (f.len() as u64 * TRI_PLANE_BYTES).max(16);
                let size = buffer_size(need, most.max(16));
                assert!(need <= size && size <= bytes, "{need} bytes in a buffer of {size}, limit {bytes}");
                all.extend_from_slice(f);
            }
            let want: Vec<(usize, usize)> = draws.iter().enumerate().flat_map(|(d, &n)| (0..n).map(move |t| (d, t))).collect();
            assert!(all == want, "triangles lost, doubled or reordered at {bytes} bytes");
        }
    }

    /// A poll that returns at once (PowerVR's Timeout) is polled again until the callback comes,
    /// and the bound is wall time: a callback on the 50th poll is waited for, one that never
    /// comes gives up after the limit however fast the polls return.
    #[test]
    fn readbacks_wait_by_the_clock_not_by_polls() {
        use std::cell::Cell;
        let polls = Cell::new(0u32);
        let ok = wait_until(std::time::Duration::from_secs(2), || polls.get() >= 50, || polls.set(polls.get() + 1));
        assert!(ok);
        assert_eq!(polls.get(), 50);
        let polls = Cell::new(0u32);
        let t = std::time::Instant::now();
        let ok = wait_until(std::time::Duration::from_millis(100), || false, || polls.set(polls.get() + 1));
        assert!(!ok);
        assert!(t.elapsed() >= std::time::Duration::from_millis(100), "{:?}", t.elapsed());
        assert!(polls.get() > 1, "polled again after each early return");
    }

    /// Every shader parses and validates with naga (no GPU needed: CI's Linux runner has none).
    #[test]
    fn shaders_validate() {
        for (name, src) in [
            ("uber", include_str!("uber.wgsl")),
            ("clear", include_str!("clear.wgsl")),
            ("copy", include_str!("copy.wgsl")),
            ("copy_tex", include_str!("copy_tex.wgsl")),
            ("restore", include_str!("restore.wgsl")),
        ] {
            let module = naga::front::wgsl::parse_str(src).unwrap_or_else(|e| panic!("{name}.wgsl: {}", e.emit_to_string(src)));
            naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::default())
                .validate(&module)
                .unwrap_or_else(|e| panic!("{name}.wgsl: {}", e.emit_to_string(src)));
        }
    }

    /// Every entry point of every shader as GLSL ES 3.10 and 3.20, as wgpu's GL backend has naga
    /// write it for a phone's driver: it must be written, and must keep GLSL ES's rules that
    /// naga does not check for us. `invariant` only on outputs: naga writes `invariant
    /// gl_FragCoord` for a fragment input from an @invariant position, which every conformant
    /// GLES driver refuses (6735d55; gfx-rs/wgpu#4481). Each is also compiled by Khronos's
    /// reference compiler, glslang (MANGO_GLSLANG, else MANGO_TESTS_DIR's from
    /// scripts/fetch-tests.sh); required under MANGO_TESTS_REQUIRED=1, as every pinned suite.
    #[test]
    fn shaders_write_valid_glsl_es() {
        use naga::back::glsl;
        let glslang = std::env::var_os("MANGO_GLSLANG").map(std::path::PathBuf::from).or_else(|| {
            let os = if cfg!(windows) { "windows/bin/glslang.exe" } else { "linux/bin/glslang" };
            let p = std::path::PathBuf::from(std::env::var_os("MANGO_TESTS_DIR")?).join("glslang").join(os);
            p.exists().then_some(p)
        });
        if glslang.is_none() {
            assert!(
                std::env::var("MANGO_TESTS_REQUIRED").as_deref() != Ok("1"),
                "glslang is missing: run scripts/fetch-tests.sh (MANGO_TESTS_DIR/glslang) or set MANGO_GLSLANG"
            );
            eprintln!("glslang not found (MANGO_GLSLANG, MANGO_TESTS_DIR): naga's checks only");
        }
        // Unique per run: CI's containers share /tmp and reuse process IDs.
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("mango-glsl-{}-{nanos}", std::process::id()));
        if glslang.is_some() {
            std::fs::create_dir_all(&dir).unwrap();
        }
        let mut written = 0;
        for (name, src) in [
            ("uber", include_str!("uber.wgsl")),
            ("clear", include_str!("clear.wgsl")),
            ("copy", include_str!("copy.wgsl")),
            ("copy_tex", include_str!("copy_tex.wgsl")),
            ("restore", include_str!("restore.wgsl")),
        ] {
            let module = naga::front::wgsl::parse_str(src).unwrap();
            let info = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
                .validate(&module)
                .unwrap();
            for ep in &module.entry_points {
                for version in [310, 320] {
                    let options = glsl::Options { version: glsl::Version::new_gles(version), ..Default::default() };
                    let pipeline = glsl::PipelineOptions { shader_stage: ep.stage, entry_point: ep.name.clone(), multiview: None };
                    let mut out = String::new();
                    let what = format!("{name}.wgsl {} as GLSL ES {version}", ep.name);
                    glsl::Writer::new(&mut out, &module, &info, &options, &pipeline, naga::proc::BoundsCheckPolicies::default())
                        .and_then(|mut w| w.write())
                        .unwrap_or_else(|e| panic!("{what}: {e}"));
                    if ep.stage != naga::ShaderStage::Vertex {
                        let bad: Vec<&str> = out.lines().filter(|l| l.trim_start().starts_with("invariant ")).collect();
                        assert!(bad.is_empty(), "{what}: `invariant` outside a vertex output: {bad:?}");
                    }
                    if let Some(tool) = &glslang {
                        let stage = match ep.stage {
                            naga::ShaderStage::Vertex => "vert",
                            naga::ShaderStage::Fragment => "frag",
                            _ => "comp",
                        };
                        let file = dir.join(format!("{name}-{}-{version}.{stage}", ep.name));
                        std::fs::write(&file, &out).unwrap();
                        let run = std::process::Command::new(tool).arg(&file).output().unwrap();
                        assert!(
                            run.status.success(),
                            "{what}: glslang refuses it ({}):
{}{}",
                            run.status,
                            String::from_utf8_lossy(&run.stdout),
                            String::from_utf8_lossy(&run.stderr)
                        );
                    }
                    written += 1;
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(written, 2 * 10, "every entry point, both versions");
    }

    /// The Draw block's size matches uber.wgsl's struct (naga's layout of it).
    #[test]
    fn draw_block_matches_the_shader() {
        let src = include_str!("uber.wgsl");
        let module = naga::front::wgsl::parse_str(src).unwrap();
        let draw = module.types.iter().find(|(_, t)| t.name.as_deref() == Some("Draw")).expect("struct Draw").1;
        let naga::TypeInner::Struct { span, .. } = draw.inner else { panic!() };
        assert_eq!(span as u64, DRAW_BYTES);
        let clear_src = include_str!("clear.wgsl");
        let clear = naga::front::wgsl::parse_str(clear_src).unwrap();
        let c = clear.types.iter().find(|(_, t)| t.name.as_deref() == Some("Clear")).unwrap().1;
        let naga::TypeInner::Struct { span, .. } = c.inner else { panic!() };
        assert_eq!(span as u64, CLEAR_BYTES);
    }

    #[test]
    fn runs_split_only_where_pixels_overlap() {
        let v = |x: f32, y: f32| geom::ScreenVertex { x, y, z: 0.0, attr: [0.0; geom::N_ATTR] };
        // A quad's two triangles (positive area, y down) share an edge but no pixel.
        let a = [v(1.0, 1.0), v(11.0, 1.0), v(11.0, 8.0)];
        let b = [v(1.0, 1.0), v(11.0, 8.0), v(1.0, 8.0)];
        let rect = [1, 1, 10, 7];
        for scale in [1, 2, 3, 4] {
            let mut cover = vec![0; EFB_WIDTH * EFB_HEIGHT * (scale * scale) as usize];
            assert!(!mark_run(&mut cover, 1, scale, &a, rect));
            assert!(!mark_run(&mut cover, 1, scale, &b, rect), "scale {scale}: the quad's halves overlap");
            assert!(mark_run(&mut cover, 1, scale, &a, rect), "scale {scale}: a triangle must overlap itself");
            // A later run never sees the earlier one's pixels.
            assert!(!mark_run(&mut cover, 2, scale, &a, rect));
        }
    }

    /// mark_run's spans are exactly the pixels its own test passes, found pixel by pixel, and
    /// include every pixel the shader's exact edge test covers.
    #[test]
    fn mark_run_spans_match_the_test() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut rnd = |lo: f32, hi: f32| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            lo + (hi - lo) * ((seed >> 40) as f32 / (1u64 << 24) as f32)
        };
        let v = |x: f32, y: f32| geom::ScreenVertex { x, y, z: 0.0, attr: [0.0; geom::N_ATTR] };
        for scale in [1u32, 2, 3, 4] {
            let s = scale as usize;
            let w = EFB_WIDTH * s;
            for _ in 0..300 {
                let mut t = [v(rnd(0.0, 60.0), rnd(0.0, 60.0)), v(rnd(0.0, 60.0), rnd(0.0, 60.0)), v(rnd(0.0, 60.0), rnd(0.0, 60.0))];
                // Positive area, y down (geom's winding).
                let area = (t[1].x - t[0].x) * (t[2].y - t[0].y) - (t[2].x - t[0].x) * (t[1].y - t[0].y);
                if area < 0.0 {
                    t.swap(1, 2);
                }
                let rect = [0, 0, 63, 63];
                let mut cover = vec![0u32; EFB_WIDTH * EFB_HEIGHT * s * s];
                mark_run(&mut cover, 1, scale, &t, rect);
                for py in 0..64 * s {
                    let fy = (py as f32 + 0.5) / scale as f32;
                    for px in 0..64 * s {
                        let fx = (px as f32 + 0.5) / scale as f32;
                        // The shader's exact test (top-left aside): every edge >= 0.
                        let exact = [(1, 2), (2, 0), (0, 1)].iter().all(|&(a, b)| {
                            let (ax, ay) = (t[a].x, t[a].y);
                            let (dx, dy) = (t[b].x - ax, t[b].y - ay);
                            dx * (fy - ay) - dy * (fx - ax) > 0.0
                        });
                        let marked = cover[py * w + px] == 1;
                        assert!(!exact || marked, "scale {scale}: ({px}, {py}) covered but not marked, {t:?}", t = t.map(|v| (v.x, v.y)));
                    }
                }
                // And the spans hold nothing outside the triangle's box.
                for py in 0..64 * s {
                    for px in 0..64 * s {
                        if cover[py * w + px] == 1 {
                            let (fx, fy) = ((px as f32 + 0.5) / scale as f32, (py as f32 + 0.5) / scale as f32);
                            let (minx, maxx) =
                                (t.iter().map(|v| v.x).fold(f32::MAX, f32::min), t.iter().map(|v| v.x).fold(f32::MIN, f32::max));
                            let (miny, maxy) =
                                (t.iter().map(|v| v.y).fold(f32::MAX, f32::min), t.iter().map(|v| v.y).fold(f32::MIN, f32::max));
                            assert!(
                                fx >= minx - 0.01 && fx <= maxx + 0.01 && fy >= miny - 0.01 && fy <= maxy + 0.01,
                                "scale {scale}: ({px}, {py}) marked outside"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn logic_ops_that_blends_express() {
        let mut st = GxState::default();
        // Logic op clear (0): zero; noop (5): keep the destination.
        st.bp[0x41] = 0x02 | 0x08;
        assert_eq!(GpuRenderer::pipe_key(&st).0.blend, Some(BlendKey { color: (0, 0, 0), alpha: (0, 0, 0) }));
        st.bp[0x41] = 0x02 | 0x08 | (5 << 12);
        assert_eq!(GpuRenderer::pipe_key(&st).0.blend, Some(BlendKey { color: (0, 1, 0), alpha: (0, 1, 0) }));
        // Blend: source alpha, inverse source alpha (sf 4, df 5).
        st.bp[0x41] = 0x01 | 0x08 | (4 << 8) | (5 << 5);
        assert_eq!(GpuRenderer::pipe_key(&st).0.blend, Some(BlendKey { color: (4, 5, 0), alpha: (4, 5, 0) }));
        // RGB8 never writes alpha; RGBA6 does when asked.
        st.bp[0x41] |= 0x10;
        assert_eq!(GpuRenderer::pipe_key(&st).0.write_mask, 0b0111);
        st.bp[0x43] = 1;
        assert_eq!(GpuRenderer::pipe_key(&st).0.write_mask, 0b1111);
    }
}

/// The render scale this renderer draws at: the one asked for, or the largest the adapter fits.
impl GpuRenderer {
    pub fn scale(&self) -> u32 {
        self.scale
    }
}

/// Put the GPU renderer behind `gc`'s graphics processor, or say why not.
pub fn install(gc: &mut mango_core::Gamecube) -> Result<String, String> {
    let r = GpuRenderer::new()?;
    let name = r.adapter().to_string();
    gc.bus.gx.renderer = Box::new(r);
    Ok(name)
}
