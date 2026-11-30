//! The emulated PC: CPU + memory + devices + BIOS/DOS services.

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;

use crate::bus::{Bus, Memory, linear};
use crate::cpu::{self, Cpu, StepResult, flags};
use crate::devices::{Devices, DevicesSnapshot};
use crate::dos::{DosSnapshot, DosState};
use crate::memdrive::MemDrive;
use crate::video::{self, Video};

/// Number of floppy drives Emu8086 supports (FLOPPY_0..FLOPPY_3).
pub const MAX_FLOPPIES: usize = 4;
/// Size of a 1.44 MB floppy image: 80 cylinders, 2 heads, 18 sectors of 512 bytes.
pub const FLOPPY_SIZE: usize = 1_474_560;

/// Segment of the ROM area that holds interrupt stubs.
pub const ROM_SEG: u16 = 0xF000;
/// Offset of the first interrupt stub (`0F FF nn CF`, 4 bytes per vector).
pub const STUB_OFF: u16 = 0x1000;
/// Offset of the ROM INT 08h handler.
const INT08_OFF: u16 = 0xE000;
/// Segment where programs are loaded (PSP for COM/EXE).
pub const PROGRAM_SEG: u16 = 0x0700;
const HISTORY_DEPTH: usize =
    rustemu_target::resources::ResourceBudget::limit(rustemu_target::resources::Resource::HistorySteps);
/// Accounted snapshot and journal bytes the step-back history keeps at most: one `REP STOSW`
/// with CX = FFFFh is a single step that journals 128 K writes (about 1 MB), so a limit in steps
/// alone could hold more than a gigabyte. Older steps are forgotten first.
pub const HISTORY_BYTES: usize =
    rustemu_target::resources::ResourceBudget::limit(rustemu_target::resources::Resource::HistoryBytes);

/// The name of BIOS drive `drive` in messages: FLOPPY_n or the hard disk.
pub fn drive_name(drive: u8) -> String {
    if drive & 0x80 != 0 { "the hard disk".into() } else { format!("FLOPPY_{drive}") }
}

/// Everything on the bus except the CPU.
pub struct System {
    /// The 1 MiB of memory (RAM, video memory, BIOS data area and ROM stubs).
    pub mem: Memory,
    /// The I/O ports and the virtual devices.
    pub dev: Devices,
    /// Keyboard buffer: (scan code << 8) | ASCII.
    pub keys: VecDeque<u16>,
    /// Hardware interrupts waiting for the CPU (IRQ0 of the timer: vector 08h), when there is no
    /// [`System::hw`].
    pub irq: VecDeque<u8>,
    /// The PC/XT hardware of an operating system booted from a floppy (interrupt controller,
    /// timer, keyboard IRQ, CMOS); `None` for programs, which see Emu8086's ports.
    pub hw: Option<crate::pc::PcHardware>,
    /// The interrupt and port trace and its breakpoints ([`crate::trace`]).
    pub trace: crate::trace::Trace,
    /// The instruction being executed, for trace entries of its port accesses and IRQs (kept
    /// up to date only while recording).
    pub(crate) trace_at: crate::trace::TraceEntry,
    /// The 8087 coprocessor.
    pub fpu: crate::fpu::Fpu,
    /// Port I/O, an accepted IRQ, a BIOS/DOS service or an 8087 instruction happened (see
    /// [`Machine::step`] history).
    pub(crate) touched: bool,
}

impl Bus for System {
    #[inline]
    fn read8(&mut self, a: u32) -> u8 {
        self.mem.read8(a)
    }
    #[inline]
    fn write8(&mut self, a: u32, v: u8) {
        self.mem.write8(a, v)
    }
    fn port_in8(&mut self, p: u16) -> u8 {
        let v = self.input8(p);
        if self.trace.sees_ports() {
            self.trace.port(p, v as u16, false, false, self.trace_at);
        }
        v
    }
    fn port_out8(&mut self, p: u16, v: u8) {
        if self.trace.sees_ports() {
            self.trace.port(p, v as u16, false, true, self.trace_at);
        }
        self.output8(p, v);
    }
    fn port_in16(&mut self, p: u16) -> u16 {
        let v = if self.hw.is_some() {
            self.input8(p) as u16 | ((self.input8(p.wrapping_add(1)) as u16) << 8)
        } else {
            self.touched = true;
            self.dev.input16(p)
        };
        if self.trace.sees_ports() {
            self.trace.port(p, v, true, false, self.trace_at);
        }
        v
    }
    fn port_out16(&mut self, p: u16, v: u16) {
        if self.trace.sees_ports() {
            self.trace.port(p, v, true, true, self.trace_at);
        }
        if self.hw.as_ref().is_some_and(|_| crate::pc::PcHardware::owns(p)) {
            self.output8(p, v as u8);
            self.output8(p.wrapping_add(1), (v >> 8) as u8);
            return;
        }
        self.touched = true;
        self.dev.output16(p, v)
    }
    fn take_irq(&mut self) -> Option<u8> {
        let v = match &mut self.hw {
            Some(hw) => hw.pic.acknowledge(),
            None => self.irq.pop_front(),
        };
        self.touched |= v.is_some();
        if let Some(vector) = v {
            let at = self.trace_at;
            self.trace.push(crate::trace::TraceEntry { kind: crate::trace::TraceKind::Irq { vector }, ..at });
        }
        v
    }
    fn fpu(&mut self) -> Option<&mut crate::fpu::Fpu> {
        self.touched = true;
        Some(&mut self.fpu)
    }
}

impl System {
    /// IN of a byte: the PC hardware of a booted OS, or Emu8086's devices.
    fn input8(&mut self, p: u16) -> u8 {
        self.touched = true;
        match &mut self.hw {
            Some(hw) if crate::pc::PcHardware::owns(p) => hw.input8(p),
            // No card answers: the bus floats high (an OS probing serial ports, network cards).
            Some(_) if !Devices::is_device_port(p) => 0xFF,
            _ => self.dev.input8(p),
        }
    }

    /// OUT of a byte: the PC hardware of a booted OS, or Emu8086's devices.
    fn output8(&mut self, p: u16, v: u8) {
        self.touched = true;
        match &mut self.hw {
            Some(hw) if crate::pc::PcHardware::owns(p) => {
                if let Some(at) = hw.output8(p, v) {
                    // The CRT controller's cursor is what the screen shows (page 0).
                    let cols = self.mem.read16(video::BDA + 0x4A).max(1);
                    self.mem.write8(video::BDA + 0x50, (at % cols) as u8);
                    self.mem.write8(video::BDA + 0x51, (at / cols) as u8);
                }
            }
            _ => self.dev.output8(p, v),
        }
    }
}

pub use rustemu_target::Event;

/// Kind of the loaded program, which decides where and how it is loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadKind {
    /// COM: one segment at PSP:0100h.
    Com,
    /// EXE (MZ): relocated at the segment after the PSP.
    Exe,
    /// BIN: raw bytes at `#load_segment#:#load_offset#`.
    Bin,
    /// Boot sector: 512 bytes at 0000:7C00h.
    Boot,
}

/// Information about the loaded program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadInfo {
    /// How it was loaded.
    pub kind: LoadKind,
    /// Physical address of the first byte of the load image.
    pub image_base: u32,
    /// Length of the load image in bytes.
    pub image_len: u32,
    /// Segment that relocations were based on (EXE) / load segment.
    pub load_segment: u16,
    /// Segment of the PSP (COM and EXE).
    pub psp: Option<u16>,
}

struct MzHeader {
    header_size: usize,
    file_size: usize,
    ss: u16,
    sp: u16,
    ip: u16,
    cs: u16,
    relocs: Vec<(u16, u16)>,
}

fn parse_mz(file: &[u8]) -> Result<MzHeader, String> {
    if file.len() < 0x1C || !matches!(&file[..2], b"MZ" | b"ZM") {
        return Err("not an MZ executable".into());
    }
    let w = |o: usize| u16::from_le_bytes([file[o], file[o + 1]]);
    let last = w(2) as usize;
    let pages = w(4) as usize;
    let nrel = w(6) as usize;
    let header_size = w(8) as usize * 16;
    let rel_off = w(0x18) as usize;
    if pages == 0 || last >= 512 {
        return Err("corrupt EXE size".into());
    }
    let file_size = if last == 0 { pages * 512 } else { (pages - 1) * 512 + last };
    if file_size > file.len() {
        return Err("truncated EXE file".into());
    }
    if !(0x1C..=file_size).contains(&header_size) {
        return Err("corrupt EXE header".into());
    }
    let rel_end = rel_off
        .checked_add(nrel.checked_mul(4).ok_or("corrupt relocation table")?)
        .ok_or("corrupt relocation table")?;
    if nrel != 0 && (rel_off < 0x1C || rel_end > header_size) {
        return Err("corrupt relocation table".into());
    }
    let image_len = file_size - header_size;
    let mut relocs = Vec::with_capacity(nrel);
    for i in 0..nrel {
        let at = rel_off + i * 4;
        let (off, seg) = (w(at), w(at + 2));
        let target = (seg as usize)
            .checked_mul(16)
            .and_then(|a| a.checked_add(off as usize))
            .and_then(|a| a.checked_add(2))
            .ok_or("corrupt relocation target")?;
        if target > image_len {
            return Err("corrupt relocation target".into());
        }
        relocs.push((off, seg));
    }
    Ok(MzHeader { header_size, file_size, ss: w(0x0E), sp: w(0x10), ip: w(0x14), cs: w(0x16), relocs })
}

