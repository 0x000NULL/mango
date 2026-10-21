//! The Flipper's front end: the command processor (YAGCD 5.1, 5.11), the pixel engine's CPU-side
//! registers (YAGCD 5.2), the GX FIFO and the GP command stream, and the register state the
//! renderers draw from (BP, CP and XF, YAGCD 5.11.1-5.11.4).
//!
//! The FIFO (YAGCD 5.4.1.1): the CPU's write-gather pipe stores into RAM at the PI's FIFO write
//! pointer (wrapping from the end to the base). With the CP linked to it (CP CR bit 4) the CP's
//! write pointer follows; whenever the CP may read (CR bit 0) it consumes the bytes between its read
//! and write pointers. With the link off, gather-pipe writes only build a display list in RAM.
//! The CP executes commands at once (our choice: CLEAN-ROOM), so it is idle again after each one.
//!
//! The renderers (mango-sw, mango-gpu) see the stream through `Renderer`: primitives with their
//! decoded vertices, EFB copies and the register state.

pub mod pending;
pub mod rstate;
pub mod vertex;

use vertex::{Format, Layout, Vertex, load_vertices};

pub const CP_BASE: u32 = 0x0C00_0000;
pub const CP_SIZE: u32 = 0x80;
pub const PE_BASE: u32 = 0x0C00_1000;
pub const PE_SIZE: u32 = 0x100;

/// XF memory and registers: matrices from 0, normal matrices from 400h, dual-texture matrices
/// from 500h, lights from 600h, registers from 1000h (YAGCD 5.11.3-5.11.4).
pub const XF_WORDS: usize = 0x1100;

/// The first byte past a FIFO whose end register holds `end`. The end register names the
/// buffer's last 32-byte line (Melee programs base + size - 4 into both the PI's and the CP's),
/// so the buffer runs to the end of that line: our reading, CLEAN-ROOM.
pub fn fifo_limit(end: u32) -> u32 {
    (end & !0x1F) + 0x20
}

/// Primitive kinds (YAGCD 5.11.5.1.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Primitive {
    Quads,
    Triangles,
    TriangleStrip,
    TriangleFan,
    Lines,
    LineStrip,
    Points,
}

/// CP-internal registers (YAGCD 5.11.2).
#[derive(Clone, Debug, Default)]
pub struct CpState {
    pub matidx_a: u32,
    pub matidx_b: u32,
    pub vcd_lo: u32,
    pub vcd_hi: u32,
    pub vat_a: [u32; 8],
    pub vat_b: [u32; 8],
    pub vat_c: [u32; 8],
    pub array_base: [u32; 16],
    pub array_stride: [u32; 16],
}

impl CpState {
    pub fn format(&self, vat: usize) -> Format {
        Format::decode(self.vat_a[vat], self.vat_b[vat], self.vat_c[vat])
    }

    fn write(&mut self, reg: u8, v: u32) {
        let r = reg as usize;
        match reg {
            0x30 => self.matidx_a = v,
            0x40 => self.matidx_b = v,
            // YAGCD lists VCD_LO/HI at 50h-57h and 60h-67h; there is one descriptor (our reading).
            0x50..=0x57 => self.vcd_lo = v,
            0x60..=0x67 => self.vcd_hi = v,
            0x70..=0x77 => self.vat_a[r - 0x70] = v,
            0x80..=0x87 => self.vat_b[r - 0x80] = v,
            0x90..=0x97 => self.vat_c[r - 0x90] = v,
            0xA0..=0xAF => self.array_base[r - 0xA0] = v,
            0xB0..=0xBF => self.array_stride[r - 0xB0] = v & 0xFF,
            _ => {}
        }
    }
}

/// The register state the GP draws with.
#[derive(Clone, Debug)]
pub struct GxState {
    pub bp: [u32; 256],
    pub cp: CpState,
    pub xf: Vec<u32>,
    /// BP's write mask (SS_MASK, FEh): applies to the next BP write only.
    bp_mask: u32,
}

impl Default for GxState {
    fn default() -> Self {
        GxState { bp: [0; 256], cp: CpState::default(), xf: vec![0; XF_WORDS], bp_mask: 0x00FF_FFFF }
    }
}

impl GxState {
    /// An XF register (1000h + n).
    pub fn xf_reg(&self, n: usize) -> u32 {
        self.xf[0x1000 + n]
    }

    /// An XF memory word as a float.
    pub fn xf_f32(&self, addr: usize) -> f32 {
        f32::from_bits(self.xf[addr % XF_WORDS])
    }
}

