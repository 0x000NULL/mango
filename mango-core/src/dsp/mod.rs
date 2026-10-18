//! The DSP interface (YAGCD 5.6): the mailboxes, the control register, ARAM and its DMA, and the
//! audio DMA that feeds the AI. The DSP itself is HLE (no DSP ROM, ever); until the microcode HLE
//! arrives (M5) mail to the DSP is logged and answered by `hle`.
//!
//! Our choices (CLEAN-ROOM): a reset completes at once; an ARAM DMA completes inside the write that
//! starts it and raises ARINT; an audio DMA block takes the time it plays for at 32 kHz stereo
//! 16-bit (4 bytes a sample), then raises AIDINT and starts the block again from the latched
//! address, as the AI keeps playing.

pub mod adpcm;

pub const DSP_BASE: u32 = 0x0C00_5000;
pub const DSP_SIZE: u32 = 0x200;
pub const ARAM_SIZE: usize = 16 * 1024 * 1024;
/// The mail the HLE DSP sends after a reset (bit 31 is the mailbox's own flag).
pub const RESET_MAIL: u32 = 0;

/// AI DSP CSR bits (YAGCD 5.6).
pub mod csr {
    pub const RES: u16 = 1 << 0;
    pub const PIINT: u16 = 1 << 1;
    pub const HALT: u16 = 1 << 2;
    pub const AIDINT: u16 = 1 << 3;
    pub const AIDINTMASK: u16 = 1 << 4;
    pub const ARINT: u16 = 1 << 5;
    pub const ARINTMASK: u16 = 1 << 6;
    pub const DSPINT: u16 = 1 << 7;
    pub const DSPINTMASK: u16 = 1 << 8;
    pub const DMA_BUSY: u16 = 1 << 9;
    pub const RESET2: u16 = 1 << 11;
    pub const STATUS: u16 = AIDINT | ARINT | DSPINT;
}

/// CPU cycles per audio sample at 32 kHz (486 MHz / 32000).
const CYCLES_PER_SAMPLE: u64 = 486_000_000 / 32_000;

#[derive(Clone, Debug)]
pub struct Dsp {
    /// CPU -> DSP mailbox (bit 31: not yet taken).
    pub to_dsp: u32,
    /// DSP -> CPU mailbox (bit 31: new mail).
    pub to_cpu: u32,
    /// Mail the DSP has still to deliver to the CPU, oldest first.
    pub outbox: std::collections::VecDeque<u32>,
    pub csr: u16,
    pub aram: Vec<u8>,
    ar_regs: [u16; 0x20],
    /// Audio DMA: the latched start, the length in bytes, playing, and when the block ends.
    ai_start: u32,
    ai_len: u32,
    ai_playing: bool,
    ai_block_end: u64,
    ai_block_start: u64,
    /// Every mail the CPU has sent (for the HLE and for probes).
    pub mail_log: Vec<u32>,
    /// Reset, waiting to run.
    greeting_pending: bool,
    /// A boot-task command whose value is the next mail.
    boot_cmd: Option<u32>,
    /// The task the CPU booted last.
    pub task: Task,
    /// A command arriving for a READY_AFTER_INIT microcode: words still to come, and its first.
    cmd_left: u32,
    cmd_first: Option<u32>,
    /// An AX command list header (BABExxxxh) waiting for its address.
    ax_header: Option<u32>,
    /// AX command lists the CPU has handed over (diagnostics).
    pub ax_lists: u64,
}

/// A DSP task as the boot mails describe it.
#[derive(Clone, Debug, Default)]
pub struct Task {
    pub iram_mmem: u32,
    pub iram_addr: u32,
    pub iram_len: u32,
    pub dram_mmem: u32,
    pub init_vector: u32,
    /// FNV-1a 64 of the IRAM image (identifies the microcode).
    pub ucode_hash: Option<u64>,
    pub started: u32,
}

/// The mail a started task sends (see `hle_receive`).
pub const TASK_INIT_MAIL: u32 = 0xDCD1_0000;

