//! Real operating systems booted from floppy images, on the PC/XT hardware of a booted OS
//! (`rustemu_core::pc`): FreeDOS, SvarDOS (Enhanced DR-DOS kernel) and ELKS (Linux for the 8086).
//!
//! The images are not in git; without them the tests are skipped:
//! - `testdata/freedos/x86BOOT.img` (or `FREEDOS_IMG`): `144m/x86BOOT.img` of `FD14-FloppyEdition.zip`
//!   (FreeDOS 1.4, ibiblio.org/pub/micro/pc-stuff/freedos/files/distributions/1.4/), SHA-256 552f7cbb…333dc;
//! - `testdata/svardos/svdos-1.44M-disk-1.img` (or `SVARDOS_IMG`): `svardos-20250427-floppy-1.44M.zip`
//!   from http://svardos.org, SHA-256 4db7fcab…ccda5;
//! - `testdata/elks/fd1440-minix.img` (or `ELKS_IMG`): ELKS v0.9.2 release asset from
//!   https://github.com/ghaerr/elks/releases, SHA-256 36e7cb1e…01e04
//!
//! FreeDOS on the hard disk: `freedos_installs_to_the_hard_disk` (ignored: billions of
//! instructions, `cargo test --release -p rustemu-session --test os_boot -- --ignored`) installs it
//! from `x86BOOT.img` and the package disks `x86DSK01.img`…`x86DSK06.img` of the same archive onto
//! an empty 64 MB disk; `freedos_boots_from_the_hard_disk` boots such a disk saved as
//! `testdata/freedos/hd64.img` (or `FREEDOS_HD`).
//!
//! Time runs on the instruction clock (IRQ0 every `TICK` instructions): the runs are repeatable.

use std::path::PathBuf;

use rustemu_core::Event;
use rustemu_session::Session;

/// Instructions per 18.2 Hz timer tick (an OS that programs the timer faster gets more IRQ0).
const TICK: u64 = 100_000;

fn image(var: &str, file: &str) -> Option<Vec<u8>> {
    let path = std::env::var_os(var)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata").join(file));
    std::fs::read(&path).ok()
}

fn boot(image: Vec<u8>) -> Session {
    let mut s = Session::new();
    let m = s.x86_mut().unwrap();
    m.history_enabled = false;
    m.instructions_per_tick = Some(TICK);
    m.floppies[0] = image;
    assert!(s.boot_from_floppy(0).unwrap());
    s
}

/// Runs `steps` instructions; the OS must neither stop nor fail.
fn run(s: &mut Session, steps: u64) {
    let m = s.x86_mut().unwrap();
    let ev = m.run(steps);
    assert_eq!(ev, Event::Budget, "at {:04X}:{:04X}\n{}", m.cpu.cs(), m.cpu.ip, m.screen_text());
}

/// Types `text` (keys go through IRQ1), running `steps` instructions after each key.
fn type_text(s: &mut Session, text: &str, steps: u64) {
    for c in text.bytes() {
        s.x86_mut().unwrap().push_char(c);
        run(s, steps);
    }
}

/// Runs until the screen shows `text`, at most `max` instructions.
fn run_until(s: &mut Session, text: &str, max: u64) {
    let mut done = 0;
    while !screen(s).contains(text) {
        assert!(done < max, "no {text:?} after {done} instructions\n{}", screen(s));
        run(s, 1_000_000);
        done += 1_000_000;
    }
}

fn screen(s: &Session) -> String {
    s.x86().unwrap().screen_text()
}

#[test]
fn svardos_boots_to_the_prompt() {
    let Some(image) = image("SVARDOS_IMG", "svardos/svdos-1.44M-disk-1.img") else {
        eprintln!("skipped: no SvarDOS image (see the module comment)");
        return;
    };
    let mut s = boot(image);
    // CONFIG.SYS and AUTOEXEC.BAT run; the installer asks for the language and idles in HLT.
    run(&mut s, 40_000_000);
    assert!(screen(&s).contains("Welcome to SvarDOS"), "{}", screen(&s));
    assert!(s.x86().unwrap().is_idle());
    // Esc quits to DOS: the shell, a file written to the floppy and read back.
    type_text(&mut s, "\x1bver\recho hello > t.txt\rtype t.txt\r", 300_000);
    let text = screen(&s);
    assert!(text.contains("SvarCOM shell"), "{text}");
    assert!(text.contains("type t.txt\nhello\n\nA:\\>"), "{text}");
}

#[test]
fn elks_boots_and_runs_commands() {
    let Some(image) = image("ELKS_IMG", "elks/fd1440-minix.img") else {
        eprintln!("skipped: no ELKS image (see the module comment)");
        return;
    };
    let mut s = boot(image);
    run(&mut s, 60_000_000);
    let text = screen(&s);
    // The CMOS has a 1.44 MB drive A:; ports without hardware read FFh (no phantom UARTs).
    assert!(text.contains("df: CMOS df0 is 1.44M"), "{text}");
    assert!(!text.contains("ttyS0"), "{text}");
    assert!(text.contains("login:"), "{text}");
    // The keyboard driver reads scan codes from port 60h in its own IRQ1 handler.
    type_text(&mut s, "root\recho Hello > /tmp/x; cat /tmp/x\runame -m\r", 300_000);
    let text = screen(&s);
    assert!(text.contains("cat /tmp/x\nHello\n"), "{text}");
    assert!(text.contains("\nibmpc i8086\n"), "{text}");
}