/// Returns the load module of a validated MZ executable, excluding its header
/// and any overlay bytes after the size declared in the header.
pub fn mz_image(file: &[u8]) -> Result<&[u8], String> {
    let h = parse_mz(file)?;
    Ok(&file[h.header_size..h.file_size])
}

/// Service result of an HLE interrupt handler.
pub(crate) enum Svc {
    Ret,
    Block,
    /// Like `Block`, but waiting for time to pass rather than for a key.
    Sleep,
    Terminate(u8),
    /// Return from the interrupt immediately and stop with this event.
    Stop(Event),
}

/// State before one step, for step-back. Kept small: most instructions only change the CPU and
/// memory; the rest is captured only for instructions that can reach devices, the keyboard or
/// BIOS/DOS (see [`Machine::may_touch_system`]).
struct Snapshot {
    cpu: Cpu,
    undo: Vec<(u32, u8)>,
    output_len: usize,
    log: crate::log::Mark,
    terminated: Option<u8>,
    tick_instr: u64,
    tick_time: Option<web_time::Instant>,
    tick_frac: f64,
    bios_ticks: u32,
    system: Option<Box<SystemSnapshot>>,
}

impl Snapshot {
    /// Snapshot storage and dynamic payload capacities charged to [`HISTORY_BYTES`].
    fn journal_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.undo.capacity() * std::mem::size_of::<(u32, u8)>()
            + self.system.as_ref().map_or(0, |s| {
                std::mem::size_of::<SystemSnapshot>()
                    + s.keys.capacity() * 2
                    + s.irq.capacity()
                    + s.dev.allocated_bytes()
                    + s.dos.allocated_bytes()
                    + s.floppy_lens.capacity() * std::mem::size_of::<usize>()
                    + s.floppy_undo.capacity() * std::mem::size_of::<(u8, usize, u8)>()
            })
    }
}

/// The step-back history: at most [`HISTORY_DEPTH`] steps and [`HISTORY_BYTES`] of journals.
#[derive(Default)]
struct History {
    steps: VecDeque<Snapshot>,
    /// Journal bytes of `steps`.
    bytes: usize,
}

impl History {
    fn push(&mut self, s: Snapshot) {
        self.bytes += s.journal_bytes();
        self.steps.push_back(s);
        while self.steps.len() > HISTORY_DEPTH || self.bytes > HISTORY_BYTES {
            let Some(old) = self.steps.pop_front() else { break };
            self.bytes -= old.journal_bytes();
        }
    }

    fn pop_back(&mut self) -> Option<Snapshot> {
        let s = self.steps.pop_back()?;
        self.bytes -= s.journal_bytes();
        Some(s)
    }

    fn clear(&mut self) {
        self.steps.clear();
        self.bytes = 0;
    }

    fn len(&self) -> usize {
        self.steps.len()
    }
}

/// Devices, DOS, keyboard/IRQ queues, mouse and floppy before a step that can change them.
struct SystemSnapshot {
    keys: VecDeque<u16>,
    irq: VecDeque<u8>,
    hw: Option<crate::pc::PcHardware>,
    dev: DevicesSnapshot,
    dos: DosSnapshot,
    mouse: (u16, u16, u16),
    mouse_visible: bool,
    wait_until: Option<web_time::Instant>,
    floppy_lens: Vec<usize>,
    floppy_undo: Vec<(u8, usize, u8)>,
    fpu: crate::fpu::Fpu,
}

/// A saved copy of the whole machine ("save the emulator's state" in Emu8086). Files the program
/// has open on the host are not part of it; they stay as they are.
#[derive(Clone)]
pub struct MachineState {
    cpu: Cpu,
    fpu: crate::fpu::Fpu,
    mem: Vec<u8>,
    dev: Devices,
    keys: VecDeque<u16>,
    irq: VecDeque<u8>,
    output: rustemu_target::OutputBuffer,
    log: crate::log::Log,
    terminated: Option<u8>,
    loaded: Option<LoadInfo>,
    dos: DosSnapshot,
    mouse: (u16, u16, u16),
    mouse_visible: bool,
    floppies: Vec<Vec<u8>>,
    hard_disk: Option<crate::disk::HardDisk>,
    hw: Option<crate::pc::PcHardware>,
}

/// The emulated PC: the CPU, the bus (memory, ports, devices), BIOS/DOS services, breakpoints
/// and the step-back history.
pub struct Machine {
    /// The processor.
    pub cpu: Cpu,
    /// Memory, ports, devices and queues.
    pub sys: System,
    /// Physical addresses where [`Machine::run`] stops.
    pub breakpoints: HashSet<u32>,
    /// The loaded program (`None` before a load).
    pub loaded: Option<LoadInfo>,
    /// Text written by the program to the console (DOS output, BIOS teletype): the last
    /// megabyte or so (see [`rustemu_target::OutputBuffer`]).
    pub output: rustemu_target::OutputBuffer,
    /// Messages for the emulator log (unsupported services and such); repeats are counted and
    /// the log is bounded (see [`crate::log`]).
    pub log: crate::log::Log,
    /// The program ended with this exit code (INT 20h, INT 21h/4Ch, RET to the PSP).
    pub terminated: Option<u8>,
    /// Record history for step-back.
    pub history_enabled: bool,
    history: History,
    history_barrier: bool,
    /// Bytes overwritten on the floppies during a step: (drive, offset, old value).
    pub(crate) floppy_journal: Option<Vec<(u8, usize, u8)>>,
    pub(crate) dos: DosState,
    /// Fixed date/time for INT 21h/1Ah (tests); `None` = host clock.
    pub fixed_time: Option<crate::dos::DateTime>,
    /// Mouse state for INT 33h: x, y (in pixels of a 640x200 virtual screen), buttons.
    pub mouse: (u16, u16, u16),
    /// The mouse cursor is shown (INT 33h/01h and 02h).
    pub mouse_visible: bool,
    /// Floppy disk images FLOPPY_0..FLOPPY_3 for INT 13h (drives A:, B:, ...; DL = 0..3), 1.44 MB
    /// geometry. There is always at least one drive; an empty image reads as unformatted.
    pub floppies: Vec<Vec<u8>>,
    /// A floppy image was replaced since the OS last asked (INT 13h/16h, the change line).
    pub(crate) floppy_changed: [bool; MAX_FLOPPIES],
    /// The hard disk (INT 13h drive 80h), if one is attached ([`Machine::attach_hard_disk`]).
    pub hard_disk: Option<crate::disk::HardDisk>,
    /// Deliver IRQ0 (INT 08h -> INT 1Ch) on timer ticks. When off, the BIOS tick count at
    /// 0040:006C is still advanced.
    pub timer_irq: bool,
    /// Why the last run stopped at a trace breakpoint ([`Machine::take_break_reason`]).
    break_reason: Option<String>,
    /// The last step entered a hardware interrupt handler ([`rustemu_target::Target::interrupted`]).
    pub(crate) interrupted: bool,
    /// Timer source: `None` = host clock (18.2 Hz), `Some(n)` = one tick every `n` instructions.
    pub instructions_per_tick: Option<u64>,
    tick_instr: u64,
    tick_time: Option<web_time::Instant>,
    tick_frac: f64,
    /// End of a running INT 15h/86h wait.
    pub(crate) wait_until: Option<web_time::Instant>,
    /// Complete INT 15h/86h waits immediately (tests, headless runs).
    pub instant_waits: bool,
}

impl Default for Machine {
    fn default() -> Self {
        Self::new()
    }
}