/// What the renderers implement. Every method has a default that does nothing, so a headless
/// run without a renderer (the null renderer) still executes the whole stream.
pub trait Renderer: Send {
    /// A primitive's vertices, in submission order. `ram` is mutable so that a renderer can land
    /// its own pending copies before it reads textures.
    fn draw(&mut self, _state: &GxState, _ram: &mut [u8], _prim: Primitive, _vertices: &[Vertex]) {}
    /// BP 52h: copy the EFB to the XFB or to a texture in RAM (and clear it if asked).
    fn efb_copy(&mut self, _state: &GxState, _ram: &mut [u8]) {}
    /// A BP register was written (after the state update).
    fn bp_written(&mut self, _state: &GxState, _ram: &mut [u8], _reg: u8) {}
    /// The picture the VI shows, when the renderer holds it (a GPU renderer keeps the XFB on
    /// the GPU): (width, height, RGBA). `None` means the VI scans the XFB out of RAM.
    fn frame(&mut self, _layout: &crate::vi::ScanLayout, _ram: &mut [u8]) -> Option<(u32, u32, Vec<u8>)> {
        None
    }
    /// RAM ranges (start, length) that copies recorded on a GPU have not written yet. Gx marks
    /// their pages, and anything that touches one calls `land` first (`pending`).
    fn pending(&self) -> Vec<(u32, u32)> {
        Vec::new()
    }
    /// Write into RAM every pending copy that overlaps `from..from + len`, and every copy
    /// recorded before the newest of those, oldest first, waiting for the GPU if it must.
    fn land(&mut self, _ram: &mut [u8], _from: u32, _len: u32) {}
    /// A field ended: write the pending copies whose bytes have arrived, without waiting.
    fn end_field(&mut self, _ram: &mut [u8]) {}
    /// RAM pages (4 KB, by number) written by the CPU or a DMA since the last call, told before
    /// the GP next runs: anything the renderer memoised from them, or from the page after each
    /// (a write that starts at a page's end runs into the next), is stale.
    fn ram_written(&mut self, _pages: &[u32]) {}
    /// The renderer's part of a save state (its EFB, side state and pictures), in a layout every
    /// renderer reads, so a state taken under one loads under another. An error when the
    /// renderer cannot read its part back (a GPU readback that failed): no state is made.
    fn save_state(&mut self) -> Result<Vec<u8>, String> {
        Ok(Vec::new())
    }
    /// Restore `save_state`'s bytes (an empty part: the renderer's own start). `ram` is the
    /// loaded state's RAM.
    fn load_state(&mut self, _data: &[u8], _ram: &[u8]) -> Result<(), String> {
        Ok(())
    }
    /// Before the app goes to the background (CORE-ABI v1.7 rule (j)): finish the device's work
    /// and keep in CPU memory what `save_state` needs, so that until the GP next runs no call
    /// touches the device (`save_state` and `load_state` included). Called with no copies
    /// pending (`Gamecube::suspend` lands them first). An error when the device could not be
    /// read; that is never a device loss.
    fn suspend(&mut self) -> Result<(), String> {
        Ok(())
    }
}

/// The renderer that draws nothing.
pub struct NullRenderer;
impl Renderer for NullRenderer {}

/// CP status register bits (YAGCD 5.1).
mod cp_sr {
    pub const OVERFLOW: u16 = 1 << 0;
    pub const UNDERFLOW: u16 = 1 << 1;
    pub const IDLE_READ: u16 = 1 << 2;
    pub const IDLE_COMMANDS: u16 = 1 << 3;
    pub const BREAKPOINT: u16 = 1 << 4;
}

/// CP control register bits.
mod cp_cr {
    pub const READ_ENABLE: u16 = 1 << 0;
    pub const BREAKPOINT_IRQ: u16 = 1 << 1;
    pub const OVERFLOW_IRQ: u16 = 1 << 2;
    pub const UNDERFLOW_IRQ: u16 = 1 << 3;
    pub const LINK: u16 = 1 << 4;
    pub const BREAKPOINT: u16 = 1 << 5;
}

/// PE interrupt status register bits (YAGCD 5.2, 100Ah).
mod pe_isr {
    pub const TOKEN_ENABLE: u16 = 1 << 0;
    pub const FINISH_ENABLE: u16 = 1 << 1;
    pub const TOKEN: u16 = 1 << 2;
    pub const FINISH: u16 = 1 << 3;
}

/// The CP's FIFO pointers (byte addresses, physical).
#[derive(Clone, Copy, Debug, Default)]
struct Fifo {
    base: u32,
    end: u32,
    hi_wm: u32,
    lo_wm: u32,
    wp: u32,
    rp: u32,
    bp: u32,
}

