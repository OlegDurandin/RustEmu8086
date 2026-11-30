# Operating systems

**English** · [Русский](Операционные-системы)

RustEmu8086 can boot a real operating system from a 1.44 MB floppy image or from a hard disk image: two DOSes and
a Linux for the 8086 run, take keys and execute commands, and FreeDOS installs itself onto the hard disk. This
page tells how to do it, what we tried and what we found (November 2026).

## How to boot an OS

1. Download the floppy image (see the table below).
2. In the emulator window: **virtual drive → load floppy image → FLOPPY_0**.
3. **virtual drive → boot from virtual floppy → FLOPPY_0**, then **run**.
4. The emulator screen opens: type in it. While the OS waits, the status line says *Idle (HLT)*.

The same works in the [web version](Web-version). Floppies are kept in memory: use **save floppy image** to keep
what the OS wrote.

### The hard disk

**virtual drive → hard disk** holds one hard disk (INT 13h drive 80h, drive C: of the OS):

- **create new hard disk → 32 / 64 / 128 MB…** — an empty disk (16 heads, 63 sectors per track) in a new image
  file you choose; the OS partitions and formats it;
- **open hard disk image…** — an image file (up to 504 MB, the CHS limit); the geometry comes from its partition
  table, otherwise 16 heads and 63 sectors;
- **save a copy as…**, **remove hard disk** (the file stays);
- **boot from hard disk** — its master boot record goes to `0000:7C00`, DL = 80h.

**The disk is its file**, as with a virtual machine: what the OS writes goes back into the image (only the changed
sectors, every two seconds while running and at once when the emulation stops or the app quits), and the disk is
attached again at the next start. The menu shows the file. A reboot (INT 19h) boots the drive the OS was booted
from. Its size counts in **Options → Resource usage** (*hard disk*, at most 504 MiB).