impl Machine {
    /// A powered-on PC: IVT and BIOS data area set up, 80186 instructions enabled, no program.
    pub fn new() -> Self {
        let mut cpu = Cpu::new();
        // Emu8086 programs use a few 80186 instructions (PUSHA/POPA, PUSH imm, ...).
        cpu.model = crate::cpu::CpuModel::I80186;
        let mut m = Machine {
            cpu,
            sys: System {
                mem: Memory::new(),
                dev: Devices::new(),
                keys: VecDeque::new(),
                irq: VecDeque::new(),
                hw: None,
                trace: Default::default(),
                trace_at: crate::trace::TraceEntry::EMPTY,
                // ... and the 8087 coprocessor (the ESC instructions).
                fpu: crate::fpu::Fpu::new(),
                touched: false,
            },
            breakpoints: HashSet::new(),
            loaded: None,
            output: Default::default(),
            log: Default::default(),
            terminated: None,
            history_enabled: true,
            history: History::default(),
            history_barrier: false,
            floppy_journal: None,
            dos: DosState::default(),
            fixed_time: None,
            mouse: (0, 0, 0),
            mouse_visible: false,
            floppies: vec![Vec::new()],
            floppy_changed: [false; MAX_FLOPPIES],
            hard_disk: None,
            timer_irq: false,
            interrupted: false,
            break_reason: None,
            instructions_per_tick: None,
            tick_instr: 0,
            tick_time: None,
            tick_frac: 0.0,
            wait_until: None,
            instant_waits: false,
        };
        m.reset();
        m
    }

    /// Directory that DOS file functions operate in (the virtual drive C:).
    pub fn set_dos_root(&mut self, root: PathBuf) {
        self.dos.drive = Some(crate::dos::DosDrive::Host(root));
    }

    /// Makes drive C: a drive in memory (the browser); see [`Machine::dos_memory_drive`].
    pub fn set_dos_memory_drive(&mut self, drive: MemDrive) {
        self.dos.files.clear();
        self.dos.cwd.clear();
        self.dos.drive = Some(crate::dos::DosDrive::Memory(drive));
    }

    /// The memory drive C:, if drive C: is one.
    pub fn dos_memory_drive(&self) -> Option<&MemDrive> {
        match self.dos.drive.as_ref()? {
            crate::dos::DosDrive::Memory(d) => Some(d),
            crate::dos::DosDrive::Host(_) => None,
        }
    }

    /// The memory drive C: for changes from outside the program (uploads, deletions).
    pub fn dos_memory_drive_mut(&mut self) -> Option<&mut MemDrive> {
        match self.dos.drive.as_mut()? {
            crate::dos::DosDrive::Memory(d) => Some(d),
            crate::dos::DosDrive::Host(_) => None,
        }
    }

    /// The host folder that is drive C:, if drive C: is one.
    pub fn dos_host_root(&self) -> Option<&std::path::Path> {
        match self.dos.drive.as_ref()? {
            crate::dos::DosDrive::Host(root) => Some(root),
            crate::dos::DosDrive::Memory(_) => None,
        }
    }

    /// Cold boot: clears memory and installs the BIOS.
    pub fn reset(&mut self) {
        let drive = self.dos.drive.take();
        self.sys.mem.set_journaling(false);
        self.sys.mem.clear();
        // Devices are separate from the CPU (separate programs in Emu8086): the robot's room,
        // the air temperature and the clock survive a reset.
        let old = std::mem::take(&mut self.sys.dev);
        self.sys.dev.clock = old.clock;
        self.sys.dev.air_temperature = old.air_temperature;
        self.sys.dev.robot = old.robot;
        self.sys.dev.robot.reset_state();
        self.sys.keys.clear();
        self.sys.irq.clear();
        self.cpu.reset();
        self.sys.fpu = crate::fpu::Fpu::new();
        self.output.clear();
        self.log.clear();
        self.terminated = None;
        self.sys.hw = None;
        self.history.clear();
        self.history_barrier = false;
        self.floppy_journal = None;
        self.loaded = None;
        self.dos = DosState { drive, ..DosState::default() };
        self.tick_instr = 0;
        self.tick_time = None;
        self.tick_frac = 0.0;
        // A delay (INT 15h/86h) of the previous program must not shorten or stretch the next
        // one's; the cursor is hidden again (the mouse position is the host's).
        self.wait_until = None;
        self.mouse_visible = false;
        self.interrupted = false;
        self.install_bios();
    }

    fn install_bios(&mut self) {
        let mem = &mut self.sys.mem;
        for n in 0..=255u16 {
            let off = STUB_OFF + n * 4;
            let a = linear(ROM_SEG, off);
            mem.load(a, &[0x0F, 0xFF, n as u8, 0xCF]);
            mem.write16(n as u32 * 4, off);
            mem.write16(n as u32 * 4 + 2, ROM_SEG);
        }
        // INT 08h (IRQ0) handler: bump the BDA tick count and chain to INT 1Ch.
        //   push ax / push ds / xor ax,ax / mov ds,ax / inc word [46Ch] / jnz +4 /
        //   inc word [46Eh] / int 1Ch / mov al,20h / out 20h,al / pop ds / pop ax / iret
        mem.load(
            linear(ROM_SEG, INT08_OFF),
            &[
                0x50, 0x1E, 0x31, 0xC0, 0x8E, 0xD8, 0xFF, 0x06, 0x6C, 0x04, 0x75, 0x04, 0xFF, 0x06, 0x6E, 0x04, 0xCD,
                0x1C, 0xB0, 0x20, 0xE6, 0x20, 0x1F, 0x58, 0xCF,
            ],
        );
        mem.write16(8 * 4, INT08_OFF);
        // Reset vector: JMP F000:E05B -> HLT loop (no ROM BASIC here).
        mem.load(0xFFFF0, &[0xEA, 0x5B, 0xE0, 0x00, 0xF0]);
        mem.load(linear(ROM_SEG, 0xE05B), &[0xF4, 0xEB, 0xFD]);
        // BIOS data area.
        // Equipment: video 80x25 colour, floppy drives (bits 7-6 = drives - 1).
        let drives = self.floppies.len().clamp(1, MAX_FLOPPIES) as u16;
        mem.write16(video::BDA + 0x10, 0x0021 | ((drives - 1) << 6));
        mem.write8(video::BDA + 0x75, self.hard_disk.is_some() as u8);
        mem.write16(video::BDA + 0x13, 640);
        mem.write16(video::BDA + 0x1A, 0x1E);
        mem.write16(video::BDA + 0x1C, 0x1E);
        mem.load(0xFFFF5, b"10/25/26");
        mem.write8(0xFFFFE, 0xFF); // model: PC
        Video::set_mode(mem, 3);
    }

    // ---- loading ------------------------------------------------------------

    fn make_psp(&mut self, seg: u16, end_seg: u16) {
        let base = linear(seg, 0);
        let mem = &mut self.sys.mem;
        for i in 0..256 {
            mem.write8(base + i, 0);
        }
        mem.load(base, &[0xCD, 0x20]);
        mem.write16(base + 2, end_seg);
        // Far call to DOS dispatcher (INT 21h stub) at PSP:0005.
        mem.write8(base + 5, 0x9A);
        mem.write16(base + 6, STUB_OFF + 0x21 * 4);
        mem.write16(base + 8, ROM_SEG);
        mem.load(base + 0x50, &[0xCD, 0x21, 0xCB]);
        mem.write8(base + 0x80, 0);
        mem.write8(base + 0x81, 0x0D);
        self.dos.psp = seg;
        self.dos.dta = (seg, 0x80);
    }

    fn after_load(&mut self, info: LoadInfo) {
        self.loaded = Some(info);
        self.terminated = None;
        self.history.clear();
        self.output.clear();
        self.cpu.set_flags_word(flags::IF);
        self.cpu.halted = false;
    }

    /// Loads a COM program at PROGRAM_SEG:0100.
    pub fn load_com(&mut self, image: &[u8]) -> Result<(), String> {
        if image.len() > 0xFF00 - 2 {
            return Err("COM program is too large".into());
        }
        self.reset();
        let seg = PROGRAM_SEG;
        self.make_psp(seg, 0xA000);
        let base = linear(seg, 0x100);
        self.sys.mem.load(base, image);
        let c = &mut self.cpu;
        c.regs = [0; 8];
        c.sregs = [seg; 4];
        c.ip = 0x100;
        c.regs[cpu::SP] = 0xFFFE;
        self.sys.mem.write16(linear(seg, 0xFFFE), 0);
        self.after_load(LoadInfo {
            kind: LoadKind::Com,
            image_base: base,
            image_len: image.len() as u32,
            load_segment: seg,
            psp: Some(seg),
        });
        Ok(())
    }

    /// Loads an MZ executable after a PSP at PROGRAM_SEG.
    pub fn load_exe(&mut self, file: &[u8]) -> Result<(), String> {
        let h = parse_mz(file)?;
        let image = &file[h.header_size..h.file_size];
        let psp = PROGRAM_SEG;
        let load = psp + 0x10;
        if linear(load, 0) as usize + image.len() > 0xA0000 {
            return Err("EXE program is too large".into());
        }

        // All validation is complete. From here on loading cannot fail, so an
        // invalid executable leaves the previously running machine untouched.
        self.reset();
        self.make_psp(psp, 0xA000);
        let base = linear(load, 0);
        self.sys.mem.load(base, image);
        for (off, seg) in h.relocs {
            let a = linear(load.wrapping_add(seg), off);
            let v = self.sys.mem.read16(a).wrapping_add(load);
            self.sys.mem.write16(a, v);
        }
        let c = &mut self.cpu;
        c.regs = [0; 8];
        c.sregs = [psp, load.wrapping_add(h.cs), load.wrapping_add(h.ss), psp];
        c.ip = h.ip;
        c.regs[cpu::SP] = h.sp;
        self.after_load(LoadInfo {
            kind: LoadKind::Exe,
            image_base: base,
            image_len: image.len() as u32,
            load_segment: load,
            psp: Some(psp),
        });
        Ok(())
    }

