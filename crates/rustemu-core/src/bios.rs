//! BIOS services: INT 10h, 13h, 15h, 16h, 1Ah, 33h.

use crate::bus::linear;
use crate::cpu::{AX, BP, BX, CX, DX, ES, flags};
use crate::machine::{Machine, Svc};
use crate::video::{self, Video};

impl Machine {
    fn ah(&self) -> u8 {
        (self.cpu.regs[AX] >> 8) as u8
    }

    pub(crate) fn int10(&mut self) -> Svc {
        let r = self.cpu.regs;
        let (al, bh, bl) = (r[AX] as u8, (r[BX] >> 8) as u8, r[BX] as u8);
        let (dh, dl) = ((r[DX] >> 8) as u8, r[DX] as u8);
        let ah = self.ah();
        let mem = &mut self.sys.mem;
        match ah {
            0x00 => {
                Video::set_mode(mem, al);
                self.sys.dev.replace_palette(video::default_palette());
            }
            0x01 => mem.write16(video::BDA_CURSOR_SHAPE, r[CX]),
            0x02 => Video::set_cursor(mem, bh, dl as u16, dh as u16),
            0x03 => {
                let (c, row) = Video::cursor(mem, bh);
                self.cpu.regs[DX] = (row << 8) | c;
                self.cpu.regs[CX] = mem.read16(video::BDA_CURSOR_SHAPE);
            }
            0x05 => {
                if al < 8 {
                    mem.write8(video::BDA_PAGE, al);
                    // The page size is in the BDA, which the program may overwrite.
                    let start = (al as u16).wrapping_mul(mem.read16(video::BDA_PAGE_SIZE));
                    mem.write16(video::BDA_PAGE_START, start);
                }
            }
            0x06 | 0x07 => {
                let (ch, cl) = (r[CX] >> 8, r[CX] & 0xFF);
                Video::scroll(mem, ah == 6, al, bh, ch, cl, dh as u16, dl as u16);
            }
            0x08 => {
                let (c, row) = Video::cursor(mem, bh);
                let (chr, attr) = Video::read_cell(mem, bh, c, row);
                self.cpu.regs[AX] = ((attr as u16) << 8) | chr as u16;
            }
            0x09 | 0x0A => {
                let (c, row) = Video::cursor(mem, bh);
                let cols = Video::cols(mem);
                let rows = Video::rows(mem);
                let attr = if ah == 9 || !Video::is_text(mem) { Some(bl) } else { None };
                let start = row as u32 * cols as u32 + c as u32;
                let end = (start + r[CX] as u32).min(cols as u32 * rows as u32);
                for pos in start..end {
                    Video::write_cell(mem, bh, (pos % cols as u32) as u16, (pos / cols as u32) as u16, al, attr);
                }
            }
            0x0B => {} // CGA palette
            0x0C => Video::put_pixel(mem, r[CX], r[DX], al),
            0x0D => {
                let v = Video::get_pixel(mem, r[CX], r[DX]);
                self.cpu.regs[AX] = (r[AX] & 0xFF00) | v as u16;
            }
            0x0E => {
                self.output.push(al);
                Video::teletype(&mut self.sys.mem, al, bl);
            }
            0x0F => {
                let mode = Video::mode(mem) as u16;
                let cols = Video::cols(mem);
                self.cpu.regs[AX] = (cols << 8) | mode;
                self.cpu.regs[BX] = (r[BX] & 0x00FF) | ((Video::page(mem) as u16) << 8);
            }
            0x10 => match al {
                // Set individual DAC register / blink control.
                0x03 => mem.write8(video::BDA + 0x65, if bl != 0 { 0x29 } else { 0x09 }),
                0x10 => {
                    let i = r[BX] as u8 as usize;
                    self.sys.dev.set_palette(i, [dh & 0x3F, (r[CX] >> 8) as u8 & 0x3F, r[CX] as u8 & 0x3F]);
                }
                0x15 => {
                    let p = self.sys.dev.palette[r[BX] as u8 as usize];
                    self.cpu.regs[DX] = ((p[0] as u16) << 8) | (r[DX] & 0xFF);
                    self.cpu.regs[CX] = ((p[1] as u16) << 8) | p[2] as u16;
                }
                _ => {}
            },
            0x11 | 0x12 => {}
            0x13 => {
                // Write string ES:BP, CX chars at DH,DL; AL bit0 = update cursor, bit1 = char/attr pairs.
                let (es, bp) = (self.cpu.sregs[ES], r[BP]);
                let (oc, or) = Video::cursor(mem, bh);
                Video::set_cursor(mem, bh, dl as u16, dh as u16);
                let mut o = bp;
                for _ in 0..r[CX] {
                    let ch = mem.read8(linear(es, o));
                    o = o.wrapping_add(1);
                    let attr = if al & 2 != 0 {
                        let a = mem.read8(linear(es, o));
                        o = o.wrapping_add(1);
                        a
                    } else {
                        bl
                    };
                    match ch {
                        7 | 8 | 10 | 13 => Video::teletype(mem, ch, attr),
                        _ => Video::put_char_advance(mem, ch, Some(attr)),
                    }
                }
                if al & 1 == 0 {
                    Video::set_cursor(mem, bh, oc, or);
                }
            }
            0x1A => {
                if al == 0 {
                    self.cpu.regs[AX] = (r[AX] & 0xFF00) | 0x1A;
                    self.cpu.regs[BX] = 0x0008;
                }
            }
            ah => self.log.push(format!("INT 10h/AH={ah:02X}h is not supported")),
        }
        Svc::Ret
    }