/// Microcodes, by the FNV-1a 64 of their IRAM image, that post a second mail of their own after
/// the task greeting: Wind Waker's (observed: its init callback polls the CPU mailbox for one more
/// mail, reads it without checking the value and marks the DSP ready).
const READY_AFTER_INIT: &[u64] = &[0x1997_EE43_D0E0_9515];

/// That second mail. The init callback does not look at it. Its replies are checked for the high
/// half F355h, and (low & FF00h) = FF00h marks a mail
/// that is not a command reply, so ours is F355FF00h (CLEAN-ROOM).
pub const READY_MAIL: u32 = 0xF355_FF00;

/// AX microcodes, by hash: Melee's.
const AX_UCODES: &[u64] = &[0x22F5_50C4_A656_EDE8];

/// The DSP handing the CPU back its turn (the task manager's DSP interrupt handler calls the
/// task's resume callback, task+2Ch, for this mail).
pub const TASK_RESUME_MAIL: u32 = 0xDCD1_0001;

/// A task's request to the CPU (the DSP interrupt handler passes this mail to the task's
/// request callback, which then reads one more mail).
pub const TASK_REQUEST_MAIL: u32 = 0xDCD1_0004;

/// A command reply, after TASK_REQUEST_MAIL: F355h (the high half Wind Waker's mail callback checks) and the
/// command's id in the low half.
pub const REPLY_BASE: u32 = 0xF355_0000;

fn fnv1a64(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01B3))
}

impl Default for Dsp {
    fn default() -> Self {
        Self::new()
    }
}

impl Dsp {
    pub fn new() -> Self {
        Dsp {
            to_dsp: 0,
            to_cpu: 0,
            outbox: Default::default(),
            csr: 0,
            aram: vec![0; ARAM_SIZE],
            ar_regs: [0; 0x20],
            ai_start: 0,
            ai_len: 0,
            ai_playing: false,
            ai_block_end: 0,
            ai_block_start: 0,
            mail_log: Vec::new(),
            greeting_pending: false,
            boot_cmd: None,
            cmd_left: 0,
            cmd_first: None,
            ax_header: None,
            ax_lists: 0,

            task: Task::default(),
        }
    }

    /// The cycle `tick` next acts at (`Bus::next_event`): the audio DMA block's end.
    pub fn next_event(&self) -> u64 {
        if self.ai_playing && self.ai_len != 0 { self.ai_block_end } else { u64::MAX }
    }

    /// Advance the audio DMA to `now`.
    pub fn tick(&mut self, now: u64) {
        if self.ai_playing && self.ai_len != 0 && now >= self.ai_block_end {
            self.csr |= csr::AIDINT;
            let block = self.block_cycles();
            // Whole blocks elapsed since the last end (a long gap without accesses).
            let late = (now - self.ai_block_end) / block;
            self.ai_block_start = self.ai_block_end + late * block;
            self.ai_block_end = self.ai_block_start + block;
        }
    }

    fn block_cycles(&self) -> u64 {
        (self.ai_len as u64 / 4).max(1) * CYCLES_PER_SAMPLE
    }

    /// The DSP line into the PI.
    pub fn interrupt(&self) -> bool {
        let c = self.csr;
        (c & csr::DSPINT != 0 && c & csr::DSPINTMASK != 0)
            || (c & csr::ARINT != 0 && c & csr::ARINTMASK != 0)
            || (c & csr::AIDINT != 0 && c & csr::AIDINTMASK != 0)
    }

    pub fn read16(&mut self, off: u32, now: u64) -> u16 {
        match off {
            0x00 => (self.to_dsp >> 16) as u16,
            0x02 => self.to_dsp as u16,
            0x04 => {
                self.fill_mailbox();
                (self.to_cpu >> 16) as u16
            }
            0x06 => {
                // Reading the low half takes the mail.
                let v = self.to_cpu as u16;
                self.to_cpu &= !0x8000_0000;
                v
            }
            0x0A => self.csr,
            // The audio DMA's start and control read back as written (Melee sets the play bit
            // by a read-modify-write of the length).
            0x30 => (self.ai_start >> 16) as u16,
            0x32 => self.ai_start as u16,
            0x36 => (self.ai_len / 32) as u16 | if self.ai_playing { 0x8000 } else { 0 },
            0x3A => {
                // AI DMA bytes left in the block now playing.
                if !self.ai_playing || self.ai_len == 0 {
                    return 0;
                }
                let done = (now.saturating_sub(self.ai_block_start) / CYCLES_PER_SAMPLE) * 4;
                (self.ai_len.saturating_sub(done as u32) / 32) as u16
            }
            // AR_MODE: titles wait for bit 0 after ARAM init (Wind Waker); YAGCD gives no bits. Ours
            // reads it as "ARAM ready", always set. Our choice: CLEAN-ROOM.
            0x16 => self.ar_regs[3] | 1,
            o if (0x10..0x50).contains(&o) => self.ar_regs[((o - 0x10) / 2) as usize & 0x1F],
            _ => 0,
        }
    }