    /// Loads a raw binary at `seg:off` and starts it there (Emu8086 `#make_bin#`).
    pub fn load_bin(&mut self, image: &[u8], seg: u16, off: u16) -> Result<(), String> {
        let base = linear(seg, off);
        if base as usize + image.len() > 0xA0000 {
            return Err("binary does not fit in memory".into());
        }
        self.reset();
        self.sys.mem.load(base, image);
        let c = &mut self.cpu;
        c.regs = [0; 8];
        c.sregs = [seg; 4];
        c.ip = off;
        c.regs[cpu::SP] = 0xFFFE;
        self.dos.psp = seg;
        self.after_load(LoadInfo {
            kind: LoadKind::Bin,
            image_base: base,
            image_len: image.len() as u32,
            load_segment: seg,
            psp: None,
        });
        Ok(())
    }

    /// Loads a boot sector at 0000:7C00.
    pub fn load_boot(&mut self, image: &[u8]) -> Result<(), String> {
        if image.len() > 512 {
            return Err("boot sector must be at most 512 bytes".into());
        }
        self.reset();
        let base = 0x7C00;
        self.sys.mem.load(base, image);
        let c = &mut self.cpu;
        c.regs = [0; 8];
        c.sregs = [0; 4];
        c.ip = 0x7C00;
        c.regs[cpu::SP] = 0x7C00;
        c.regs[cpu::DX] = 0;
        self.after_load(LoadInfo {
            kind: LoadKind::Boot,
            image_base: base,
            image_len: image.len() as u32,
            load_segment: 0,
            psp: None,
        });
        Ok(())
    }

    /// Writes DOS command line parameters into the PSP (offset 80h: length, text, CR).
    /// Like DOS, the text starts with a space: `"p1 p2"` is stored as `" p1 p2"`.
    pub fn set_command_line(&mut self, args: &str) {
        let Some(psp) = self.loaded.as_ref().and_then(|l| l.psp) else { return };
        let text: Vec<u8> =
            if args.is_empty() { Vec::new() } else { std::iter::once(b' ').chain(args.bytes()).take(126).collect() };
        let base = linear(psp, 0x80);
        self.sys.mem.write8(base, text.len() as u8);
        self.sys.mem.load(base + 1, &text);
        self.sys.mem.write8(base + 1 + text.len() as u32, 0x0D);
    }

    /// Sets a register by name (`AX`..`DI`, `CS`..`SS`, `IP`, `FLAGS`).
    pub fn set_register(&mut self, name: &str, v: u16) -> bool {
        let u = name.to_ascii_uppercase();
        if let Some(i) = cpu::REG16_NAMES.iter().position(|r| *r == u) {
            self.cpu.regs[i] = v;
        } else if let Some(i) = cpu::REG8_NAMES.iter().position(|r| *r == u) {
            self.cpu.set_reg8(i as u8, v as u8);
        } else if let Some(i) = cpu::SREG_NAMES.iter().position(|r| *r == u) {
            self.cpu.sregs[i] = v;
        } else if u == "IP" {
            self.cpu.ip = v;
        } else if u == "FLAGS" {
            self.cpu.set_flags_word(v);
        } else {
            return false;
        }
        true
    }

    // ---- keyboard -------------------------------------------------------------

    /// Puts a key into the BIOS keyboard buffer: scan code and ASCII (at most 64 waiting keys).
    /// A booted OS gets it from the keyboard instead: scan codes with IRQ1 (see [`crate::pc`]).
    pub fn push_key(&mut self, scan: u8, ascii: u8) {
        if let Some(hw) = &mut self.sys.hw {
            hw.keyboard.type_key(scan, ascii);
            hw.update_keyboard();
            return;
        }
        if self.sys.keys.len() < 64 {
            self.sys.keys.push_back(((scan as u16) << 8) | ascii as u16);
        }
        self.sys.dev.last_scan = scan;
        self.cpu.halted = false;
    }

    /// Pushes a character typed by the user, deriving the scan code.
    pub fn push_char(&mut self, c: u8) {
        let scan = crate::keyboard::scan_code_for(c);
        self.push_key(scan, c);
    }

    /// A BIOS/DOS service waits for a key (INT 16h, INT 21h input functions).
    pub fn is_waiting_input(&self) -> bool {
        self.dos.waiting
    }

    /// Keys typed and not yet taken: in the BIOS buffer, or still in the keyboard of a booted OS.
    pub fn has_pending_input(&self) -> bool {
        !self.sys.keys.is_empty() || self.sys.hw.as_ref().is_some_and(|hw| hw.keyboard.has_pending())
    }

    /// An operating system booted from a floppy runs here (see [`Machine::boot_os`]).
    pub fn is_booted_os(&self) -> bool {
        self.sys.hw.is_some()
    }

    /// The CPU executed HLT and waits for an interrupt (a booted OS idles so).
    pub fn is_idle(&self) -> bool {
        self.sys.hw.is_some() && self.cpu.halted && self.cpu.flags & flags::IF != 0
    }

    /// A hardware interrupt the CPU takes before the next instruction (interrupts enabled).
    fn irq_ready(&self) -> bool {
        self.cpu.flags & flags::IF != 0
            && match &self.sys.hw {
                Some(hw) => hw.pic.pending().is_some(),
                None => !self.sys.irq.is_empty(),
            }
    }

    /// An operating system was booted from floppy `drive` (sector 1 is loaded at 0000:7C00): it
    /// gets the PC/XT hardware ([`crate::pc`]: interrupt controller, timer with IRQ0, keyboard
    /// with IRQ1, CMOS), HLT waits for an interrupt instead of ending the program, and INT 19h
    /// boots the floppy again. Loading a program ([`Machine::reset`]) ends it.
    pub fn boot_os(&mut self, drive: u8) {
        let mut hw = crate::pc::PcHardware::new(drive);
        hw.fixed_time = self.fixed_time;
        hw.has_hard_disk = self.hard_disk.is_some();
        self.sys.hw = Some(hw);
        // The reset vector (JMP FFFF:0000) reboots too: BOP 19h before the HLT loop.
        self.sys.mem.load(linear(ROM_SEG, 0xE05B), &[0x0F, 0xFF, 0x19, 0xF4, 0xEB, 0xFD]);
    }

    /// The boot sector of BIOS drive `drive` (0..3 floppies, 80h the hard disk).
    pub fn boot_sector(&self, drive: u8) -> Result<Vec<u8>, String> {
        let name = drive_name(drive);
        let image = if drive == 0x80 {
            self.hard_disk.as_ref().map(|d| &d.data[..]).ok_or("there is no hard disk")?
        } else {
            self.floppies.get(drive as usize).map(|f| &f[..]).ok_or(format!("there is no {name}"))?
        };
        if image.len() < 512 {
            return Err(format!("{name} is empty"));
        }
        Ok(image[..512].to_vec())
    }

    /// INT 19h, a jump to the reset vector or a reset through the keyboard controller in a
    /// booted OS: a cold boot from the same drive.
    pub(crate) fn reboot(&mut self) -> Event {
        let drive = self.sys.hw.as_ref().map_or(0, |hw| hw.boot_drive);
        let sector = match self.boot_sector(drive) {
            Ok(s) => s,
            Err(e) => return Event::Error(format!("reboot: {e}")),
        };
        if let Err(e) = self.load_boot(&sector) {
            return Event::Error(e);
        }
        self.cpu.regs[cpu::DX] = drive as u16;
        self.boot_os(drive);
        self.log.push(format!("Reboot from {}", drive_name(drive)));
        Event::Continue
    }

    // ---- execution --------------------------------------------------------------

    /// Whether `addr` lies in BIOS ROM (stubs and ROM routines). Code there runs within one step.
    fn in_stubs(addr: u32) -> bool {
        addr >= linear(ROM_SEG, 0)
    }

    /// Executes one instruction. Calls into BIOS/DOS stubs complete within the same step.
    pub fn step(&mut self) -> Event {
        let ev = self.step_cpu();
        self.sys.trace.port_hit = None;
        self.sys.dev.tick(1);
        self.timer(1);
        ev
    }

