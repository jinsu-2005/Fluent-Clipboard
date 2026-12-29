//! ClipVault Slint UI library: compiled components, bounded LRU thumbnail cache, and formatting helpers.

slint::include_modules!();

use clipvault_core::model::ContentCategory;
use slint::{Image, SharedPixelBuffer};
use std::collections::VecDeque;
use std::path::Path;

pub const PAGE_SIZE: usize = 36;
pub const MAX_CACHED_THUMBNAILS: usize = 18;

/// Strictly bounded LRU cache of decoded RGBA thumbnail buffers to prevent unbounded UI memory growth.
pub struct BoundedThumbnailCache {
    capacity: usize,
    entries: VecDeque<(String, Image)>,
}

impl BoundedThumbnailCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: VecDeque::with_capacity(capacity.max(1)),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn insert_decoded(&mut self, key: String, img: Image) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            self.entries.remove(pos);
        } else if self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back((key, img));
    }

    pub fn get_or_load_disk(&mut self, path_str: &str) -> Option<Image> {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == path_str) {
            let entry = self.entries.remove(pos)?;
            let img = entry.1.clone();
            self.entries.push_back(entry);
            return Some(img);
        }

        let decoded = decode_image_file(Path::new(path_str))?;
        self.insert_decoded(path_str.to_string(), decoded.clone());
        Some(decoded)
    }
}

pub fn decode_image_file(path: &Path) -> Option<Image> {
    let rgba = image::open(path).ok()?.to_rgba8();
    let (w, h) = rgba.dimensions();
    let buf = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(rgba.as_raw(), w, h);
    Some(Image::from_rgba8(buf))
}

pub fn format_bytes_human(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

pub fn category_badge(cat: ContentCategory) -> &'static str {
    match cat {
        ContentCategory::Text => "TEXT",
        ContentCategory::Links => "LINK",
        ContentCategory::Image => "IMG",
        ContentCategory::Screenshot => "SNAP",
        ContentCategory::Files => "FILE",
        ContentCategory::Videos => "VIDEO",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_lru_evicts_oldest_beyond_capacity() {
        let mut cache = BoundedThumbnailCache::new(3);
        for i in 0..10 {
            cache.insert_decoded(format!("thumb_{i}.png"), Image::default());
            assert!(cache.len() <= 3, "LRU cache must never exceed capacity 3");
        }
        assert_eq!(cache.len(), 3);
    }
}
