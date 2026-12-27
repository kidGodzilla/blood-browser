use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use egui::ColorImage;
use memmap2::Mmap;

pub const DEFAULT_SLOTS: u32 = 2;
/// 16 MiB per slot initially (fits up to ~2048x2048 RGBA8); grows automatically on overflow.
pub const INITIAL_SLOT_BYTES: usize = 16 * 1024 * 1024;

pub struct ShmFramebuffer {
    path: PathBuf,
    slots: u32,
    slot_bytes: usize,
    mmap: Mmap,
}

impl ShmFramebuffer {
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
        let next = align_slot(required_bytes.max(self.slot_bytes * 2));
        let total = self.slots as usize * next;
        let mmap = create_and_map(&self.path, total)?;
        self.slot_bytes = next;
        self.mmap = mmap;
        Ok(())
    }

    pub fn read_color_image(
        &self,
        offset: usize,
        byte_len: usize,
        width: usize,
        height: usize,
    ) -> Option<ColorImage> {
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
        let slice = &self.mmap[offset..end];
        Some(ColorImage::from_rgba_premultiplied([width, height], slice))
    }
}

impl Drop for ShmFramebuffer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn align_slot(bytes: usize) -> usize {
    let min = 256 * 1024;
    let b = bytes.max(min);
    // Round up to 1 MiB boundaries so resizing doesn't churn on every pixel drag.
    let mb = 1024 * 1024;
    b.div_ceil(mb) * mb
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