    /// Advances the system timer after `instructions` executed instructions.
    fn timer(&mut self, instructions: u64) {
        if self.sys.hw.is_some() {
            // A booted OS: the 8253 counts 1.19 MHz; IRQ0 at the rate it programmed.
            let clocks = match self.instructions_per_tick {
                Some(n) => instructions as f64 * 65536.0 / n.max(1) as f64,
                None => {
                    let now = web_time::Instant::now();
                    let last = self.tick_time.replace(now).unwrap_or(now);
                    // Long pauses (debugger stopped) do not produce a burst of time.
                    now.duration_since(last).as_secs_f64().min(0.5) * crate::pc::PIT_HZ
                }
            };
            if let Some(hw) = &mut self.sys.hw {
                hw.advance(clocks);
            }
            return;
        }
        let ticks = match self.instructions_per_tick {
            Some(n) => {
                self.tick_instr += instructions;
                let t = self.tick_instr / n.max(1);
                self.tick_instr %= n.max(1);
                t
            }
            None => {
                let now = web_time::Instant::now();
                let last = *self.tick_time.get_or_insert(now);
                let el = now.duration_since(last).as_secs_f64();
                if el < 0.01 {
                    return;
                }
                self.tick_time = Some(now);
                // Long pauses (debugger stopped) do not produce a burst of ticks.
                self.tick_frac += el.min(0.5) * 18.206_5;
                let t = self.tick_frac as u64;
                self.tick_frac -= t as f64;
                t
            }
        };
        if ticks == 0 {
            return;
        }
        if self.timer_irq {
            if self.sys.irq.is_empty() {
                self.sys.irq.push_back(8);
            }
        } else {
            let a = video::BDA + 0x6C;
            let v = self.sys.mem.read16(a) as u32 | ((self.sys.mem.read16(a + 2) as u32) << 16);
            let v = (v + ticks as u32) % 0x1800B0;
            self.sys.mem.write16(a, v as u16);
            self.sys.mem.write16(a + 2, (v >> 16) as u16);
        }
    }

    fn step_cpu(&mut self) -> Event {
        if let Some(code) = self.terminated {
            return Event::Terminated(code);
        }
        if !self.history_enabled {
            self.floppy_journal = None;
            self.sys.dev.cancel_snapshot();
            if self.sys.mem.is_journaling() {
                self.sys.mem.set_journaling(false);
            }
            return self.step_with_stubs();
        }
        self.history_barrier = false;
        self.sys.touched = false;
        self.sys.mem.set_journaling(true);
        // The journal stays on between steps; what was written since the last step is not part
        // of this instruction's undo (or of the step-back would revert the debugger's edits).
        self.sys.mem.discard_journal();
        let snap_system = if self.may_touch_system() {
            Some(self.begin_system_snapshot())
        } else {
            self.floppy_journal = None;
            self.sys.dev.cancel_snapshot();
            None
        };
        let snap_cpu = self.cpu.clone();
        let out_len = self.output.len();
        let log_mark = self.log.mark();
        let snap_terminated = self.terminated;
        let snap_tick_instr = self.tick_instr;
        let snap_tick_time = self.tick_time;
        let snap_tick_frac = self.tick_frac;
        let ticks_addr = video::BDA + 0x6C;
        let snap_bios_ticks =
            self.sys.mem.read16(ticks_addr) as u32 | ((self.sys.mem.read16(ticks_addr + 2) as u32) << 16);
        let ev = self.step_with_stubs();
        {
            let undo = self.sys.mem.take_journal();
            let snap_system = snap_system.map(|s| self.finish_system_snapshot(s));
            // Safety net: an instruction that was not expected to reach devices or services did
            // (e.g. a CPU exception handled by a BIOS stub). Its old state was not captured.
            if snap_system.is_none() && self.sys.touched {
                self.history_barrier = true;
            }
            if self.history_barrier {
                self.history.clear();
                return ev;
            }
            // Re-polling a blocked input service changes nothing and is not worth recording.
            let idle = matches!(ev, Event::WaitingInput | Event::Sleeping)
                && undo.is_empty()
                && self.cpu.same_state(&snap_cpu)
                && self.output.len() == out_len
                && self.log.mark() == log_mark
                && self.terminated == snap_terminated
                && snap_system.as_ref().is_none_or(|s| self.system_unchanged(s));
            if !idle {
                self.history.push(Snapshot {
                    cpu: snap_cpu,
                    undo,
                    output_len: out_len,
                    log: log_mark,
                    terminated: snap_terminated,
                    tick_instr: snap_tick_instr,
                    tick_time: snap_tick_time,
                    tick_frac: snap_tick_frac,
                    bios_ticks: snap_bios_ticks,
                    system: snap_system.map(Box::new),
                });
            }
        }
        ev
    }

    /// Complete internal BIOS services within a debugger step. An IRQ handled entirely by
    /// BIOS must also execute the interrupted instruction: otherwise a timer tick between
    /// every click consumes every step and the debugger never advances. User IRQ handlers
    /// remain visible and are stepped normally.
    fn step_with_stubs(&mut self) -> Event {
        let pc = self.cpu.pc();
        let count = self.cpu.instr_count;
        let mut ev = self.step_inner();
        // Hardware interrupt entry executes no opcode (unlike INT n or a CPU trap).
        let irq = ev == Event::Continue && self.cpu.instr_count == count && self.cpu.pc() != pc;
        let bios_irq = irq && Self::in_stubs(self.cpu.pc());
        // Still in a handler when the step ends, unless the BIOS alone served it and the
        // interrupted instruction then ran.
        self.interrupted = irq;
        for pass in 0..2 {
            let mut guard = 0;
            while ev == Event::Continue && Self::in_stubs(self.cpu.pc()) && guard < 256 {
                ev = self.step_inner();
                guard += 1;
            }
            if pass == 0 && bios_irq && ev == Event::Continue && self.cpu.pc() == pc {
                self.interrupted = false;
                ev = self.step_inner();
            } else {
                break;
            }
        }
        ev
    }

    /// Can the next step change devices, the keyboard/IRQ queues, DOS or the floppy? Only port
    /// I/O, software interrupts, CPU exceptions (divide error, BOUND, INTO, single-step trap),
    /// hardware IRQs and code in the BIOS segment do.
    fn may_touch_system(&self) -> bool {
        let c = &self.cpu;
        if c.cs() == ROM_SEG || c.flags & flags::TF != 0 || self.irq_ready() {
            return true;
        }
        let pc = c.pc();
        let mut op = 0;
        for i in 0..6 {
            op = self.sys.mem.read8((pc + i) & 0xF_FFFF);
            if !matches!(op, 0x26 | 0x2E | 0x36 | 0x3E | 0xF0 | 0xF1 | 0xF2 | 0xF3) {
                break;
            }
        }
        // ... and ESC: the 8087 state is saved only for its instructions.
        matches!(op, 0x62 | 0x6C..=0x6F | 0xCC..=0xCE | 0xD4 | 0xD8..=0xDF | 0xE4..=0xE7 | 0xEC..=0xEF | 0xF6 | 0xF7)
    }

    fn begin_system_snapshot(&mut self) -> SystemSnapshot {
        self.floppy_journal = Some(Vec::new());
        SystemSnapshot {
            keys: self.sys.keys.clone(),
            irq: self.sys.irq.clone(),
            hw: self.sys.hw.clone(),
            dev: self.sys.dev.begin_snapshot(),
            dos: self.dos.snapshot(),
            mouse: self.mouse,
            mouse_visible: self.mouse_visible,
            wait_until: self.wait_until,
            floppy_lens: self.floppies.iter().map(Vec::len).collect(),
            floppy_undo: Vec::new(),
            fpu: self.sys.fpu.clone(),
        }
    }

    fn finish_system_snapshot(&mut self, s: SystemSnapshot) -> SystemSnapshot {
        SystemSnapshot {
            dev: self.sys.dev.finish_snapshot(s.dev),
            floppy_undo: self.floppy_journal.take().unwrap_or_default(),
            ..s
        }
    }

    fn system_unchanged(&self, s: &SystemSnapshot) -> bool {
        s.floppy_undo.is_empty()
            && self.sys.fpu == s.fpu
            && self.sys.keys == s.keys
            && self.sys.irq == s.irq
            && self.sys.hw == s.hw
            && s.dev.is_unchanged(&self.sys.dev)
            && self.dos.snapshot() == s.dos
            && self.mouse == s.mouse
            && self.mouse_visible == s.mouse_visible
            && self.wait_until == s.wait_until
    }

    fn step_inner(&mut self) -> Event {
        if self.sys.trace.enabled {
            self.trace_instruction();
        }
        let ev = self.step_cpu_once();
        // The OS pulsed the CPU reset line through the keyboard controller (OUT 64h, FEh).
        if self.sys.hw.as_ref().is_some_and(|hw| hw.reset_requested) {
            return self.reboot();
        }
        ev
    }

