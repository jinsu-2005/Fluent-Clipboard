//! Fluent Clipboard Slint UI library: compiled components, bounded LRU thumbnail cache,
//! background-friendly magic-byte image decoding, and clean human formatting helpers.

slint::include_modules!();

pub mod updates;

use fluent_clipboard_core::i18n;
use image::imageops::FilterType;
use slint::{Color, Image, SharedPixelBuffer};
use std::collections::VecDeque;
use std::io::Cursor;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const PAGE_SIZE: usize = 36;
pub const THUMB_MAX_W: u32 = 280;
pub const THUMB_MAX_H: u32 = 180;
pub const MAX_CACHED_THUMBNAILS: usize = 32;
pub const INSPECTOR_IMAGE_MAX_W: u32 = 960;
pub const INSPECTOR_IMAGE_MAX_H: u32 = 640;

/// Raw RGBA pixel buffer decoded off the UI thread (`Send`), converted to `slint::Image` in O(1) on UI thread.
pub struct DecodedRgba {
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl DecodedRgba {
    pub fn into_slint_image(self) -> Image {
        let buf = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
            &self.pixels,
            self.width,
            self.height,
        );
        Image::from_rgba8(buf)
    }
}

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

    pub fn get_cached(&mut self, key: &str) -> Option<Image> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(pos)?;
        let img = entry.1.clone();
        self.entries.push_back(entry);
        Some(img)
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
        if let Some(hit) = self.get_cached(path_str) {
            return Some(hit);
        }
        let decoded = decode_image_file_bounded(Path::new(path_str), THUMB_MAX_W, THUMB_MAX_H)?;
        self.insert_decoded(path_str.to_string(), decoded.clone());
        Some(decoded)
    }
}

fn dynamic_to_bounded_rgba(dyn_img: image::DynamicImage, max_w: u32, max_h: u32) -> DecodedRgba {
    let resized = if dyn_img.width() > max_w || dyn_img.height() > max_h {
        dyn_img.resize(max_w, max_h, FilterType::Triangle)
    } else {
        dyn_img
    };
    let rgba = resized.to_rgba8();
    let (width, height) = rgba.dimensions();
    DecodedRgba {
        pixels: rgba.into_raw(),
        width,
        height,
    }
}

/// Decodes and prescales an image file on a worker thread using magic-byte header detection (handles `.bin` blobs).
pub fn decode_rgba_file_bounded(path: &Path, max_w: u32, max_h: u32) -> Option<DecodedRgba> {
    let reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let decoded = reader.decode().ok()?;
    Some(dynamic_to_bounded_rgba(decoded, max_w, max_h))
}

/// Decodes and prescales raw image bytes (e.g. DPAPI-decrypted PNG blobs) on a worker thread.
pub fn decode_rgba_bytes_bounded(bytes: &[u8], max_w: u32, max_h: u32) -> Option<DecodedRgba> {
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let decoded = reader.decode().ok()?;
    Some(dynamic_to_bounded_rgba(decoded, max_w, max_h))
}

/// Decodes an image file from disk using magic-byte format detection into a `slint::Image`.
pub fn decode_image_file(path: &Path) -> Option<Image> {
    decode_image_file_bounded(path, INSPECTOR_IMAGE_MAX_W, INSPECTOR_IMAGE_MAX_H)
}

/// Decodes an image file using header magic bytes and bounds dimensions to avoid multi-megabyte UI buffers.
pub fn decode_image_file_bounded(path: &Path, max_w: u32, max_h: u32) -> Option<Image> {
    decode_rgba_file_bounded(path, max_w, max_h).map(DecodedRgba::into_slint_image)
}

/// Decodes raw image bytes (e.g. DPAPI-decrypted PNG blobs) with bounded preview dimensions.
pub fn decode_image_bytes_bounded(bytes: &[u8], max_w: u32, max_h: u32) -> Option<Image> {
    decode_rgba_bytes_bounded(bytes, max_w, max_h).map(DecodedRgba::into_slint_image)
}

pub fn parse_hex_color(hex: &str) -> Color {
    let h = hex.trim().trim_start_matches('#');
    if h.len() == 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&h[0..2], 16),
            u8::from_str_radix(&h[2..4], 16),
            u8::from_str_radix(&h[4..6], 16),
        ) {
            return Color::from_rgb_u8(r, g, b);
        }
    }
    Color::from_rgb_u8(0x38, 0xbd, 0xf8)
}

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn format_bytes_clean(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        let kb = bytes as f64 / 1024.0;
        if kb >= 100.0 {
            format!("{kb:.0} KB")
        } else {
            format!("{kb:.1} KB")
        }
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

pub fn format_relative_time(lang: &str, ts_ms: i64, now_ms: i64) -> String {
    i18n::format_relative_time(lang, ts_ms, now_ms)
}

pub fn friendly_source_app(raw: &str) -> String {
    let base = Path::new(raw.trim())
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(raw.trim());
    if base.is_empty() {
        return "Clipboard".to_string();
    }
    match base.to_ascii_lowercase().as_str() {
        "snippingtool.exe" | "screenclippinghost.exe" => "Snipping Tool".to_string(),
        "code.exe" => "VS Code".to_string(),
        "msedge.exe" => "Edge".to_string(),
        "chrome.exe" => "Chrome".to_string(),
        "firefox.exe" => "Firefox".to_string(),
        "explorer.exe" => "File Explorer".to_string(),
        "windowsterminal.exe" => "Terminal".to_string(),
        "notepad.exe" => "Notepad".to_string(),
        _ => base.to_string(),
    }
}

pub fn extract_url_host(url: &str) -> String {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))
        .unwrap_or(url.trim());
    rest.split('/').next().unwrap_or(rest).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgba};

    #[test]
    fn thumbnail_lru_evicts_oldest_beyond_capacity() {
        let mut cache = BoundedThumbnailCache::new(3);
        for i in 0..10 {
            cache.insert_decoded(format!("thumb_{i}.png"), Image::default());
            assert!(cache.len() <= 3, "LRU cache must never exceed capacity 3");
        }
        assert_eq!(cache.len(), 3);
    }

    #[test]
    fn decodes_extensionless_bin_png_blob_and_bounds_4k_preview() {
        let dir = std::env::temp_dir().join("fluent_clipboard_ui_img_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let blob_path = dir.join("abcdef0123456789.bin");

        let img = ImageBuffer::from_fn(1600, 1200, |x, y| {
            Rgba([(x & 0xFF) as u8, (y & 0xFF) as u8, 200, 255])
        });
        let mut raw_png = Cursor::new(Vec::new());
        img.write_to(&mut raw_png, image::ImageFormat::Png).unwrap();
        std::fs::write(&blob_path, raw_png.get_ref()).unwrap();

        let thumb = decode_rgba_file_bounded(&blob_path, THUMB_MAX_W, THUMB_MAX_H)
            .expect("must decode and prescale card thumbnail");
        assert!(thumb.width <= THUMB_MAX_W);
        assert!(thumb.height <= THUMB_MAX_H);

        let decoded = decode_image_file_bounded(&blob_path, 960, 640)
            .expect("must decode PNG stored with .bin extension via magic bytes");
        assert!(decoded.size().width <= 960);
        assert!(decoded.size().height <= 640);

        let from_mem = decode_image_bytes_bounded(raw_png.get_ref(), 480, 320)
            .expect("must decode raw PNG bytes");
        assert!(from_mem.size().width <= 480);
        assert!(from_mem.size().height <= 320);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
