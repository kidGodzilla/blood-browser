use std::fs::OpenOptions;
use std::path::Path;

use memmap2::Mmap;

/// Triple buffering (`slots = 3`, `maxFramesInFlight = 2`) lets Blood rasterize frame N+1
/// into slot B while Metal displays slot A with zero tearing or lockstep round-trip stalls.
pub const DEFAULT_SLOTS: u32 = 3;

/// Read-only memory map of a browser-managed framebuffer shm file returned by
/// `Blood.attachFramebuffer`. Blood's front process owns creation, sizing, and cleanup.
pub struct ShmFramebuffer {
    slots: u32,
    slot_bytes: usize,
    mmap: Mmap,
}

impl ShmFramebuffer {
    /// Compute an aligned slot byte size suitable for the given viewport and DPR.
    pub fn slot_bytes_for_viewport(width: u32, height: u32, dpr: f32) -> usize {
        let pw = ((width.max(1) as f32) * dpr.max(1.0)).ceil() as usize;
        let ph = ((height.max(1) as f32) * dpr.max(1.0)).ceil() as usize;
        align_slot(pw.saturating_mul(ph).saturating_mul(4))
    }

    /// Compute the next aligned slot byte size after an overflow notification.
    pub fn next_slot_bytes(&self, required_bytes: usize) -> usize {
        align_slot(required_bytes.max(self.slot_bytes + 4 * 1024 * 1024))
    }

    /// Map a browser-managed backing file read-only.
    pub fn open_read_only(path: &str, slots: u32, slot_bytes: usize) -> Result<Self, String> {
        let p = Path::new(path);
        let file = OpenOptions::new()
            .read(true)
            .open(p)
            .map_err(|e| format!("open {}: {e}", p.display()))?;
        let expected = (slots.max(1) as usize).saturating_mul(slot_bytes);
        // SAFETY: Backing file was created and pre-sized by Blood's front process, is opened
        // read-only here, and Blood only writes into the inactive ring slot before signaling
        // `Blood.framebufferReady`.
        let mmap = unsafe { Mmap::map(&file) }.map_err(|e| format!("mmap {}: {e}", p.display()))?;
        if mmap.len() < expected {
            return Err(format!(
                "shm {} too small: {} < {}",
                p.display(),
                mmap.len(),
                expected
            ));
        }
        Ok(Self {
            slots,
            slot_bytes,
            mmap,
        })
    }

    pub fn slots(&self) -> u32 {
        self.slots
    }

    /// Borrow the exact premultiplied RGBA8 bytes for direct `wgpu::Queue::write_texture`
    /// upload with zero intermediate heap allocation or CPU copy.
    pub fn frame_slice(
        &self,
        offset: usize,
        byte_len: usize,
        width: usize,
        height: usize,
    ) -> Option<&[u8]> {
        if width == 0 || height == 0 {
            return None;
        }
        let expected = width.checked_mul(height)?.checked_mul(4)?;
        if byte_len < expected {
            return None;
        }
        let end = offset.checked_add(expected)?;
        if end > self.mmap.len() {
            return None;
        }
        Some(&self.mmap[offset..end])
    }
}

pub fn align_slot(bytes: usize) -> usize {
    let min = 512 * 1024;
    let b = bytes.max(min);
    // Round up to 512 KiB boundaries to minimize slack while avoiding per-pixel resize churn.
    let step = 512 * 1024;
    b.div_ceil(step) * step
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn align_slot_rounds_up_to_512kib() {
        assert_eq!(align_slot(0), 512 * 1024);
        assert_eq!(align_slot(512 * 1024), 512 * 1024);
        assert_eq!(align_slot(512 * 1024 + 1), 1024 * 1024);
    }

    #[test]
    fn open_read_only_validates_bounds_and_size() {
        let path = std::env::temp_dir().join(format!("heme-ro-test-{}.rgba", std::process::id()));
        let slot_bytes = 512 * 1024;
        {
            let f = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .expect("create fixture");
            f.set_len((slot_bytes * DEFAULT_SLOTS as usize) as u64)
                .expect("size fixture");
        }
        let shm = ShmFramebuffer::open_read_only(
            path.to_str().expect("utf8 path"),
            DEFAULT_SLOTS,
            slot_bytes,
        )
        .expect("map read-only");
        assert_eq!(shm.slots(), DEFAULT_SLOTS);
        assert_eq!(shm.frame_slice(0, 16, 2, 2).map(<[u8]>::len), Some(16));
        assert_eq!(
            shm.frame_slice(slot_bytes, 16, 2, 2).map(<[u8]>::len),
            Some(16)
        );
        assert!(shm.frame_slice(0, 16, 0, 2).is_none());
        assert!(shm.frame_slice(0, 12, 2, 2).is_none());
        assert!(shm
            .frame_slice(slot_bytes * DEFAULT_SLOTS as usize, 16, 2, 2)
            .is_none());
        drop(shm);
        let _ = fs::remove_file(&path);
    }
}