    /// Recording the trace: the context of this instruction for its port accesses and IRQs,
    /// and an `INT n` it is (BIOS code itself, in segment F000, is not traced).
    fn trace_instruction(&mut self) {
        let c = &self.cpu;
        let at = crate::trace::TraceEntry {
            instruction: c.instr_count,
            cs: c.cs(),
            ip: c.ip,
            kind: crate::trace::TraceKind::Irq { vector: 0 },
            regs: [c.regs[cpu::AX], c.regs[cpu::BX], c.regs[cpu::CX], c.regs[cpu::DX]],
            ds_es: [c.sregs[cpu::DS], c.sregs[cpu::ES]],
        };
        self.sys.trace_at = at;
        if let Some(vector) = self.int_at_pc() {
            let ah = (self.cpu.regs[cpu::AX] >> 8) as u8;
            let kind = crate::trace::TraceKind::Int { vector, ah, via_call: false, result: None };
            self.sys.trace.push(crate::trace::TraceEntry { kind, ..at });
        }
    }

    /// The vector of the `INT n` / `INT3` / `INTO` (with OF set) at CS:IP, outside the BIOS.
    fn int_at_pc(&self) -> Option<u8> {
        if self.cpu.cs() == ROM_SEG {
            return None;
        }
        let pc = self.cpu.pc();
        match self.sys.mem.read8(pc) {
            0xCD => Some(self.sys.mem.read8((pc + 1) & 0xF_FFFF)),
            0xCC => Some(3),
            0xCE if self.cpu.flags & flags::OF != 0 => Some(4),
            _ => None,
        }
    }

    /// An interrupt breakpoint for the instruction at CS:IP.
    fn int_break_at_pc(&self) -> Option<crate::trace::IntBreak> {
        let vector = self.int_at_pc()?;
        self.sys.trace.int_break(vector, (self.cpu.regs[cpu::AX] >> 8) as u8)
    }

    /// A BIOS service `n` returned: its traced call gets AX and CF. Without one (an OS reached
    /// the service by a far call to the old vector) a call is recorded, at the caller's return
    /// address on the stack — unless an IRQ of this vector entered it.
    fn trace_service(&mut self, n: u8, ss: u16, sp: u16) {
        let (ax, cf) = (self.cpu.regs[cpu::AX], self.cpu.flags & flags::CF != 0);
        if self.sys.trace.complete(n, ax, cf) {
            return;
        }
        let irq = self.sys.trace.entries().last().is_some_and(|e| e.kind == crate::trace::TraceKind::Irq { vector: n });
        if irq {
            return;
        }
        let ip = self.sys.mem.read16(linear(ss, sp));
        let cs = self.sys.mem.read16(linear(ss, sp.wrapping_add(2)));
        let at = self.sys.trace_at;
        let ah = (at.regs[0] >> 8) as u8;
        let kind = crate::trace::TraceKind::Int { vector: n, ah, via_call: true, result: Some((ax, cf)) };
        self.sys.trace.push(crate::trace::TraceEntry { cs, ip, kind, ..at });
    }

    /// Why the last [`Machine::run`] stopped with [`Event::Breakpoint`] when it was not an
    /// address breakpoint: an interrupt or port breakpoint of the trace ("INT 13h AH=02").
    pub fn take_break_reason(&mut self) -> Option<String> {
        self.break_reason.take()
    }

    fn step_cpu_once(&mut self) -> Event {
        match self.cpu.step(&mut self.sys) {
            StepResult::Ok => Event::Continue,
            StepResult::Halted if self.irq_ready() => Event::Continue,
            // A booted OS idles until the timer or a key interrupts. On the host clock time has to
            // pass (the caller runs again later); on the instruction clock halted steps count.
            StepResult::Halted if self.is_idle() => match self.instructions_per_tick {
                None => Event::Sleeping,
                Some(_) => Event::Continue,
            },
            StepResult::Halted if self.sys.hw.is_none() && !self.sys.irq.is_empty() => Event::Continue,
            StepResult::Halted => Event::Halted,
            StepResult::Bop(n) => self.service(n),
        }
    }

    /// Runs up to `budget` steps, stopping at breakpoints and events.
    pub fn run(&mut self, budget: u64) -> Event {
        self.run_counted(budget).0
    }

    /// Like [`Machine::run`], also returning the number of consumed steps.
    pub fn run_counted(&mut self, budget: u64) -> (Event, u64) {
        // Devices advance in small slices so programs polling them see progress.
        const SLICE: u64 = 128;
        let mut ev = Event::Budget;
        let mut done = 0;
        let mut pending = 0;
        while done < budget {
            if done > 0 && !self.breakpoints.is_empty() && self.breakpoints.contains(&self.cpu.pc()) {
                ev = Event::Breakpoint;
                break;
            }
            if done > 0
                && !self.sys.trace.int_breaks.is_empty()
                && let Some(b) = self.int_break_at_pc()
            {
                let ah = b.ah.map(|a| format!(" AH={a:02X}h")).unwrap_or_default();
                self.break_reason = Some(format!("INT {:02X}h{ah}", b.vector));
                ev = Event::Breakpoint;
                break;
            }
            let e = self.step_cpu();
            done += 1;
            if let Some((port, out)) = self.sys.trace.port_hit.take() {
                self.break_reason = Some(format!("{} port {port:04X}h", if out { "OUT to" } else { "IN from" }));
                ev = if e == Event::Continue { Event::Breakpoint } else { e };
                break;
            }
            pending += 1;
            if pending == SLICE {
                self.sys.dev.tick(pending);
                self.timer(pending);
                pending = 0;
            }
            if e != Event::Continue {
                ev = e;
                break;
            }
        }
        self.sys.dev.tick(pending);
        self.timer(pending);
        (ev, done)
    }

    /// Undoes the last step. Returns false when there is no history.
    pub fn step_back(&mut self) -> bool {
        match self.history.pop_back() {
            Some(s) => {
                self.sys.mem.set_journaling(false);
                self.sys.mem.undo(&s.undo);
                self.cpu = s.cpu;
                self.output.truncate(s.output_len);
                self.log.restore(s.log);
                self.terminated = s.terminated;
                self.tick_instr = s.tick_instr;
                self.tick_time = s.tick_time;
                self.tick_frac = s.tick_frac;
                let ticks_addr = video::BDA + 0x6C;
                self.sys.mem.write16(ticks_addr, s.bios_ticks as u16);
                self.sys.mem.write16(ticks_addr + 2, (s.bios_ticks >> 16) as u16);
                if let Some(sys) = s.system {
                    let sys = *sys;
                    self.sys.keys = sys.keys;
                    self.sys.irq = sys.irq;
                    self.sys.hw = sys.hw;
                    self.sys.fpu = sys.fpu;
                    self.sys.dev.restore(sys.dev);
                    self.dos.restore(sys.dos);
                    self.mouse = sys.mouse;
                    self.mouse_visible = sys.mouse_visible;
                    self.wait_until = sys.wait_until;
                    for (d, i, value) in sys.floppy_undo.into_iter().rev() {
                        match (d, &mut self.hard_disk) {
                            (0x80, Some(hd)) => {
                                hd.data[i] = value;
                                hd.mark_dirty(i, 1);
                            }
                            _ => self.floppies[d as usize][i] = value,
                        }
                    }
                    for (f, len) in self.floppies.iter_mut().zip(sys.floppy_lens) {
                        f.truncate(len);
                    }
                }
                true
            }
            None => false,
        }
    }

    /// Number of recorded steps that [`Machine::step_back`] can undo.
    pub fn history_len(&self) -> usize {
        self.history.len()
    }

    /// Accounted snapshot and journal bytes retained (at most [`HISTORY_BYTES`]).
    pub fn history_bytes(&self) -> usize {
        self.history.bytes
    }

    /// CPU state before each recorded step, oldest first (the step-back history; the execution
    /// trace of the GUI).
    pub fn history_cpus(&self) -> impl DoubleEndedIterator<Item = &Cpu> + ExactSizeIterator {
        self.history.steps.iter().map(|s| &s.cpu)
    }

    /// The last recorded step: the CPU before it and the memory it wrote, as (address, byte
    /// before) in the order written (an address can repeat; its first entry is the old value).
    pub fn last_step(&self) -> Option<(&Cpu, &[(u32, u8)])> {
        self.history.steps.back().map(|s| (&s.cpu, s.undo.as_slice()))
    }

    /// Forgets the step-back history.
    pub fn clear_history(&mut self) {
        self.history.clear();
    }

    /// Copies the complete machine state.
    pub fn save_state(&self) -> MachineState {
        MachineState {
            cpu: self.cpu.clone(),
            fpu: self.sys.fpu.clone(),
            mem: self.sys.mem.slice(0, crate::bus::MEM_SIZE).to_vec(),
            dev: self.sys.dev.clone(),
            keys: self.sys.keys.clone(),
            irq: self.sys.irq.clone(),
            output: self.output.clone(),
            log: self.log.clone(),
            terminated: self.terminated,
            loaded: self.loaded.clone(),
            dos: self.dos.snapshot(),
            mouse: self.mouse,
            mouse_visible: self.mouse_visible,
            floppies: self.floppies.clone(),
            hard_disk: self.hard_disk.clone(),
            hw: self.sys.hw.clone(),
        }
    }

