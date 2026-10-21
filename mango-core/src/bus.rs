//! The physical address space (YAGCD 4.1): 24 MB of main RAM, the hardware registers at
//! 0C000000h, and the GX FIFO's write-gather address at 0C008000h. Everything is big-endian.
//!
//! The hardware register blocks this build does not model yet keep a plain register file, so a
//! value written reads back; `unmodelled_io` counts those accesses.

use crate::ai::{AI_BASE, AI_SIZE, Ai};
use crate::di::{DI_BASE, DI_SIZE, Di};
use crate::dsp::{DSP_BASE, DSP_SIZE, Dsp};
use crate::exi::{EXI_BASE, EXI_SIZE, Exi};
use crate::gx::{CP_BASE, CP_SIZE, Gx, PE_BASE, PE_SIZE};
use crate::icache::{self, HID0_ICE, HID0_ICFI, HID0_ILOCK, ICache};
use crate::pi::{Pi, int};
use crate::si::{SI_BASE, SI_SIZE, Si};
use crate::vi::Vi;

pub const RAM_SIZE: usize = 24 * 1024 * 1024;

/// The hardware registers (YAGCD 4.1, chapter 5), as physical addresses.
pub const IO_BASE: u32 = 0x0C00_0000;
pub const IO_SIZE: u32 = 0x1_0000;
pub const VI_BASE: u32 = 0x0C00_2000;
pub const PI_BASE: u32 = 0x0C00_3000;
/// The write-gather pipe: any write to its first 8 bytes (a 64-bit store covers both words) goes
/// to the GX FIFO.
pub const GX_FIFO: u32 = 0x0C00_8000;
/// The locked half of the data cache (Gekko manual 3.x, HID2[LCE]) as software addresses it: 16 KB
/// at E0000000h, the address titles map it to with a BAT (YAGCD 4.1, "L2 Cache").
pub const LOCKED_BASE: u32 = 0xE000_0000;
pub const LOCKED_SIZE: u32 = 0x4000;

const WRITTEN_PAGES: usize = 8192;
/// `store_flags` bits: the page is in `written` (told to the renderer at its next run), and the
/// page holds compiled code (the JIT's; then `code_lines` says which 32-byte lines).
pub const WRITTEN: u8 = 1;
const CODE: u8 = 2;
const CODE_LINE_SHIFT: u32 = 5;

/// `Bus::jit_view`.
#[derive(Clone, Copy)]
pub struct JitView {
    pub ram: *mut u8,
    pub ram_fast: *const usize,
    pub store_flags: *const u8,
    /// The instruction cache's last line (`ICache::last_line`): a fetch from it changes nothing.
    pub icache_last: *const u32,
}

pub struct Bus {
    pub ram: Vec<u8>,
    /// The RAM the sized accesses reach directly: all of it, or none while a GPU copy is
    /// pending (gx::pending), so the fast path costs nothing extra and every access takes the
    /// slow path, which lands what it touches. `sync_fast` keeps it in step.
    ram_fast: usize,
    /// RAM pages (4 KB) written since the renderer was last told (`tell_written`), each once,
    /// and a flag per page, sized for 32 MB so that a masked index needs no bounds check. The
    /// renderer drops what it memoised from those pages (`Renderer::ram_written`). A sized
    /// write marks the page it starts in only; one that runs into the next page is covered by
    /// the renderer taking each page told as that page and the next.
    written: Vec<u32>,
    /// Per page: WRITTEN and CODE. A sized write's fast path is one load and one compare
    /// (`!= WRITTEN`); anything else takes `mark_cold`.
    store_flags: [u8; WRITTEN_PAGES],
    /// One bit per 32-byte line of RAM that compiled code was built from (empty until a JIT
    /// marks code), and the lines written since the JIT last looked (`take_code_writes`). Not
    /// state: the JIT drops every block when a state loads.
    code_lines: Vec<u64>,
    code_writes: Vec<u32>,
    pub vi: Vi,
    pub pi: Pi,
    pub exi: Exi,
    pub dsp: Dsp,
    pub si: Si,
    pub di: Di,
    pub gx: Gx,
    pub ai: Ai,
    /// The sound output (not state: a load starts it over).
    pub audio: crate::audio::Sink,
    /// The DVD audio stream on its way to `audio` (not state: restarted by a load).
    pub stream_out: crate::stream::StreamOut,
    /// The high half of a 16-bit write pair to a 32-bit register (EXI, SI), held for its low half.
    io32_high: Option<(u32, u16)>,
    /// The locked cache's 16 KB.
    pub locked: Vec<u8>,
    /// The register file behind the blocks not yet modelled (offsets from IO_BASE).
    io: Vec<u8>,
    /// The CPU's cycle count at the current access (for registers that read the beam position).
    pub now: u64,
    pub unmodelled_io: u64,
    /// Set by every access that is not RAM (hardware registers, the gather pipe): such an access
    /// can change a device's deadlines or the interrupt line, so the CPU's fast run loop polls
    /// again after it (`Cpu::run_fast`). Never read by `Cpu::step`; not state.
    pub events_dirty: bool,
    /// Accesses to unmodelled registers by physical address (reads, writes), for probes.
    pub unmodelled_log: std::collections::BTreeMap<u32, (u64, u64)>,
    /// Bytes written to the GX FIFO through the gather pipe.
    pub gx_fifo_bytes: u64,
    /// When set, the most recent hardware register accesses (probes and title bring-up).
    pub io_trace: Option<IoTrace>,
    /// The CPU's instruction cache (`icache`): machine state, kept here because filling a line
    /// reads RAM as the bus does (landing pending GPU copies first) and compiled code is told
    /// when a line it was built from leaves the cache.
    pub icache: ICache,
    /// JIT_CHECK: when set, each instruction cache set as it was before its first change
    /// (`icache_journal_take`), so a checked block's cache accesses can be undone and compared.
    icache_journal: Option<Vec<IcacheSet>>,
}

/// One instruction cache set as the journal keeps it: (set, tags, valid, PLRU, words).
pub type IcacheSet = (usize, [u32; icache::WAYS], u8, u8, [u32; icache::WAYS * 8]);

/// A ring of the last hardware register accesses.
#[derive(Clone, Debug, Default)]
pub struct IoTrace {
    pub capacity: usize,
    pub log: std::collections::VecDeque<IoAccess>,
}

#[derive(Clone, Copy, Debug)]
pub struct IoAccess {
    pub cycle: u64,
    pub pa: u32,
    pub value: u32,
    pub size: u8,
    pub write: bool,
}

impl Default for Bus {
    fn default() -> Self {
        Self::new()
    }
}

