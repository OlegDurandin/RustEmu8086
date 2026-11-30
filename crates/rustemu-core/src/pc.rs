//! The hardware of an IBM PC/XT that an operating system drives itself: the interrupt controller
//! 8259 (ports 20h/21h), the timer 8253 (40h–43h), the keyboard controller with IRQ1 (60h, 64h)
//! and port 61h, the CMOS clock (70h/71h) and the CRT controller's cursor (3D4h/3D5h).
//!
//! Programs run as in Emu8086 without it: their ports are latches and IRQ0 comes from a queue.
//! It is switched on by booting from a floppy ([`crate::Machine::boot_os`]): the OS programs the
//! timer, masks and acknowledges interrupts and reads scan codes from port 60h in its INT 09h.

use std::collections::VecDeque;

use crate::dos::DateTime;

/// Frequency of the timer's input clock, Hz.
pub const PIT_HZ: f64 = 1_193_182.0;

/// The interrupt controller 8259A, single (PC/XT): edge-triggered requests, fully nested
/// priorities (IRQ0 highest), specific and non-specific EOI, auto-EOI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pic {
    /// Interrupt request register: bit n = IRQ n raised and not yet acknowledged.
    pub irr: u8,
    /// In-service register: bit n = the handler of IRQ n runs (until its EOI).
    pub isr: u8,
    /// Interrupt mask register (port 21h): bit n = IRQ n masked.
    pub imr: u8,
    /// Vector of IRQ0 (ICW2); IRQ n is vector `base + n`.
    pub base: u8,
    /// Next initialization word expected at port 21h: 2, 3, 4, or 0 = initialized.
    init: u8,
    single: bool,
    needs_icw4: bool,
    auto_eoi: bool,
    read_isr: bool,
}

impl Default for Pic {
    /// As the BIOS leaves it: vectors 08h–0Fh, IRQ 0, 1 and 6 (timer, keyboard, floppy) enabled.
    fn default() -> Self {
        Pic {
            irr: 0,
            isr: 0,
            imr: 0xBC,
            base: 8,
            init: 0,
            single: true,
            needs_icw4: true,
            auto_eoi: false,
            read_isr: false,
        }
    }
}

impl Pic {
    /// Raises IRQ `n` (0..7).
    pub fn raise(&mut self, n: u8) {
        self.irr |= 1 << n;
    }

    /// The IRQ the CPU would get now: the highest priority unmasked request above every
    /// interrupt in service.
    pub fn pending(&self) -> Option<u8> {
        let req = self.irr & !self.imr;
        for n in 0..8 {
            if self.isr & (1 << n) != 0 {
                return None;
            }
            if req & (1 << n) != 0 {
                return Some(n);
            }
        }
        None
    }

    /// The CPU acknowledges the pending IRQ: returns its vector.
    pub fn acknowledge(&mut self) -> Option<u8> {
        let n = self.pending()?;
        self.irr &= !(1 << n);
        if !self.auto_eoi {
            self.isr |= 1 << n;
        }
        Some(self.base.wrapping_add(n))
    }

    /// Non-specific EOI: the highest priority interrupt in service ends.
    pub fn eoi(&mut self) {
        if self.isr != 0 {
            self.isr &= self.isr - 1;
        }
    }

    fn write(&mut self, port: u16, v: u8) {
        if port & 1 == 0 {
            if v & 0x10 != 0 {
                // ICW1: initialization starts.
                self.imr = 0;
                self.isr = 0;
                self.irr = 0;
                self.read_isr = false;
                self.single = v & 2 != 0;
                self.needs_icw4 = v & 1 != 0;
                self.auto_eoi = false;
                self.init = 2;
            } else if v & 0x08 != 0 {
                // OCW3: which register port 20h reads.
                if v & 2 != 0 {
                    self.read_isr = v & 1 != 0;
                }
            } else {
                // OCW2: end of interrupt.
                match v >> 5 {
                    1 => self.eoi(),
                    3 => self.isr &= !(1 << (v & 7)),
                    _ => {}
                }
            }
            return;
        }
        let next_after_icw3 = if self.needs_icw4 { 4 } else { 0 };
        match self.init {
            2 => {
                self.base = v & 0xF8;
                self.init = if self.single { next_after_icw3 } else { 3 };
            }
            3 => self.init = next_after_icw3,
            4 => {
                self.auto_eoi = v & 2 != 0;
                self.init = 0;
            }
            _ => self.imr = v,
        }
    }

    fn read(&self, port: u16) -> u8 {
        match (port & 1, self.read_isr) {
            (0, true) => self.isr,
            (0, false) => self.irr,
            _ => self.imr,
        }
    }
}