The hard disk is in the desktop app only: in the [web version](Web-version) the *hard disk* menu links to the
download page (an image of hundreds of megabytes does not belong in a web page's memory).

### Installing FreeDOS

1. Create a 64 MB hard disk, load `x86BOOT.img` of `FD14-FloppyEdition.zip` into FLOPPY_0, boot from it.
2. Language **1**, *proceed* **Y**. The installer partitions C: and asks to reboot: **Y** (it boots the floppy
   again), **1**, **Y**.
3. *Format your drive* **Y**, *proceed* **Y**: system files go to C:.
4. *Insert diskette #2*: load `x86DSK01.img` into FLOPPY_0 and press a key; then `x86DSK02.img` … `x86DSK06.img`
   each time it asks for the next `FREEDOS.0nn` file. Wait for the request: a disk swapped too early makes the
   installer ask again for a file of the previous disk.
5. *The installation of FreeDOS 1.4 has completed*: the system is already in the disk's file; **boot from hard disk** — the
   `FDCONFIG.SYS` menu, FreeCOM, `C:\>`.

In emulated time this takes a few minutes, most of it unpacking the archives of disks 3–6.

## Results

| System | Image | Result |
|---|---|---|
| [FreeDOS](https://www.freedos.org) 1.4 — FreeDOS kernel 2043 (DOS 7.10), FreeCOM 0.86 shell | `FD14-FloppyEdition.zip` → `144m/x86BOOT.img` and `x86DSK01…06.img` | **works and installs**: from the floppy — the language menu (press **1**, or wait for the countdown), the installer; **N** leaves the `A:\>` prompt (`ver /r`, `mem` 499 KB free, `dir`, files written to the floppy; the package disks can go to drive B:). With a hard disk the installer partitions it, reboots, formats C:, unpacks the six package disks; then FreeDOS boots from C: (`mem` 500 KB free, 57 MB free on a 64 MB disk) |
| [SvarDOS](http://svardos.org) 20250427 — a free DOS, Enhanced DR-DOS kernel 7.10, SvarCOM shell | `svardos-20250427-floppy-1.44M.zip` → `svdos-1.44M-disk-1.img` | **works**: `CONFIG.SYS` and `AUTOEXEC.BAT` run, the installer starts; **Esc** quits to `A:\>`; `dir`, `mem` (640 KB, 559 KB free), `ver`, `type`, `echo … > file` — files are written to the floppy |
| [ELKS](https://github.com/ghaerr/elks) 0.9.2 — Linux for the 8086 | release asset `fd1440-minix.img` | **works**: the kernel boots in under a second of emulated time, mounts the Minix root file system, `login:` as `root`; `ls`, `ps`, `uname -a`, pipes, files in `/tmp`; the date comes from the CMOS clock |
| [MikeOS](https://mikeos.sourceforge.net) 4.7 | `mikeos.flp` | **does not run**: its boot loader and kernel use 386 instructions (`mov eax`, `movzx`, `fs`/`gs`, `pushad`). On an 8086 the 66h prefix is an alias of `JBE`, so the processor jumps into the middle of the boot sector |

The processor is an 8086 with the 80186 extensions: systems that need a 386 or protected mode cannot run.

## What it took

### Step 1: SvarDOS as it was

SvarDOS booted with no changes to the emulator: the BIOS services were enough. The DOS kernel installs its own
INT 21h over ours (the interrupt vectors are real), and from then on our DOS services are not called. The only
services in the log were INT 14h (serial port) and INT 17h (printer), which the installer only polls.

The one obstacle was the GUI: DOS waits for a key in `HLT` with interrupts enabled, and in Emu8086 `HLT` ends the
program. So after a floppy boot `HLT` with IF = 1 became *waiting for an interrupt*. Ordinary programs keep the
Emu8086 behaviour.

### Step 2: ELKS — a system that drives the hardware itself

ELKS booted up to `fd0: 1440K` and stopped: it waited for timer interrupts. With timer IRQs it reached
`login:`, but it could not get keys: its keyboard driver reads scan codes from port 60h in its own IRQ1 handler.
Other signs of missing hardware: four phantom 16750 serial ports and a network card with MAC `ff:ff:ff:ff:ff:ff`
(our unknown ports returned the last value written), the date 1991 (no CMOS clock).

So after a floppy boot the machine is now a PC/XT for an OS:

| Hardware | Ports | What the OS gets |
|---|---|---|
| interrupt controller 8259 | 20h, 21h | initialization (its own vectors), masks, priorities, EOI, IRR/ISR reads |
| timer 8253 | 40h–43h | IRQ0 at the rate the OS programs (ELKS: 100 Hz), in real time; counter reads |
| keyboard and its controller | 60h, 64h | make and break scan codes with Shift/Ctrl, one at a time with IRQ1 |
| port 61h | 61h | speaker gate, refresh toggle, counter 2 output |
| CMOS | 70h, 71h | the host's date and time, drive A: 1.44 MB, 640 KB |
| CRT controller | 3D4h, 3D5h | the cursor position shown on the screen |
| no device | the rest | reads FFh, as on an empty bus |

The BIOS INT 09h reads the scan code and fills the keyboard buffer when the OS does not take over the keyboard
(SvarDOS); INT 19h boots the floppy again. The Emu8086 virtual devices stay on their ports.

### Step 3: FreeDOS

FreeDOS 1.4 booted on the same hardware with no further changes: the kernel, the `FDCONFIG.SYS` menu, FreeCOM and
the installer's batch files. The installer wants a hard disk, so at first it could only be aborted.

### Step 4: a hard disk and a full installation

The hard disk is an image in memory with a CHS geometry. INT 13h got drive 80h (read, write, verify, parameters,
drive type with its size in sectors; no LBA extensions, as on an XT BIOS) and the BIOS data area and CMOS report
the disk. FreeDOS partitioned it (FDISK), rebooted, formatted it and installed itself, asking for six diskettes.

Swapping diskettes needed the floppy **change line** (INT 13h/16h): loading an image into a drive raises it, and
it stays up until the drive is accessed (reset, seek, read, write), as on the real drive; the DOS kernel then
re-reads the disk instead of using cached sectors of the previous one. A reboot through the keyboard controller
(`OUT 64h, FEh`) is handled like INT 19h.

The one false trail was ours: the test script swapped the next disk while the installer was still unpacking the
previous one, and the installer — rightly — asked for the file again.

## Known limitations

- Floppies are 1.44 MB only (80 cylinders, 2 heads, 18 sectors). One hard disk, CHS only (up to 504 MB). No
  serial ports, no printer, no CGA graphics modes.
- While the OS idles, the GUI delivers timer ticks once per frame (about 60 a second), so a 100 Hz clock falls
  behind a little in idle time.
- Single-stepping inside an OS often enters the timer handler: time passes between clicks, as on real hardware.
- Step back works through interrupts (the controller, timer and keyboard are restored), but the history is short
  for an OS that runs millions of instructions a second.

## For developers

- The hardware: `rustemu_core::pc` (`PcHardware`, `Pic`, `Pit`, `Keyboard`), switched on by `Machine::boot_os`;
  the hard disk — `rustemu_core::disk::HardDisk`, `Machine::attach_hard_disk`; a diskette swap —
  `Machine::insert_floppy` (the change line).
- Tests: `cargo test -p rustemu-session --test os_boot` (time on the instruction clock, repeatable) and the UI
  test `operating_systems_run_in_the_emulator` (snapshots `63_svardos`, `64_elks`, `65_freedos`,
  `66_freedos_hard_disk`). The images are not in git: put them in `testdata/freedos/x86BOOT.img`,
  `testdata/svardos/svdos-1.44M-disk-1.img` and `testdata/elks/fd1440-minix.img` (or set `FREEDOS_IMG`,
  `SVARDOS_IMG`, `ELKS_IMG`); without them the tests are skipped. The full FreeDOS installation —
  `cargo test --release -p rustemu-session --test os_boot -- --ignored` (the package disks
  `testdata/freedos/x86DSK01…06.img`, about two minutes); the installed disk saved as
  `testdata/freedos/hd64.img` (`FREEDOS_HD_OUT=…` writes it) is booted by `freedos_boots_from_the_hard_disk`.
- Trying another image headless:
  `cargo run --release -p rustemu-session --example boot_image -- image.img [seconds] [keys]` prints the screen,
  the emulator log, how many times each `INT nn` / `AH` and each port was used, and where the CPU spends its time.
  In keys, `\r` is Enter, `~` waits 10 s, `<text>` runs until a new prompt ends with `text` (`<>` — a command
  prompt), `^` puts the next of `DISKS=a.img,b.img` into drive A:. `FLOPPY1=image` puts a second floppy in B:,
  `HDD=64` (MB) or `HDD=image` attaches a hard disk, `HDD_OUT=file` saves it at the end, `BOOT=hd` boots it,
  `SHOTS=5,10` prints the screen at those seconds, `TAIL=s` runs after the keys, `FAST=1` runs whole slices as the
  GUI does (`SLOW_AFTER=n` — step by step after the n-th swap), `ITICK=n` — the instruction clock.
- Speed (CPU time, M-series): about 47 million instructions a second for programs, about 40 million for a booted OS
  (the timer reads the host clock every 128 instructions).

## Watching an OS work

**aux → interrupts & ports** in the emulator window (see [Debugging](Debugging#interrupts-and-ports)) records
every `INT nn` with its registers and what the BIOS answered, port accesses and IRQs, and stops before a chosen
interrupt (`INT 13h AH=02h`) or after an access to a port. Booting FreeDOS with it on shows the boot sector
reading the root directory, the FAT and `KERNEL.SYS` sector by sector, then the kernel setting up the interrupt
controller, the timer and the clock. Lesson 31 of the [course](https://github.com/OlegDurandin/rustemu-course)
(*How DOS boots*) walks through it.

See also: [BIOS and DOS interrupts](BIOS-and-DOS-interrupts), [Differences from Emu8086](Differences-from-Emu8086).