    /// The RAM a register write would touch, for gx::pending: an AR DMA (the count's low half
    /// starts it), or the microcode a mail may make the HLE read.
    pub fn dma_range(&self, off: u32, v: u16) -> Option<(u32, u32)> {
        match off {
            0x2A => {
                let mm = ((self.ar(0x20) << 16) | self.ar(0x22)) & 0x03FF_FFE0;
                let len = (((self.ar(0x28) & 0x7FFF) << 16) | v as u32) & 0x03FF_FFE0;
                Some((mm, len))
            }
            0x02 => Some((self.task.iram_mmem & 0x01FF_FFFF, self.task.iram_len)),
            _ => None,
        }
    }

    pub fn write16(&mut self, off: u32, v: u16, ram: &mut [u8], now: u64) {
        match off {
            0x00 => self.to_dsp = (self.to_dsp & 0xFFFF) | (v as u32) << 16,
            0x02 => {
                self.to_dsp = (self.to_dsp & 0xFFFF_0000) | v as u32;
                // The DSP takes the mail at once.
                let mail = self.to_dsp;
                self.to_dsp &= !0x8000_0000;
                self.mail_log.push(mail);
                self.hle_receive(mail, ram);
            }
            0x0A => {
                let status = self.csr & csr::STATUS & !v;
                let keep = csr::HALT | csr::AIDINTMASK | csr::ARINTMASK | csr::DSPINTMASK;
                self.csr = (v & keep) | status;
                if v & csr::RES != 0 {
                    self.reset();
                }
                // A DSP out of reset and not halted runs; its first act is the greeting.
                if self.greeting_pending && self.csr & csr::HALT == 0 {
                    self.greeting_pending = false;
                    self.hle_start();
                }
                if v & csr::PIINT != 0 {
                    // The CPU asserting the DSP's interrupt: the HLE sees it as a nudge.
                }
            }
            0x30 => self.ai_start = (self.ai_start & 0xFFFF) | (v as u32 & 0x03FF) << 16,
            0x32 => self.ai_start = (self.ai_start & 0xFFFF_0000) | (v as u32 & 0xFFE0),
            0x36 => {
                self.ai_len = (v as u32 & 0x7FFF) * 32;
                let play = v & 0x8000 != 0;
                if play && !self.ai_playing {
                    self.ai_block_start = now;
                    self.ai_block_end = now + self.block_cycles();
                }
                self.ai_playing = play;
            }
            o if (0x10..0x50).contains(&o) => {
                self.ar_regs[((o - 0x10) / 2) as usize & 0x1F] = v;
                if o == 0x2A {
                    self.aram_dma(ram);
                }
            }
            _ => {}
        }
    }

    fn ar(&self, off: u32) -> u32 {
        self.ar_regs[((off - 0x10) / 2) as usize] as u32
    }

    /// AR_DMA: count high bit 15 = from ARAM to memory; addresses and length in bytes.
    fn aram_dma(&mut self, ram: &mut [u8]) {
        let mm = ((self.ar(0x20) << 16) | self.ar(0x22)) & 0x03FF_FFE0;
        let ar = ((self.ar(0x24) << 16) | self.ar(0x26)) & 0x03FF_FFE0;
        let cnt_h = self.ar(0x28);
        let len = (((cnt_h & 0x7FFF) << 16) | self.ar(0x2A)) & 0x03FF_FFE0;
        let to_ram = cnt_h & 0x8000 != 0;
        for i in 0..len {
            let m = (mm + i) as usize;
            if m >= ram.len() {
                break;
            }
            let cell = self.aram_cell(ar + i);
            match (cell, to_ram) {
                (Some(a), true) => ram[m] = self.aram[a],
                (Some(a), false) => self.aram[a] = ram[m],
                (None, true) => ram[m] = 0,
                (None, false) => {}
            }
        }
        self.csr |= csr::ARINT;
    }

