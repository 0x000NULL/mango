//! The DSP interface (YAGCD 5.6): the mailboxes, the control register, ARAM and its DMA, and the
//! audio DMA that feeds the AI. The DSP itself is HLE (no DSP ROM, ever); until the microcode HLE
//! arrives (M5) mail to the DSP is logged and answered by `hle`.
//!
//! Our choices (CLEAN-ROOM): a reset completes at once; an ARAM DMA completes inside the write that
//! starts it and raises ARINT; an audio DMA block takes the time it plays for at the DSP sample
//! rate (AICR bit 6: 32 or 48 kHz) stereo 16-bit (4 bytes a sample), then raises AIDINT and starts
//! the block again from the latched address, as the AI keeps playing. Its samples are read from
//! RAM as they play (`pump`), into the machine's 48 kHz output (`audio.rs`).

pub mod adpcm;
pub mod ax;
pub mod zelda;

pub const DSP_BASE: u32 = 0x0C00_5000;
pub const DSP_SIZE: u32 = 0x200;
pub const ARAM_SIZE: usize = 16 * 1024 * 1024;
/// The mail the HLE DSP sends after a reset, 8071FEEDh with the mailbox's own flag (bit 31):
/// Pikmin's DSP boot checks it before booting its task (CLEAN-ROOM).
pub const RESET_MAIL: u32 = 0x0071_FEED;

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

/// CPU cycles per two audio samples at 32 kHz (486 MHz / 16000), and per sample at 48 kHz.
const CYCLES_PER_2_SAMPLES_32K: u64 = 486_000_000 / 16_000;
const CYCLES_PER_SAMPLE_48K: u64 = 486_000_000 / 48_000;

/// The cycle sample `i` of a block plays at, from the block's start.
fn sample_cycles(i: u64, rate32: bool) -> u64 {
    if rate32 { i * CYCLES_PER_2_SAMPLES_32K / 2 } else { i * CYCLES_PER_SAMPLE_48K }
}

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
    /// The block playing: where it reads from, its rate (AICR bit 6 when it started: 32 kHz)
    /// and the samples of it already sent out.
    ai_block_addr: u32,
    ai_block_rate32: bool,
    ai_block_sent: u32,
    /// Every mail the CPU has sent (for the HLE and for probes).
    pub mail_log: Vec<u32>,
    /// Reset, waiting to run.
    greeting_pending: bool,
    /// A boot-task command whose value is the next mail.
    boot_cmd: Option<u32>,
    /// The task the CPU booted last.
    pub task: Task,
    /// A command arriving for a READY_AFTER_INIT microcode: words still to come, and those so far.
    cmd_left: u32,
    cmd_words: Vec<u32>,
    /// The Zelda microcode's frame state, and when it next asks for a sub-frame (u64::MAX: not).
    zelda: zelda::Zelda,
    zelda_request_at: u64,
    /// An AX command list header (BABExxxxh) waiting for its address.
    ax_header: Option<u32>,
    /// AX command lists the CPU has handed over (diagnostics).
    pub ax_lists: u64,
    /// The task manager: a yield or finish awaiting its answer, and the switch mails so far.
    tm_pending: bool,
    switch: Option<Vec<u32>>,
    /// The card unlock task: FF000000h received, its parameter block's address next.
    card_cmd: bool,
    /// RAM the HLE wrote since the bus last took them (for its page marks; not state).
    pub written: Vec<(u32, u32)>,
    /// The first unknown AX command met (logged once; not state).
    pub ax_unknown: Vec<u16>,
    /// An unknown microcode taken for AX (logged once; not state).
    pub ax_guessed: Option<u64>,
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

/// Pikmin's microcode and Luigi's Mansion's, by hash (CLEAN-ROOM "The DSP"; Luigi's Mansion's
/// library is Pikmin's, relocated). It shares Wind Waker's voice
/// blocks and its 81h/82h but frames commands by their opcode, not a count, renders a sub-frame
/// for each plain 0 mail and answers that with DSPINT alone.
const PIKMIN_UCODES: &[u64] = &[0xD871_775D_FAA8_5A47, 0xEB58_32FE_28D2_3EF5];

/// Pikmin's commands and their words, by opcode. Others are taken as one word.
fn pikmin_words(op: u32) -> u32 {
    match op {
        0x81 => 5,
        0x82 => 3,
        0x8B | 0x8C => 2,
        _ => 1,
    }
}

/// How long Pikmin's DSP takes over a sub-frame, in samples at the audio DMA's rate (our choice:
/// its CPU starts a frame only when an output buffer is free, so rendering just has to keep
/// ahead of playback).
const PIKMIN_RENDER_SAMPLES: u64 = 20;

/// AX microcodes, by hash: Melee's.
const AX_UCODES: &[(u64, ax::Rev)] = &[(0x22F5_50C4_A656_EDE8, ax::Rev::Melee), (0x78B0_D729_3758_8197, ax::Rev::FZero)];