#[test]
fn freedos_boots_to_the_prompt() {
    let Some(image) = image("FREEDOS_IMG", "freedos/x86BOOT.img") else {
        eprintln!("skipped: no FreeDOS image (see the module comment)");
        return;
    };
    let mut s = boot(image);
    // The language menu of FDCONFIG.SYS counts down; 1 = English.
    run_until(&mut s, "Please select your language", 30_000_000);
    type_text(&mut s, "1", 300_000);
    run_until(&mut s, "Do you want to proceed [Y,N]?", 100_000_000);
    // No hard disk to install to: abort the installer, the FreeCOM shell stays.
    type_text(&mut s, "n\r", 300_000);
    run_until(&mut s, "has been aborted", 30_000_000);
    run_until(&mut s, "A:\\>", 30_000_000);
    type_text(&mut s, "cls\rver /r\recho Hello > hello.txt\rtype hello.txt\r", 300_000);
    run(&mut s, 10_000_000);
    let text = screen(&s);
    assert!(text.contains("FreeDOS kernel 2043"), "{text}");
    assert!(text.contains("type hello.txt\nHello\n"), "{text}");
}

/// The last two non-empty lines of the screen: a prompt is new when they change.
fn tail2(s: &Session) -> Vec<String> {
    let text = screen(s);
    let lines: Vec<&str> = text.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect();
    lines[lines.len().saturating_sub(2)..].iter().map(|l| l.to_string()).collect()
}

/// Runs until a new prompt ends with `text` (the last two lines differ from `previous`).
fn prompt(s: &mut Session, previous: &mut Vec<String>, text: &str, max: u64) {
    let mut done = 0;
    loop {
        let now = tail2(s);
        if now != *previous && now.last().is_some_and(|l| l.ends_with(text)) {
            *previous = now;
            return;
        }
        assert!(done < max, "no {text:?} after {done} instructions\n{}", screen(s));
        run(s, 1_000_000);
        done += 1_000_000;
    }
}

#[test]
#[ignore = "installs FreeDOS from seven floppies: billions of instructions"]
fn freedos_installs_to_the_hard_disk() {
    let Some(boot) = image("FREEDOS_IMG", "freedos/x86BOOT.img") else {
        eprintln!("skipped: no FreeDOS image (see the module comment)");
        return;
    };
    let disks: Vec<Vec<u8>> =
        (1..=6).filter_map(|i| image(&format!("FREEDOS_DSK{i}"), &format!("freedos/x86DSK0{i}.img"))).collect();
    assert_eq!(disks.len(), 6, "the package disks x86DSK01..06.img are needed");
    let mut s = Session::new();
    let m = s.x86_mut().unwrap();
    m.history_enabled = false;
    m.instructions_per_tick = Some(TICK);
    m.floppies[0] = boot;
    m.attach_hard_disk(Some(rustemu_core::disk::HardDisk::new(64).unwrap()));
    assert!(s.boot_from_floppy(0).unwrap());
    let mut p = Vec::new();
    const LONG: u64 = 10_000_000_000;
    // Language; proceed; partition C: and reboot (INT 19h boots the floppy again).
    for (text, keys) in [
        ("is: OFF", "1"),
        ("[Y,N]?", "y\r"),
        ("[Y,N]?", "y\r"),
        ("is: OFF", "1"),
        ("[Y,N]?", "y\r"),
        // Format C:, then install.
        ("[Y,N]?", "y\r"),
        ("[Y,N]?", "y\r"),
    ] {
        prompt(&mut s, &mut p, text, LONG);
        type_text(&mut s, keys, 300_000);
    }
    assert!(screen(&s).contains("Success"), "{}", screen(&s));
    // Each package disk when asked for: the swap raises the change line (INT 13h/16h).
    for disk in disks {
        prompt(&mut s, &mut p, "continue.", LONG);
        s.x86_mut().unwrap().insert_floppy(0, disk).unwrap();
        type_text(&mut s, " ", 300_000);
    }
    prompt(&mut s, &mut p, "[Y,N]?", LONG);
    assert!(screen(&s).contains("The installation of FreeDOS 1.4 has completed."), "{}", screen(&s));
    // Without the floppy: boot the hard disk.
    s.boot_from_hard_disk().unwrap();
    run_until(&mut s, "C:\\>", 200_000_000);
    if let Ok(out) = std::env::var("FREEDOS_HD_OUT") {
        std::fs::write(out, &s.x86().unwrap().hard_disk.as_ref().unwrap().data).unwrap();
    }
}

#[test]
fn freedos_boots_from_the_hard_disk() {
    let Some(disk) = image("FREEDOS_HD", "freedos/hd64.img") else {
        eprintln!("skipped: no installed FreeDOS disk (see the module comment)");
        return;
    };
    let mut s = Session::new();
    let m = s.x86_mut().unwrap();
    m.history_enabled = false;
    m.instructions_per_tick = Some(TICK);
    m.attach_hard_disk(Some(rustemu_core::disk::HardDisk::from_image(disk).unwrap()));
    assert!(s.boot_from_hard_disk().unwrap());
    // FDCONFIG.SYS menu counts down to "with some drivers"; FreeCOM on C:.
    run_until(&mut s, "C:\\>", 300_000_000);
    type_text(&mut s, "ver /r\rdir c:\\freedos\r", 300_000);
    run(&mut s, 20_000_000);
    let text = screen(&s);
    assert!(text.contains("FreeDOS kernel 2043"), "{text}");
    assert!(text.contains("Volume in drive C is FREEDOS2025"), "{text}");
    assert!(text.contains("PACKAGES"), "{text}");
}