    /// The ARAM byte an AR address reaches, by AR_SIZE's low 3 bits, for the retail 16 MB part
    /// and no expansion. Size code 4 decodes a 32 MB space that ignores address bit 22 (bits 23-24
    /// reach the part's top two lines); the other codes address it directly, with nothing above
    /// 16 MB (reads 0, writes dropped). This is what Melee's ARAM size probe needs to find 16 MB
    /// (CLEAN-ROOM).
    fn aram_cell(&self, a: u32) -> Option<usize> {
        if self.ar(0x12) & 7 >= 4 {
            let a = a & 0x01FF_FFFF;
            Some(((a & 0x003F_FFFF) | ((a >> 1) & 0x00C0_0000)) as usize)
        } else {
            ((a as usize) < ARAM_SIZE).then_some(a as usize)
        }
    }

    /// A reset completes at once; HALT keeps the value written with it.
    fn reset(&mut self) {
        self.csr &= !(csr::RES | csr::RESET2);
        self.to_dsp = 0;
        self.to_cpu = 0;
        self.outbox.clear();
        self.greeting_pending = true;
    }

    /// Move the next outgoing mail into the CPU mailbox once the last one has been taken.
    fn fill_mailbox(&mut self) {
        if self.to_cpu & 0x8000_0000 == 0 {
            if let Some(m) = self.outbox.pop_front() {
                self.to_cpu = m | 0x8000_0000;
            }
        }
    }

    /// Queue a mail to the CPU (delivery alone raises no interrupt).
    pub fn send(&mut self, mail: u32) {
        self.outbox.push_back(mail);
        self.fill_mailbox();
    }

    /// The DSP asserting its interrupt to the CPU (DSPINT).
    pub fn interrupt_cpu(&mut self) {
        self.csr |= csr::DSPINT;
    }

    // ---- HLE (M5 replaces these with the microcode HLE) ------------------------------------------

    /// Once running after a reset the DSP greets the CPU with one mail. Titles wait for its
    /// arrival (Melee's audio init clears HALT, then polls CPU mailbox bit 31) without checking
    /// the value, which is not public: ours is 80000000h. Our choice: CLEAN-ROOM.
    fn hle_start(&mut self) {
        self.send(RESET_MAIL);
    }

    /// Mail to the DSP. The boot-task mails (YAGCD 5.6.2.4) arrive as command/value pairs:
    /// 80F3A001h main-memory IRAM image, 80F3C002h IRAM address, 80F3A002h length, 80F3B002h
    /// DRAM image, 80F3D001h the init vector, which starts the task. A started task greets the
    /// CPU with DCD10000h and DSPINT: the value Melee's DSP interrupt handler compares against
    /// to call the task's init callback. The microcode is hashed (FNV-1a
    /// 64 of the IRAM image) for the microcode HLE at M5.
    /// The booted task greets the CPU (and some microcodes follow with a mail of their own).
    fn task_started(&mut self) {
        self.send(TASK_INIT_MAIL);
        if self.task.ucode_hash.is_some_and(|h| READY_AFTER_INIT.contains(&h)) {
            self.send(READY_MAIL);
        }
        self.interrupt_cpu();
    }

    /// Wind Waker's command protocol (its send routine mails
    /// the word count, then the words; the reply is DCD10004h, then F355h with the command's id,
    /// the first word's high half, which its reply handler matches against the oldest
    /// pending command). The command is
    /// acknowledged as soon as its last word arrives; what it asks of the DSP is M5's.
    fn zelda_mail(&mut self, mail: u32) {
        if self.cmd_left == 0 {
            self.cmd_left = mail;
            self.cmd_first = None;
            return;
        }
        self.cmd_first.get_or_insert(mail);
        self.cmd_left -= 1;
        if self.cmd_left == 0 {
            let id = self.cmd_first.take().unwrap_or(0) >> 16;
            self.send(TASK_REQUEST_MAIL);
            self.send(REPLY_BASE | id);
            self.interrupt_cpu();
        }
    }