/// The AX revision for an unknown microcode that speaks AX's protocol (its lists by BABExxxxh and
/// an address): the latest we know (2026-10-19), logged once and listed in COMPAT.
const AX_FALLBACK: ax::Rev = ax::Rev::FZero;

/// The DSP handing the CPU back its turn (the task manager's DSP interrupt handler calls the
/// task's resume callback, task+2Ch, for this mail).
pub const TASK_RESUME_MAIL: u32 = 0xDCD1_0001;

/// A task yielding: the CPU's task manager then carries on, switches or halts (its DSP
/// interrupt handler answers CDD10003h, CDD10001h or CDD10002h).
pub const TASK_YIELD_MAIL: u32 = 0xDCD1_0002;

/// A task finished (the handler calls the task's done callback, task+30h).
pub const TASK_DONE_MAIL: u32 = 0xDCD1_0003;

/// The task manager's answers to a yield or a finish.
pub mod tm {
    /// Switch: ten mails follow: the outgoing task's save area (three words, zeros
    /// when none), the incoming task's IRAM (main-memory address, length, DSP address), then its
    /// init vector and three zeros when it has never run, or its resume vector and its save area.
    pub const SWITCH: u32 = 0xCDD1_0001;
    /// No task left: the DSP is free.
    pub const HALT: u32 = 0xCDD1_0002;
    /// Carry on with the task that yielded.
    pub const CONTINUE: u32 = 0xCDD1_0003;
}

