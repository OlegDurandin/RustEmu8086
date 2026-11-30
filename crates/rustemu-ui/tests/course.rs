//! The course in `course/`: every program assembles and runs as its `;!` lines say, and every
//! link and listing in the lessons shows the current text of its program.
//!
//! `;! input: 12\n30\n` (`#!` in MIPS programs) — keys to type (`\n` is Enter); `;! output: text` — text the program
//! prints; `;! screen: text` — text on the screen at the end; `;! endless` — the program does not
//! end (it runs for a while, then its output is checked).
//!
//! A lesson links to a program with `(…/RustEmu8086/#name=file.asm…)` and shows its text in the
//! ```asm block after `<!-- program: file.asm -->`. `COURSE_UPDATE_LINKS=1 cargo test -p rustemu-ui
//! --test course` rewrites both from `course/programs/` (the template `_*.md` is skipped).
//!
//! MIPS32 programs (`.s`) run on the MIPS machine; `;! mars: db smc …` gives MARS's settings by
//! its command line options (`db`, `smc`, `sm`, `np`, `we`, `mc <config>`), and their links carry
//! `&arch=MIPS32`.
//!
//! The course is a repository of its own (github.com/OlegDurandin/rustemu-course), cloned into
//! `course/` (ignored here) or anywhere `COURSE_DIR` names; without it the tests are skipped.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use rustemu_core::Event;
use rustemu_session::{Arch, Session};
use rustemu_ui::app::WEB_URL;

/// The course directory (`COURSE_DIR`, else `course/` of the workspace), or `None` (with a note)
/// when it is not there.
fn course() -> Option<PathBuf> {
    let dir = std::env::var_os("COURSE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../course"));
    if dir.is_dir() {
        Some(dir)
    } else {
        eprintln!("no course at {}, skipping", dir.display());
        None
    }
}

fn files(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == ext))
        .collect();
    v.sort();
    v
}

/// Values of the `;! key: value` lines (`;! key` alone gives "").
fn tags<'a>(text: &'a str, key: &str) -> Vec<&'a str> {
    text.lines()
        // `;!` in 8086 programs, `#!` in MIPS ones (their comments).
        .filter_map(|l| l.trim().strip_prefix(";!").or_else(|| l.trim().strip_prefix("#!")))
        .filter_map(|l| {
            let (k, v) = l.split_once(':').unwrap_or((l, ""));
            (k.trim() == key).then(|| v.trim())
        })
        .collect()
}

/// Text of the 80x25 screen.
fn screen(s: &Session) -> String {
    (0..80 * 25u32).map(|i| s.x86().unwrap().sys.mem.read8(0xB8000 + i * 2) as char).collect()
}

/// A program for MIPS32 (MARS's syntax): its file is `.s`.
fn is_mips(name: &str) -> bool {
    name.ends_with(".s")
}

/// The programs of the course: 8086 (`.asm`) and MIPS32 (`.s`).
fn program_files(dir: &Path) -> Vec<PathBuf> {
    let mut v = files(dir, "asm");
    v.extend(files(dir, "s"));
    v
}

/// MARS's settings of `;! mars: …` (its command line options).
fn mars_settings(text: &str) -> rustemu_mips::Settings {
    let mut s = rustemu_mips::Settings::default();
    let options = tags(text, "mars").join(" ");
    let mut words = options.split_whitespace();
    while let Some(o) = words.next() {
        match o {
            "db" => s.delayed_branching = true,
            "smc" => s.self_modifying = true,
            "sm" => s.start_at_main = true,
            "np" => s.pseudo_instructions = false,
            "we" => s.warnings_are_errors = true,
            "mc" => s.memory = words.next().and_then(rustemu_mips::MemoryConfig::from_id).expect("mc <config>"),
            _ => panic!("unknown MARS option {o}"),
        }
    }
    s
}

