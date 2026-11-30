//! The hard disk of the PC (INT 13h drive 80h, DOS drive C: of a booted OS): an image in memory
//! with a CHS geometry, as an XT BIOS sees it (at most 1024 cylinders, 16 heads, 63 sectors).
//!
//! Not to be confused with the DOS drive C: of programs ([`crate::dos`]), a host folder or a
//! [`crate::memdrive::MemDrive`] behind INT 21h: the hard disk holds sectors, and the operating
//! system on it has its own file system.

/// Bytes in a sector.
pub const SECTOR: usize = 512;
/// The largest disk the BIOS can address with CHS: 1024 x 16 x 63 sectors (504 MB), the
/// [`rustemu_target::resources::Resource::DiskBytes`] budget.
pub const MAX_BYTES: usize =
    rustemu_target::resources::ResourceBudget::limit(rustemu_target::resources::Resource::DiskBytes);

/// A hard disk image and its geometry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardDisk {
    /// The sectors, `cylinders * heads * sectors * 512` bytes.
    pub data: Vec<u8>,
    /// Cylinders, 1..=1024.
    pub cylinders: u16,
    /// Heads, 1..=16.
    pub heads: u8,
    /// Sectors per track, 1..=63.
    pub sectors: u8,
    /// Sectors written since [`HardDisk::take_dirty`]: one bit each (a file behind the disk is
    /// brought up to date by writing only them).
    dirty: Vec<u64>,
}

impl HardDisk {
    /// An empty (unpartitioned) disk of about `mb` megabytes: 16 heads, 63 sectors per track.
    pub fn new(mb: usize) -> Result<HardDisk, String> {
        let bytes = mb.checked_mul(1024 * 1024).filter(|&b| b <= MAX_BYTES);
        let Some(bytes) = bytes else {
            return Err(format!("a disk is at most {} MB (CHS)", MAX_BYTES / 1024 / 1024));
        };
        let cylinders = (bytes / (16 * 63 * SECTOR)).clamp(1, 1024);
        let len = cylinders * 16 * 63 * SECTOR;
        Ok(HardDisk::with(vec![0; len], cylinders as u16, 16, 63))
    }

    /// A disk from an image file. The geometry comes from the partition table when there is one
    /// (the end of a partition: its last head and sector), otherwise 16 heads and 63 sectors; the
    /// image is padded to whole cylinders.
    pub fn from_image(mut data: Vec<u8>) -> Result<HardDisk, String> {
        if data.len() < SECTOR {
            return Err("a hard disk image has at least one 512-byte sector".into());
        }
        if data.len() > MAX_BYTES {
            return Err(format!("a disk is at most {} MB (CHS)", MAX_BYTES / 1024 / 1024));
        }
        let (heads, sectors) = partition_geometry(&data).unwrap_or((16, 63));
        let cylinder = heads as usize * sectors as usize * SECTOR;
        let cylinders = data.len().div_ceil(cylinder).min(1024);
        data.resize(cylinders * cylinder, 0);
        Ok(HardDisk::with(data, cylinders as u16, heads, sectors))
    }

    fn with(data: Vec<u8>, cylinders: u16, heads: u8, sectors: u8) -> HardDisk {
        let dirty = vec![0; (data.len() / SECTOR).div_ceil(64)];
        HardDisk { data, cylinders, heads, sectors, dirty }
    }

    /// Notes that bytes `start..start + len` were written.
    pub fn mark_dirty(&mut self, start: usize, len: usize) {
        if len == 0 {
            return;
        }
        for s in start / SECTOR..=(start + len - 1) / SECTOR {
            if let Some(w) = self.dirty.get_mut(s / 64) {
                *w |= 1 << (s % 64);
            }
        }
    }

    /// Some sector was written since the last [`HardDisk::take_dirty`].
    pub fn is_dirty(&self) -> bool {
        self.dirty.iter().any(|&w| w != 0)
    }

    /// The written parts since the last call, as byte ranges (adjacent sectors merged), and
    /// forgets them.
    pub fn take_dirty(&mut self) -> Vec<std::ops::Range<usize>> {
        let mut runs: Vec<std::ops::Range<usize>> = Vec::new();
        for (i, w) in self.dirty.iter_mut().enumerate() {
            let mut bits = std::mem::take(w);
            while bits != 0 {
                let b = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let start = (i * 64 + b) * SECTOR;
                match runs.last_mut() {
                    Some(r) if r.end == start => r.end += SECTOR,
                    _ => runs.push(start..start + SECTOR),
                }
            }
        }
        runs
    }

    /// Byte offset of cylinder / head / sector (sector numbers start at 1), when inside the disk.
    pub fn offset(&self, cyl: usize, head: usize, sector: usize) -> Option<usize> {
        if cyl >= self.cylinders as usize
            || head >= self.heads as usize
            || !(1..=self.sectors as usize).contains(&sector)
        {
            return None;
        }
        Some(((cyl * self.heads as usize + head) * self.sectors as usize + sector - 1) * SECTOR)
    }

    /// Size in sectors.
    pub fn total_sectors(&self) -> u32 {
        (self.data.len() / SECTOR) as u32
    }
}

/// Heads and sectors per track from the end CHS of the first partition of an MBR.
fn partition_geometry(data: &[u8]) -> Option<(u8, u8)> {
    if data[510] != 0x55 || data[511] != 0xAA {
        return None;
    }
    (0..4).find_map(|i| {
        let e = &data[0x1BE + i * 16..0x1BE + (i + 1) * 16];
        let (kind, head, sector) = (e[4], e[5], e[6] & 0x3F);
        (kind != 0 && head < 16 && sector > 0).then_some((head + 1, sector))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_of_new_and_partitioned_disks() {
        let d = HardDisk::new(32).unwrap();
        assert_eq!((d.cylinders, d.heads, d.sectors), (65, 16, 63));
        assert_eq!(d.offset(0, 0, 1), Some(0));
        assert_eq!(d.offset(0, 1, 1), Some(63 * 512));
        assert_eq!(d.offset(65, 0, 1), None);
        assert!(HardDisk::new(505).is_err() && HardDisk::new(usize::MAX).is_err());
        // A partition ending at head 7, sector 17: 8 heads, 17 sectors (an old MFM disk).
        let mut image = vec![0; 20 * 8 * 17 * 512 - 100];
        image[0x1BE + 4] = 0x06;
        image[0x1BE + 5] = 7;
        image[0x1BE + 6] = 17;
        image[510] = 0x55;
        image[511] = 0xAA;
        let d = HardDisk::from_image(image).unwrap();
        assert_eq!((d.cylinders, d.heads, d.sectors), (20, 8, 17));
        assert_eq!(d.data.len(), 20 * 8 * 17 * 512);
    }

    #[test]
    fn written_sectors_are_merged_and_forgotten() {
        let mut d = HardDisk::new(1).unwrap();
        assert!(!d.is_dirty());
        d.mark_dirty(512, 1024); // sectors 1, 2
        d.mark_dirty(1536, 1); // sector 3
        d.mark_dirty(64 * 512 - 1, 2); // sectors 63, 64 (two words of the bitmap)
        assert_eq!(d.take_dirty(), [512..2048, 63 * 512..65 * 512]);
        assert!(!d.is_dirty() && d.take_dirty().is_empty());
    }
}