    /// Returns to a state saved with [`Machine::save_state`]. The step-back history is cleared.
    pub fn restore_state(&mut self, s: MachineState) {
        self.sys.mem.set_journaling(false);
        self.sys.mem.load(0, &s.mem);
        self.cpu = s.cpu;
        self.sys.fpu = s.fpu;
        self.sys.dev = s.dev;
        self.sys.dev.cancel_snapshot();
        self.sys.keys = s.keys;
        self.sys.irq = s.irq;
        self.output = s.output;
        self.log = s.log;
        self.terminated = s.terminated;
        self.loaded = s.loaded;
        self.dos.restore(s.dos);
        self.mouse = s.mouse;
        self.mouse_visible = s.mouse_visible;
        self.floppies = s.floppies;
        self.hard_disk = s.hard_disk;
        self.sys.hw = s.hw;
        self.update_equipment();
        self.wait_until = None;
        self.history.clear();
        self.history_barrier = false;
        self.floppy_journal = None;
    }

    /// Adds a floppy drive with an empty 1.44 MB disk (Emu8086's "create new floppy drive").
    /// Returns its number, or None when there are already four drives.
    pub fn add_floppy(&mut self) -> Option<usize> {
        if self.floppies.len() >= MAX_FLOPPIES {
            return None;
        }
        self.floppies.push(vec![0; FLOPPY_SIZE]);
        self.update_equipment();
        Some(self.floppies.len() - 1)
    }

    /// Keeps the number of floppy drives in the BIOS equipment word (0040:0010, bits 7-6) and
    /// the number of hard disks (0040:0075).
    fn update_equipment(&mut self) {
        let drives = self.floppies.len().clamp(1, MAX_FLOPPIES) as u16;
        let a = video::BDA + 0x10;
        let w = self.sys.mem.read16(a);
        self.sys.mem.write16(a, (w & !0x00C0) | 0x0001 | ((drives - 1) << 6));
        self.sys.mem.write8(video::BDA + 0x75, self.hard_disk.is_some() as u8);
    }

    /// Puts a disk image into floppy drive `drive` (padded to 1.44 MB): the OS sees the change
    /// line (INT 13h/16h), as when a diskette is swapped.
    pub fn insert_floppy(&mut self, drive: usize, mut image: Vec<u8>) -> Result<(), String> {
        if drive >= self.floppies.len() {
            return Err(format!("there is no FLOPPY_{drive}"));
        }
        if image.len() > FLOPPY_SIZE {
            return Err(format!("a floppy image is at most {FLOPPY_SIZE} bytes (1.44 MB)"));
        }
        image.resize(FLOPPY_SIZE, 0);
        self.floppies[drive] = image;
        self.floppy_changed[drive] = true;
        // A swap cannot be undone by step back.
        self.history.clear();
        Ok(())
    }

    /// Attaches a hard disk (INT 13h drive 80h) or removes it (`None`).
    pub fn attach_hard_disk(&mut self, disk: Option<crate::disk::HardDisk>) {
        self.hard_disk = disk;
        self.history.clear();
        self.update_equipment();
    }

    pub(crate) fn mark_history_barrier(&mut self) {
        self.history_barrier = true;
    }

    fn service(&mut self, n: u8) -> Event {
        self.sys.touched = true;
        // Status flags as seen by the caller (they were pushed by INT).
        let ss = self.cpu.sregs[cpu::SS];
        let sp = self.cpu.regs[cpu::SP];
        let fl_addr = linear(ss, sp.wrapping_add(4));
        let caller_flags = self.sys.mem.read16(fl_addr);
        self.cpu.flags = (self.cpu.flags & !flags::STATUS) | (caller_flags & flags::STATUS);
        let r = match n {
            0x00 => Svc::Stop(Event::Error("divide error (division by zero or overflow)".into())),
            0x03 => Svc::Stop(Event::Breakpoint),
            0x09 if self.sys.hw.is_some() => self.int09(),
            0x19 if self.sys.hw.is_some() => return self.reboot(),
            0x05 | 0x08 | 0x1C | 0x01 | 0x04 => Svc::Ret,
            0x10 => self.int10(),
            0x11 => {
                self.cpu.regs[cpu::AX] = self.sys.mem.read16(video::BDA + 0x10);
                Svc::Ret
            }
            0x12 => {
                self.cpu.regs[cpu::AX] = 640;
                Svc::Ret
            }
            0x13 => self.int13(),
            0x15 => self.int15(),
            0x16 => self.int16(),
            // Reboot: the program ends (Emu8086 restarts the machine).
            0x19 => Svc::Terminate(0),
            0x1A => self.int1a(),
            0x20 => Svc::Terminate(0),
            0x21 => self.int21(),
            0x33 => self.int33(),
            _ => {
                self.log.push(format!("INT {n:02X}h is not implemented (AX={:04X})", self.cpu.regs[cpu::AX]));
                Svc::Ret
            }
        };
        match r {
            Svc::Ret => {
                self.dos.waiting = false;
                if self.sys.trace.enabled {
                    self.trace_service(n, ss, sp);
                }
                let f = self.sys.mem.read16(fl_addr);
                let nf = (f & !flags::STATUS) | (self.cpu.flags & flags::STATUS);
                self.sys.mem.write16(fl_addr, nf);
                Event::Continue
            }
            Svc::Block => {
                self.dos.waiting = true;
                // A booted OS gets keys with IRQ1: the BIOS waits with interrupts enabled.
                if self.sys.hw.is_some() {
                    self.cpu.flags |= flags::IF;
                }
                self.cpu.ip = self.cpu.ip.wrapping_sub(3);
                Event::WaitingInput
            }
            Svc::Sleep => {
                self.cpu.ip = self.cpu.ip.wrapping_sub(3);
                Event::Sleeping
            }
            Svc::Terminate(code) => {
                self.dos.waiting = false;
                self.terminated = Some(code);
                self.hle_iret();
                Event::Terminated(code)
            }
            Svc::Stop(ev) => {
                self.hle_iret();
                ev
            }
        }
    }

    /// Performs the IRET of the stub immediately.
    fn hle_iret(&mut self) {
        let ip = self.cpu.pop(&mut self.sys);
        let cs = self.cpu.pop(&mut self.sys);
        let f = self.cpu.pop(&mut self.sys);
        self.cpu.ip = ip;
        self.cpu.sregs[cpu::CS] = cs;
        self.cpu.set_flags_word(f);
    }

    /// Writes a character to the console (screen + output capture).
    pub(crate) fn console_out(&mut self, ch: u8) {
        self.output.push(ch);
        let attr = 0x07;
        Video::teletype(&mut self.sys.mem, ch, attr);
    }

    /// The text of the screen in text modes, one line per row.
    pub fn screen_text(&self) -> String {
        Video::screen_text(&self.sys.mem)
    }

    /// Reads a `$`-terminated or NUL-terminated string from memory (max `limit` bytes).
    pub fn read_string(&self, seg: u16, off: u16, term: u8, limit: usize) -> Vec<u8> {
        let mut v = Vec::new();
        let mut o = off;
        while v.len() < limit {
            let b = self.sys.mem.read8(linear(seg, o));
            if b == term {
                break;
            }
            v.push(b);
            o = o.wrapping_add(1);
        }
        v
    }
}

#[cfg(test)]
mod irq_step_tests {
    use super::*;

    #[test]
    fn bios_timer_irq_does_not_consume_the_debugger_step() {
        for history in [false, true] {
            let mut m = Machine::new();
            m.load_com(&[0xB8, 0x34, 0x12, 0x90, 0xF4]).unwrap(); // MOV AX,1234h; NOP; HLT
            m.history_enabled = history;
            m.sys.irq.push_back(8);
            let before = m.cpu.clone();
            assert_eq!(m.step(), Event::Continue);
            assert_eq!(m.cpu.ip, before.ip + 3);
            assert_eq!(m.cpu.regs[cpu::AX], 0x1234);
            if history {
                assert!(m.step_back());
                assert_eq!(m.cpu, before);
                assert_eq!(m.sys.irq.front(), Some(&8));
                assert_eq!(m.step(), Event::Continue);
                assert_eq!(m.cpu.regs[cpu::AX], 0x1234);
            }
        }
    }