pub struct Gx {
    pub state: GxState,
    pub renderer: Box<dyn Renderer>,
    cp_regs: [u16; 0x40],
    cp_cr: u16,
    cp_sr: u16,
    fifo: Fifo,
    pe_regs: [u16; 0x80],
    pe_isr: u16,
    pub pe_token: u16,
    /// Bytes of a command not yet complete (the stream arrives in pieces).
    pending: Vec<u8>,
    /// The bytes `pending` must reach before its command can run (0: not known; not kept in a
    /// state, so a loaded one parses once to learn it again).
    need: usize,
    /// The FIFO chunk being run, reused.
    chunk: Vec<u8>,
    /// Each VAT's decoded layout (rebuilt when its registers change; not kept in a state).
    layouts: [Option<Layout>; 8],
    /// A draw's vertices, reused.
    verts: Vec<Vertex>,
    /// Commands and primitives executed (diagnostics).
    pub commands: u64,
    pub primitives: u64,
    pub vertices: u64,
    /// An opcode the parser did not know, with the stream's offset (diagnostics).
    pub bad_opcode: Option<u8>,
    /// The pages the renderer's pending copies cover (`Renderer::pending`).
    pub copies_pending: pending::PendingPages,
    /// The RAM each EFB copy may write, at most (start, length), until Bus takes them: compiled
    /// code over it is dropped (M6). Not state.
    pub copies_issued: Vec<(u32, u32)>,
}

impl Default for Gx {
    fn default() -> Self {
        Self::new()
    }
}

impl Gx {
    pub fn new() -> Self {
        Gx {
            state: GxState::default(),
            renderer: Box::new(NullRenderer),
            cp_regs: [0; 0x40],
            cp_cr: 0,
            cp_sr: cp_sr::IDLE_READ | cp_sr::IDLE_COMMANDS,
            fifo: Fifo::default(),
            pe_regs: [0; 0x80],
            pe_isr: 0,
            pe_token: 0,
            pending: Vec::new(),
            need: 0,
            chunk: Vec::new(),
            layouts: [None; 8],
            verts: Vec::new(),
            commands: 0,
            primitives: 0,
            vertices: 0,
            bad_opcode: None,
            copies_pending: pending::PendingPages::new(crate::bus::RAM_SIZE),
            copies_issued: Vec::new(),
        }
    }

    // ---- copies pending on a GPU (gx::pending) -----------------------------------------------------

    fn refresh_pending(&mut self) {
        let ranges = self.renderer.pending();
        if !ranges.is_empty() || self.copies_pending.any() {
            self.copies_pending.set(&ranges);
        }
    }

    /// Before anything reads or writes `from..from + len`: land the renderer's copies pending
    /// there.
    #[inline]
    pub fn land(&mut self, ram: &mut [u8], from: u32, len: u32) {
        if self.copies_pending.hit(from, len) {
            self.renderer.land(ram, from, len);
            self.refresh_pending();
        }
    }

    /// Land every pending copy (a save state, a harness comparing RAM).
    pub fn land_all(&mut self, ram: &mut [u8]) {
        if self.copies_pending.any() {
            self.renderer.land(ram, 0, ram.len() as u32);
            self.refresh_pending();
        }
    }

    /// The renderer's picture (`Renderer::frame`), which may land copies over the RAM it reads.
    pub fn frame(&mut self, layout: &crate::vi::ScanLayout, ram: &mut [u8]) -> Option<(u32, u32, Vec<u8>)> {
        let f = self.renderer.frame(layout, ram);
        if self.copies_pending.any() {
            self.refresh_pending();
        }
        f
    }

    /// The end of a field: the renderer writes the copies that have arrived.
    pub fn end_field(&mut self, ram: &mut [u8]) {
        if self.copies_pending.any() {
            self.renderer.end_field(ram);
            self.refresh_pending();
        }
    }

    // ---- interrupts ------------------------------------------------------------------------------

    pub fn pe_token_interrupt(&self) -> bool {
        self.pe_isr & pe_isr::TOKEN != 0 && self.pe_isr & pe_isr::TOKEN_ENABLE != 0
    }

    pub fn pe_finish_interrupt(&self) -> bool {
        self.pe_isr & pe_isr::FINISH != 0 && self.pe_isr & pe_isr::FINISH_ENABLE != 0
    }

    pub fn cp_interrupt(&self) -> bool {
        (self.cp_sr & cp_sr::OVERFLOW != 0 && self.cp_cr & cp_cr::OVERFLOW_IRQ != 0)
            || (self.cp_sr & cp_sr::UNDERFLOW != 0 && self.cp_cr & cp_cr::UNDERFLOW_IRQ != 0)
            || (self.cp_sr & cp_sr::BREAKPOINT != 0 && self.cp_cr & cp_cr::BREAKPOINT_IRQ != 0)
    }

    // ---- CP registers (0C000000h) ------------------------------------------------------------------