    /// IRQ1 of a booted OS (see [`crate::pc`]): reads the scan code from the keyboard, keeps the
    /// shift state in the BIOS data area, puts a typed key into the keyboard buffer, ends the
    /// interrupt.
    pub(crate) fn int09(&mut self) -> Svc {
        let Some(hw) = &mut self.sys.hw else {
            return Svc::Ret;
        };
        let b = hw.keyboard.read_data();
        hw.pic.eoi();
        hw.update_keyboard();
        let bit = match b.code & 0x7F {
            0x36 => 0x01,
            0x2A => 0x02,
            0x1D => 0x04,
            0x38 => 0x08,
            _ => 0,
        };
        let flags_at = video::BDA + 0x17;
        if bit != 0 && b.code != 0xFA {
            let f = self.sys.mem.read8(flags_at);
            self.sys.mem.write8(flags_at, if b.code & 0x80 != 0 { f & !bit } else { f | bit });
        }
        if let (true, Some(ascii)) = (b.code < 0x80, b.ascii)
            && self.sys.keys.len() < 64
        {
            self.sys.keys.push_back(((b.code as u16) << 8) | ascii as u16);
        }
        Svc::Ret
    }

    pub(crate) fn int16(&mut self) -> Svc {
        match self.ah() {
            0x00 | 0x10 => match self.sys.keys.pop_front() {
                Some(k) => {
                    self.cpu.regs[AX] = k;
                    Svc::Ret
                }
                None => Svc::Block,
            },
            0x01 | 0x11 => {
                match self.sys.keys.front() {
                    Some(&k) => {
                        self.cpu.regs[AX] = k;
                        self.cpu.set_flag(flags::ZF, false);
                    }
                    None => self.cpu.set_flag(flags::ZF, true),
                }
                Svc::Ret
            }
            0x02 | 0x12 => {
                self.cpu.regs[AX] &= 0xFF00;
                Svc::Ret
            }
            0x05 => {
                let cx = self.cpu.regs[CX];
                self.push_key((cx >> 8) as u8, cx as u8);
                self.cpu.regs[AX] &= 0xFF00;
                Svc::Ret
            }
            _ => Svc::Ret,
        }
    }

    pub(crate) fn int1a(&mut self) -> Svc {
        let t = self.now();
        match self.ah() {
            0x00 => {
                let secs = t.hour as u32 * 3600 + t.minute as u32 * 60 + t.second as u32;
                let ticks = (secs as u64 * 1_193_180 / 65536) as u32 + t.hundredths as u32 * 18 / 100;
                self.cpu.regs[CX] = (ticks >> 16) as u16;
                self.cpu.regs[DX] = ticks as u16;
                self.cpu.regs[AX] &= 0xFF00;
            }
            0x02 => {
                self.cpu.regs[CX] = ((bcd(t.hour) as u16) << 8) | bcd(t.minute) as u16;
                self.cpu.regs[DX] = (bcd(t.second) as u16) << 8;
                self.cpu.set_flag(flags::CF, false);
            }
            0x04 => {
                self.cpu.regs[CX] = ((bcd((t.year / 100) as u8) as u16) << 8) | bcd((t.year % 100) as u8) as u16;
                self.cpu.regs[DX] = ((bcd(t.month) as u16) << 8) | bcd(t.day) as u16;
                self.cpu.set_flag(flags::CF, false);
            }
            _ => {}
        }
        Svc::Ret
    }