/// One counter of the timer 8253.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Counter {
    /// Counts per period, 1..=65536 (a written 0 means 65536).
    reload: u32,
    mode: u8,
    /// Access: 1 = low byte, 2 = high byte, 3 = low then high.
    access: u8,
    /// Timer clock when the count was loaded.
    start: u64,
    /// Mode 0: the terminal count has not been reached yet.
    armed: bool,
    write_low: Option<u8>,
    read_high: bool,
    latched: Option<u16>,
}

impl Default for Counter {
    fn default() -> Self {
        // As the BIOS programs counter 0: mode 3, 65536 counts (18.2 Hz).
        Counter {
            reload: 65536,
            mode: 3,
            access: 3,
            start: 0,
            armed: false,
            write_low: None,
            read_high: false,
            latched: None,
        }
    }
}

impl Counter {
    fn elapsed(&self, now: u64) -> u64 {
        now.saturating_sub(self.start)
    }

    /// The current count (counts down from `reload`).
    fn count(&self, now: u64) -> u16 {
        let r = self.reload as u64;
        (r - self.elapsed(now) % r) as u16
    }

    /// The output pin: high for the first half of a square wave (mode 3), or after the terminal
    /// count (mode 0), or except for the last count (mode 2).
    fn out(&self, now: u64) -> bool {
        let r = self.reload as u64;
        let e = self.elapsed(now);
        match self.mode {
            0 => e >= r,
            2 => e % r != r - 1,
            _ => e % r < r.div_ceil(2),
        }
    }

    fn write(&mut self, v: u8, now: u64) {
        let value = match self.access {
            1 => v as u32,
            2 => (v as u32) << 8,
            _ => match self.write_low.take() {
                None => {
                    self.write_low = Some(v);
                    return;
                }
                Some(lo) => lo as u32 | ((v as u32) << 8),
            },
        };
        self.reload = if value == 0 { 65536 } else { value };
        self.start = now;
        self.armed = true;
    }

    fn read(&mut self, now: u64) -> u8 {
        let value = self.latched.unwrap_or_else(|| self.count(now));
        let (byte, done) = match self.access {
            1 => (value as u8, true),
            2 => ((value >> 8) as u8, true),
            _ if self.read_high => ((value >> 8) as u8, true),
            _ => (value as u8, false),
        };
        self.read_high = !done;
        if done {
            self.latched = None;
        }
        byte
    }
}

/// The timer 8253: counter 0 drives IRQ0, counter 2 the speaker (its output is bit 5 of port
/// 61h); counter 1 (DRAM refresh) only counts.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Pit {
    counters: [Counter; 3],
    /// Timer clocks since the boot.
    pub clock: u64,
    frac: f64,
}

impl Pit {
    /// Advances by `clocks` input clocks (with a fraction carried over). Returns whether counter
    /// 0 reached its terminal count, that is IRQ0.
    pub fn advance(&mut self, clocks: f64) -> bool {
        self.frac += clocks;
        let n = self.frac as u64;
        self.frac -= n as f64;
        let before = self.clock;
        self.clock += n;
        let c = &mut self.counters[0];
        let r = c.reload as u64;
        if c.mode == 0 {
            let fire = c.armed && c.elapsed(self.clock) >= r;
            if fire {
                c.armed = false;
            }
            fire
        } else {
            c.elapsed(self.clock) / r > c.elapsed(before) / r
        }
    }

    /// Reloads per second of counter 0 (the IRQ0 rate).
    pub fn irq0_hz(&self) -> f64 {
        PIT_HZ / self.counters[0].reload as f64
    }

    fn write(&mut self, port: u16, v: u8) {
        let now = self.clock;
        if port == 0x43 {
            let ch = (v >> 6) as usize;
            if ch == 3 {
                return; // read-back is an 8254 command
            }
            let c = &mut self.counters[ch];
            let access = (v >> 4) & 3;
            if access == 0 {
                c.latched.get_or_insert(c.count(now));
                return;
            }
            c.access = access;
            c.mode = match (v >> 1) & 7 {
                6 => 2,
                7 => 3,
                m => m,
            };
            c.write_low = None;
            c.read_high = false;
            c.latched = None;
            return;
        }
        self.counters[(port - 0x40) as usize].write(v, now);
    }

    fn read(&mut self, port: u16) -> u8 {
        let now = self.clock;
        self.counters[(port - 0x40) as usize].read(now)
    }
}

/// One byte the keyboard sends: a make or break scan code, and for the key's make code the
/// character the GUI typed (the BIOS INT 09h puts it into the keyboard buffer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScanByte {
    /// Scan code; bit 7 set = key released.
    pub code: u8,
    /// ASCII of the typed key (0 for extended keys), only on its make code.
    pub ascii: Option<u8>,
}

/// The keyboard and its controller: scan codes wait in a queue, one at a time in the output
/// buffer (port 60h) with IRQ1, the next after the previous was handled (no IRQ1 in service).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Keyboard {
    queue: VecDeque<ScanByte>,
    /// The byte in the output buffer.
    pub data: ScanByte,
    /// Output buffer full: `data` has not been read yet.
    pub full: bool,
}

