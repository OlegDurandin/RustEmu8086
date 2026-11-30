//! Boots a 1.44 MB floppy image headless and reports what happened: the event, CS:IP, the text
//! screen, the emulator log and every `INT nn` (with AH) the guest executed.
//!
//! `cargo run --release -p rustemu-session --example boot_image -- <image> [seconds] [keys]`
//! The OS runs `seconds` (default 3) of host time; then each key is typed and it runs 0.3 s
//! more. In keys `\r` is Enter.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use rustemu_core::Event;
use rustemu_session::Session;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let image = std::fs::read(&args[1]).expect("image");
    let secs: f64 = args.get(2).map(|s| s.parse().unwrap()).unwrap_or(3.0);
    let keys = args.get(3).map(|s| s.replace("\\r", "\r")).unwrap_or_default();
    // SHOTS=s1,s2,...: print the screen at these seconds of the boot run.
    let shots: Vec<f64> =
        std::env::var("SHOTS").map(|v| v.split(',').map(|x| x.parse().unwrap()).collect()).unwrap_or_default();

    let mut s = Session::new();
    let m = s.x86_mut().unwrap();
    m.history_enabled = false;
    // ITICK=n: the instruction clock (a timer tick every n instructions) instead of the host's:
    // repeatable runs.
    m.instructions_per_tick = std::env::var("ITICK").ok().and_then(|v| v.parse().ok());
    m.floppies[0] = image;
    m.floppies[0].resize(1_474_560, 0);
    // FLOPPY1=image: a second floppy in drive B:.
    if let Some(path) = std::env::var_os("FLOPPY1") {
        let i = m.add_floppy().unwrap();
        m.floppies[i] = std::fs::read(path).expect("FLOPPY1");
        m.floppies[i].resize(1_474_560, 0);
    }
    // HDD=<megabytes> (a new empty disk) or HDD=<image>: the hard disk, drive 80h.
    if let Ok(v) = std::env::var("HDD") {
        let disk = match v.parse::<usize>() {
            Ok(mb) => rustemu_core::disk::HardDisk::new(mb),
            Err(_) => rustemu_core::disk::HardDisk::from_image(std::fs::read(&v).expect("HDD image")),
        };
        m.attach_hard_disk(Some(disk.expect("HDD")));
    }
    // TRACE=n: record the machine's trace (INT, ports, IRQ) and print its first n events.
    let trace_first: Option<usize> = std::env::var("TRACE").ok().and_then(|v| v.parse().ok());
    s.x86_mut().unwrap().sys.trace.enabled = trace_first.is_some();
    // BOOT=hd: boot from the hard disk instead of FLOPPY_0.
    if std::env::var("BOOT").as_deref() == Ok("hd") {
        s.boot_from_hard_disk().unwrap();
    } else {
        s.boot_from_floppy(0).unwrap();
    }
    // DISKS=a.img,b.img: a `^` in the keys puts the next one into drive A:.
    let mut disks = std::env::var("DISKS")
        .map(|v| v.split(',').map(String::from).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter();
    // PROGRAM=1: without the OS hardware (as an Emu8086 boot program), for comparisons.
    if std::env::var_os("PROGRAM").is_some() {
        s.x86_mut().unwrap().sys.hw = None;
    }

    let mut calls: BTreeMap<(u8, u8), u64> = BTreeMap::new();
    let mut ports: BTreeMap<(bool, u16), u64> = BTreeMap::new();
    // SLOW_AFTER=n: FAST (if set) only until the n-th `^` disk swap, then step by step (statistics).
    let slow = std::rc::Rc::new(std::cell::Cell::new(false));
    let slow_in_run = slow.clone();
    let slow_after: Option<usize> = std::env::var("SLOW_AFTER").ok().and_then(|v| v.parse().ok());
    let mut swaps = 0;
    let mut run = |s: &mut Session, time: Duration| {
        let m = s.x86_mut().unwrap();
        let start = Instant::now();
        let mut ev = Event::Continue;
        let mut shot = 0;
        // FAST=1: whole slices with `run`, as the GUI does (no INT/port statistics).
        if std::env::var_os("FAST").is_some() && !slow_in_run.get() {
            let count = m.cpu.instr_count;
            while start.elapsed() < time {
                if shot < shots.len() && start.elapsed().as_secs_f64() >= shots[shot] {
                    println!(
                        "=== {:.1} s, CS:IP {:04X}:{:04X} ===\n{}",
                        shots[shot],
                        m.cpu.cs(),
                        m.cpu.ip,
                        m.screen_text().trim_end()
                    );
                    shot += 1;
                }
                ev = m.run(200_000);
                if !matches!(ev, Event::Budget | Event::Sleeping | Event::WaitingInput) {
                    break;
                }
            }
            let n = m.cpu.instr_count - count;
            println!(
                "[{n} instructions in {:.1} s: {:.1} M/s]",
                time.as_secs_f64(),
                n as f64 / time.as_secs_f64() / 1e6
            );
            return ev;
        }
        while start.elapsed() < time {
            if shot < shots.len() && start.elapsed().as_secs_f64() >= shots[shot] {
                println!(
                    "=== {:.1} s, CS:IP {:04X}:{:04X} ===\n{}",
                    shots[shot],
                    m.cpu.cs(),
                    m.cpu.ip,
                    m.screen_text().trim_end()
                );
                shot += 1;
            }
            let pc = m.cpu.pc();
            let op = m.sys.mem.read8(pc);
            if op == 0xCD && m.cpu.cs() != 0xF000 {
                let n = m.sys.mem.read8(pc + 1);
                *calls.entry((n, (m.cpu.regs[0] >> 8) as u8)).or_default() += 1;
                // DEBUG_DOS=1: file names of INT 21h open / find first / FCB calls.
                let ah = (m.cpu.regs[0] >> 8) as u8;
                if n == 0x21
                    && matches!(ah, 0x3D | 0x4E | 0x0F | 0x11 | 0x6C)
                    && std::env::var_os("DEBUG_DOS").is_some()
                {
                    let (seg, off) =
                        if ah == 0x6C { (m.cpu.sregs[3], m.cpu.regs[6]) } else { (m.cpu.sregs[3], m.cpu.regs[2]) };
                    let base = (seg as u32) * 16;
                    let name: String = (0..64)
                        .map(|i| m.sys.mem.read8(base + off.wrapping_add(i) as u32))
                        .take_while(|&b| b != 0)
                        .map(|b| b as char)
                        .collect();
                    eprintln!("DOS AH={ah:02X} {name:?}");
                }
                if n == 0x24 {
                    // A critical error: AL = drive, DI = error code (0Fh invalid disk change...).
                    println!(
                        "[INT 24h: AX={:04X} DI={:04X} at {:04X}:{:04X}]",
                        m.cpu.regs[0],
                        m.cpu.regs[7],
                        m.cpu.cs(),
                        m.cpu.ip
                    );
                }
            }
            // IN/OUT: (direction, port).
            let port = match op {
                0xE4..=0xE7 => Some(m.sys.mem.read8(pc + 1) as u16),
                0xEC..=0xEF => Some(m.cpu.regs[2]),
                _ => None,
            };
            if let Some(p) = port {
                *ports.entry((op & 2 != 0, p)).or_default() += 1;
            }
            ev = m.step();
            // An idle OS sleeps in HLT: time passes, the timer wakes it.
            if !matches!(ev, Event::Continue | Event::Sleeping | Event::WaitingInput) {
                break;
            }
        }
        ev
    };

    let mut ev = run(&mut s, Duration::from_secs_f64(secs));
    // PAUSE=seconds: run after each key (default 0.3). In keys, `~` waits 10 s, `^` puts the next
    // of DISKS into drive A:, `<text>` runs (up to 5 minutes) until the last line of the screen
    // ends with `text` — a new prompt (`<>`: one ending with `>`, as `C:\>`).
    let pause = std::env::var("PAUSE").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.3);
    let mut rest = keys.as_str();
    // The last two lines of the screen at the previous prompt: a prompt is new when they differ
    // (an echoed key does not make one; the same "Press any key" after a different line does).
    let tail2 = |screen: &str| -> Vec<String> {
        let lines: Vec<&str> = screen.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect();
        lines[lines.len().saturating_sub(2)..].iter().map(|l| l.to_string()).collect()
    };
    let mut prompt: Vec<String> = Vec::new();
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        match c {
            '~' => ev = run(&mut s, Duration::from_secs(10)),
            '^' => {
                let path = disks.next().expect("DISKS: no more disks");
                s.x86_mut().unwrap().insert_floppy(0, std::fs::read(&path).expect("disk")).unwrap();
                println!("[inserted {path}]");
                swaps += 1;
                if slow_after == Some(swaps) {
                    slow.set(true);
                }
            }
            '<' => {
                let end = rest.find('>').expect("<text> without >");
                // `<>`: a command prompt (a line ending with `>`).
                let text = if end == 0 { ">" } else { &rest[..end] };
                rest = &rest[end + 1..];
                let start = Instant::now();
                loop {
                    ev = run(&mut s, Duration::from_millis(200));
                    let screen = s.x86().unwrap().screen_text();
                    let last = screen.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim_end();
                    let now = tail2(&screen);
                    if now != prompt && last.ends_with(text) {
                        prompt = now;
                        println!("[{:.1} s until {text:?}]", start.elapsed().as_secs_f64());
                        break;
                    }
                    assert!(start.elapsed() < Duration::from_secs(300), "no {text:?}:\n{screen}");
                }
            }
            c => {
                s.x86_mut().unwrap().push_char(c as u8);
                ev = run(&mut s, Duration::from_secs_f64(pause));
            }
        }
    }
    // TAIL=seconds: run this long after the last key.
    if let Some(t) = std::env::var("TAIL").ok().and_then(|v| v.parse::<f64>().ok()) {
        ev = run(&mut s, Duration::from_secs_f64(t));
    }
    if let Some(n) = trace_first {
        println!("--- trace: first {n} events ---");
        for e in s.x86().unwrap().sys.trace.entries().take(n) {
            println!(
                "{:>10} {:04X}:{:04X} {:?} AX={:04X} BX={:04X} CX={:04X} DX={:04X} ES={:04X}",
                e.instruction, e.cs, e.ip, e.kind, e.regs[0], e.regs[1], e.regs[2], e.regs[3], e.ds_es[1]
            );
        }
    }
    // HDD_OUT=<file>: save the hard disk image.
    if let (Ok(out), Some(d)) = (std::env::var("HDD_OUT"), &s.x86().unwrap().hard_disk) {
        std::fs::write(&out, &d.data).expect("HDD_OUT");
        println!("[hard disk saved to {out}]");
    }
    // CS:IP samples of the last run: where the CPU spends its time.
    let m = s.x86_mut().unwrap();
    let mut where_: BTreeMap<(u16, u16), u32> = BTreeMap::new();
    for _ in 0..200_000 {
        *where_.entry((m.cpu.cs(), m.cpu.ip & 0xFFF0)).or_default() += 1;
        m.step();
    }
    let mut hot: Vec<_> = where_.into_iter().collect();
    hot.sort_by_key(|e| std::cmp::Reverse(e.1));
    println!("--- hot CS:IP (16-byte blocks of the next 200000 steps) ---");
    for ((cs, ip), n) in hot.iter().take(6) {
        println!("{cs:04X}:{ip:04X} {n}");
    }
    let m = s.x86().unwrap();
    println!("event: {ev:?}  CS:IP = {:04X}:{:04X}", m.cpu.cs(), m.cpu.ip);
    let bda = |o: u32| m.sys.mem.read8(0x400 + o);
    println!("video mode {:02X}h, page {}, columns {}", bda(0x49), bda(0x62), bda(0x4A));
    println!("--- screen ---\n{}", m.screen_text());
    println!("--- log ---");
    for l in m.log.lines() {
        println!("{l}");
    }
    println!("--- INT nn / AH: count ---");
    for ((n, ah), c) in calls {
        println!("INT {n:02X} AH={ah:02X}: {c}");
    }
    println!("--- IN/OUT port: count ---");
    for ((out, p), c) in ports {
        println!("{} {p:04X}h: {c}", if out { "OUT" } else { "IN " });
    }
}