    pub(crate) fn int15(&mut self) -> Svc {
        match self.ah() {
            // Wait CX:DX microseconds (real time).
            0x86 => {
                let us = ((self.cpu.regs[CX] as u64) << 16) | self.cpu.regs[DX] as u64;
                let now = web_time::Instant::now();
                match self.wait_until {
                    _ if self.instant_waits => {}
                    None => {
                        self.wait_until = Some(now + std::time::Duration::from_micros(us));
                        return Svc::Sleep;
                    }
                    Some(t) if now < t => return Svc::Sleep,
                    Some(_) => {}
                }
                self.wait_until = None;
                self.cpu.set_flag(flags::CF, false);
            }
            0x88 => self.cpu.regs[AX] = 0,
            0xC0 => {
                self.cpu.set_flag(flags::CF, true);
                self.cpu.regs[AX] = 0x8600;
            }
            _ => self.cpu.set_flag(flags::CF, true),
        }
        Svc::Ret
    }

    /// INT 13h: the floppies (DL = 0..3, 1.44 MB) and the hard disk (DL = 80h). Sector transfers
    /// in CHS; no LBA extensions (41h fails, as on an XT BIOS).
    pub(crate) fn int13(&mut self) -> Svc {
        let ah = self.ah();
        let dl = self.cpu.regs[DX] as u8;
        let hard = dl & 0x80 != 0;
        let present = if hard { dl == 0x80 && self.hard_disk.is_some() } else { (dl as usize) < self.floppies.len() };
        let result: Result<(), u8> = match ah {
            // Reset, recalibrate, seek, ready: nothing to wait for.
            0x00 | 0x0C | 0x0D | 0x10 | 0x11 => Ok(()),
            // Status of the last operation.
            0x01 => {
                self.set_al(0);
                Ok(())
            }
            0x02 | 0x03 => self.disk_rw(ah == 3).map(|n| self.set_al(n)),
            // Verify: the sectors are there.
            0x04 => self.disk_rw_check().map(|n| self.set_al(n)),
            0x08 if !present => Err(if hard { 0x07 } else { 0x01 }),
            0x08 if hard => {
                let d = self.hard_disk.as_ref().expect("present");
                let cyl = d.cylinders - 1;
                self.cpu.regs[AX] = 0;
                self.cpu.regs[CX] = ((cyl & 0xFF) << 8) | ((cyl >> 8) << 6) | d.sectors as u16;
                self.cpu.regs[DX] = ((d.heads as u16 - 1) << 8) | 1;
                Ok(())
            }
            0x08 => {
                // 1.44M floppy geometry; DL = number of drives.
                self.cpu.regs[AX] = 0;
                self.cpu.regs[BX] = 0x0004;
                self.cpu.regs[CX] = (79 << 8) | 18;
                self.cpu.regs[DX] = (1 << 8) | self.floppies.len() as u16;
                Ok(())
            }
            // Drive type: a floppy with change line, or a fixed disk with its size in sectors.
            0x15 if !present => {
                self.cpu.regs[AX] &= 0x00FF;
                Ok(())
            }
            0x15 if hard => {
                let n = self.hard_disk.as_ref().expect("present").total_sectors();
                self.cpu.regs[CX] = (n >> 16) as u16;
                self.cpu.regs[DX] = n as u16;
                self.cpu.regs[AX] = 0x0300 | (self.cpu.regs[AX] & 0xFF);
                Ok(())
            }
            0x15 => {
                self.cpu.regs[AX] = 0x0200 | (self.cpu.regs[AX] & 0xFF);
                Ok(())
            }
            // Change line: the diskette was swapped. As on the drive, it stays up until the head
            // moves (a reset, seek, read or write of this drive).
            0x16 if !hard && present => {
                if self.floppy_changed[dl as usize] {
                    Err(0x06)
                } else {
                    Ok(())
                }
            }
            _ => Err(0x01),
        };
        if !hard && present && matches!(ah, 0x00 | 0x02 | 0x03 | 0x04 | 0x0C) && result.is_ok() {
            self.floppy_changed[dl as usize] = false;
        }
        match result {
            Ok(()) => {
                if ah != 0x15 {
                    self.cpu.regs[AX] &= 0x00FF;
                }
                self.cpu.set_flag(flags::CF, false);
            }
            Err(code) => {
                self.cpu.regs[AX] = (code as u16) << 8 | (self.cpu.regs[AX] & 0xFF);
                if matches!(ah, 0x02..=0x04) {
                    self.cpu.regs[AX] &= 0xFF00;
                }
                self.cpu.set_flag(flags::CF, true);
            }
        }
        Svc::Ret
    }