/// Most scan codes the queue holds (a pasted text waits in the GUI's own buffer).
const KEY_QUEUE: usize = 512;

impl Keyboard {
    /// Queues a typed key: Shift or Ctrl down when the character needs it, the key down and up.
    pub fn type_key(&mut self, scan: u8, ascii: u8) {
        if self.queue.len() + 6 > KEY_QUEUE {
            return;
        }
        let shift = ascii.is_ascii_uppercase() || b"!@#$%^&*()_+{}|:\"<>?~".contains(&ascii);
        let ctrl = (1..=26).contains(&ascii) && !matches!(scan, 0x0E | 0x0F | 0x1C | 0x01);
        let modifier = if shift {
            Some(0x2A)
        } else if ctrl {
            Some(0x1D)
        } else {
            None
        };
        let mut push = |code: u8, ascii: Option<u8>| self.queue.push_back(ScanByte { code, ascii });
        if let Some(m) = modifier {
            push(m, None);
        }
        push(scan & 0x7F, Some(ascii));
        push(scan | 0x80, None);
        if let Some(m) = modifier {
            push(m | 0x80, None);
        }
    }

    /// Keys typed and not yet taken by the computer.
    pub fn has_pending(&self) -> bool {
        !self.queue.is_empty() || self.full
    }

    /// Reads port 60h: the byte in the output buffer, which is then empty.
    pub fn read_data(&mut self) -> ScanByte {
        self.full = false;
        self.data
    }
}

/// The PC/XT hardware of a booted operating system (see the module documentation).
#[derive(Debug, Clone, PartialEq)]
pub struct PcHardware {
    /// Interrupt controller.
    pub pic: Pic,
    /// Timer.
    pub pit: Pit,
    /// Keyboard controller.
    pub keyboard: Keyboard,
    /// The floppy drive booted from (INT 19h boots it again).
    pub boot_drive: u8,
    /// Port 61h as last written (bit 0: gate of counter 2, bit 1: speaker).
    port61: u8,
    refresh: bool,
    cmos_index: u8,
    crtc_index: u8,
    /// CRT controller registers 0Ah–0Fh (cursor shape, start address, cursor position).
    pub crtc: [u8; 16],
    /// Date and time for the CMOS clock instead of the host's (tests).
    pub fixed_time: Option<DateTime>,
    /// A hard disk is attached (CMOS type 47, user-defined).
    pub has_hard_disk: bool,
    /// The OS asked the keyboard controller to reset the CPU (command FEh to port 64h).
    pub reset_requested: bool,
}

impl PcHardware {
    /// The hardware as the BIOS leaves it after booting from `boot_drive`.
    pub fn new(boot_drive: u8) -> Self {
        PcHardware {
            pic: Pic::default(),
            pit: Pit::default(),
            keyboard: Keyboard::default(),
            boot_drive,
            port61: 0,
            refresh: false,
            cmos_index: 0,
            crtc_index: 0,
            crtc: [0; 16],
            fixed_time: None,
            has_hard_disk: false,
            reset_requested: false,
        }
    }

    /// Ports this hardware answers.
    pub fn owns(port: u16) -> bool {
        matches!(port, 0x20 | 0x21 | 0x40..=0x43 | 0x60 | 0x61 | 0x64 | 0x70 | 0x71 | 0x3D4 | 0x3D5)
    }

    /// Advances the timer by `clocks`; IRQ0 on its terminal count. Then the keyboard.
    pub fn advance(&mut self, clocks: f64) {
        if self.pit.advance(clocks) {
            self.pic.raise(0);
        }
        self.update_keyboard();
    }

    /// The next scan code goes to the output buffer (with IRQ1) once the previous one was read
    /// and its interrupt has ended.
    pub fn update_keyboard(&mut self) {
        let busy = (self.pic.isr | self.pic.irr) & 2 != 0;
        if !self.keyboard.full
            && !busy
            && let Some(b) = self.keyboard.queue.pop_front()
        {
            self.keyboard.data = b;
            self.keyboard.full = true;
            self.pic.raise(1);
        }
    }

    /// IN of a byte from one of [`PcHardware::owns`]'s ports.
    pub fn input8(&mut self, port: u16) -> u8 {
        match port {
            0x20 | 0x21 => self.pic.read(port),
            0x40..=0x42 => self.pit.read(port),
            0x43 => 0xFF,
            0x60 => self.keyboard.read_data().code,
            0x61 => {
                // Bit 4 toggles with the DRAM refresh; bit 5 is counter 2's output.
                self.refresh = !self.refresh;
                let out2 = self.pit.counters[2].out(self.pit.clock);
                (self.port61 & 0x0F) | if self.refresh { 0x10 } else { 0 } | if out2 { 0x20 } else { 0 }
            }
            0x64 => 0x14 | self.keyboard.full as u8,
            0x70 => self.cmos_index,
            0x71 => self.cmos(self.cmos_index),
            0x3D4 => self.crtc_index,
            0x3D5 => self.crtc[(self.crtc_index & 0x0F) as usize],
            _ => 0xFF,
        }
    }