impl Bus {
    pub fn new() -> Self {
        Bus {
            ram: vec![0; RAM_SIZE],
            ram_fast: RAM_SIZE,
            written: Vec::new(),
            store_flags: [0; WRITTEN_PAGES],
            code_lines: Vec::new(),
            code_writes: Vec::new(),
            icache: ICache::default(),
            icache_journal: None,
            vi: Vi::new(),
            pi: Pi::new(),
            exi: Exi::new(),
            dsp: Dsp::new(),
            si: Si::new(),
            di: Di::new(None),
            gx: Gx::new(),
            ai: Ai::new(),
            audio: Default::default(),
            stream_out: Default::default(),
            io32_high: None,
            locked: vec![0; LOCKED_SIZE as usize],
            io: vec![0; IO_SIZE as usize],
            now: 0,
            unmodelled_io: 0,
            events_dirty: false,
            unmodelled_log: Default::default(),
            gx_fifo_bytes: 0,
            io_trace: None,
        }
    }

    /// Whether `pa` is in main RAM (the only place code can run from).
    pub fn is_memory(&self, pa: u32) -> bool {
        (pa as usize) < RAM_SIZE
    }

    /// The PI's interrupt output to the CPU (YAGCD 5.4.1: masked causes).
    pub fn interrupt_line(&self) -> bool {
        self.pi.line(self.sources())
    }

    /// The devices' interrupt lines, as INTSR bits.
    pub fn sources(&self) -> u32 {
        let mut s = 0;
        if self.vi.interrupt() {
            s |= int::VI;
        }
        if self.exi.interrupt() {
            s |= int::EXI;
        }
        if self.dsp.interrupt() {
            s |= int::DSP;
        }
        if self.si.interrupt() {
            s |= int::SI;
        }
        if self.di.interrupt() {
            s |= int::DI;
        }
        if self.gx.pe_token_interrupt() {
            s |= int::PE_TOKEN;
        }
        if self.gx.pe_finish_interrupt() {
            s |= int::PE_FINISH;
        }
        if self.gx.cp_interrupt() {
            s |= int::CP;
        }
        if self.ai.interrupt() {
            s |= int::AI;
        }
        s
    }

    /// Before RAM at `pa..pa + len` is read or written: land any GPU copy pending there
    /// (gx::pending). One branch while nothing is pending.
    #[inline(always)]
    fn before_ram(&mut self, pa: u32, len: u32) {
        if self.ram_fast == 0 {
            self.land_cold(pa, len);
        }
    }

    /// A sized write (at most 8 bytes) to RAM starting at `a`: its page joins `written` the
    /// first time, and a write over compiled code is recorded. One load and a branch.
    #[inline(always)]
    fn mark(&mut self, a: usize) {
        let p = (a >> 12) & (WRITTEN_PAGES - 1);
        if self.store_flags[p] != WRITTEN {
            self.mark_cold(a as u32, 8);
        }
    }

    #[cold]
    #[inline(never)]
    fn mark_cold(&mut self, a: u32, len: u32) {
        let p = (a as usize >> 12) & (WRITTEN_PAGES - 1);
        if self.store_flags[p] & WRITTEN == 0 {
            self.store_flags[p] |= WRITTEN;
            self.written.push(p as u32);
        }
        if self.store_flags[p] & CODE != 0 {
            self.code_check(a, len);
        }
    }

    /// Writes to `pa..pa + len` (DMA, the loader, a harness).
    fn mark_range(&mut self, pa: u32, len: u32) {
        if len == 0 {
            return;
        }
        let (first, last) = (pa as usize >> 12, (pa as usize + len as usize - 1) >> 12);
        for p in first..=last.min(first + WRITTEN_PAGES - 1) {
            if self.store_flags[p & (WRITTEN_PAGES - 1)] != WRITTEN {
                // This page's part of the range.
                let lo = (pa as usize).max(p << 12);
                let hi = (pa as usize + len as usize).min((p + 1) << 12);
                self.mark_cold(lo as u32, (hi - lo) as u32);
            }
        }
    }

    /// Record the code lines that `a..a + len` touches (a page marked CODE).
    fn code_check(&mut self, a: u32, len: u32) {
        let (first, last) = (a >> CODE_LINE_SHIFT, (a + len.max(1) - 1) >> CODE_LINE_SHIFT);
        for line in first..=last {
            let (w, b) = ((line / 64) as usize, line % 64);
            if self.code_lines.get(w).is_some_and(|x| x >> b & 1 != 0) && self.code_writes.last() != Some(&line) {
                self.code_writes.push(line);
            }
        }
    }

    /// Writes the CPU does not see coming, by the renderer (EFB copies to RAM): only compiled code
    /// cares (the renderer knows its own copies), so only the code lines are checked.
    fn code_written_range(&mut self, pa: u32, len: u32) {
        if self.code_lines.is_empty() || len == 0 || pa as usize >= RAM_SIZE {
            return;
        }
        let len = len.min(RAM_SIZE as u32 - pa);
        let (first, last) = (pa as usize >> 12, (pa as usize + len as usize - 1) >> 12);
        for p in first..=last {
            if self.store_flags[p] & CODE != 0 {
                let lo = (pa as usize).max(p << 12);
                let hi = (pa as usize + len as usize).min((p + 1) << 12);
                self.code_check(lo as u32, (hi - lo) as u32);
            }
        }
    }

    // ---- compiled code (the JIT, M6) -------------------------------------------------------------

    /// Raw views for compiled code's loads and stores (M6 step 4d), taken afresh for every block
    /// run. Compiled code uses them only as `read*`/`write*`'s fast paths do: RAM below
    /// `*ram_fast` (RAM_SIZE, or 0 while a GPU copy is pending), and a store only to a page whose
    /// `store_flags` byte is exactly `WRITTEN` (so `mark` would do nothing); everything else goes
    /// through the interpreter.
    ///
    /// SAFETY (for the caller): the pointers are derived from this `&mut Bus` and are valid only
    /// until the next reference to the Bus or its RAM is made. Compiled code takes the view, runs
    /// one block, and hands control back to anything holding `&mut Bus` only after the block
    /// returns; a helper the block calls that makes a `&mut Bus` (the interpreter's fallback)
    /// takes a fresh view from it before returning, and the block re-reads the pointers from its
    /// context at every access.
    pub fn jit_view(&mut self) -> JitView {
        JitView {
            ram: self.ram.as_mut_ptr(),
            ram_fast: &self.ram_fast,
            store_flags: self.store_flags.as_ptr(),
            icache_last: &self.icache.last_line,
        }
    }