    /// Drive DL, the byte offset of CH/CL/DH and the byte count of AL sectors; error codes of the
    /// BIOS (80h no drive, 04h sector not found).
    fn disk_place(&self) -> Result<(u8, usize, usize), u8> {
        let r = self.cpu.regs;
        let count = r[AX] as u8 as usize;
        let cyl = ((r[CX] >> 8) | ((r[CX] & 0xC0) << 2)) as usize;
        let sector = (r[CX] & 0x3F) as usize;
        let head = (r[DX] >> 8) as usize;
        let drive = r[DX] as u8;
        let (start, size) = if drive == 0x80 {
            let d = self.hard_disk.as_ref().ok_or(0x80u8)?;
            (d.offset(cyl, head, sector).ok_or(0x04u8)?, d.data.len())
        } else {
            if drive as usize >= self.floppies.len() {
                return Err(0x80);
            }
            if cyl >= 80 || head >= 2 || !(1..=18).contains(&sector) {
                return Err(0x04);
            }
            (((cyl * 2 + head) * 18 + sector - 1) * 512, crate::machine::FLOPPY_SIZE)
        };
        if count == 0 || start + count * 512 > size {
            return Err(0x04);
        }
        Ok((drive, start, count * 512))
    }

    /// INT 13h/04h: the sectors exist. Returns the count.
    fn disk_rw_check(&mut self) -> Result<u8, u8> {
        self.disk_place().map(|(_, _, len)| (len / 512) as u8)
    }

    /// Sector transfer between ES:BX and the image of drive DL. Returns the sector count.
    fn disk_rw(&mut self, write: bool) -> Result<u8, u8> {
        let (drive, start, len) = self.disk_place()?;
        let (es, bx) = (self.cpu.sregs[ES], self.cpu.regs[BX]);
        if write && drive == 0x80 {
            self.hard_disk.as_mut().expect("placed").mark_dirty(start, len);
        }
        let image = if drive == 0x80 {
            &mut self.hard_disk.as_mut().expect("placed").data
        } else {
            let f = &mut self.floppies[drive as usize];
            if f.len() < crate::machine::FLOPPY_SIZE {
                f.resize(crate::machine::FLOPPY_SIZE, 0);
            }
            f
        };
        for i in 0..len {
            let a = linear(es, bx.wrapping_add(i as u16));
            let at = start + i;
            if write {
                if let Some(journal) = &mut self.floppy_journal {
                    journal.push((drive, at, image[at]));
                }
                image[at] = self.sys.mem.read8(a);
            } else {
                self.sys.mem.write8(a, image[at]);
            }
        }
        Ok((len / 512) as u8)
    }

    pub(crate) fn int33(&mut self) -> Svc {
        match self.cpu.regs[AX] {
            0x0000 => {
                self.cpu.regs[AX] = 0xFFFF;
                self.cpu.regs[BX] = 2;
                self.mouse_visible = false;
            }
            0x0001 => self.mouse_visible = true,
            0x0002 => self.mouse_visible = false,
            0x0003 => {
                self.cpu.regs[BX] = self.mouse.2;
                self.cpu.regs[CX] = self.mouse.0;
                self.cpu.regs[DX] = self.mouse.1;
            }
            0x0004 => {
                self.mouse.0 = self.cpu.regs[CX];
                self.mouse.1 = self.cpu.regs[DX];
            }
            _ => {}
        }
        Svc::Ret
    }
}