    /// OUT of a byte to one of [`PcHardware::owns`]'s ports. Returns the new cursor position
    /// (offset in characters) when the CRT controller's cursor moved.
    pub fn output8(&mut self, port: u16, v: u8) -> Option<u16> {
        match port {
            0x20 | 0x21 => {
                self.pic.write(port, v);
                self.update_keyboard();
            }
            0x40..=0x43 => self.pit.write(port, v),
            // A command to the keyboard (LEDs, rate): it answers ACK.
            0x60 => self.keyboard.queue.push_front(ScanByte { code: 0xFA, ascii: None }),
            0x61 => self.port61 = v,
            0x64 if v == 0xFE => self.reset_requested = true,
            0x70 => self.cmos_index = v & 0x7F,
            0x3D4 => self.crtc_index = v,
            0x3D5 => {
                let i = (self.crtc_index & 0x0F) as usize;
                self.crtc[i] = v;
                if i == 0x0E || i == 0x0F {
                    return Some(((self.crtc[0x0E] as u16) << 8) | self.crtc[0x0F] as u16);
                }
            }
            _ => {}
        }
        None
    }

    /// The CMOS of an AT: the clock in BCD, 24-hour, a 1.44 MB drive A:, 640 KB.
    fn cmos(&self, index: u8) -> u8 {
        let t = self.fixed_time.unwrap_or_else(crate::dos::host_now);
        let bcd = |v: u8| ((v / 10) << 4) | (v % 10);
        match index {
            0x00 => bcd(t.second),
            0x02 => bcd(t.minute),
            0x04 => bcd(t.hour),
            0x06 => t.weekday + 1,
            0x07 => bcd(t.day),
            0x08 => bcd(t.month),
            0x09 => bcd((t.year % 100) as u8),
            0x0A => 0x26,
            0x0B => 0x02,
            0x0D => 0x80,
            0x10 => 0x40,
            0x12 if self.has_hard_disk => 0xF0,
            0x19 if self.has_hard_disk => 47,
            0x14 => 0x41,
            0x15 => 0x80,
            0x16 => 0x02,
            0x32 => bcd((t.year / 100) as u8),
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pic_priorities_and_eoi() {
        let mut p = Pic { imr: 0, ..Pic::default() };
        p.raise(1);
        p.raise(0);
        assert_eq!(p.acknowledge(), Some(8));
        // IRQ1 waits until the timer's handler ends.
        assert_eq!(p.pending(), None);
        p.write(0x20, 0x20);
        assert_eq!(p.acknowledge(), Some(9));
        // Initialization: vectors from 70h, IRQ0 masked.
        for (port, v) in [(0x20, 0x13), (0x21, 0x70), (0x21, 0x01), (0x21, 0x01)] {
            p.write(port, v);
        }
        p.raise(0);
        p.raise(3);
        assert_eq!(p.acknowledge(), Some(0x73));
        p.write(0x20, 0x63);
        assert_eq!(p.isr, 0);
        p.write(0x20, 0x0B);
        assert_eq!(p.read(0x20), 0);
    }

    #[test]
    fn pit_rates_and_latched_counts() {
        let mut t = Pit::default();
        assert!(!t.advance(65535.0));
        assert!(t.advance(1.0));
        // Counter 0 at 100 Hz: 11932 counts.
        t.write(0x43, 0x36);
        t.write(0x40, 11932u16 as u8);
        t.write(0x40, (11932u16 >> 8) as u8);
        assert!((t.irq0_hz() - 100.0).abs() < 0.01);
        t.advance(100.0);
        t.write(0x43, 0x00);
        t.advance(50.0);
        let count = t.read(0x40) as u16 | ((t.read(0x40) as u16) << 8);
        assert_eq!(count, 11832);
        assert!(t.advance(11832.0));
    }

    #[test]
    fn keyboard_sends_shift_and_break_codes_one_at_a_time() {
        let mut hw = PcHardware::new(0);
        hw.pic.imr = 0;
        hw.keyboard.type_key(0x1E, b'A');
        hw.update_keyboard();
        let codes: Vec<u8> = std::iter::from_fn(|| {
            let v = hw.pic.acknowledge()?;
            assert_eq!(v, 9);
            let b = hw.input8(0x60);
            hw.output8(0x20, 0x20);
            Some(b)
        })
        .collect();
        assert_eq!(codes, [0x2A, 0x1E, 0x9E, 0xAA]);
    }
}