/// Runs a MIPS program with its input and checks its output.
fn check_mips(name: &str, text: &str) -> Vec<String> {
    let mut s = Session::new_mips();
    if let Err(e) = s.load_mips_source_with(name, text, &mars_settings(text)) {
        return vec![format!("{name}: {e}")];
    }
    let m = s.mips_mut().unwrap();
    m.instant_waits = true;
    m.dialogs_in_console = true;
    m.push_text(&tags(text, "input").concat().replace("\\n", "\n"));
    let ev = m.run(10_000_000);
    let mut problems = Vec::new();
    if ev != Event::Terminated(0) {
        problems.push(format!("{name}: ended with {ev:?}"));
    }
    let output = m.console.text();
    for want in tags(text, "output") {
        if !output.contains(want) {
            problems.push(format!("{name}: no {want:?} in the output {output:?}"));
        }
    }
    problems
}

fn check(path: &Path) -> Vec<String> {
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    let text = std::fs::read_to_string(path).unwrap();
    if is_mips(&name) {
        return check_mips(&name, &text);
    }
    let sandbox = std::env::temp_dir().join(format!("rustemu_course_{}_{name}", std::process::id()));
    std::fs::create_dir_all(&sandbox).unwrap();
    let mut s = Session::new();
    if let Err(e) = s.load_path(path) {
        return vec![format!("{name}: {e}")];
    }
    s.x86_mut().unwrap().set_dos_root(sandbox.clone());
    s.x86_mut().unwrap().instant_waits = true;
    s.x86_mut().unwrap().history_enabled = false;
    s.x86_mut().unwrap().instructions_per_tick = Some(2000);
    let input: String = tags(&text, "input").concat().replace("\\n", "\r");
    let mut keys: Vec<u8> = input.into_bytes();
    let endless = !tags(&text, "endless").is_empty();
    let mut ev = Event::Budget;
    for _ in 0..100 {
        ev = s.x86_mut().unwrap().run(1_000_000);
        match ev {
            Event::WaitingInput if !keys.is_empty() => s.x86_mut().unwrap().push_char(keys.remove(0)),
            Event::Sleeping | Event::Continue => {}
            Event::Budget if !endless => {}
            _ => break,
        }
    }
    std::fs::remove_dir_all(&sandbox).ok();

    let mut problems = Vec::new();
    let expected = if endless { Event::Budget } else { Event::Terminated(0) };
    if ev != expected {
        problems.push(format!("{name}: ended with {ev:?}, expected {expected:?}"));
    }
    if !keys.is_empty() {
        problems.push(format!("{name}: input not read: {:?}", String::from_utf8_lossy(&keys)));
    }
    problems.extend(s.x86().unwrap().log.lines().map(|l| format!("{name}: {l}")));
    let output = String::from_utf8_lossy(s.x86().unwrap().output.bytes()).into_owned();
    for want in tags(&text, "output") {
        if !output.contains(want) {
            problems.push(format!("{name}: no {want:?} in the output {output:?}"));
        }
    }
    let screen = screen(&s);
    for want in tags(&text, "screen") {
        if !screen.contains(want) {
            problems.push(format!("{name}: no {want:?} on the screen"));
        }
    }
    problems
}