fn bcd(v: u8) -> u8 {
    ((v / 10) << 4) | (v % 10)
}

#[cfg(test)]
mod disk_tests {
    use crate::cpu::{AX, CX, DX, flags};
    use crate::disk::HardDisk;
    use crate::machine::{Event, Machine};

    /// Runs `code` (a boot sector) until its HLT; history on.
    fn run(m: &mut Machine, code: &[u8]) {
        m.load_boot(code).unwrap();
        m.history_enabled = true;
        assert_eq!(m.run(1000), Event::Halted);
    }

    #[test]
    fn hard_disk_parameters_read_write_and_step_back() {
        let mut m = Machine::new();
        m.attach_hard_disk(Some(HardDisk::new(32).unwrap()));
        m.hard_disk.as_mut().unwrap().data[63 * 512] = 0x5A; // cylinder 0, head 1, sector 1
        // AH=08 DL=80: parameters. Then read C0 H1 S1 to 0000:0600, write it to C64 H15 S63.
        #[rustfmt::skip]
        let code = [
            0xB4, 0x08, 0xB2, 0x80, 0xCD, 0x13, 0x89, 0x0E, 0x00, 0x05, 0x89, 0x16, 0x02, 0x05, // params -> [500h]
            0x31, 0xC0, 0x8E, 0xC0, 0xBB, 0x00, 0x06,                                     // ES:BX = 0:600
            0xB8, 0x01, 0x02, 0xB9, 0x01, 0x00, 0xBA, 0x80, 0x01, 0xCD, 0x13,             // read 1 sector
            0xB8, 0x01, 0x03, 0xB9, 0x3F, 0x40, 0xBA, 0x80, 0x0F, 0xCD, 0x13,             // write C64 S63 H15
            0xF4,
        ];
        run(&mut m, &code);
        // 65 cylinders: CH = 64, CL = 63; DH = 15 heads - 1, DL = 1 disk.
        assert_eq!(m.sys.mem.read16(0x500), 0x403F);
        assert_eq!(m.sys.mem.read16(0x502), 0x0F01);
        assert_eq!(m.sys.mem.read8(0x600), 0x5A);
        assert!(!m.cpu.flag(flags::CF));
        let last = m.hard_disk.as_ref().unwrap().data.len() - 512;
        assert_eq!(m.hard_disk.as_ref().unwrap().data[last], 0x5A);
        // Step back over the write restores the disk.
        assert!(m.step_back()); // HLT
        assert!(m.step_back()); // INT 13h write
        assert_eq!(m.hard_disk.as_ref().unwrap().data[last], 0);
    }

    #[test]
    fn drive_types_and_the_change_line() {
        let mut m = Machine::new();
        m.attach_hard_disk(Some(HardDisk::new(32).unwrap()));
        m.load_boot(&[0xF4]).unwrap();
        let call = |m: &mut Machine, ax: u16, dl: u8| {
            m.cpu.regs[AX] = ax;
            m.cpu.regs[DX] = dl as u16;
            m.cpu.regs[CX] = 0;
            m.int13();
            (m.cpu.regs[AX] >> 8, m.cpu.flag(flags::CF), m.cpu.regs[CX], m.cpu.regs[DX])
        };
        // A fixed disk of 65 * 16 * 63 sectors; a floppy with change line; no second hard disk.
        assert_eq!(call(&mut m, 0x1500, 0x80), (3, false, 0x0000, 0xFFF0));
        assert_eq!(call(&mut m, 0x1500, 0).0, 2);
        assert!(call(&mut m, 0x0800, 0x81).1);
        // Swapping the diskette raises the change line until the drive is accessed.
        assert!(!call(&mut m, 0x1600, 0).1);
        m.insert_floppy(0, vec![1; 512]).unwrap();
        let (ah, cf, ..) = call(&mut m, 0x1600, 0);
        assert_eq!((ah, cf), (6, true));
        assert!(call(&mut m, 0x1600, 0).1);
        call(&mut m, 0x0000, 0);
        assert!(!call(&mut m, 0x1600, 0).1);
        // No LBA extensions (an XT BIOS).
        assert!(call(&mut m, 0x4100, 0x80).1);
    }
}
