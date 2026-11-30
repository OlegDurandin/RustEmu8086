//! The hard disk of the 8086 machine kept in a file (the desktop): an image file is opened or
//! created once, written sectors go back into it (only those, a few times a second at most and
//! when the emulation stops or the app quits), and it is attached again at the next start.
//!
//! The path is [`crate::app::Settings::hard_disk`]. The browser has no hard disk (the menu points to
//! the desktop app).

use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use rustemu_core::disk::HardDisk;

use super::App;

/// Seconds between writes of a running machine's changed sectors to the file.
const FLUSH_SECONDS: f64 = 2.0;

impl App {
    /// The file behind the hard disk, when there is one and the 8086 machine has the disk.
    pub fn hard_disk_file(&self) -> Option<&Path> {
        let attached = self.x86_session().and_then(|s| s.x86()).is_some_and(|m| m.hard_disk.is_some());
        self.settings.hard_disk.as_deref().filter(|_| attached)
    }

    /// Creates an empty disk of `mb` megabytes in the file `path` (sparse: zeros take no space)
    /// and attaches it; its sectors are written there from now on.
    pub fn create_hard_disk(&mut self, path: &Path, mb: usize) -> Result<(), String> {
        let disk = HardDisk::new(mb)?;
        let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
        file.set_len(disk.data.len() as u64).map_err(|e| format!("{}: {e}", path.display()))?;
        self.attach_hard_disk_file(disk, path.to_path_buf())
    }

    /// Opens the image file `path` as the hard disk; changes are written back into it.
    pub fn open_hard_disk(&mut self, path: &Path) -> Result<(), String> {
        let image = crate::drive_ui::read_image(path, rustemu_core::disk::MAX_BYTES)?;
        let disk = HardDisk::from_image(image)?;
        self.attach_hard_disk_file(disk, path.to_path_buf())
    }

    fn attach_hard_disk_file(&mut self, disk: HardDisk, path: PathBuf) -> Result<(), String> {
        // What the previous disk has not written yet goes to its own file first.
        self.flush_hard_disk()?;
        let m = self.x86_session_mut().and_then(|s| s.x86_mut()).ok_or("no 8086 machine")?;
        m.attach_hard_disk(Some(disk));
        self.settings.hard_disk = Some(path);
        Ok(())
    }

    /// Writes a copy of the whole disk to `path` (the disk stays with its own file).
    pub fn save_hard_disk_copy(&mut self, path: &Path) -> Result<(), String> {
        let m = self.x86_session().and_then(|s| s.x86()).ok_or("no 8086 machine")?;
        let d = m.hard_disk.as_ref().ok_or("there is no hard disk")?;
        std::fs::write(path, &d.data).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Detaches the hard disk (after writing what it has not written yet); it is not attached
    /// at the next start.
    pub fn remove_hard_disk(&mut self) -> Result<(), String> {
        self.flush_hard_disk()?;
        if let Some(m) = self.x86_session_mut().and_then(|s| s.x86_mut()) {
            m.attach_hard_disk(None);
        }
        self.settings.hard_disk = None;
        Ok(())
    }

    /// Writes the sectors changed since the last time into the disk's file. Without a file (or
    /// without a disk) there is nothing to do.
    pub fn flush_hard_disk(&mut self) -> Result<(), String> {
        let Some(path) = self.settings.hard_disk.clone() else { return Ok(()) };
        let Some(d) = self.x86_session_mut().and_then(|s| s.x86_mut()).and_then(|m| m.hard_disk.as_mut()) else {
            return Ok(());
        };
        if !d.is_dirty() {
            return Ok(());
        }
        let runs = d.take_dirty();
        let written = (|| {
            let mut f = std::fs::OpenOptions::new().write(true).open(&path)?;
            for r in &runs {
                f.seek(SeekFrom::Start(r.start as u64))?;
                f.write_all(&d.data[r.clone()])?;
            }
            f.flush()
        })();
        if let Err(e) = written {
            // Kept for the next try.
            for r in runs {
                d.mark_dirty(r.start, r.len());
            }
            return Err(format!("{}: {e}", path.display()));
        }
        Ok(())
    }

    /// Attaches the disk of the settings at the start (and again when the 8086 machine was
    /// replaced). A missing or unreadable file is forgotten, with a notice.
    pub fn restore_hard_disk(&mut self) {
        if self.front.browser {
            return;
        }
        let Some(path) = self.settings.hard_disk.clone() else { return };
        let missing = self.x86_session().and_then(|s| s.x86()).is_some_and(|m| m.hard_disk.is_none());
        if !missing {
            return;
        }
        let image = crate::drive_ui::read_image(&path, rustemu_core::disk::MAX_BYTES).and_then(HardDisk::from_image);
        match (image, self.x86_session_mut().and_then(|s| s.x86_mut())) {
            (Ok(disk), Some(m)) => m.attach_hard_disk(Some(disk)),
            (Err(e), _) => {
                self.settings.hard_disk = None;
                self.notice("Hard disk", &format!("The hard disk image could not be opened, it is detached:\n\n{e}"));
            }
            (Ok(_), None) => {}
        }
    }

    /// Once a frame: the file gets the changed sectors every [`FLUSH_SECONDS`] while running and
    /// at once when stopped; a replaced 8086 machine gets the disk back.
    pub(crate) fn hard_disk_tick(&mut self, now: f64) {
        if self.front.browser || self.settings.hard_disk.is_none() {
            return;
        }
        self.restore_hard_disk();
        let running = self.run != super::RunMode::Paused;
        if running && now - self.hard_disk_flushed < FLUSH_SECONDS {
            return;
        }
        self.hard_disk_flushed = now;
        if let Err(e) = self.flush_hard_disk() {
            if !std::mem::replace(&mut self.hard_disk_warned, true) {
                self.notice("Hard disk", &format!("Changes of the hard disk could not be written:\n\n{e}"));
            }
        } else {
            self.hard_disk_warned = false;
        }
    }
}
