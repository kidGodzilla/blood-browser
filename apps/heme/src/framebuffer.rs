use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use memmap2::Mmap;

/// Triple buffering (`slots = 3`, `maxFramesInFlight = 2`) lets Blood rasterize frame N+1
/// into slot B while Metal displays slot A with zero tearing or lockstep round-trip stalls.
pub const DEFAULT_SLOTS: u32 = 3;

pub struct ShmFramebuffer {
    path: PathBuf,
    slots: u32,
    slot_bytes: usize,
    mmap: Mmap,
}

impl ShmFramebuffer {
    pub fn for_viewport(
        tab_id: u64,
        slots: u32,
        width: u32,
        height: u32,
        dpr: f32,
    ) -> Result<Self, String> {
        let pw = ((width.max(1) as f32) * dpr.max(1.0)).ceil() as usize;
        let ph = ((height.max(1) as f32) * dpr.max(1.0)).ceil() as usize;
        let needed = pw.saturating_mul(ph).saturating_mul(4);
        Self::new(tab_id, slots, needed)
    }

    pub fn new(tab_id: u64, slots: u32, slot_bytes: usize) -> Result<Self, String> {
        let slots = slots.clamp(2, 4);
        let slot_bytes = align_slot(slot_bytes);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("heme-fb-{pid}-{tab_id}.rgba"));
        let mmap = create_and_map(&path, slots as usize * slot_bytes)?;
        Ok(Self {
            path,
            slots,
            slot_bytes,
            mmap,
        })
    }

    pub fn path_str(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }

    pub fn slots(&self) -> u32 {
        self.slots
    }

    pub fn slot_bytes(&self) -> usize {
        self.slot_bytes
    }

    pub fn grow(&mut self, required_bytes: usize) -> Result<(), String> {
        let next = align_slot(required_bytes.max(self.slot_bytes + 4 * 1024 * 1024));
        let total = self.slots as usize * next;
        let mmap = create_and_map(&self.path, total)?;
        self.slot_bytes = next;
        self.mmap = mmap;
        Ok(())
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

impl Drop for ShmFramebuffer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn align_slot(bytes: usize) -> usize {
    let min = 512 * 1024;
    let b = bytes.max(min);
    // Round up to 512 KiB boundaries to minimize slack while avoiding per-pixel resize churn.
    let step = 512 * 1024;
    b.div_ceil(step) * step
}

fn create_and_map(path: &Path, total_bytes: usize) -> Result<Mmap, String> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    file.set_len(total_bytes as u64)
        .map_err(|e| format!("set_len {}: {e}", path.display()))?;
    // SAFETY: Backing file is pre-sized to `total_bytes`, owned by this process, and only written
    // in-place into the inactive ring slot by Blood Browser before signaling `Blood.framebufferReady`.
    unsafe { Mmap::map(&file) }.map_err(|e| format!("mmap {}: {e}", path.display()))
}