    fn distance(&self) -> u32 {
        let f = &self.fifo;
        if f.wp >= f.rp { f.wp - f.rp } else { (fifo_limit(f.end) - f.base).saturating_sub(f.rp - f.wp) }
    }

    fn update_watermarks(&mut self) {
        let d = self.distance();
        let mut sr = self.cp_sr & !(cp_sr::OVERFLOW | cp_sr::UNDERFLOW);
        if self.fifo.hi_wm != 0 && d > self.fifo.hi_wm {
            sr |= cp_sr::OVERFLOW;
        }
        if d < self.fifo.lo_wm {
            sr |= cp_sr::UNDERFLOW;
        }
        self.cp_sr = sr;
    }

    pub fn cp_read16(&self, off: u32) -> u16 {
        let pair = |v: u32, hi: bool| if hi { (v >> 16) as u16 } else { v as u16 };
        let f = &self.fifo;
        match off {
            0x00 => self.cp_sr,
            0x02 => self.cp_cr,
            0x0E => self.pe_token,
            0x20 | 0x22 => pair(f.base, off == 0x22),
            0x24 | 0x26 => pair(f.end, off == 0x26),
            0x28 | 0x2A => pair(f.hi_wm, off == 0x2A),
            0x2C | 0x2E => pair(f.lo_wm, off == 0x2E),
            0x30 | 0x32 => pair(self.distance(), off == 0x32),
            0x34 | 0x36 => pair(f.wp, off == 0x36),
            0x38 | 0x3A => pair(f.rp, off == 0x3A),
            0x3C | 0x3E => pair(f.bp, off == 0x3E),
            o => self.cp_regs[(o / 2) as usize & 0x3F],
        }
    }

    /// A CP register write; `ram` lets a read-enable or a moved write pointer run the FIFO.
    pub fn cp_write16(&mut self, off: u32, v: u16, ram: &mut [u8]) {
        let set = |r: &mut u32, hi: bool, v: u16| {
            *r = if hi { (*r & 0xFFFF) | (v as u32 & 0x03FF) << 16 } else { (*r & 0xFFFF_0000) | (v as u32 & 0xFFE0) };
        };
        let f = &mut self.fifo;
        match off {
            0x00 => {}
            0x02 => {
                // The breakpoint's status holds while it and its interrupt stay enabled; clearing
                // either acknowledges it (YAGCD 5.1; Metroid Prime clears bit 5, CLEAN-ROOM).
                if v & cp_cr::BREAKPOINT == 0 || v & cp_cr::BREAKPOINT_IRQ == 0 {
                    self.cp_sr &= !cp_sr::BREAKPOINT;
                }
                self.cp_cr = v;
            }
            0x04 => {
                // Clear register: bit 0 overflow, bit 1 underflow.
                if v & 1 != 0 {
                    self.cp_sr &= !cp_sr::OVERFLOW;
                }
                if v & 2 != 0 {
                    self.cp_sr &= !cp_sr::UNDERFLOW;
                }
                return;
            }
            0x20 | 0x22 => set(&mut f.base, off == 0x22, v),
            0x24 | 0x26 => set(&mut f.end, off == 0x26, v),
            0x28 | 0x2A => set(&mut f.hi_wm, off == 0x2A, v),
            0x2C | 0x2E => set(&mut f.lo_wm, off == 0x2E, v),
            0x30 | 0x32 => {}
            0x34 | 0x36 => set(&mut f.wp, off == 0x36, v),
            0x38 | 0x3A => set(&mut f.rp, off == 0x3A, v),
            0x3C | 0x3E => set(&mut f.bp, off == 0x3E, v),
            o => self.cp_regs[(o / 2) as usize & 0x3F] = v,
        }
        self.run_fifo(ram);
        self.update_watermarks();
    }

    /// The gather pipe moved the PI's write pointer to `pi_wp`: follow it when linked.
    pub fn pi_wrote(&mut self, pi_wp: u32, ram: &mut [u8]) {
        if self.cp_cr & cp_cr::LINK != 0 {
            self.fifo.wp = pi_wp;
            self.run_fifo(ram);
        }
        self.update_watermarks();
    }

    /// With the breakpoint enabled, whether the read pointer has reached it. The FIFO is written
    /// in 32-byte bursts (YAGCD 5.4.1.1) and the breakpoint is burst aligned, but our gather pipe
    /// writes each store at once, so the GP may already be inside the burst at the breakpoint,
    /// which it would not have read yet: that counts as reached.
    fn at_breakpoint(&self) -> bool {
        self.cp_cr & cp_cr::BREAKPOINT != 0 && self.fifo.rp.wrapping_sub(self.fifo.bp) < 32
    }