#[test]
fn course_programs_run_as_described() {
    let Some(course) = course() else { return };
    let problems: Vec<String> = program_files(&course.join("programs")).iter().flat_map(|p| check(p)).collect();
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// The name of the program in a link (`…#name=file.asm&code=…`).
fn link_name(link: &str) -> Option<&str> {
    let start = link.find("name=")? + 5;
    let rest = &link[start..];
    Some(&rest[..rest.find('&').unwrap_or(rest.len())])
}

/// Puts the current text of the programs into the ```asm blocks after `<!-- program: name -->`.
fn with_listings(text: &str, programs: &Path, linked: &mut BTreeSet<String>, problems: &mut Vec<String>) -> String {
    const MARK: &str = "<!-- program: ";
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find(MARK) {
        let after = i + MARK.len();
        let Some(close) = rest[after..].find("-->") else { break };
        let name = rest[after..after + close].trim();
        let block_start = rest[after..].find("```asm\n").map(|b| after + b + "```asm\n".len());
        let block_end = block_start.and_then(|s| rest[s..].find("```").map(|e| s + e));
        let (Some(s), Some(e)) = (block_start, block_end) else {
            problems.push(format!("no ```asm block after the mark of {name}"));
            break;
        };
        out.push_str(&rest[..s]);
        match std::fs::read_to_string(programs.join(name)) {
            Ok(code) => {
                linked.insert(name.to_string());
                out.push_str(&code);
                if !code.ends_with('\n') {
                    out.push('\n');
                }
            }
            Err(_) => {
                problems.push(format!("a listing of a missing program: {name}"));
                out.push_str(&rest[s..e]);
            }
        }
        rest = &rest[e..];
    }
    out.push_str(rest);
    out
}

#[test]
fn lesson_links_open_the_current_programs() {
    let Some(course) = course() else { return };
    let update = std::env::var_os("COURSE_UPDATE_LINKS").is_some();
    let programs = course.join("programs");
    let prefix = format!("({WEB_URL}#");
    let mut linked = BTreeSet::new();
    let mut problems = Vec::new();
    for lesson in files(&course, "md") {
        let lesson_name = lesson.file_name().unwrap().to_string_lossy().into_owned();
        if lesson_name.starts_with('_') {
            continue;
        }
        let text = std::fs::read_to_string(&lesson).unwrap();
        let mut listing_problems = Vec::new();
        let listed = with_listings(&text, &programs, &mut linked, &mut listing_problems);
        problems.extend(listing_problems.into_iter().map(|p| format!("{lesson_name}: {p}")));
        if listed != text && !update {
            problems.push(format!("{lesson_name}: the text of a program in the lesson is out of date"));
        }
        let mut out = String::new();
        let mut rest = listed.as_str();
        while let Some(i) = rest.find(&prefix) {
            let start = i + prefix.len();
            let end = start + rest[start..].find(')').unwrap_or(rest.len() - start);
            let link = &rest[start..end];
            out.push_str(&rest[..start]);
            let fresh = link_name(link).and_then(|name| {
                let code = std::fs::read_to_string(programs.join(name)).ok()?;
                linked.insert(name.to_string());
                let arch = if is_mips(name) { Arch::Mips32 } else { Arch::I8086 };
                Some(rustemu_ui::share::fragment_for(arch, name, &code, false))
            });
            match fresh {
                Some(f) if f == link => out.push_str(link),
                Some(f) if update => out.push_str(&f),
                Some(_) => {
                    problems.push(format!("{lesson_name}: the link to {} is out of date", link_name(link).unwrap()));
                    out.push_str(link);
                }
                None => {
                    problems.push(format!("{lesson_name}: a link to a missing program: {link:.40}"));
                    out.push_str(link);
                }
            }
            rest = &rest[end..];
        }
        out.push_str(rest);
        if update && out != text {
            std::fs::write(&lesson, out).unwrap();
        }
    }
    for p in program_files(&programs) {
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        if !linked.contains(&name) {
            problems.push(format!("{name}: no lesson links to it"));
        }
    }
    assert!(
        problems.is_empty(),
        "\n{}\n\nCOURSE_UPDATE_LINKS=1 cargo test -p rustemu-ui --test course updates the links.",
        problems.join("\n")
    );
}

/// Lesson 19: the kernel goes to the floppy from sector 2, the loader to the boot sector; booting
/// from the floppy runs the loader (with its source) and then the kernel.
#[test]
fn lesson_19_boots_from_the_floppy() {
    let Some(course) = course() else { return };
    let programs = course.join("programs");
    let mut s = Session::new();
    s.load_path(&programs.join("19_kernel.asm")).unwrap();
    let kernel = s.loaded_bytes().unwrap().to_vec();
    assert_eq!(s.write_floppy(0, 0, 0, 2, &kernel), Ok(1));
    s.load_path(&programs.join("19_loader.asm")).unwrap();
    s.write_boot_sector(0).unwrap();
    s.boot_from_floppy(0).unwrap();
    assert!(s.program.is_some(), "the loader keeps its source after booting from the floppy");
    s.x86_mut().unwrap().run(1_000_000);
    let screen = screen(&s);
    assert!(screen.contains("Loading kernel...") && screen.contains("Kernel started from the floppy!"), "{screen}");
    assert_eq!(s.x86().unwrap().cpu.cs(), 0x0800);
}

/// Lesson 31: a FAT12 floppy built here (a 1.44 MB BPB, a volume label, two files, a directory and
/// a deleted entry in the root directory at sector 19); the programs print its BPB, where the
/// root directory is (sector 19 = cylinder 0, head 1, sector 2) and the files.
#[test]
fn lesson_31_reads_the_boot_sector_and_the_root_directory() {
    let Some(course) = course() else { return };
    let programs = course.join("programs");
    let mut floppy = vec![0u8; 1_474_560];
    let boot = &mut floppy[..512];
    boot[3..11].copy_from_slice(b"LESSON31");
    boot[11..13].copy_from_slice(&512u16.to_le_bytes());
    boot[13] = 1;
    boot[14..16].copy_from_slice(&1u16.to_le_bytes());
    boot[16] = 2;
    boot[17..19].copy_from_slice(&224u16.to_le_bytes());
    boot[19..21].copy_from_slice(&2880u16.to_le_bytes());
    boot[22..24].copy_from_slice(&9u16.to_le_bytes());
    boot[24..26].copy_from_slice(&18u16.to_le_bytes());
    boot[26..28].copy_from_slice(&2u16.to_le_bytes());
    boot[43..54].copy_from_slice(b"COURSE DISK");
    boot[54..62].copy_from_slice(b"FAT12   ");
    boot[510] = 0x55;
    boot[511] = 0xAA;
    let entries: [(&[u8; 11], u8, u32); 5] = [
        (b"COURSE DISK", 0x08, 0),
        (b"KERNEL  SYS", 0x07, 46_220),
        (b"\xE5LD     TXT", 0x20, 10),
        (b"COMMAND COM", 0x20, 87_654),
        (b"FREEDOS    ", 0x10, 0),
    ];
    for (i, (name, attr, size)) in entries.iter().enumerate() {
        let e = &mut floppy[19 * 512 + i * 32..19 * 512 + (i + 1) * 32];
        e[..11].copy_from_slice(*name);
        e[11] = *attr;
        e[28..32].copy_from_slice(&size.to_le_bytes());
    }
    let run = |name: &str| {
        let mut s = Session::new();
        s.load_path(&programs.join(name)).unwrap();
        s.x86_mut().unwrap().floppies[0] = floppy.clone();
        assert_eq!(s.x86_mut().unwrap().run(10_000_000), Event::Terminated(0));
        String::from_utf8_lossy(s.x86().unwrap().output.bytes()).into_owned()
    };
    let info = run("31_bootinfo.asm");
    for want in [
        "OEM name:            LESSON31",
        "Root entries:        224",
        "Volume label:        COURSE DISK",
        "Root at sector:      19",
        "Root sectors:        14",
        "Data at sector:      33",
        "Sector 19 = cylinder 0, head 1, sector 2",
    ] {
        assert!(info.contains(want), "no {want:?} in\n{info}");
    }
    let dir = run("31_rootdir.asm");
    for want in ["KERNEL   SYS  46220", "COMMAND  COM  87654", "FREEDOS       <DIR>", "Files: 3"] {
        assert!(dir.contains(want), "no {want:?} in\n{dir}");
    }
    assert!(!dir.contains("COURSE") && !dir.contains("LD "), "{dir}");
}