    /// Compiled code was built from `pa..pa + len`: writes there are recorded from now on. The
    /// page before is marked too, so a write that starts there and runs into this one is seen.
    pub fn set_code(&mut self, pa: u32, len: u32) {
        if len == 0 || pa as usize >= RAM_SIZE {
            return;
        }
        if self.code_lines.is_empty() {
            self.code_lines = vec![0; (WRITTEN_PAGES << 12 >> CODE_LINE_SHIFT) / 64];
        }
        let len = len.min(RAM_SIZE as u32 - pa);
        for line in pa >> CODE_LINE_SHIFT..=(pa + len - 1) >> CODE_LINE_SHIFT {
            self.code_lines[(line / 64) as usize] |= 1 << (line % 64);
        }
        let (first, last) = ((pa as usize >> 12).saturating_sub(1), (pa as usize + len as usize - 1) >> 12);
        for p in first..=last {
            self.store_flags[p] |= CODE;
        }
    }

    /// No compiled code any more (the JIT flushed every block, or a state loaded).
    pub fn clear_code(&mut self) {
        for f in self.store_flags.iter_mut() {
            *f &= !CODE;
        }
        self.code_lines.clear();
        self.code_writes.clear();
    }

    /// Whether code lines were written since `take_code_writes` (one load: the JIT checks it
    /// after every store it cannot prove is not code, and at every block's end).
    #[inline(always)]
    pub fn code_written(&self) -> bool {
        !self.code_writes.is_empty()
    }