    /// HLT ends a program, but a booted OS idles with it until an interrupt: the timer (IRQ0
    /// through the ROM INT 08h) or a key (IRQ1, the BIOS INT 09h fills the keyboard buffer).
    /// With interrupts disabled it still stops.
    #[test]
    fn hlt_in_a_booted_os_waits_for_interrupts() {
        // STI or CLI; HLT; MOV AX,1234h; HLT
        let image = |sti: bool| [if sti { 0xFB } else { 0xFA }, 0xF4, 0xB8, 0x34, 0x12, 0xF4];
        let mut m = Machine::new();
        m.load_boot(&image(true)).unwrap();
        assert_eq!(m.run(100), Event::Halted);
        assert!(!m.is_booted_os());

        m.load_boot(&image(true)).unwrap();
        m.boot_os(0);
        assert_eq!(m.run(100), Event::Sleeping);
        assert!(m.is_idle() && !m.is_waiting_input());
        m.push_char(b'X');
        assert!(m.has_pending_input());
        assert_eq!(m.run(1000), Event::Sleeping);
        assert_eq!(m.cpu.regs[cpu::AX], 0x1234);
        // Shift down, X down, X up, Shift up: one key in the buffer, Shift released.
        assert_eq!(m.sys.keys, [0x2D58]);
        assert!(!m.sys.hw.as_ref().unwrap().keyboard.has_pending());
        assert_eq!(m.sys.mem.read8(video::BDA + 0x17), 0);
        // A saved state keeps the hardware; a cold boot (loading a program) ends it.
        let state = m.save_state();
        m.load_boot(&image(true)).unwrap();
        assert!(!m.is_booted_os());
        m.restore_state(state);
        assert!(m.is_booted_os());

        // On the instruction clock: 18.2 Hz IRQ0 every 1000 instructions, counted by INT 08h.
        m.load_boot(&image(true)).unwrap();
        m.boot_os(0);
        m.instructions_per_tick = Some(1000);
        assert_eq!(m.run(10_500), Event::Budget);
        assert_eq!(m.sys.mem.read16(video::BDA + 0x6C), 10);
        assert_eq!(m.sys.hw.as_ref().unwrap().pic.isr, 0);

        m.load_boot(&image(false)).unwrap();
        m.boot_os(0);
        assert_eq!(m.run(100), Event::Halted);
    }

    /// Step back through the interrupts of a booted OS restores the interrupt controller, the
    /// timer and the keyboard as they were before each step.
    #[test]
    fn step_back_restores_the_pc_hardware() {
        let mut m = Machine::new();
        m.load_boot(&[0xFB, 0xF4, 0xB8, 0x34, 0x12, 0xF4]).unwrap();
        m.boot_os(0);
        m.instructions_per_tick = Some(1000);
        m.history_enabled = true;
        // STI; HLT, then the key wakes it.
        m.step();
        m.step();
        assert!(m.is_idle());
        m.push_char(b'X');
        let (cpu, hw) = (m.cpu.clone(), m.sys.hw.clone());
        let mut steps = 0;
        while m.cpu.regs[cpu::AX] != 0x1234 {
            m.step();
            steps += 1;
            assert!(steps < 100);
        }
        assert_eq!(m.sys.keys, [0x2D58]);
        for _ in 0..steps {
            assert!(m.step_back());
        }
        assert_eq!(m.cpu, cpu);
        let (now, before) = (m.sys.hw.as_ref().unwrap(), hw.as_ref().unwrap());
        assert_eq!((now.pic.irr, now.pic.isr, &now.keyboard), (before.pic.irr, before.pic.isr, &before.keyboard));
        assert!(m.sys.keys.is_empty());
    }

    /// The trace records INT calls with what the BIOS answered and port accesses; its
    /// breakpoints stop before an INT and after a port access.
    #[test]
    fn trace_records_and_stops_on_interrupts_and_ports() {
        use crate::trace::{IntBreak, TraceKind};
        // MOV AH,0Eh; MOV AL,'A'; INT 10h; OUT 50h,AL; IN AL,51h; MOV AX,4C00h; INT 21h
        let code = [0xB4, 0x0E, 0xB0, 0x41, 0xCD, 0x10, 0xE6, 0x50, 0xE4, 0x51, 0xB8, 0x00, 0x4C, 0xCD, 0x21];
        let mut m = Machine::new();
        m.load_com(&code).unwrap();
        m.sys.trace.enabled = true;
        assert_eq!(m.run(100), Event::Terminated(0));
        let kinds: Vec<TraceKind> = m.sys.trace.entries().map(|e| e.kind).collect();
        assert_eq!(
            kinds[..3],
            [
                TraceKind::Int { vector: 0x10, ah: 0x0E, via_call: false, result: Some((0x0E41, false)) },
                TraceKind::Out { port: 0x50, value: 0x41, word: false },
                TraceKind::In { port: 0x51, value: 0xFF, word: false },
            ]
        );
        assert!(matches!(kinds[3], TraceKind::Int { vector: 0x21, ah: 0x4C, .. }));
        assert_eq!(m.sys.trace.entries().next().unwrap().ip, 0x104);
        assert_eq!(m.sys.trace.ints[&(0x10, 0x0E)], 1);

        // Breakpoints: before INT 10h AH=0Eh, after IN from port 51h.
        m.load_com(&code).unwrap();
        m.sys.trace.int_breaks.push(IntBreak { vector: 0x10, ah: Some(0x0E) });
        m.sys.trace.port_breaks.push(0x51);
        assert_eq!(m.run(100), Event::Breakpoint);
        assert_eq!(m.cpu.ip, 0x104);
        assert_eq!(m.take_break_reason().as_deref(), Some("INT 10h AH=0Eh"));
        assert_eq!(m.run(100), Event::Breakpoint);
        assert_eq!(m.cpu.ip, 0x10A);
        assert_eq!(m.take_break_reason().as_deref(), Some("IN from port 0051h"));
        assert_eq!(m.run(100), Event::Terminated(0));
    }

    /// INT 19h in a booted OS boots the floppy again; in a program it ends the program.
    #[test]
    fn int19_reboots_a_booted_os() {
        let mut m = Machine::new();
        m.floppies[0] = vec![0; FLOPPY_SIZE];
        m.floppies[0][..3].copy_from_slice(&[0x40, 0xCD, 0x19]); // INC AX; INT 19h
        let sector = m.floppies[0][..512].to_vec();
        m.load_boot(&sector).unwrap();
        assert_eq!(m.run(10), Event::Terminated(0));
        m.load_boot(&sector).unwrap();
        m.boot_os(0);
        assert_eq!(m.run(2), Event::Budget);
        assert_eq!((m.cpu.ip, m.cpu.regs[cpu::AX]), (0x7C00, 0));
        assert!(m.is_booted_os());
        assert!(m.log.lines().any(|l| l.contains("Reboot from FLOPPY_0")));
    }

    #[test]
    fn user_timer_handler_remains_visible_to_the_debugger() {
        for vector in [8u8, 0x1C] {
            let mut m = Machine::new();
            m.load_com(&[0xB8, 0x34, 0x12, 0xF4]).unwrap();
            let cs = m.cpu.cs();
            m.sys.mem.write16(vector as u32 * 4, 0x200);
            m.sys.mem.write16(vector as u32 * 4 + 2, cs);
            m.sys.mem.load(linear(cs, 0x200), &[0x43, 0xCF]); // INC BX; IRET
            m.sys.irq.push_back(8);
            assert_eq!(m.step(), Event::Continue);
            assert_eq!(m.cpu.pc(), linear(cs, 0x200));
            assert_eq!(m.cpu.regs[cpu::AX], 0);
            let bx = m.cpu.regs[cpu::BX];
            assert_eq!(m.step(), Event::Continue);
            assert_eq!(m.cpu.regs[cpu::BX], bx + 1);
        }
    }
}

#[cfg(test)]
mod mz_tests {
    use super::*;

    fn word(file: &mut [u8], at: usize, value: u16) {
        file[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn mz(image: &[u8]) -> Vec<u8> {
        let mut file = vec![0; 0x20];
        file[..2].copy_from_slice(b"MZ");
        file.extend_from_slice(image);
        let size = file.len() as u16;
        word(&mut file, 2, size);
        word(&mut file, 4, 1);
        word(&mut file, 8, 2);
        word(&mut file, 0x18, 0x1C);
        file
    }

    #[test]
    fn mz_validation_rejects_truncation_and_bad_relocations() {
        assert!(mz_image(b"MZ").is_err());

        let mut truncated = mz(&[0xF4]);
        word(&mut truncated, 2, 0);
        word(&mut truncated, 4, 2);
        assert!(mz_image(&truncated).is_err());

        let mut bad_reloc = mz(&[0xF4, 0x90]);
        word(&mut bad_reloc, 6, 1);
        word(&mut bad_reloc, 0x1C, 1);
        word(&mut bad_reloc, 0x1E, 0);
        assert!(mz_image(&bad_reloc).is_err());
    }

    #[test]
    fn mz_image_excludes_the_header_and_overlay() {
        let mut file = mz(&[0xF4, 0x90]);
        file.extend_from_slice(&[0xAA, 0xBB]);
        assert_eq!(mz_image(&file).unwrap(), [0xF4, 0x90]);
    }
}