/// Microcodes, by hash, HLE'd as the memory card unlock's task (CLEAN-ROOM): FF000000h, then
/// a parameter block's address; one word is written to the
/// block's output pointer and the task finishes. Melee's: the FNV-1a 64 of its 160h-byte IRAM
/// image at 00401040h (Melee with a blank card, field 85: CLEAN-ROOM), taken
/// together with the rest of the task as the card library sets it: IRAM length 160h, DSP address
/// 0 and init vector 10h (2026-10-18).
const CARD_UNLOCK_UCODES: &[u64] = &[0x5882_0DFB_800F_FF2A];
const CARD_UNLOCK_SHAPE: (u32, u32, u32) = (0x160, 0, 0x10);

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
            ai_block_addr: 0,
            ai_block_rate32: true,
            ai_block_sent: 0,
            mail_log: Vec::new(),
            greeting_pending: false,
            boot_cmd: None,
            cmd_left: 0,
            cmd_words: Vec::new(),
            zelda: Default::default(),
            zelda_request_at: u64::MAX,
            ax_header: None,
            ax_lists: 0,
            written: Vec::new(),
            tm_pending: false,
            switch: None,
            card_cmd: false,
            ax_unknown: Vec::new(),
            ax_guessed: None,

            task: Task::default(),
        }
    }

    /// The cycle `tick` next acts at (`Bus::next_event`): the audio DMA block's end, when `pump`
    /// is due, or the Zelda microcode's next sub-frame request.
    pub fn next_event(&self) -> u64 {
        let block = if self.ai_playing && self.ai_len != 0 { self.ai_block_end } else { u64::MAX };
        block.min(self.zelda_request_at)
    }

    /// Whether the block playing has ended by `now` (then `pump` is due).
    #[inline(always)]
    pub fn audio_due(&self, now: u64) -> bool {
        self.ai_playing && self.ai_len != 0 && now >= self.ai_block_end
    }

    /// Play the audio DMA up to `now`: send the samples whose time has come from RAM to `out`,
    /// raise AIDINT at each block's end and start the next from the latched address. While it is
    /// stopped, `out` gets silence. `rate32` is AICR bit 6, taken as each block starts.
    pub fn pump(&mut self, now: u64, ram: &[u8], out: &mut crate::audio::Sink, rate32: bool) {
        loop {
            if !self.ai_playing || self.ai_len == 0 {
                out.silence_to(now);
                return;
            }
            let n = self.ai_len / 4;
            let until = now.min(self.ai_block_end);
            while self.ai_block_sent < n && self.ai_block_start + sample_cycles(self.ai_block_sent as u64, self.ai_block_rate32) < until {
                let at = (self.ai_block_addr + 4 * self.ai_block_sent) as usize;
                let s = ram.get(at..at + 4).map_or([0; 2], |b| [i16::from_be_bytes([b[0], b[1]]), i16::from_be_bytes([b[2], b[3]])]);
                out.push(s, self.ai_block_rate32);
                self.ai_block_sent += 1;
            }
            if now < self.ai_block_end {
                return;
            }
            self.csr |= csr::AIDINT;
            self.start_block(self.ai_block_end, rate32);
        }
    }

    /// The RAM the block playing reads (for landing GPU copies before `pump`).
    pub fn audio_range(&self) -> (u32, u32) {
        (self.ai_block_addr, self.ai_len)
    }

    fn start_block(&mut self, at: u64, rate32: bool) {
        self.ai_block_start = at;
        self.ai_block_rate32 = rate32;
        self.ai_block_end = at + sample_cycles((self.ai_len as u64 / 4).max(1), rate32);
        self.ai_block_addr = self.ai_start;
        self.ai_block_sent = 0;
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
                let elapsed = now.saturating_sub(self.ai_block_start);
                let done = if self.ai_block_rate32 { elapsed * 2 / CYCLES_PER_2_SAMPLES_32K } else { elapsed / CYCLES_PER_SAMPLE_48K } * 4;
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

    /// A register write. `rate32` is AICR bit 6 (the audio DMA's rate for a block it starts).
    pub fn write16(&mut self, off: u32, v: u16, ram: &mut [u8], now: u64, rate32: bool) {
        match off {
            0x00 => self.to_dsp = (self.to_dsp & 0xFFFF) | (v as u32) << 16,
            0x02 => {
                self.to_dsp = (self.to_dsp & 0xFFFF_0000) | v as u32;
                // The DSP takes the mail at once.
                let mail = self.to_dsp;
                self.to_dsp &= !0x8000_0000;
                self.mail_log.push(mail);
                self.hle_receive(mail, ram, now, rate32);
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
                    self.start_block(now, rate32);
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

    /// Once running after a reset the DSP greets the CPU with one mail. Melee's audio init only
    /// waits for its arrival (it clears HALT, then polls CPU mailbox bit 31); Pikmin's and Luigi's
    /// Mansion's require it to be 8071FEEDh before they send the boot mails.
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
        if self.is_pikmin() {
            // Pikmin reads one mail after the boot and ignores its value; a DSPINT
            // with no frame under way would end its audio thread.
            self.send(TASK_INIT_MAIL);
            return;
        }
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
    fn zelda_mail(&mut self, mail: u32, ram: &mut [u8], now: u64, rate32: bool) {
        if self.cmd_left == 0 {
            // A count of 0 still sends one word (the send makes it 1 after mailing it).
            self.cmd_left = mail.max(1);
            self.cmd_words.clear();
            return;
        }
        self.cmd_words.push(mail);
        self.cmd_left -= 1;
        if self.cmd_left == 0 {
            let words = std::mem::take(&mut self.cmd_words);
            let id = words[0] >> 16;
            self.send(TASK_REQUEST_MAIL);
            self.send(REPLY_BASE | id);
            self.interrupt_cpu();
            self.zelda.command(&words, ram, &self.aram, &mut self.written);
            if self.zelda.wants_request() {
                // The DSP asks for the next sub-frame once this one has played (80 samples at the
                // audio DMA's rate: 2026-10-18), in emulated time.
                self.zelda_request_at = now + sample_cycles(zelda::SUBFRAME as u64, rate32);
            }
        }
    }

    /// The Zelda microcode's request for the next sub-frame (F355FF00h after DCD10004h), when
    /// its time has come (`zelda_request_at`).
    pub fn zelda_request_due(&self, now: u64) -> bool {
        now >= self.zelda_request_at
    }

    pub fn zelda_request(&mut self) {
        self.zelda_request_at = u64::MAX;
        if self.is_pikmin() {
            // Pikmin's sub-frame is done: DSPINT alone (its handler reads no mail).
            self.interrupt_cpu();
            return;
        }
        self.send(TASK_REQUEST_MAIL);
        self.send(READY_MAIL);
        self.interrupt_cpu();
    }

    fn is_pikmin(&self) -> bool {
        self.task.started > 0 && self.task.ucode_hash.is_some_and(|h| PIKMIN_UCODES.contains(&h))
    }

    /// Pikmin's protocol (CLEAN-ROOM "The DSP"). A command's
    /// opcode gives its length; the reply is any mail but 88881357h (its reply wait
    /// skips that one), with no DSPINT, so ours is Wind Waker's F355h with the id. A plain 0 is
    /// a sub-frame, answered later with DSPINT alone. 8Bh is the memory card
    /// unlock: its parameter block is the card task's, answered the same way (the title reads
    /// the output).
    fn pikmin_mail(&mut self, mail: u32, ram: &mut [u8], now: u64, rate32: bool) {
        if self.cmd_left == 0 && mail == 0 {
            if self.zelda.subframe(ram, &self.aram, &mut self.written) {
                self.zelda_request_at = now + sample_cycles(PIKMIN_RENDER_SAMPLES, rate32);
            }
            return;
        }
        if self.cmd_left == 0 {
            self.cmd_left = pikmin_words(mail >> 24);
            self.cmd_words.clear();
        }
        self.cmd_words.push(mail);
        self.cmd_left -= 1;
        if self.cmd_left > 0 {
            return;
        }
        let words = std::mem::take(&mut self.cmd_words);
        match words[0] >> 24 {
            0x81 | 0x82 => self.zelda.command(&words, ram, &self.aram, &mut self.written),
            0x8B => self.card_output(words[1], ram),
            0x80 => {}
            _ => {
                let op = (words[0] >> 16) as u16;
                if !self.ax_unknown.contains(&op) {
                    eprintln!("dsp: Pikmin's microcode: unknown command {:08x}", words[0]);
                    self.ax_unknown.push(op);
                }
            }
        }
        self.send(REPLY_BASE | words[0] >> 16);
    }

    /// Melee's AX protocol (the library mails BABE0180h, then the command list's
    /// address; the task's resume callback, reached by DCD10001h, hands over the next
    /// list or marks the DSP free). The list runs at once (`ax::run_list`) and is answered.
    fn ax_mail(&mut self, mail: u32, rev: ax::Rev, ram: &mut [u8]) {
        if mail >> 16 == 0xBABE {
            self.ax_header = Some(mail);
            return;
        }
        if self.ax_header.take().is_some() {
            self.ax_lists += 1;
            let report = ax::run_list(mail, rev, ram, &self.aram, &mut self.written);
            // Each unknown command once, with where it was (2026-10-19: the next
            // title's gaps show the same way).
            if let Some(c) = report.unknown_command.filter(|c| !self.ax_unknown.contains(c)) {
                eprintln!(
                    "dsp: AX list {mail:08x}: unknown command {c:04x} at +{:x}; the rest of the list is skipped",
                    report.unknown_at
                );
                self.ax_unknown.push(c);
            }
            // A list ends at a yield, the task manager's chance to run another task (the card
            // unlock's); alone, it answers CDD10003h and calls the resume callback all the same.
            self.yield_to_cpu(TASK_YIELD_MAIL);
        }
    }

    /// The AX revision this mail is for: a known AX microcode's, or for an unknown one whose mail
    /// is AX's (BABExxxxh, or the list address after it) the fallback, logged once.
    fn ax_rev(&mut self, mail: u32) -> Option<ax::Rev> {
        let h = self.task.ucode_hash.filter(|_| self.task.started > 0)?;
        if let Some(&(_, rev)) = AX_UCODES.iter().find(|&&(k, _)| k == h) {
            return Some(rev);
        }
        if self.known_ucode(h) || (mail >> 16 != 0xBABE && self.ax_header.is_none()) {
            return None;
        }
        if self.ax_guessed != Some(h) {
            eprintln!("dsp: unknown AX revision {h:016x}, using {AX_FALLBACK:?}'s");
            self.ax_guessed = Some(h);
        }
        Some(AX_FALLBACK)
    }

    /// A yield or finish, with DSPINT; the task manager's answer comes next.
    fn yield_to_cpu(&mut self, mail: u32) {
        self.send(mail);
        self.interrupt_cpu();
        self.tm_pending = true;
    }

    /// The task manager's answer to a yield or finish, and a switch's ten mails. Returns whether
    /// the mail was the task manager's.
    fn tm_mail(&mut self, mail: u32, ram: &[u8]) -> bool {
        if let Some(m) = &mut self.switch {
            m.push(mail);
            if m.len() == 10 {
                let m = self.switch.take().unwrap();
                self.task.iram_mmem = m[3];
                self.task.iram_len = m[4];
                self.task.iram_addr = m[5];
                self.task.init_vector = m[6];
                let (at, len) = ((m[3] & 0x01FF_FFFF) as usize, m[4] as usize);
                self.task.ucode_hash = ram.get(at..at + len).map(fnv1a64);
                self.task.started += 1;
                self.card_cmd = false;
                if m[7..10] == [0, 0, 0] {
                    // Never run: it starts at its init vector and greets like a booted task.
                    if self.task.ucode_hash.is_some_and(|h| !self.known_ucode(h)) {
                        eprintln!("dsp: switch to an unknown microcode {:016x?} ({:x} bytes)", self.task.ucode_hash, m[4]);
                    }
                    self.task_started();
                } else {
                    self.send(TASK_RESUME_MAIL);
                    self.interrupt_cpu();
                }
            }
            return true;
        }
        if !self.tm_pending {
            return false;
        }
        match mail {
            tm::SWITCH => self.switch = Some(Vec::with_capacity(10)),
            tm::HALT | tm::CONTINUE => {}
            _ => return false,
        }
        self.tm_pending = false;
        true
    }

    fn known_ucode(&self, h: u64) -> bool {
        AX_UCODES.iter().any(|&(k, _)| k == h) || READY_AFTER_INIT.contains(&h) || PIKMIN_UCODES.contains(&h) || self.is_card_unlock_task(h)
    }

    /// The card unlock's task: its hash and the task's shape (length, DSP address, init vector).
    fn is_card_unlock_task(&self, h: u64) -> bool {
        let t = &self.task;
        CARD_UNLOCK_UCODES.contains(&h) && (t.iram_len, t.iram_addr, t.init_vector) == CARD_UNLOCK_SHAPE
    }

    /// The memory card unlock's task: FF000000h, then
    /// its parameter block (+0 input, +4 length 8, +8 0, +Ch output). Our card takes any answer,
    /// so the HLE writes 0 to the output and finishes (CLEAN-ROOM: never read, never computed).
    fn card_mail(&mut self, mail: u32, ram: &mut [u8]) {
        if mail == 0xFF00_0000 {
            self.card_cmd = true;
            return;
        }
        if !std::mem::take(&mut self.card_cmd) {
            return;
        }
        self.card_output(mail, ram);
        self.yield_to_cpu(TASK_DONE_MAIL);
    }

    /// A card unlock's parameter block (+0 input, +4 length 8, +8 0, +Ch output): 0 to the output.
    fn card_output(&mut self, block: u32, ram: &mut [u8]) {
        let block = (block & 0x01FF_FFFF) as usize;
        let out = ram.get(block + 0xC..block + 0x10).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) & 0x01FF_FFFF);
        if let Some(out) = out.filter(|&o| (o as usize) + 4 <= ram.len()) {
            ram[out as usize..out as usize + 4].fill(0);
            self.written.push((out, 4));
        }
    }

    fn hle_receive(&mut self, mail: u32, ram: &mut [u8], now: u64, rate32: bool) {
        if self.tm_mail(mail, ram) {
            return;
        }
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
            self.zelda_mail(mail, ram, now, rate32);
            return;
        }
        if self.is_pikmin() {
            self.pikmin_mail(mail, ram, now, rate32);
            return;
        }
        if let Some(rev) = self.ax_rev(mail) {
            self.ax_mail(mail, rev, ram);
            return;
        }
        if self.task.started > 0 && self.task.ucode_hash.is_some_and(|h| self.is_card_unlock_task(h)) {
            self.card_mail(mail, ram);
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
        d.write16(0x0A, csr::RES | csr::RESET2 | csr::HALT, &mut ram, 0, true);
        assert_eq!(d.read16(0x0A, 0) & (csr::RES | csr::HALT), csr::HALT);
        assert_eq!(d.read16(0x04, 0) & 0x8000, 0, "halted: no greeting yet");
        d.write16(0x0A, 0, &mut ram, 0, true);
        // The greeting once it runs.
        assert_eq!(d.read16(0x04, 0), 0x8071, "the greeting, 8071FEEDh");
        assert_eq!(d.read16(0x06, 0), 0xFEED);
        d.write16(0x00, 0x80F3, &mut ram, 0, true);
        d.write16(0x02, 0xA001, &mut ram, 0, true);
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
                d.write16(o, v as u16, ram, 0, true);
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
        d.write16(0x12, 0x64, &mut ram, 0, true);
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
        d.write16(0x12, 0x63, &mut ram, 0, true);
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
        let w = |d: &mut Dsp, ram: &mut Vec<u8>, o, v| d.write16(o, v, ram, 0, true);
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
            d.write16(0x00, (m >> 16) as u16, ram, 0, true);
            d.write16(0x02, m as u16, ram, 0, true);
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
            d.write16(0x00, (m >> 16) as u16, &mut ram, 0, true);
            d.write16(0x02, m as u16, &mut ram, 0, true);
        }
        assert_eq!(d.read16(0x04, 0) & 0x8000, 0, "no reply before the last word");
        d.write16(0x00, 0x806A, &mut ram, 0, true);
        d.write16(0x02, 0x79E0, &mut ram, 0, true);
        assert_eq!((d.read16(0x04, 0), d.read16(0x06, 0)), (0xDCD1, 0x0004));
        assert_eq!((d.read16(0x04, 0), d.read16(0x06, 0)), (0xF355 | 0x8000, 0x8100));
        assert_ne!(d.csr & csr::DSPINT, 0);
    }

    fn mail(d: &mut Dsp, ram: &mut [u8], m: u32) {
        d.write16(0x00, (m >> 16) as u16, ram, 0, true);
        d.write16(0x02, m as u16, ram, 0, true);
    }

    fn take(d: &mut Dsp) -> Option<u32> {
        let hi = d.read16(0x04, 0);
        (hi & 0x8000 != 0).then(|| ((hi as u32) << 16 | d.read16(0x06, 0) as u32) & 0x7FFF_FFFF)
    }

    #[test]
    fn ax_command_lists_end_at_a_yield() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x1000];
        // An empty list (0Fh) at 800h.
        ram[0x800..0x802].copy_from_slice(&0x000Fu16.to_be_bytes());
        d.task.ucode_hash = Some(AX_UCODES[0].0);
        d.task.started = 1;
        mail(&mut d, &mut ram, 0xBABE_0180);
        mail(&mut d, &mut ram, 0x8000_0800);
        assert_eq!(d.ax_lists, 1);
        assert_eq!(take(&mut d), Some(TASK_YIELD_MAIL & 0x7FFF_FFFF));
        assert_ne!(d.csr & csr::DSPINT, 0);
        // Alone, the task manager carries on, and the next list follows.
        mail(&mut d, &mut ram, tm::CONTINUE);
        mail(&mut d, &mut ram, 0xBABE_0180);
        mail(&mut d, &mut ram, 0x8000_0800);
        assert_eq!(d.ax_lists, 2);
    }

    /// An unknown microcode whose first mail is AX's runs as the fallback revision (and is taken
    /// for AX no sooner); one that mails something else is left alone.
    #[test]
    fn an_unknown_microcode_speaking_ax_runs_as_ax() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x1000];
        ram[0x800..0x802].copy_from_slice(&0x000Fu16.to_be_bytes());
        d.task.ucode_hash = Some(0x1234);
        d.task.started = 1;
        mail(&mut d, &mut ram, 0x8000_0800);
        assert_eq!((d.ax_lists, take(&mut d)), (0, None), "not AX's mail");
        mail(&mut d, &mut ram, 0xBABE_0180);
        mail(&mut d, &mut ram, 0x8000_0800);
        assert_eq!(d.ax_lists, 1);
        assert_eq!(d.ax_guessed, Some(0x1234));
        assert_eq!(take(&mut d), Some(TASK_YIELD_MAIL & 0x7FFF_FFFF));
    }

    /// A task added while AX runs (Melee's card unlock): at AX's yield the task manager switches
    /// to the new task (never run: zeros after its init vector), which greets; when it finishes,
    /// back to AX with its save area, which resumes.
    #[test]
    fn the_task_manager_switches_tasks_at_a_yield() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x2000];
        ram[0x800..0x802].copy_from_slice(&0x000Fu16.to_be_bytes());
        ram[0x1040..0x11A0].fill(0x77); // the new task's IRAM image
        d.task.ucode_hash = Some(AX_UCODES[0].0);
        d.task.started = 1;
        mail(&mut d, &mut ram, 0xBABE_0180);
        mail(&mut d, &mut ram, 0x8000_0800);
        assert_eq!(take(&mut d), Some(TASK_YIELD_MAIL & 0x7FFF_FFFF));
        mail(&mut d, &mut ram, tm::SWITCH);
        for m in [0x0000_0100, 0x2000, 0, 0x0000_1040, 0x160, 0, 0x10, 0, 0, 0] {
            assert_eq!(take(&mut d), None, "nothing before the tenth mail");
            mail(&mut d, &mut ram, m);
        }
        assert_eq!(d.task.ucode_hash, Some(fnv1a64(&[0x77; 0x160])));
        assert_eq!((d.task.iram_mmem, d.task.iram_len, d.task.init_vector), (0x1040, 0x160, 0x10));
        assert_eq!(take(&mut d), Some(TASK_INIT_MAIL & 0x7FFF_FFFF), "a new task greets");
        // Its work (the card HLE below) ends in a finish; the manager switches back to AX.
        d.yield_to_cpu(TASK_DONE_MAIL);
        assert_eq!(take(&mut d), Some(TASK_DONE_MAIL & 0x7FFF_FFFF));
        mail(&mut d, &mut ram, tm::SWITCH);
        for m in [0, 0, 0, 0x0000_0400, 0x19E0, 0, 0x22, 0x0000_0100, 0x2000, 0] {
            mail(&mut d, &mut ram, m);
        }
        assert_eq!(take(&mut d), Some(TASK_RESUME_MAIL & 0x7FFF_FFFF), "a task with a save area resumes");
        // Only an answer the manager owes is read as one: CDD1xxxxh is otherwise the task's.
        assert!(!d.tm_mail(tm::CONTINUE, &ram));
    }

    /// Only the whole shape makes the card task: its hash with another length, DSP address or
    /// init vector is an unknown task, silent. (The real image is never in the repo, so the task's
    /// fields are set as a switch would set them.)
    #[test]
    fn the_card_unlock_task_is_known_by_its_whole_shape() {
        let (len, addr, vector) = CARD_UNLOCK_SHAPE;
        for (shape, card) in
            [((len, addr, vector), true), ((len + 0x10, addr, vector), false), ((len, 0x80, vector), false), ((len, addr, 0x20), false)]
        {
            let mut d = Dsp::new();
            let mut ram = vec![0u8; 0x1000];
            for (o, v) in [(0x100, 0x8000_0200u32), (0x104, 8), (0x108, 0), (0x10C, 0x8000_0300)] {
                ram[o..o + 4].copy_from_slice(&v.to_be_bytes());
            }
            ram[0x300..0x304].fill(0xEE);
            d.task.ucode_hash = Some(CARD_UNLOCK_UCODES[0]);
            (d.task.iram_len, d.task.iram_addr, d.task.init_vector) = shape;
            d.task.started = 1;
            mail(&mut d, &mut ram, 0xFF00_0000);
            mail(&mut d, &mut ram, 0x8000_0100);
            assert_eq!(ram[0x300..0x304] == [0; 4], card, "{shape:x?}");
            assert_eq!(take(&mut d), card.then_some(TASK_DONE_MAIL & 0x7FFF_FFFF), "{shape:x?}");
        }
    }

    /// The card unlock's answer written over a cached line leaves the line's code as it was until
    /// icbi (`icache_tests`).
    #[test]
    fn the_card_unlock_answer_leaves_a_cached_line() {
        crate::icache_tests::hle_stays_stale(
            "card unlock",
            0x300,
            |bus| {
                for (o, v) in [(0x100, 0x8000_0200u32), (0x104, 8), (0x108, 0), (0x10C, 0x8000_0300)] {
                    bus.ram[o..o + 4].copy_from_slice(&v.to_be_bytes());
                }
                bus.ram[0x300..0x304].fill(0xEE);
            },
            |bus| {
                bus.dsp.card_mail(0xFF00_0000, &mut bus.ram);
                bus.dsp.card_mail(0x8000_0100, &mut bus.ram);
            },
        );
    }

    #[test]
    fn the_card_unlock_task_answers_and_finishes() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x1000];
        // Its parameter block at 100h: input 200h, length 8, 0, output 300h.
        for (o, v) in [(0x100, 0x8000_0200u32), (0x104, 8), (0x108, 0), (0x10C, 0x8000_0300)] {
            ram[o..o + 4].copy_from_slice(&v.to_be_bytes());
        }
        ram[0x300..0x304].fill(0xEE);
        d.card_mail(0xFF00_0000, &mut ram);
        assert_eq!(take(&mut d), None);
        d.card_mail(0x8000_0100, &mut ram);
        assert_eq!(&ram[0x300..0x304], &[0; 4], "one word written to the output");
        assert_eq!(d.written, [(0x300, 4)]);
        assert_eq!(take(&mut d), Some(TASK_DONE_MAIL & 0x7FFF_FFFF));
        assert_ne!(d.csr & csr::DSPINT, 0);
    }

    /// After rendering a sub-frame (group 3 of a frame begun by 82h) the Zelda HLE asks for the
    /// next one 80 samples later at the audio DMA's rate, in emulated time, and says so in
    /// `next_event`.
    #[test]
    fn the_zelda_request_comes_80_samples_after_a_subframe() {
        for (rate32, period) in [(true, 80 * 30375 / 2), (false, 80 * 10125)] {
            let mut d = Dsp::new();
            let mut ram = vec![0u8; 0x1000];
            d.task.ucode_hash = Some(READY_AFTER_INIT[0]);
            d.task.started = 1;
            let send = |d: &mut Dsp, ram: &mut Vec<u8>, m: u32, now: u64| {
                d.write16(0x00, (m >> 16) as u16, ram, now, rate32);
                d.write16(0x02, m as u16, ram, now, rate32);
            };
            for m in [3u32, 0x8207_5FFB, 0x8000_0000, 0x8000_0460, 0, 0x0003_0000] {
                send(&mut d, &mut ram, m, 1000);
            }
            while take(&mut d).is_some() {}
            assert_eq!(d.next_event(), 1000 + period);
            assert!(!d.zelda_request_due(1000 + period - 1));
            assert!(d.zelda_request_due(1000 + period));
            d.zelda_request();
            assert_eq!(take(&mut d), Some(TASK_REQUEST_MAIL & 0x7FFF_FFFF));
            assert_eq!(take(&mut d), Some(READY_MAIL & 0x7FFF_FFFF));
            assert_eq!(d.next_event(), u64::MAX);
        }
    }

    /// Wind Waker mails a count of 0 for its one-word commands (command 3) and
    /// still sends the word: the stream stays in step.
    #[test]
    fn a_count_of_zero_still_carries_one_word() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x10];
        d.task.ucode_hash = Some(READY_AFTER_INIT[0]);
        d.task.started = 1;
        for m in [0u32, 0x0003_0000, 1, 0x0001_0000] {
            mail(&mut d, &mut ram, m);
        }
        let replies: Vec<u32> = std::iter::from_fn(|| take(&mut d)).collect();
        let ack = TASK_REQUEST_MAIL & 0x7FFF_FFFF;
        assert_eq!(replies, [ack, (REPLY_BASE | 3) & 0x7FFF_FFFF, ack, (REPLY_BASE | 1) & 0x7FFF_FFFF]);
    }

    /// Pikmin: a greeting without DSPINT, commands framed by their opcode and answered without
    /// DSPINT, and each plain 0 a sub-frame answered later by DSPINT alone.
    #[test]
    fn pikmins_protocol_frames_by_opcode_and_interrupts_per_subframe() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x2000];
        d.task.ucode_hash = Some(PIKMIN_UCODES[0]);
        d.task.started = 1;
        d.task_started();
        assert_eq!(take(&mut d), Some(TASK_INIT_MAIL & 0x7FFF_FFFF));
        assert_eq!(d.csr & csr::DSPINT, 0);
        mail(&mut d, &mut ram, 0x8000_0000);
        assert_eq!(take(&mut d), Some((REPLY_BASE | 0x8000) & 0x7FFF_FFFF));
        for m in [0x8207_4000, 0x8000_0000, 0x8000_0460] {
            assert_eq!(take(&mut d), None, "no reply before the last word");
            mail(&mut d, &mut ram, m);
        }
        assert_eq!(take(&mut d), Some((REPLY_BASE | 0x8207) & 0x7FFF_FFFF));
        assert_eq!(d.csr & csr::DSPINT, 0, "replies raise no DSPINT");
        for _ in 0..7 {
            mail(&mut d, &mut ram, 0);
            assert_eq!(d.next_event(), 20 * 30375 / 2);
            d.zelda_request();
            assert_eq!(take(&mut d), None, "a sub-frame sends no mail");
            assert_ne!(d.csr & csr::DSPINT, 0);
            d.csr &= !csr::DSPINT;
        }
        mail(&mut d, &mut ram, 0);
        assert_eq!(d.next_event(), u64::MAX, "nothing past the frame's seventh");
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
        d.write16(0x16, 0, &mut ram, 0, true);
        assert_eq!(d.read16(0x16, 0) & 1, 1);
    }

    #[test]
    fn audio_dma_raises_aidint_per_block() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x100];
        let mut out = crate::audio::Sink::default();
        // 32 * 4 = 128 bytes = 32 samples a block, at 32 kHz: 15187.5 cycles a sample.
        d.write16(0x36, 0x8000 | 4, &mut ram, 1000, true);
        d.pump(1000 + 31 * 30375 / 2, &ram, &mut out, true);
        assert_eq!(d.csr & csr::AIDINT, 0);
        assert!(!d.audio_due(1000 + 32 * 30375 / 2 - 1));
        assert!(d.audio_due(1000 + 32 * 30375 / 2));
        d.pump(1000 + 32 * 30375 / 2, &ram, &mut out, true);
        assert_ne!(d.csr & csr::AIDINT, 0);
        d.write16(0x0A, csr::AIDINT, &mut ram, 0, true);
        assert_eq!(d.csr & csr::AIDINT, 0);
        // At 48 kHz (AICR bit 6 clear) the next block takes 10125 cycles a sample.
        let at = 1000 + 32 * 30375 / 2;
        d.pump(at + 1, &ram, &mut out, false);
        assert!(!d.audio_due(at + 32 * 30375 / 2 - 1));
        d.write16(0x36, 4, &mut ram, at, true);
        d.write16(0x36, 0x8000 | 4, &mut ram, at, false);
        assert!(d.audio_due(at + 32 * 10125));
        // The control register reads back, so the play bit can be set by read-modify-write.
        d.write16(0x36, 0x14, &mut ram, 0, true);
        assert_eq!(d.read16(0x36, 0), 0x14);
        let v = d.read16(0x36, 0);
        d.write16(0x36, v | 0x8000, &mut ram, 0, true);
        assert_eq!(d.read16(0x36, 0), 0x8014);
    }

    /// The samples go out as they play, read from RAM at that moment, and the block restarts
    /// from the address latched at its end.
    #[test]
    fn audio_dma_reads_ram_as_it_plays() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x200];
        for i in 0..0x100 {
            ram[2 * i..2 * i + 2].copy_from_slice(&(i as i16).to_be_bytes());
        }
        let mut out = crate::audio::Sink::default();
        d.write16(0x32, 0x0000, &mut ram, 0, false);
        d.write16(0x36, 0x8000 | 2, &mut ram, 0, false); // 64 bytes = 16 samples
        d.pump(3 * 10125 + 1, &ram, &mut out, false);
        assert_eq!(out.frames, [[0, 1], [2, 3], [4, 5], [6, 7]]);
        // A write ahead of the cursor is heard; the latch moves on for the next block.
        ram[16..20].copy_from_slice(&[0x7F, 0xFF, 0x80, 0x00]);
        d.write16(0x32, 0x0100, &mut ram, 0, false);
        d.pump(16 * 10125 + 1, &ram, &mut out, false);
        assert_eq!(out.frames.len(), 17);
        assert_eq!(out.frames[4], [32767, -32768]);
        assert_eq!(out.frames[15], [30, 31]);
        assert_eq!(out.frames[16], [0x80, 0x81], "the next block, from 100h");
        // Stopped, the output is silence up to the time.
        d.write16(0x36, 2, &mut ram, 16 * 10125 + 1, false);
        d.pump(20 * 10125, &ram, &mut out, false);
        assert_eq!(out.frames.len(), 20);
        assert_eq!(out.frames[19], [0, 0]);
    }
}

// The mail log is a probe's: not state.
crate::fields!(Dsp {
    to_dsp,
    to_cpu,
    outbox,
    csr,
    aram,
    ar_regs,
    ai_start,
    ai_len,
    ai_playing,
    ai_block_end,
    ai_block_start,
    ai_block_addr,
    ai_block_rate32,
    ai_block_sent,
    greeting_pending,
    boot_cmd,
    task,
    cmd_left,
    cmd_words,
    zelda,
    zelda_request_at,
    ax_header,
    ax_lists,
    tm_pending,
    switch,
    card_cmd,
});
crate::fields!(Task { iram_mmem, iram_addr, iram_len, dram_mmem, init_vector, ucode_hash, started });