    /// Melee's AX protocol (the library mails BABE0180h, then the command list's
    /// address; the task's resume callback, reached by DCD10001h, hands over the next
    /// list or marks the DSP free). The list is taken as done at once; mixing it is M5's.
    fn ax_mail(&mut self, mail: u32) {
        if mail >> 16 == 0xBABE {
            self.ax_header = Some(mail);
            return;
        }
        if self.ax_header.take().is_some() {
            self.ax_lists += 1;
            self.send(TASK_RESUME_MAIL);
            self.interrupt_cpu();
        }
    }

    fn hle_receive(&mut self, mail: u32, ram: &[u8]) {
        if let Some(cmd) = self.boot_cmd.take() {
            match cmd {
                0x80F3_A001 => self.task.iram_mmem = mail,
                0x80F3_C002 => self.task.iram_addr = mail,
                0x80F3_A002 => self.task.iram_len = mail,
                0x80F3_B002 => self.task.dram_mmem = mail,
                0x80F3_D001 => {
                    self.task.init_vector = mail;
                    let (at, len) = ((self.task.iram_mmem & 0x01FF_FFFF) as usize, self.task.iram_len as usize);
                    self.task.ucode_hash = ram.get(at..at + len).map(fnv1a64);
                    self.task.started += 1;
                    self.task_started();
                }
                _ => {}
            }
            return;
        }
        if self.task.started > 0 && self.task.ucode_hash.is_some_and(|h| READY_AFTER_INIT.contains(&h)) {
            self.zelda_mail(mail);
            return;
        }
        if self.task.started > 0 && self.task.ucode_hash.is_some_and(|h| AX_UCODES.contains(&h)) {
            self.ax_mail(mail);
            return;
        }
        if mail >> 16 == 0x80F3 {
            self.boot_cmd = Some(mail);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_completes_and_mail_flows() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x100];
        d.write16(0x0A, csr::RES | csr::RESET2 | csr::HALT, &mut ram, 0);
        assert_eq!(d.read16(0x0A, 0) & (csr::RES | csr::HALT), csr::HALT);
        assert_eq!(d.read16(0x04, 0) & 0x8000, 0, "halted: no greeting yet");
        d.write16(0x0A, 0, &mut ram, 0);
        // The greeting once it runs.
        assert_eq!(d.read16(0x04, 0), 0x8000);
        assert_eq!(d.read16(0x06, 0), 0x0000);
        d.write16(0x00, 0x80F3, &mut ram, 0);
        d.write16(0x02, 0xA001, &mut ram, 0);
        assert_eq!(d.mail_log, [0x80F3_A001]);
        assert_eq!(d.read16(0x00, 0) & 0x8000, 0, "taken");
        d.send(0x1234_5678);
        assert_eq!(d.read16(0x04, 0), 0x9234);
        assert_eq!(d.read16(0x06, 0), 0x5678);
        assert_eq!(d.read16(0x04, 0) & 0x8000, 0);
        assert_eq!(d.csr & csr::DSPINT, 0);
    }