    /// Consume the FIFO between the read and write pointers, stopping at an enabled breakpoint
    /// (which sets SR bit 4; YAGCD 5.1).
    fn run_fifo(&mut self, ram: &mut [u8]) {
        if self.cp_cr & cp_cr::READ_ENABLE == 0 {
            return;
        }
        let mut guard = 0usize;
        loop {
            if self.at_breakpoint() {
                self.cp_sr |= cp_sr::BREAKPOINT;
                return;
            }
            if self.fifo.rp == self.fifo.wp || guard >= ram.len() {
                return;
            }
            let (rp, wp, end, base) = (self.fifo.rp, self.fifo.wp, fifo_limit(self.fifo.end), self.fifo.base);
            // Up to the write pointer, or to the end of the buffer (where the PI's side wraps
            // too), or to an enabled breakpoint ahead.
            let mut limit = if wp > rp { wp } else { end };
            if self.cp_cr & cp_cr::BREAKPOINT != 0 && self.fifo.bp > rp && self.fifo.bp < limit {
                limit = self.fifo.bp;
            }
            let (s, e) = (rp as usize, (limit as usize).min(ram.len()));
            if s >= e {
                break;
            }
            self.land(ram, s as u32, (e - s) as u32);
            let mut chunk = std::mem::take(&mut self.chunk);
            chunk.clear();
            chunk.extend_from_slice(&ram[s..e]);
            guard += chunk.len();
            self.fifo.rp = if limit == end && wp <= rp { base } else { limit };
            self.feed(&chunk, ram);
            self.chunk = chunk;
        }
    }

    // ---- PE registers (0C001000h) ------------------------------------------------------------------

    pub fn pe_read16(&self, off: u32) -> u16 {
        match off {
            0x0A => self.pe_isr,
            0x0E => self.pe_token,
            o => self.pe_regs[(o / 2) as usize & 0x7F],
        }
    }

    pub fn pe_write16(&mut self, off: u32, v: u16) {
        match off {
            0x0A => {
                // Status bits clear on a 1; the enables are stored.
                let status = self.pe_isr & (pe_isr::TOKEN | pe_isr::FINISH) & !v;
                self.pe_isr = (v & (pe_isr::TOKEN_ENABLE | pe_isr::FINISH_ENABLE)) | status;
            }
            0x0E => self.pe_token = v,
            o => self.pe_regs[(o / 2) as usize & 0x7F] = v,
        }
    }

    // ---- the command stream ----------------------------------------------------------------------

    /// Bytes of the command stream (from the FIFO); incomplete commands wait for the rest,
    /// without being parsed again until enough has arrived.
    pub fn feed(&mut self, bytes: &[u8], ram: &mut [u8]) {
        if self.pending.is_empty() {
            let used = self.execute(bytes, ram, 0);
            self.pending.extend_from_slice(&bytes[used..]);
        } else {
            self.pending.extend_from_slice(bytes);
            if self.pending.len() < self.need {
                return;
            }
            let mut buf = std::mem::take(&mut self.pending);
            let used = self.execute(&buf, ram, 0);
            buf.drain(..used);
            self.pending = buf;
        }
        if !self.pending.is_empty() {
            let pending = std::mem::take(&mut self.pending);
            self.need = self.command_len(&pending).unwrap_or(3);
            self.pending = pending;
        }
    }

    /// VAT `vat`'s layout under the current CP registers.
    fn layout(&mut self, vat: usize) -> &Layout {
        let cp = &self.state.cp;
        if !self.layouts[vat].as_ref().is_some_and(|l| l.matches(cp, vat)) {
            self.layouts[vat] = Some(Layout::new(cp, vat));
        }
        self.layouts[vat].as_ref().unwrap()
    }

    /// A state was loaded: what the command in progress needs is not known.
    pub fn loaded(&mut self) {
        self.need = 0;
    }

    /// The length of the command `data` starts with, or None until its count (bytes 1-2) has
    /// arrived.
    fn command_len(&mut self, data: &[u8]) -> Option<usize> {
        let op = data[0];
        let count = || (data.len() >= 3).then(|| u16::from_be_bytes([data[1], data[2]]) as usize);
        Some(match op {
            0x00 | 0x48 => 1,
            0x08 => 6,
            0x10 => 5 + 4 * (count()? + 1),
            0x20 | 0x28 | 0x30 | 0x38 => 5,
            0x40 => 9,
            0x61 => 5,
            0x80..=0xBF => 3 + count()? * self.layout((op & 7) as usize).size,
            _ => {
                // Unknown: skip the byte (and remember it, for diagnostics).
                self.bad_opcode.get_or_insert(op);
                1
            }
        })
    }