    /// The 32-byte lines (by address >> 5) of compiled code written since the last call.
    pub fn take_code_writes(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.code_writes)
    }

    // ---- the instruction cache (M6-ICACHE) -------------------------------------------------------

    /// An instruction fetch from RAM at `pa`: through the instruction cache when `ctl` (HID0, or 0
    /// for a cache-inhibited fetch) has ICE, else from RAM. A fetch from the line of the last hit
    /// is one compare.
    #[inline(always)]
    pub fn ifetch(&mut self, pa: u32, ctl: u32) -> u32 {
        if ctl & HID0_ICE != 0 {
            if pa >> 5 == self.icache.last_line {
                return self.icache.data[self.icache.last_at + ((pa >> 2) & 7) as usize];
            }
            return self.ifetch_cold(pa, ctl);
        }
        self.read32(pa)
    }

    /// A fetch from another line: a hit updates the PLRU bits; a miss fills the lowest invalid way
    /// or the PLRU victim from RAM (a pending GPU copy landed first), unless HID0[ILOCK], when it
    /// reads RAM and fills nothing (3.4.1.6).
    #[inline(never)]
    fn ifetch_cold(&mut self, pa: u32, ctl: u32) -> u32 {
        let line = pa >> 5;
        let set = ICache::set_of(line);
        let word = ((pa >> 2) & 7) as usize;
        let way = match self.icache.lookup(line) {
            Some(way) => {
                self.journal(set);
                self.icache.touch(set, way);
                way
            }
            None if ctl & HID0_ILOCK != 0 => return self.read32(pa),
            None => {
                let base = line << 5;
                self.before_ram(base, 32);
                let mut words = [0u32; 8];
                for (i, w) in words.iter_mut().enumerate() {
                    *w = u32::from_be_bytes(self.ram[base as usize + 4 * i..][..4].try_into().unwrap());
                }
                self.journal(set);
                let way = self.icache.victim(set);
                if self.icache.valid[set] >> way & 1 != 0 {
                    self.icache_leaving(set, way);
                }
                self.icache.fill(way, line, words);
                way
            }
        };
        self.icache.last_line = line;
        self.icache.last_at = (set * icache::WAYS + way) * 8;
        self.icache.data[self.icache.last_at + word]
    }

    /// What a fetch at `pa` would read, without touching the cache (compiled code, the idle-loop
    /// analysis): the cached word on a hit, RAM otherwise.
    pub fn ifetch_peek(&mut self, pa: u32, ctl: u32) -> u32 {
        if ctl & HID0_ICE != 0
            && let Some(way) = self.icache.lookup(pa >> 5)
        {
            return self.icache.words(ICache::set_of(pa >> 5), way)[((pa >> 2) & 7) as usize];
        }
        self.read32(pa)
    }

    /// `ifetch_peek` with RAM as it is (no pending GPU copy landed): for analysis only.
    pub fn ifetch_quiet(&self, pa: u32, ctl: u32) -> u32 {
        if ctl & HID0_ICE != 0
            && let Some(way) = self.icache.lookup(pa >> 5)
        {
            return self.icache.words(ICache::set_of(pa >> 5), way)[((pa >> 2) & 7) as usize];
        }
        self.ram_read32(pa)
    }

    /// A valid line leaves the cache (eviction, icbi, ICFI). Compiled code built from it while its
    /// bytes differed from RAM is stale from now on: tell the JIT, as for a write.
    fn icache_leaving(&mut self, set: usize, way: usize) {
        if self.code_lines.is_empty() {
            return;
        }
        let line = self.icache.tags[set * icache::WAYS + way];
        let (w, b) = ((line / 64) as usize, line % 64);
        if self.code_lines.get(w).is_some_and(|x| x >> b & 1 != 0) {
            let base = (line as usize) << 5;
            let same = self.icache.words(set, way).iter().enumerate().all(|(i, &v)| self.ram[base + 4 * i..][..4] == v.to_be_bytes());
            if !same && self.code_writes.last() != Some(&line) {
                self.code_writes.push(line);
            }
        }
    }

    /// `icbi` at physical `pa`: every way of its set (3.4.2.6), whatever HID0 says.
    pub fn icbi(&mut self, pa: u32) {
        let set = ICache::set_of(pa >> 5);
        for way in 0..icache::WAYS {
            if self.icache.valid[set] >> way & 1 != 0 {
                self.icache_leaving(set, way);
            }
        }
        self.icache.invalidate_set(set).for_each(drop);
    }

    /// HID0 was written (`v`): ICFI with ICE set invalidates the whole cache (3.4.1.4); any
    /// change of ICE or ILOCK is seen from the next fetch.
    pub fn hid0_written(&mut self, v: u32) {
        if v & HID0_ICFI != 0 && v & HID0_ICE != 0 {
            let lines: Vec<(usize, usize)> = self.icache.lines().map(|(s, w, _)| (s, w)).collect();
            for (set, way) in lines {
                self.icache_leaving(set, way);
            }
            self.icache.flash_invalidate();
        }
        self.icache.forget_last();
    }

    /// JIT_CHECK: keep each set as it was before its first change from now on.
    pub fn icache_journal_start(&mut self) {
        self.icache_journal = Some(Vec::new());
    }

    /// The sets kept since `icache_journal_start`, which stops journalling.
    pub fn icache_journal_take(&mut self) -> Vec<IcacheSet> {
        self.icache_journal.take().unwrap_or_default()
    }

    #[inline]
    fn journal(&mut self, set: usize) {
        if let Some(j) = &mut self.icache_journal
            && !j.iter().any(|e| e.0 == set)
        {
            j.push(Self::icache_set_of(&self.icache, set));
        }
    }

    fn icache_set_of(c: &ICache, set: usize) -> IcacheSet {
        let r = set * icache::WAYS..(set + 1) * icache::WAYS;
        let words: [u32; icache::WAYS * 8] = c.data[r.start * 8..r.end * 8].try_into().unwrap();
        (set, c.tags[r].try_into().unwrap(), c.valid[set], c.plru[set], words)
    }

    /// The sets as they are now (JIT_CHECK compares them after a replay).
    pub fn icache_sets(&self, sets: &[usize]) -> Vec<IcacheSet> {
        sets.iter().map(|&s| Self::icache_set_of(&self.icache, s)).collect()
    }

    /// Put sets back as `icache_sets` or the journal kept them.
    pub fn icache_restore(&mut self, sets: &[IcacheSet]) {
        for (set, tags, valid, plru, words) in sets.iter().rev() {
            let r = set * icache::WAYS..(set + 1) * icache::WAYS;
            self.icache.tags[r.clone()].copy_from_slice(tags);
            self.icache.valid[*set] = *valid;
            self.icache.plru[*set] = *plru;
            self.icache.data[r.start * 8..r.end * 8].copy_from_slice(words);
        }
        self.icache.forget_last();
    }

    /// The instruction cache's save-state section (`ICAC`, docs/M6-ICACHE.md "Save states"): per
    /// set and way a tag word (PA bits 0-19 in bits 31-12, bit 0 valid; 0 for an invalid way),
    /// the PLRU bits per set, then the shadows: the valid lines whose bytes differ from RAM now,
    /// as (the line's physical address, its 32 bytes) in ascending address order.
    pub fn icache_put(&self, w: &mut crate::state::Writer) {
        use crate::state::Field;
        let c = &self.icache;
        for set in 0..icache::SETS {
            for way in 0..icache::WAYS {
                let t = if c.valid[set] >> way & 1 != 0 { (c.tags[set * icache::WAYS + way] << 5) & 0xFFFF_F000 | 1 } else { 0 };
                t.put(w);
            }
        }
        c.plru.put(w);
        let mut shadows: Vec<(u32, [u8; 32])> = c
            .lines()
            .filter_map(|(set, way, line)| {
                let mut bytes = [0u8; 32];
                for (i, v) in c.words(set, way).iter().enumerate() {
                    bytes[4 * i..4 * i + 4].copy_from_slice(&v.to_be_bytes());
                }
                let base = (line as usize) << 5;
                (self.ram[base..base + 32] != bytes).then_some((line << 5, bytes))
            })
            .collect();
        shadows.sort_by_key(|s| s.0);
        (shadows.len() as u32).put(w);
        for (pa, bytes) in &shadows {
            pa.put(w);
            w.bytes(bytes);
        }
    }

    /// Read an `ICAC` section into a cache whose valid lines are rebuilt from RAM plus the
    /// shadows (`icache_apply`, once RAM has loaded).
    pub fn icache_get(r: &mut crate::state::Reader) -> Result<(ICache, Vec<(u32, [u8; 32])>), crate::state::StateError> {
        use crate::state::{Field, StateError};
        let mut c = ICache::default();
        for set in 0..icache::SETS {
            for way in 0..icache::WAYS {
                let mut t = 0u32;
                t.get(r)?;
                if t & 1 != 0 {
                    if t & 0xFFE != 0 {
                        return Err(StateError::Section(*b"ICAC"));
                    }
                    c.tags[set * icache::WAYS + way] = ((t & 0xFFFF_F000) | (set as u32) << 5) >> 5;
                    c.valid[set] |= 1 << way;
                } else if t != 0 {
                    return Err(StateError::Section(*b"ICAC"));
                }
            }
        }
        c.plru.get(r)?;
        let mut n = 0u32;
        n.get(r)?;
        let mut shadows = Vec::new();
        for _ in 0..n {
            let mut pa = 0u32;
            pa.get(r)?;
            let bytes: [u8; 32] = r.take(32)?.try_into().unwrap();
            if pa & 31 != 0 || c.lookup(pa >> 5).is_none() {
                return Err(StateError::Section(*b"ICAC"));
            }
            shadows.push((pa, bytes));
        }
        Ok((c, shadows))
    }

    /// Install a cache read by `icache_get`: valid lines from RAM, then the shadows over them.
    pub fn icache_apply(&mut self, mut c: ICache, shadows: &[(u32, [u8; 32])]) {
        let lines: Vec<(usize, usize, u32)> = c.lines().collect();
        for (set, way, line) in lines {
            let base = (line as usize) << 5;
            let i = (set * icache::WAYS + way) * 8;
            for k in 0..8 {
                c.data[i + k] = u32::from_be_bytes(self.ram[base + 4 * k..][..4].try_into().unwrap());
            }
        }
        for (pa, bytes) in shadows {
            let line = pa >> 5;
            let (set, way) = (ICache::set_of(line), c.lookup(line).unwrap());
            let i = (set * icache::WAYS + way) * 8;
            for k in 0..8 {
                c.data[i + k] = u32::from_be_bytes(bytes[4 * k..4 * k + 4].try_into().unwrap());
            }
        }
        c.forget_last();
        self.icache = c;
    }

    /// Before the GP runs (the renderer reads RAM only then): tell it which pages were written.
    #[inline(always)]
    fn tell_written(&mut self) {
        if !self.written.is_empty() {
            self.tell_written_cold();
        }
    }

    #[cold]
    #[inline(never)]
    fn tell_written_cold(&mut self) {
        self.gx.renderer.ram_written(&self.written);
        for &p in &self.written {
            self.store_flags[p as usize] &= !WRITTEN;
        }
        self.written.clear();
    }

    /// The bus's sections of a save state (`Gamecube::save_state`): RAM, each device, the rest.
    pub fn save_state(&mut self, w: &mut crate::state::Writer) {
        use crate::state::Field;
        w.section(b"RAM ", |w| w.bytes(&self.ram));
        w.section(b"VI  ", |w| self.vi.put(w));
        w.section(b"PI  ", |w| self.pi.put(w));
        w.section(b"EXI ", |w| self.exi.put(w));
        w.section(b"DSP ", |w| self.dsp.put(w));
        w.section(b"SI  ", |w| self.si.put(w));
        w.section(b"DI  ", |w| self.di.put(w));
        w.section(b"GX  ", |w| self.gx.put(w));
        w.section(b"AI  ", |w| self.ai.put(w));
        w.section(b"BUS ", |w| {
            self.io32_high.put(w);
            self.locked.put(w);
            self.io.put(w);
            self.now.put(w);
            self.unmodelled_io.put(w);
            self.gx_fifo_bytes.put(w);
        });
    }

    pub fn load_state(&mut self, r: &mut crate::state::Reader) -> Result<(), crate::state::StateError> {
        use crate::state::{Field, StateError};
        let ram = &mut self.ram;
        r.section(b"RAM ", |r| {
            if r.remaining() != ram.len() {
                return Err(StateError::Short);
            }
            ram.copy_from_slice(r.take(RAM_SIZE)?);
            Ok(())
        })?;
        r.section(b"VI  ", |r| self.vi.get(r))?;
        r.section(b"PI  ", |r| self.pi.get(r))?;
        r.section(b"EXI ", |r| self.exi.get(r))?;
        r.section(b"DSP ", |r| self.dsp.get(r))?;
        r.section(b"SI  ", |r| self.si.get(r))?;
        r.section(b"DI  ", |r| self.di.get(r))?;
        r.section(b"GX  ", |r| self.gx.get(r))?;
        self.gx.loaded();
        r.section(b"AI  ", |r| self.ai.get(r))?;
        r.section(b"BUS ", |r| {
            self.io32_high.get(r)?;
            self.locked.get(r)?;
            self.io.get(r)?;
            self.now.get(r)?;
            self.unmodelled_io.get(r)?;
            self.gx_fifo_bytes.get(r)
        })
    }

    /// After a state loads: no copy is pending, and every page counts as written, so nothing
    /// the renderer memoised survives.
    pub fn after_load(&mut self) {
        self.audio.restart(self.now);
        self.stream_out.restart(self.now);
        self.gx.copies_pending.set(&[]);
        self.sync_fast();
        self.mark_range(0, RAM_SIZE as u32);
    }

    /// After anything that can change what is pending (the command processor, a landing).
    #[inline(always)]
    fn sync_fast(&mut self) {
        self.ram_fast = if self.gx.copies_pending.any() { 0 } else { RAM_SIZE };
    }

    /// Out of line, so the accesses stay small enough to inline.
    #[cold]
    #[inline(never)]
    fn land_cold(&mut self, pa: u32, len: u32) {
        self.gx.land(&mut self.ram, pa, len);
        self.sync_fast();
    }

    /// A DI command completing: land what is pending over its DMA buffer, run it, and mark
    /// the buffer written.
    #[cold]
    #[inline(never)]
    fn di_complete(&mut self) {
        if let Some((a, n)) = self.di.dma_due(self.now) {
            self.before_ram(a, n);
        }
        if let Some((a, n)) = self.di.tick(self.now, &mut self.ram) {
            self.mark_range(a, n);
        }
    }

    /// Land the GPU copies pending over `pa..pa + len` (the VI's scan-out of RAM, a harness).
    pub fn land(&mut self, pa: u32, len: u32) {
        self.before_ram(pa, len);
    }

    /// Land every pending GPU copy (save states, a harness comparing RAM).
    pub fn land_all(&mut self) {
        self.gx.land_all(&mut self.ram);
        self.sync_fast();
    }

    /// The picture the renderer holds (`Renderer::frame`), or None when the VI scans RAM.
    pub fn renderer_frame(&mut self, layout: &crate::vi::ScanLayout) -> Option<(u32, u32, Vec<u8>)> {
        let f = self.gx.frame(layout, &mut self.ram);
        self.sync_fast();
        f
    }

    /// A field ended: the renderer writes the copies that have arrived.
    pub fn end_field(&mut self) {
        if self.ram_fast == 0 {
            self.gx.end_field(&mut self.ram);
            self.sync_fast();
        }
        self.audio_pump();
    }

    /// Play the audio DMA up to now into `audio` (landing GPU copies over the block first).
    #[cold]
    #[inline(never)]
    pub fn audio_pump(&mut self) {
        let (a, n) = self.dsp.audio_range();
        self.before_ram(a, n);
        let rate32 = self.ai.dsp_32k();
        self.dsp.pump(self.now, &self.ram, &mut self.audio, rate32);
        // The DVD audio stream, mixed in by time (`stream`).
        let (playing, afr, vr) = (self.ai.stream_playing(), self.ai.stream_32k(), self.ai.volume());
        let open = self.di.cover_open();
        let disc = &mut self.di.disc;
        let mut read = |off: u64, buf: &mut [u8]| !open && disc.as_mut().is_some_and(|d| d.read(off, buf).is_ok());
        self.stream_out.pump(self.now, playing, afr, vr, &mut self.di.stream, &mut read);
        let made = self.audio.made();
        self.stream_out.mix(&mut self.audio.frames, made);
    }

    /// The first cycle at which `tick` can do anything: the earliest device deadline. Every
    /// device that keeps time on its own is here; the rest change only when the CPU accesses
    /// them (which sets `events_dirty`), and the VI's display interrupts and SI's vblank come at
    /// the line and field boundaries `Gamecube::run_frame` stops at.
    pub fn next_event(&self) -> u64 {
        self.dsp.next_event().min(self.di.next_event()).min(self.ai.next_event())
    }

    /// Whether a GPU copy is pending (an access to RAM may then land it, changing RAM).
    pub fn copies_pending(&self) -> bool {
        self.ram_fast == 0
    }

    /// Advance the devices that keep time on their own to `now` (the CPU calls it each step).
    pub fn tick(&mut self) {
        if self.dsp.audio_due(self.now) {
            self.audio_pump();
        }
        if self.dsp.zelda_request_due(self.now) {
            self.dsp.zelda_request();
        }
        if self.di.due(self.now) {
            self.di_complete();
        }
        self.ai.tick(self.now);
    }

    /// Emulated seconds since power-on (the CPU clock, 486 MHz), for the RTC.
    fn seconds(&self) -> u32 {
        (self.now / 486_000_000) as u32
    }

    // ---- RAM helpers for the loader and the harness (physical addresses, no side effects) ------
    // (The mutable ones land pending GPU copies first; `ram_slice` and `ram_read32` see RAM as
    // it is, so a harness comparing RAM calls `land_all` first.)

    pub fn ram_slice(&self, pa: u32, len: usize) -> &[u8] {
        let a = pa as usize;
        &self.ram[a..a + len]
    }

    pub fn ram_slice_mut(&mut self, pa: u32, len: usize) -> &mut [u8] {
        self.before_ram(pa, len as u32);
        self.mark_range(pa, len as u32);
        let a = pa as usize;
        &mut self.ram[a..a + len]
    }

    pub fn ram_read32(&self, pa: u32) -> u32 {
        let a = pa as usize;
        u32::from_be_bytes(self.ram[a..a + 4].try_into().unwrap())
    }

    pub fn ram_write32(&mut self, pa: u32, v: u32) {
        self.before_ram(pa, 4);
        self.mark_range(pa, 4);
        let a = pa as usize;
        self.ram[a..a + 4].copy_from_slice(&v.to_be_bytes());
    }

    fn locked_index(pa: u32) -> Option<usize> {
        pa.checked_sub(LOCKED_BASE).filter(|o| *o < LOCKED_SIZE).map(|o| o as usize)
    }

    /// dcbz_l: zero the 32-byte line at `pa` (in the locked cache when it lies there; any other
    /// address is zeroed in memory, an approximation: CLEAN-ROOM).
    pub fn locked_cache_zero(&mut self, pa: u32) {
        let pa = pa & !31;
        if let Some(i) = Self::locked_index(pa) {
            self.locked[i..i + 32].fill(0);
        } else if (pa as usize) + 32 <= RAM_SIZE {
            self.before_ram(pa, 32);
            self.mark(pa as usize);
            self.ram[pa as usize..pa as usize + 32].fill(0);
        }
    }

    /// One 32-byte line of a locked-cache DMA (Gekko manual 9.3.1): from memory at `mem` into the
    /// locked cache at `lc` (`load`), or back. `false` if `lc` misses the locked cache.
    pub fn locked_dma_line(&mut self, mem: u32, lc: u32, load: bool) -> bool {
        let Some(i) = Self::locked_index(lc & !31) else {
            return false;
        };
        for k in 0..32 {
            if load {
                self.locked[i + k] = self.read8(mem + k as u32);
            } else {
                let v = self.locked[i + k];
                self.write8(mem + k as u32, v);
            }
        }
        true
    }

    // ---- sized accesses -------------------------------------------------------------------------

    #[inline(always)]
    pub fn read8(&mut self, pa: u32) -> u8 {
        if (pa as usize) < self.ram_fast {
            return self.ram[pa as usize];
        }
        self.read8_slow(pa)
    }

    #[inline(never)]
    fn read8_slow(&mut self, pa: u32) -> u8 {
        if (pa as usize) < RAM_SIZE {
            self.land_cold(pa, 1);
            return self.ram[pa as usize];
        }
        if let Some(i) = Self::locked_index(pa) {
            return self.locked[i];
        }
        let h = self.read16(pa & !1);
        if pa & 1 == 0 { (h >> 8) as u8 } else { h as u8 }
    }

    #[inline(always)]
    pub fn read16(&mut self, pa: u32) -> u16 {
        let a = pa as usize;
        if a + 1 < self.ram_fast {
            return u16::from_be_bytes([self.ram[a], self.ram[a + 1]]);
        }
        self.read16_slow(pa)
    }

    #[inline(never)]
    fn read16_slow(&mut self, pa: u32) -> u16 {
        let a = pa as usize;
        if a + 1 < RAM_SIZE {
            self.land_cold(pa, 2);
            return u16::from_be_bytes([self.ram[a], self.ram[a + 1]]);
        }
        if (IO_BASE..IO_BASE + IO_SIZE).contains(&pa) {
            let v = self.io_read16(pa - IO_BASE);
            self.trace(pa, v as u32, 2, false);
            return v;
        }
        if let Some(i) = Self::locked_index(pa) {
            return u16::from_be_bytes([self.locked[i], self.locked[(i + 1) % LOCKED_SIZE as usize]]);
        }
        0
    }

    #[inline(always)]
    pub fn read32(&mut self, pa: u32) -> u32 {
        let a = pa as usize;
        if a + 3 < self.ram_fast {
            return u32::from_be_bytes(self.ram[a..a + 4].try_into().unwrap());
        }
        self.read32_slow(pa)
    }

    #[inline(never)]
    fn read32_slow(&mut self, pa: u32) -> u32 {
        let a = pa as usize;
        if a + 3 < RAM_SIZE {
            self.land_cold(pa, 4);
            return u32::from_be_bytes(self.ram[a..a + 4].try_into().unwrap());
        }
        if let Some(v) = self.io32_read(pa) {
            self.trace(pa, v, 4, false);
            return v;
        }
        ((self.read16(pa) as u32) << 16) | self.read16(pa.wrapping_add(2)) as u32
    }

    pub fn read64(&mut self, pa: u32) -> u64 {
        ((self.read32(pa) as u64) << 32) | self.read32(pa.wrapping_add(4)) as u64
    }

    #[inline(always)]
    pub fn write8(&mut self, pa: u32, v: u8) {
        if (pa as usize) < self.ram_fast {
            self.mark(pa as usize);
            self.ram[pa as usize] = v;
            return;
        }
        self.write8_slow(pa, v)
    }

    #[inline(never)]
    fn write8_slow(&mut self, pa: u32, v: u8) {
        if (pa as usize) < RAM_SIZE {
            self.land_cold(pa, 1);
            self.mark(pa as usize);
            self.ram[pa as usize] = v;
        } else if let Some(i) = Self::locked_index(pa) {
            self.locked[i] = v;
        } else if pa & !7 == GX_FIFO {
            self.gather(&[v]);
        } else if (IO_BASE..IO_BASE + IO_SIZE).contains(&pa) {
            // Byte writes to a 16-bit register replace that byte.
            let h = self.io_read16((pa & !1) - IO_BASE);
            let h = if pa & 1 == 0 { (h & 0x00FF) | (v as u16) << 8 } else { (h & 0xFF00) | v as u16 };
            self.io_write16((pa & !1) - IO_BASE, h);
        }
    }

    #[inline(always)]
    pub fn write16(&mut self, pa: u32, v: u16) {
        let a = pa as usize;
        if a + 1 < self.ram_fast {
            self.mark(a);
            self.ram[a..a + 2].copy_from_slice(&v.to_be_bytes());
            return;
        }
        self.write16_slow(pa, v)
    }

    #[inline(never)]
    fn write16_slow(&mut self, pa: u32, v: u16) {
        let a = pa as usize;
        if a + 1 < RAM_SIZE {
            self.land_cold(pa, 2);
            self.mark(a);
            self.ram[a..a + 2].copy_from_slice(&v.to_be_bytes());
        } else if Self::locked_index(pa).is_some() {
            self.write8(pa, (v >> 8) as u8);
            self.write8(pa.wrapping_add(1), v as u8);
        } else if pa & !7 == GX_FIFO {
            self.gather(&v.to_be_bytes());
        } else if (IO_BASE..IO_BASE + IO_SIZE).contains(&pa) {
            self.trace(pa, v as u32, 2, true);
            self.io_write16(pa - IO_BASE, v);
        }
    }

    fn trace(&mut self, pa: u32, value: u32, size: u8, write: bool) {
        if let Some(t) = &mut self.io_trace {
            if t.log.len() >= t.capacity.max(1) {
                t.log.pop_front();
            }
            t.log.push_back(IoAccess { cycle: self.now, pa, value, size, write });
        }
    }

    #[inline(always)]
    pub fn write32(&mut self, pa: u32, v: u32) {
        let a = pa as usize;
        if a + 3 < self.ram_fast {
            self.mark(a);
            self.ram[a..a + 4].copy_from_slice(&v.to_be_bytes());
            return;
        }
        self.write32_slow(pa, v)
    }

    #[inline(never)]
    fn write32_slow(&mut self, pa: u32, v: u32) {
        let a = pa as usize;
        if a + 3 < RAM_SIZE {
            self.land_cold(pa, 4);
            self.mark(a);
            self.ram[a..a + 4].copy_from_slice(&v.to_be_bytes());
        } else if pa & !7 == GX_FIFO {
            self.gather(&v.to_be_bytes());
        } else if self.io32_write(pa, v) {
            self.trace(pa, v, 4, true);
        } else {
            self.write16(pa, (v >> 16) as u16);
            self.write16(pa.wrapping_add(2), v as u16);
        }
    }

    pub fn write64(&mut self, pa: u32, v: u64) {
        self.write32(pa, (v >> 32) as u32);
        self.write32(pa.wrapping_add(4), v as u32);
    }

    /// The write-gather pipe (YAGCD 5.4.1.1): bytes go to RAM at the PI FIFO's write pointer, which
    /// wraps from the end (exclusive) to the base; the CP follows when linked.
    fn gather(&mut self, bytes: &[u8]) {
        self.events_dirty = true;
        self.gx_fifo_bytes += bytes.len() as u64;
        let (base, end, mut wp) = self.pi.fifo();
        let limit = crate::gx::fifo_limit(end);
        for &b in bytes {
            if (wp as usize) < RAM_SIZE {
                self.before_ram(wp, 1);
                self.mark(wp as usize);
                self.ram[wp as usize] = b;
            }
            wp += 1;
            if end > base && wp >= limit {
                wp = base;
            }
        }
        self.pi.set_fifo_wp(wp);
        self.tell_written();
        self.gx.pi_wrote(wp, &mut self.ram);
        self.sync_fast();
        self.take_copies_issued();
    }

    /// EFB copies the command processor just ran write RAM the CPU did not: compiled code there
    /// is dropped.
    #[inline(always)]
    fn take_copies_issued(&mut self) {
        if !self.gx.copies_issued.is_empty() {
            for (a, n) in std::mem::take(&mut self.gx.copies_issued) {
                self.code_written_range(a, n);
            }
        }
    }

    // ---- 32-bit register blocks (EXI, SI) ----------------------------------------------------------

    fn is_io32(pa: u32) -> bool {
        (EXI_BASE..EXI_BASE + EXI_SIZE).contains(&pa)
            || (SI_BASE..SI_BASE + SI_SIZE).contains(&pa)
            || (DI_BASE..DI_BASE + DI_SIZE).contains(&pa)
            || (AI_BASE..AI_BASE + AI_SIZE).contains(&pa)
    }

    fn io32_read(&mut self, pa: u32) -> Option<u32> {
        self.events_dirty = true;
        if (EXI_BASE..EXI_BASE + EXI_SIZE).contains(&pa) {
            return Some(self.exi.read32(pa - EXI_BASE));
        }
        if (SI_BASE..SI_BASE + SI_SIZE).contains(&pa) {
            return Some(self.si.read32(pa - SI_BASE));
        }
        if (DI_BASE..DI_BASE + DI_SIZE).contains(&pa) {
            return Some(self.di.read32(pa - DI_BASE));
        }
        if (AI_BASE..AI_BASE + AI_SIZE).contains(&pa) {
            return Some(self.ai.read32(pa - AI_BASE, self.now));
        }
        None
    }

    /// A register's value without a read's side effects (for half writes).
    fn io32_peek(&self, pa: u32) -> u32 {
        if (EXI_BASE..EXI_BASE + EXI_SIZE).contains(&pa) {
            return self.exi.read32(pa - EXI_BASE);
        }
        if (DI_BASE..DI_BASE + DI_SIZE).contains(&pa) {
            return self.di.read32(pa - DI_BASE);
        }
        if (AI_BASE..AI_BASE + AI_SIZE).contains(&pa) {
            return self.ai.read32(pa - AI_BASE, self.now);
        }
        self.si.clone().read32(pa - SI_BASE)
    }

    fn io32_write(&mut self, pa: u32, v: u32) -> bool {
        self.events_dirty = true;
        if (EXI_BASE..EXI_BASE + EXI_SIZE).contains(&pa) {
            let seconds = self.seconds();
            if let Some((a, n)) = self.exi.dma_range(pa - EXI_BASE, v) {
                self.before_ram(a, n);
                self.mark_range(a, n);
            }
            self.exi.write32(pa - EXI_BASE, v, &mut self.ram, seconds);
            return true;
        }
        if (SI_BASE..SI_BASE + SI_SIZE).contains(&pa) {
            self.si.write32(pa - SI_BASE, v);
            return true;
        }
        if (DI_BASE..DI_BASE + DI_SIZE).contains(&pa) {
            let now = self.now;
            self.di.write32(pa - DI_BASE, v, now);
            return true;
        }
        if (AI_BASE..AI_BASE + AI_SIZE).contains(&pa) {
            let now = self.now;
            if pa == AI_BASE {
                self.audio_pump();
            }
            self.ai.write32(pa - AI_BASE, v, now);
            return true;
        }
        false
    }

    // ---- hardware registers -----------------------------------------------------------------------

    fn io_read16(&mut self, off: u32) -> u16 {
        self.events_dirty = true;
        let pa = IO_BASE + off;
        if (VI_BASE..VI_BASE + 0x100).contains(&pa) {
            return self.vi.read16(pa - VI_BASE, self.now);
        }
        if (PI_BASE..PI_BASE + 0x100).contains(&pa) {
            return self.pi.read16(pa - PI_BASE, self.sources());
        }
        if (DSP_BASE..DSP_BASE + DSP_SIZE).contains(&pa) {
            return self.dsp.read16(pa - DSP_BASE, self.now);
        }
        if (CP_BASE..CP_BASE + CP_SIZE).contains(&pa) {
            return self.gx.cp_read16(pa - CP_BASE);
        }
        if (PE_BASE..PE_BASE + PE_SIZE).contains(&pa) {
            return self.gx.pe_read16(pa - PE_BASE);
        }
        if let Some(r) = self.io32_read(pa & !3) {
            return if pa & 2 == 0 { (r >> 16) as u16 } else { r as u16 };
        }
        self.unmodelled_io += 1;
        self.unmodelled_log.entry(pa).or_default().0 += 1;
        let o = off as usize & !1;
        u16::from_be_bytes([self.io[o], self.io[o + 1]])
    }

    fn io_write16(&mut self, off: u32, v: u16) {
        self.events_dirty = true;
        let pa = IO_BASE + off;
        if (VI_BASE..VI_BASE + 0x100).contains(&pa) {
            return self.vi.write16(pa - VI_BASE, v);
        }
        if (PI_BASE..PI_BASE + 0x100).contains(&pa) {
            return self.pi.write16(pa - PI_BASE, v);
        }
        if (DSP_BASE..DSP_BASE + DSP_SIZE).contains(&pa) {
            let now = self.now;
            // What has played so far is read before a mail (the HLE may write RAM) or a change
            // to the audio DMA.
            if matches!(pa - DSP_BASE, 0x02 | 0x30 | 0x32 | 0x36) {
                self.audio_pump();
            }
            if let Some((a, n)) = self.dsp.dma_range(pa - DSP_BASE, v) {
                self.before_ram(a, n);
                self.mark_range(a, n);
            }
            let rate32 = self.ai.dsp_32k();
            if pa - DSP_BASE == 0x02 && self.ram_fast == 0 {
                // A mail may make the HLE read and write RAM anywhere (an AX list, its PBs).
                self.land_all();
            }
            self.dsp.write16(pa - DSP_BASE, v, &mut self.ram, now, rate32);
            for (a, n) in std::mem::take(&mut self.dsp.written) {
                self.mark_range(a, n);
            }
            return;
        }
        if (CP_BASE..CP_BASE + CP_SIZE).contains(&pa) {
            self.tell_written();
            let r = self.gx.cp_write16(pa - CP_BASE, v, &mut self.ram);
            self.sync_fast();
            self.take_copies_issued();
            return r;
        }
        if (PE_BASE..PE_BASE + PE_SIZE).contains(&pa) {
            return self.gx.pe_write16(pa - PE_BASE, v);
        }
        if Self::is_io32(pa) {
            // A 32-bit register written as halves: the high half waits for the low one; a lone
            // low half keeps the register's high half.
            let reg = pa & !3;
            if pa & 2 == 0 {
                self.io32_high = Some((reg, v));
                return;
            }
            let high = match self.io32_high.take() {
                Some((r, h)) if r == reg => h,
                _ => (self.io32_peek(reg) >> 16) as u16,
            };
            self.io32_write(reg, (high as u32) << 16 | v as u32);
            return;
        }
        self.unmodelled_io += 1;
        self.unmodelled_log.entry(pa).or_default().1 += 1;
        let o = off as usize & !1;
        self.io[o..o + 2].copy_from_slice(&v.to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gx_fifo_wraps_after_the_line_its_end_register_names() {
        // A 64-byte FIFO at 1000h with its end registers at the last word (base + size - 4), as
        // Melee programs them (observed); the CP linked and reading.
        let mut bus = Bus::new();
        let (base, end) = (0x1000u32, 0x103Cu32);
        bus.write32(PI_BASE + 0x0C, base);
        bus.write32(PI_BASE + 0x10, end);
        bus.write32(PI_BASE + 0x14, base);
        for (off, v) in [(0x20, base), (0x24, end), (0x34, base), (0x38, base)] {
            bus.write16(0x0C00_0000 + off, v as u16);
            bus.write16(0x0C00_0000 + off + 2, (v >> 16) as u16);
        }
        bus.write16(0x0C00_0002, 0x11);
        // 40 BP writes of 5 bytes: 200 bytes, wrapping three times.
        for i in 0..40u32 {
            bus.write8(GX_FIFO, 0x61);
            bus.write32(GX_FIFO, 0xF2 << 24 | i);
        }
        assert_eq!(bus.gx.commands, 40);
        assert_eq!(bus.gx.state.bp[0xF2], 39);
        assert_eq!(bus.pi.fifo().2, base + 200 % 0x40);
    }

    /// RAM writes reach the renderer as pages, each once, before the GP next runs, and a
    /// page is told again only after it is written again.
    #[test]
    fn writes_over_compiled_code_are_recorded_by_line() {
        let mut bus = Bus::new();
        bus.set_code(0x8040, 0x40); // lines 0x402 and 0x403
        // Data beside the code, in the same page: a bitmap test, nothing recorded.
        bus.write32(0x8000, 1);
        bus.write32(0x80A0, 1);
        assert!(!bus.code_written());
        // Over the code: its line, once however often it is written in a row.
        bus.write32(0x8044, 2);
        bus.write8(0x8045, 2);
        assert_eq!(bus.take_code_writes(), vec![0x402]);
        // The page told to the renderer keeps its CODE bit: the next write is still seen.
        bus.write16(0x0C00_0002, 0);
        bus.write32(0x8060, 3);
        assert_eq!(bus.take_code_writes(), vec![0x403]);
        // A write that starts in the page before and runs into the code's page.
        bus.set_code(0xA000, 4);
        bus.write32(0x9FFE, 4);
        assert_eq!(bus.take_code_writes(), vec![0x500]);
        // DMA, dcbz and the harness's slices go through mark_range.
        bus.ram_slice_mut(0x7FF0, 0x80).fill(9);
        assert_eq!(bus.take_code_writes(), vec![0x402, 0x403]);
        bus.locked_cache_zero(0x8040);
        assert_eq!(bus.take_code_writes(), vec![0x402]);
        // After a flush nothing is code.
        bus.clear_code();
        bus.write32(0x8044, 5);
        assert!(!bus.code_written());
    }

    #[test]
    fn written_pages_are_told_before_the_gp_runs() {
        use std::sync::{Arc, Mutex};
        struct Told(Arc<Mutex<Vec<Vec<u32>>>>);
        impl crate::gx::Renderer for Told {
            fn ram_written(&mut self, pages: &[u32]) {
                let mut p = pages.to_vec();
                p.sort();
                self.0.lock().unwrap().push(p);
            }
        }
        let told = Arc::new(Mutex::new(Vec::new()));
        let mut bus = Bus::new();
        bus.gx.renderer = Box::new(Told(told.clone()));
        bus.write32(0x5000, 1);
        bus.write8(0x5FFF, 2);
        bus.write16(0x7FFF, 3); // runs into page 8: told as 7 (the renderer covers the next)
        bus.write32(0x9FFE, 4); // into A: told as 9
        bus.locked_cache_zero(0x20000);
        bus.ram_slice_mut(0x30000, 0x2000).fill(5);
        assert!(told.lock().unwrap().is_empty(), "nothing is told until the GP runs");
        // A CP register write: the GP may run.
        bus.write16(0x0C00_0002, 0);
        bus.write16(0x0C00_0002, 0);
        bus.write32(0x5004, 6);
        bus.write16(0x0C00_0002, 0);
        let t = told.lock().unwrap();
        assert_eq!(*t, vec![vec![5, 7, 9, 0x20, 0x30, 0x31], vec![5]]);
    }
}