    /// Melee's ARAM size probe, replayed: the read-backs that decide the
    /// size have to come out as a 16 MB part with no expansion.
    #[test]
    fn melees_aram_probe_finds_16_mb() {
        const MB: u32 = 1 << 20;
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x100];
        // 00h: the "written" pattern, 20h: the "probe" pattern, 40h: read-backs.
        for i in 0..8 {
            ram[4 * i..4 * i + 4].copy_from_slice(&0xBAD0_BAD0u32.to_be_bytes());
            ram[0x20 + 4 * i..0x24 + 4 * i].copy_from_slice(&0xDEAD_BEEFu32.to_be_bytes());
        }
        let dma = |d: &mut Dsp, ram: &mut Vec<u8>, to_ram: bool, mm: u32, ar: u32| {
            for (o, v) in
                [(0x20, mm >> 16), (0x22, mm), (0x24, ar >> 16), (0x26, ar), (0x28, if to_ram { 0x8000 } else { 0 }), (0x2A, 0x20)]
            {
                d.write16(o, v as u16, ram, 0);
            }
        };
        // Whether a read-back of `ar` gives the probe pattern.
        let probe = |d: &mut Dsp, ram: &mut Vec<u8>, ar: u32| {
            ram[0x40..0x60].fill(0);
            dma(d, ram, true, 0x40, ar);
            ram[0x40..0x60] == ram[0x20..0x40]
        };
        // Round 1, in size code 4: fill five addresses, probe pattern at 0, then the first
        // read-back to alias 0 names the internal size.
        d.write16(0x12, 0x64, &mut ram, 0);
        for ar in [0, 2 * MB, 0x200, 16 * MB, 4 * MB] {
            dma(&mut d, &mut ram, false, 0, ar);
        }
        dma(&mut d, &mut ram, false, 0x20, 0);
        assert!(probe(&mut d, &mut ram, 0));
        let mut internal = 32 * MB;
        for (ar, size) in [(2 * MB, 2 * MB), (16 * MB, 4 * MB), (0x200, 8 * MB), (4 * MB, 16 * MB)] {
            if probe(&mut d, &mut ram, ar) {
                internal = size;
                break;
            }
        }
        assert_eq!(internal, 16 * MB);
        // Round 2, in that size's code (3): the same above it; no probe pattern at its base
        // means no expansion.
        d.write16(0x12, 0x63, &mut ram, 0);
        for ar in [16 * MB, 18 * MB, 32 * MB, 16 * MB + 0x200, 20 * MB] {
            dma(&mut d, &mut ram, false, 0, ar);
        }
        dma(&mut d, &mut ram, false, 0x20, 16 * MB);
        assert!(!probe(&mut d, &mut ram, 16 * MB));
        // And the 16 MB itself is all there.
        dma(&mut d, &mut ram, false, 0x20, 16 * MB - 0x20);
        assert!(probe(&mut d, &mut ram, 16 * MB - 0x20));
    }

    #[test]
    fn aram_dma_both_ways() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x200];
        ram[0x40..0x60].fill(0xAB);
        let w = |d: &mut Dsp, ram: &mut Vec<u8>, o, v| d.write16(o, v, ram, 0);
        w(&mut d, &mut ram, 0x22, 0x0040);
        w(&mut d, &mut ram, 0x26, 0x1000);
        w(&mut d, &mut ram, 0x28, 0);
        w(&mut d, &mut ram, 0x2A, 0x20);
        assert!(d.aram[0x1000..0x1020].iter().all(|&b| b == 0xAB));
        assert_ne!(d.csr & csr::ARINT, 0);
        w(&mut d, &mut ram, 0x22, 0x0100);
        w(&mut d, &mut ram, 0x28, 0x8000);
        w(&mut d, &mut ram, 0x2A, 0x20);
        assert!(ram[0x100..0x120].iter().all(|&b| b == 0xAB));
    }

    #[test]
    fn boot_task_starts_and_greets() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x200];
        ram[0x100..0x110].fill(0x5A);
        let mail = |d: &mut Dsp, ram: &mut Vec<u8>, m: u32| {
            d.write16(0x00, (m >> 16) as u16, ram, 0);
            d.write16(0x02, m as u16, ram, 0);
        };
        for m in [0x80F3_A001, 0x8000_0100, 0x80F3_C002, 0, 0x80F3_A002, 0x10, 0x80F3_B002, 0] {
            mail(&mut d, &mut ram, m);
        }
        assert_eq!(d.task.started, 0);
        mail(&mut d, &mut ram, 0x80F3_D001);
        mail(&mut d, &mut ram, 0x10);
        assert_eq!(d.task.started, 1);
        assert_eq!(d.task.ucode_hash, Some(fnv1a64(&[0x5A; 16])));
        assert_eq!((d.read16(0x04, 0), d.read16(0x06, 0)), (0xDCD1, 0x0000));
        assert_ne!(d.csr & csr::DSPINT, 0);
        // Nothing follows for a microcode not in READY_AFTER_INIT.
        assert_eq!(d.read16(0x04, 0) & 0x8000, 0);
    }

    #[test]
    fn wind_wakers_commands_are_acknowledged_with_their_id() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x10];
        d.task.ucode_hash = Some(READY_AFTER_INIT[0]);
        d.task.started = 1;
        for m in [5u32, 0x8100_0040, 0x806A_19E0, 0x8039_8F20, 0x8039_8EE0] {
            d.write16(0x00, (m >> 16) as u16, &mut ram, 0);
            d.write16(0x02, m as u16, &mut ram, 0);
        }
        assert_eq!(d.read16(0x04, 0) & 0x8000, 0, "no reply before the last word");
        d.write16(0x00, 0x806A, &mut ram, 0);
        d.write16(0x02, 0x79E0, &mut ram, 0);
        assert_eq!((d.read16(0x04, 0), d.read16(0x06, 0)), (0xDCD1, 0x0004));
        assert_eq!((d.read16(0x04, 0), d.read16(0x06, 0)), (0xF355 | 0x8000, 0x8100));
        assert_ne!(d.csr & csr::DSPINT, 0);
    }

    #[test]
    fn ax_command_lists_are_answered_with_resume() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x10];
        d.task.ucode_hash = Some(AX_UCODES[0]);
        d.task.started = 1;
        for m in [0xBABE_0180u32, 0x804A_9A00] {
            d.write16(0x00, (m >> 16) as u16, &mut ram, 0);
            d.write16(0x02, m as u16, &mut ram, 0);
        }
        assert_eq!(d.ax_lists, 1);
        assert_eq!((d.read16(0x04, 0), d.read16(0x06, 0)), (0xDCD1, 0x0001));
        assert_ne!(d.csr & csr::DSPINT, 0);
    }

    #[test]
    fn wind_wakers_microcode_follows_the_greeting_with_a_second_mail() {
        let mut d = Dsp::new();
        d.task.ucode_hash = Some(READY_AFTER_INIT[0]);
        d.task_started();
        assert_eq!((d.read16(0x04, 0), d.read16(0x06, 0)), (0xDCD1, 0x0000));
        assert_eq!((d.read16(0x04, 0), d.read16(0x06, 0)), ((READY_MAIL >> 16) as u16 | 0x8000, READY_MAIL as u16));
    }

    #[test]
    fn ar_mode_reads_ready() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x10];
        d.write16(0x16, 0, &mut ram, 0);
        assert_eq!(d.read16(0x16, 0) & 1, 1);
    }

    #[test]
    fn audio_dma_raises_aidint_per_block() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x10];
        // 32 * 4 = 128 bytes = 32 samples a block.
        d.write16(0x36, 0x8000 | 4, &mut ram, 1000);
        d.tick(1000 + 31 * CYCLES_PER_SAMPLE);
        assert_eq!(d.csr & csr::AIDINT, 0);
        d.tick(1000 + 32 * CYCLES_PER_SAMPLE);
        assert_ne!(d.csr & csr::AIDINT, 0);
        d.write16(0x0A, csr::AIDINT, &mut ram, 0);
        assert_eq!(d.csr & csr::AIDINT, 0);
        // The control register reads back, so the play bit can be set by read-modify-write.
        d.write16(0x36, 0x14, &mut ram, 0);
        assert_eq!(d.read16(0x36, 0), 0x14);
        let v = d.read16(0x36, 0);
        d.write16(0x36, v | 0x8000, &mut ram, 0);
        assert_eq!(d.read16(0x36, 0), 0x8014);
    }
}

// The mail log is a probe's: not state.
crate::fields!(Dsp {
    to_dsp, to_cpu, outbox, csr, aram, ar_regs, ai_start, ai_len, ai_playing, ai_block_end, ai_block_start,
    greeting_pending, boot_cmd, task, cmd_left, cmd_first, ax_header, ax_lists,
});
crate::fields!(Task { iram_mmem, iram_addr, iram_len, dram_mmem, init_vector, ucode_hash, started });