    /// Execute whole commands from `data`; returns the bytes used. `depth` bounds nested display
    /// lists.
    fn execute(&mut self, data: &[u8], ram: &mut [u8], depth: u32) -> usize {
        let mut at = 0;
        let be32 = |d: &[u8], i: usize| u32::from_be_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]);
        while at < data.len() {
            let op = data[at];
            let Some(need) = self.command_len(&data[at..]) else {
                return at;
            };
            if data.len() - at < need {
                return at;
            }
            let cmd = &data[at..at + need];
            self.commands += 1;
            match op {
                0x08 => self.state.cp.write(cmd[1], be32(cmd, 2)),
                0x10 => {
                    let n = u16::from_be_bytes([cmd[1], cmd[2]]) as usize + 1;
                    let addr = u16::from_be_bytes([cmd[3], cmd[4]]) as usize;
                    for i in 0..n {
                        let a = addr + i;
                        if a < XF_WORDS {
                            self.state.xf[a] = be32(cmd, 5 + 4 * i);
                        }
                    }
                }
                0x20 | 0x28 | 0x30 | 0x38 => {
                    // Indexed XF load (YAGCD 5.11.5.9): from array C0h+n (ARRAY_BASE ACh-AFh).
                    let unit = ((op - 0x20) / 8) as usize;
                    let index = u16::from_be_bytes([cmd[1], cmd[2]]) as usize;
                    let w = u16::from_be_bytes([cmd[3], cmd[4]]);
                    let (n, addr) = ((w >> 12) as usize + 1, (w & 0xFFF) as usize);
                    let base = (self.state.cp.array_base[12 + unit] & 0x03FF_FFFF) as usize
                        + index * self.state.cp.array_stride[12 + unit] as usize;
                    self.land(ram, base as u32, 4 * n as u32);
                    for i in 0..n {
                        let m = base + 4 * i;
                        if m + 4 <= ram.len() && addr + i < XF_WORDS {
                            self.state.xf[addr + i] = be32(ram, m);
                        }
                    }
                }
                0x40 => {
                    let addr = (be32(cmd, 1) & 0x03FF_FFFF) as usize;
                    let size = be32(cmd, 5) as usize;
                    if depth < 8 && addr + size <= ram.len() {
                        self.land(ram, addr as u32, size as u32);
                        let list = ram[addr..addr + size].to_vec();
                        self.execute(&list, ram, depth + 1);
                    }
                }
                0x61 => self.bp_write(cmd[1], be32(cmd, 1) & 0x00FF_FFFF, ram),
                0x80..=0xBF => self.draw(op, cmd, ram),
                _ => {}
            }
            at += need;
        }
        at
    }

    fn draw(&mut self, op: u8, cmd: &[u8], ram: &mut [u8]) {
        let prim = match op & 0xF8 {
            0x80 => Primitive::Quads,
            0x90 => Primitive::Triangles,
            0x98 => Primitive::TriangleStrip,
            0xA0 => Primitive::TriangleFan,
            0xA8 => Primitive::Lines,
            0xB0 => Primitive::LineStrip,
            0xB8 => Primitive::Points,
            _ => {
                self.bad_opcode.get_or_insert(op);
                return;
            }
        };
        let vat = (op & 7) as usize;
        let n = u16::from_be_bytes([cmd[1], cmd[2]]) as usize;
        let layout = *self.layout(vat);
        let mut verts = std::mem::take(&mut self.verts);
        let mut done = false;
        if self.copies_pending.any() {
            // Indexed attributes read RAM: if any read reaches a pending copy, land it and read
            // again.
            let mut reads = Vec::new();
            load_vertices(&layout, &self.state.cp, &cmd[3..], n, ram, &mut verts, Some(&mut reads));
            let hits: Vec<(u32, u32)> = reads.into_iter().filter(|&(a, l)| self.copies_pending.hit(a, l)).collect();
            done = hits.is_empty();
            for (a, l) in hits {
                self.land(ram, a, l);
            }
        }
        if !done {
            load_vertices(&layout, &self.state.cp, &cmd[3..], n, ram, &mut verts, None);
        }
        self.primitives += 1;
        self.vertices += n as u64;
        self.renderer.draw(&self.state, ram, prim, &verts);
        self.verts = verts;
        // The renderer lands what its own texture reads reach.
        if self.copies_pending.any() {
            self.refresh_pending();
        }
    }

    /// A BP register write (YAGCD 5.11.1), through SS_MASK, with the side effects of the
    /// registers that act.
    fn bp_write(&mut self, reg: u8, v: u32, ram: &mut [u8]) {
        if reg == 0xFE {
            self.state.bp_mask = v;
            return;
        }
        let mask = std::mem::replace(&mut self.state.bp_mask, 0x00FF_FFFF);
        let r = reg as usize;
        self.state.bp[r] = (self.state.bp[r] & !mask) | (v & mask);
        match reg {
            // PE_DONE: the drawing is finished.
            0x45 => self.pe_isr |= pe_isr::FINISH,
            // PE_TOKEN (no interrupt) and PE_TOKEN_INT.
            0x47 => self.pe_token = v as u16,
            0x48 => {
                self.pe_token = v as u16;
                self.pe_isr |= pe_isr::TOKEN;
            }
            0x52 => {
                // At most: the destination for the source's lines (or tile rows) at the stride,
                // or four bytes a pixel where the stride is smaller (as mango-sw reads BP 49h-4Dh).
                let bp = &self.state.bp;
                let (w, h) = ((bp[0x4A] & 0x3FF) + 1, ((bp[0x4A] >> 10) & 0x3FF) + 1);
                let dest = ((bp[0x4B] & 0x00FF_FFFF) << 5) & 0x01FF_FFFF;
                let stride = ((bp[0x4D] & 0x3FF) * 32).max(4 * w);
                self.copies_issued.push((dest, stride * (h + 1)));
                self.renderer.efb_copy(&self.state, ram);
                self.refresh_pending();
            }
            _ => {}
        }
        self.renderer.bp_written(&self.state, ram, reg);
        if self.copies_pending.any() {
            self.refresh_pending();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bp(reg: u8, v: u32) -> [u8; 5] {
        let w = (reg as u32) << 24 | v;
        let b = w.to_be_bytes();
        [0x61, b[0], b[1], b[2], b[3]]
    }

    #[test]
    fn registers_tokens_and_split_commands() {
        let mut gx = Gx::new();
        let mut ram = vec![0u8; 0x1000];
        // CP: VCD_LO = POS direct.
        gx.feed(&[0x08, 0x50, 0x00, 0x00, 0x02, 0x00], &mut ram);
        assert_eq!(gx.state.cp.vcd_lo, 0x200);
        // XF: two words at 1005h, split across feeds.
        let xf = [0x10, 0x00, 0x01, 0x10, 0x05, 0, 0, 0, 7, 0, 0, 0];
        gx.feed(&xf, &mut ram);
        assert_eq!(gx.state.xf[0x1005], 0);
        gx.feed(&[9], &mut ram);
        assert_eq!((gx.state.xf[0x1005], gx.state.xf[0x1006]), (7, 9));
        // A token with its interrupt, and draw done.
        gx.pe_write16(0x0A, pe_isr::TOKEN_ENABLE | pe_isr::FINISH_ENABLE);
        gx.feed(&bp(0x48, 0x1234), &mut ram);
        assert_eq!(gx.pe_token, 0x1234);
        assert!(gx.pe_token_interrupt());
        gx.feed(&bp(0x45, 2), &mut ram);
        assert!(gx.pe_finish_interrupt());
        gx.pe_write16(0x0A, pe_isr::TOKEN_ENABLE | pe_isr::FINISH_ENABLE | pe_isr::TOKEN | pe_isr::FINISH);
        assert!(!gx.pe_token_interrupt() && !gx.pe_finish_interrupt());
        // SS_MASK: only the masked bits change, once.
        gx.feed(&bp(0x40, 0xFFFF), &mut ram);
        gx.feed(&bp(0xFE, 0x00F0), &mut ram);
        gx.feed(&bp(0x40, 0x0000), &mut ram);
        assert_eq!(gx.state.bp[0x40], 0xFF0F);
        gx.feed(&bp(0x40, 0x0000), &mut ram);
        assert_eq!(gx.state.bp[0x40], 0);
    }

    struct Count(std::sync::Arc<std::sync::Mutex<Vec<(Primitive, Vec<[f32; 3]>)>>>);
    impl Renderer for Count {
        fn draw(&mut self, _: &GxState, _: &mut [u8], prim: Primitive, v: &[Vertex]) {
            self.0.lock().unwrap().push((prim, v.iter().map(|v| v.pos).collect()));
        }
    }

    #[test]
    fn draws_and_display_lists_through_the_fifo() {
        let mut gx = Gx::new();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        gx.renderer = Box::new(Count(seen.clone()));
        let mut ram = vec![0u8; 0x4000];
        // POS xyz f32 in format 1.
        let mut s = vec![0x08, 0x50, 0, 0, 0x02, 0x00, 0x08, 0x71, 0, 0, 0, 0x09];
        s.extend([0x91, 0x00, 0x01]);
        for x in [1.0f32, 2.0, 3.0] {
            s.extend(x.to_be_bytes());
        }
        // A display list at 2000h holding one point at (4, 5, 6).
        let mut dl = vec![0xB9, 0x00, 0x01];
        for x in [4.0f32, 5.0, 6.0] {
            dl.extend(x.to_be_bytes());
        }
        dl.resize(32, 0);
        ram[0x2000..0x2020].copy_from_slice(&dl);
        s.extend([0x40, 0, 0, 0x20, 0x00, 0, 0, 0, 32]);
        // Through the FIFO: base 1000h, end 1FE0h, linked and reading.
        let at = 0x1000;
        ram[at..at + s.len()].copy_from_slice(&s);
        for (o, v) in [(0x20, 0x1000), (0x22, 0), (0x24, 0x1FE0), (0x26, 0), (0x38, 0x1000), (0x3A, 0), (0x34, 0x1000), (0x36, 0)] {
            gx.cp_write16(o, v, &mut ram);
        }
        gx.cp_write16(0x02, cp_cr::READ_ENABLE | cp_cr::LINK, &mut ram);
        gx.pi_wrote(0x1000 + s.len() as u32, &mut ram);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0], (Primitive::Triangles, vec![[1.0, 2.0, 3.0]]));
        assert_eq!(seen[1], (Primitive::Points, vec![[4.0, 5.0, 6.0]]));
        assert_eq!(gx.cp_read16(0x38) as usize, 0x1000 + s.len());
    }

    #[test]
    fn commands_split_anywhere_run_once_whole() {
        // An XF load of two words, a BP write and a NOP, fed in every split of one and two bytes.
        let mut s = vec![0x10, 0x00, 0x01, 0x00, 0x20, 0, 0, 0, 7, 0, 0, 0, 9];
        s.extend(bp(0x40, 0x0055));
        s.push(0x00);
        for step in [1, 2, 5, s.len()] {
            let mut gx = Gx::new();
            let mut ram = vec![0u8; 0x100];
            for (i, c) in s.chunks(step).enumerate() {
                gx.feed(c, &mut ram);
                if (i + 1) * step < 13 {
                    assert_eq!(gx.commands, 0, "step {step}");
                }
            }
            assert_eq!((gx.commands, gx.state.xf[0x20], gx.state.xf[0x21], gx.state.bp[0x40]), (3, 7, 9, 0x55), "step {step}");
            assert!(gx.pending.is_empty());
        }
    }

    #[test]
    fn the_fifo_stops_at_an_enabled_breakpoint() {
        let mut gx = Gx::new();
        let mut ram = vec![0u8; 0x4000];
        // NOPs, with a BP write at 1020h (the breakpoint).
        ram[0x1020..0x1025].copy_from_slice(&bp(0x40, 0x1234));
        for (o, v) in [(0x20, 0x1000), (0x24, 0x1FE0), (0x38, 0x1000), (0x34, 0x1000), (0x3C, 0x1020)] {
            gx.cp_write16(o, v, &mut ram);
        }
        let on = cp_cr::READ_ENABLE | cp_cr::LINK;
        gx.cp_write16(0x02, on | cp_cr::BREAKPOINT | cp_cr::BREAKPOINT_IRQ, &mut ram);
        gx.pi_wrote(0x1040, &mut ram);
        assert_eq!(gx.cp_read16(0x38), 0x1020);
        assert_eq!(gx.cp_read16(0x00) & cp_sr::BREAKPOINT, cp_sr::BREAKPOINT);
        assert!(gx.cp_interrupt());
        assert_eq!(gx.state.bp[0x40], 0);
        // Inside the burst at the breakpoint counts as reached (our gather pipe is not burst-wise).
        gx.cp_write16(0x02, on, &mut ram);
        assert!(!gx.cp_interrupt());
        assert_eq!(gx.cp_read16(0x38), 0x1040);
        assert_eq!(gx.state.bp[0x40], 0x1234);
        gx.cp_write16(0x3C, 0x1020, &mut ram);
        gx.cp_write16(0x02, on | cp_cr::BREAKPOINT | cp_cr::BREAKPOINT_IRQ, &mut ram);
        assert!(!gx.cp_interrupt());
        gx.cp_write16(0x38, 0x1030, &mut ram);
        assert!(gx.cp_interrupt());
    }
}

crate::fields!(CpState { matidx_a, matidx_b, vcd_lo, vcd_hi, vat_a, vat_b, vat_c, array_base, array_stride });
crate::fields!(GxState { bp, cp, xf, bp_mask });
crate::fields!(Fifo { base, end, hi_wm, lo_wm, wp, rp, bp });
// The renderer keeps its own section; the pending pages are empty in a state (copies land first).
crate::fields!(Gx { state, cp_regs, cp_cr, cp_sr, fifo, pe_regs, pe_isr, pe_token, pending, commands, primitives, vertices, bad_opcode });
