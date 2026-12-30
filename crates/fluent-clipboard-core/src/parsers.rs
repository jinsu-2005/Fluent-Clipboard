//! Memory-safe, strictly bounded parsers and builders for untrusted Win32 clipboard payloads.

use crate::model::{CapturedFileEntry, ContentCategory};
use image::codecs::png::PngEncoder;
use image::imageops::FilterType;
use image::{ColorType, DynamicImage, ImageEncoder, ImageReader, Rgba, RgbaImage};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const MAX_IMAGE_DIM: u32 = 16_384;
const MAX_IMAGE_PIXELS: u64 = 64_000_000;
const THUMB_MAX_W: u32 = 240;
const THUMB_MAX_H: u32 = 160;

#[derive(Debug, Clone)]
pub struct CfHtmlParsed {
    pub fragment: String,
    pub source_url: Option<String>,
    pub full_utf8: String,
}

#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub png_bytes: Vec<u8>,
    pub thumb_png: Vec<u8>,
}

pub fn parse_utf16le_bytes(raw: &[u8], max_bytes: usize) -> Option<String> {
    let capped = &raw[..(raw.len().min(max_bytes) & !1usize)];
    if capped.is_empty() {
        return None;
    }
    let nul_pos = capped
        .as_chunks::<2>()
        .0
        .iter()
        .position(|c| *c == [0, 0])
        .map(|i| i * 2)
        .unwrap_or(capped.len());
    let valid_slice = &capped[..nul_pos];
    if valid_slice.is_empty() {
        return None;
    }
    let iter = valid_slice
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c));
    let mut out = String::with_capacity(valid_slice.len() / 2);
    for ch in char::decode_utf16(iter) {
        out.push(ch.unwrap_or(char::REPLACEMENT_CHARACTER));
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

pub fn parse_ansi_bytes(raw: &[u8], max_bytes: usize) -> Option<String> {
    let capped = &raw[..raw.len().min(max_bytes)];
    let end = capped.iter().position(|&b| b == 0).unwrap_or(capped.len());
    if end == 0 {
        return None;
    }
    let slice = &capped[..end];
    let s = match std::str::from_utf8(slice) {
        Ok(utf8) => utf8.to_string(),
        Err(_) => slice.iter().map(|&b| b as char).collect(),
    };
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

pub fn parse_cf_html(raw: &[u8]) -> Option<CfHtmlParsed> {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    if end == 0 {
        return None;
    }
    let full = String::from_utf8_lossy(&raw[..end]).into_owned();
    let mut start_frag: Option<usize> = None;
    let mut end_frag: Option<usize> = None;
    let mut source_url: Option<String> = None;

    for line in full.lines().take(20) {
        if let Some(v) = line.strip_prefix("StartFragment:") {
            start_frag = v.trim().parse::<usize>().ok();
        } else if let Some(v) = line.strip_prefix("EndFragment:") {
            end_frag = v.trim().parse::<usize>().ok();
        } else if let Some(v) = line.strip_prefix("SourceURL:") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                source_url = Some(trimmed.to_string());
            }
        } else if line.trim_start().starts_with('<') {
            break;
        }
    }

    let bytes = full.as_bytes();
    let fragment = match (start_frag, end_frag) {
        (Some(s), Some(e)) if s < e && e <= bytes.len() => {
            String::from_utf8_lossy(&bytes[s..e]).into_owned()
        }
        _ => full.clone(),
    };

    Some(CfHtmlParsed {
        fragment,
        source_url,
        full_utf8: full,
    })
}

pub fn build_cf_html(fragment: &str, source_url: Option<&str>) -> Vec<u8> {
    let url_line = match source_url {
        Some(u) if !u.trim().is_empty() => format!("SourceURL:{}\r\n", u.trim()),
        _ => String::new(),
    };
    let prefix_html = "<html>\r\n<body>\r\n<!--StartFragment-->";
    let suffix_html = "<!--EndFragment-->\r\n</body>\r\n</html>";

    // Fixed-width 10-digit header makes exact byte-offset calculation deterministic in one pass.
    let dummy_header = format!(
        "Version:0.9\r\nStartHTML:{:010}\r\nEndHTML:{:010}\r\nStartFragment:{:010}\r\nEndFragment:{:010}\r\n{}",
        0, 0, 0, 0, url_line
    );
    let start_html = dummy_header.len();
    let start_fragment = start_html + prefix_html.len();
    let end_fragment = start_fragment + fragment.len();
    let end_html = end_fragment + suffix_html.len();

    let header = format!(
        "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\nStartFragment:{start_fragment:010}\r\nEndFragment:{end_fragment:010}\r\n{url_line}"
    );
    let mut out = Vec::with_capacity(end_html);
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(prefix_html.as_bytes());
    out.extend_from_slice(fragment.as_bytes());
    out.extend_from_slice(suffix_html.as_bytes());
    out
}

pub fn classify_text(text: &str, _source_url: Option<&str>) -> (ContentCategory, String, String) {
    let trimmed = text.trim();
    let is_single_line =
        !trimmed.contains('\n') && !trimmed.contains('\r') && !trimmed.contains(' ');
    let is_url = is_single_line
        && (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
        && trimmed.len() > 10;

    let category = if is_url {
        ContentCategory::Links
    } else {
        ContentCategory::Text
    };

    let first_non_empty = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("(Whitespace)");
    let title: String = first_non_empty.chars().take(180).collect();
    let preview: String = text.chars().take(4096).collect();
    (category, title, preview)
}

fn encode_thumbnail_only(rgba: RgbaImage) -> Result<(u32, u32, Vec<u8>), String> {
    let (width, height) = rgba.dimensions();
    let thumb_rgba = if width > THUMB_MAX_W || height > THUMB_MAX_H {
        DynamicImage::ImageRgba8(rgba)
            .resize(THUMB_MAX_W, THUMB_MAX_H, FilterType::Triangle)
            .to_rgba8()
    } else {
        rgba
    };
    let (tw, th) = thumb_rgba.dimensions();
    let mut thumb_png = Vec::new();
    PngEncoder::new(&mut thumb_png)
        .write_image(thumb_rgba.as_raw(), tw, th, ColorType::Rgba8.into())
        .map_err(|e| format!("Thumbnail PNG encode failed: {e}"))?;
    Ok((width, height, thumb_png))
}

fn encode_rgba_and_thumbnail(rgba: RgbaImage) -> Result<DecodedImage, String> {
    let (width, height) = rgba.dimensions();
    let mut png_bytes = Vec::new();
    PngEncoder::new(&mut png_bytes)
        .write_image(rgba.as_raw(), width, height, ColorType::Rgba8.into())
        .map_err(|e| format!("PNG encode failed: {e}"))?;

    let (_, _, thumb_png) = encode_thumbnail_only(rgba)?;

    Ok(DecodedImage {
        width,
        height,
        png_bytes,
        thumb_png,
    })
}

pub fn decode_png_bytes(raw: &[u8], max_bytes: usize) -> Result<DecodedImage, String> {
    if raw.is_empty() || raw.len() > max_bytes {
        return Err(format!("Invalid PNG size: {} bytes", raw.len()));
    }
    let reader = image::ImageReader::with_format(Cursor::new(raw), image::ImageFormat::Png);
    let (w, h) = reader
        .into_dimensions()
        .map_err(|e| format!("PNG header error: {e}"))?;
    if w == 0
        || h == 0
        || w > MAX_IMAGE_DIM
        || h > MAX_IMAGE_DIM
        || (w as u64) * (h as u64) > MAX_IMAGE_PIXELS
    {
        return Err(format!("PNG dimensions {w}x{h} out of safety bounds"));
    }
    let decoded = image::load_from_memory_with_format(raw, image::ImageFormat::Png)
        .map_err(|e| format!("PNG decode error: {e}"))?
        .to_rgba8();

    let (tw, th) = if w > THUMB_MAX_W || h > THUMB_MAX_H {
        let t = DynamicImage::ImageRgba8(decoded)
            .resize(THUMB_MAX_W, THUMB_MAX_H, FilterType::Triangle)
            .to_rgba8();
        let dims = t.dimensions();
        let mut thumb_png = Vec::new();
        PngEncoder::new(&mut thumb_png)
            .write_image(t.as_raw(), dims.0, dims.1, ColorType::Rgba8.into())
            .map_err(|e| e.to_string())?;
        return Ok(DecodedImage {
            width: w,
            height: h,
            png_bytes: raw.to_vec(),
            thumb_png,
        });
    } else {
        (w, h)
    };

    Ok(DecodedImage {
        width: tw,
        height: th,
        png_bytes: raw.to_vec(),
        thumb_png: raw.to_vec(),
    })
}

fn read_u16_le(b: &[u8], off: usize) -> Result<u16, String> {
    let s = b.get(off..off + 2).ok_or("DIB truncated u16")?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32_le(b: &[u8], off: usize) -> Result<u32, String> {
    let s = b.get(off..off + 4).ok_or("DIB truncated u32")?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_i32_le(b: &[u8], off: usize) -> Result<i32, String> {
    let s = b.get(off..off + 4).ok_or("DIB truncated i32")?;
    Ok(i32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[derive(Debug, Clone, Copy)]
struct ChannelMask {
    mask: u32,
    shift: u32,
    max_val: u64,
}

impl ChannelMask {
    fn from_mask(mask: u32) -> Self {
        if mask == 0 {
            return Self {
                mask: 0,
                shift: 0,
                max_val: 0,
            };
        }
        let shift = mask.trailing_zeros();
        let shifted = mask >> shift;
        let bits = shifted.count_ones();
        // Use u64 to avoid `1u32 << 32` shift overflow when a malformed mask is `0xFFFF_FFFF`.
        let max_val = (1u64 << bits) - 1;
        Self {
            mask,
            shift,
            max_val,
        }
    }

    #[inline]
    fn extract(self, pixel: u32) -> u8 {
        if self.mask == 0 {
            return 255;
        }
        if self.max_val == 0 {
            return 0;
        }
        let raw = ((pixel & self.mask) >> self.shift) as u64;
        // Clamp `raw` to `max_val` in case a malformed DIB specifies non-contiguous bitmask bits.
        let clamped = raw.min(self.max_val);
        ((clamped * 255 + (self.max_val / 2)) / self.max_val) as u8
    }
}

/// Safely decodes `CF_DIB` (`BITMAPINFOHEADER`) and `CF_DIBV5` (`BITMAPV5HEADER`) clipboard buffers.
pub fn decode_dib_bytes(raw: &[u8], max_bytes: usize) -> Result<DecodedImage, String> {
    if raw.len() < 40 || raw.len() > max_bytes {
        return Err(format!("Invalid DIB buffer length: {}", raw.len()));
    }
    let header_size = read_u32_le(raw, 0)? as usize;
    if header_size < 40 || header_size > raw.len() {
        return Err(format!("Invalid DIB header size: {header_size}"));
    }

    let width_i = read_i32_le(raw, 4)?;
    let height_i = read_i32_le(raw, 8)?;
    let bit_count = read_u16_le(raw, 14)?;
    let compression = read_u32_le(raw, 16)?;
    let clr_used = read_u32_le(raw, 32)?;

    if !matches!(bit_count, 1 | 4 | 8 | 16 | 24 | 32) {
        return Err(format!("Unsupported DIB bit depth: {bit_count}"));
    }
    if width_i <= 0 || height_i == 0 || height_i == i32::MIN {
        return Err(format!("Invalid DIB dimensions {width_i}x{height_i}"));
    }
    let width = width_i as u32;
    let top_down = height_i < 0;
    let height = height_i.unsigned_abs();
    if width > MAX_IMAGE_DIM
        || height > MAX_IMAGE_DIM
        || (width as u64) * (height as u64) > MAX_IMAGE_PIXELS
    {
        return Err(format!("DIB dimensions {width}x{height} exceed safety cap"));
    }

    // BI_PNG = 5 embeds a PNG stream directly after header
    if compression == 5 {
        return decode_png_bytes(&raw[header_size..], max_bytes);
    }
    if compression != 0 && compression != 3 && compression != 6 {
        return Err(format!("Unsupported DIB compression: {compression}"));
    }

    let mut r_mask = 0x00FF_0000u32;
    let mut g_mask = 0x0000_FF00u32;
    let mut b_mask = 0x0000_00FFu32;
    let mut a_mask = if bit_count == 32 {
        0xFF00_0000u32
    } else {
        0u32
    };
    let mut pixel_offset = header_size;

    if compression == 3 || compression == 6 {
        // BI_BITFIELDS or BI_ALPHABITFIELDS
        if header_size >= 56 {
            r_mask = read_u32_le(raw, 40)?;
            g_mask = read_u32_le(raw, 44)?;
            b_mask = read_u32_le(raw, 48)?;
            if header_size >= 108 {
                a_mask = read_u32_le(raw, 52)?;
            } else {
                a_mask = 0;
            }
        } else {
            let mask_count = if compression == 6 { 4 } else { 3 };
            if raw.len() < header_size + mask_count * 4 {
                return Err("DIB truncated bitfield masks".to_string());
            }
            r_mask = read_u32_le(raw, header_size)?;
            g_mask = read_u32_le(raw, header_size + 4)?;
            b_mask = read_u32_le(raw, header_size + 8)?;
            a_mask = if mask_count == 4 {
                read_u32_le(raw, header_size + 12)?
            } else {
                0
            };
            pixel_offset += mask_count * 4;
        }
    } else if bit_count == 16 {
        // Default 16-bit BI_RGB is 5-5-5
        r_mask = 0x7C00;
        g_mask = 0x03E0;
        b_mask = 0x001F;
        a_mask = 0;
    }

    let palette_entries = if bit_count <= 8 {
        if clr_used > 0 {
            clr_used as usize
        } else {
            1usize << bit_count
        }
    } else {
        (clr_used as usize) * usize::from(compression == 0)
    };
    let palette_offset = pixel_offset;
    pixel_offset = pixel_offset
        .checked_add(palette_entries.saturating_mul(4))
        .ok_or("DIB palette offset overflow")?;

    let row_bits = (width as usize)
        .checked_mul(bit_count as usize)
        .ok_or("DIB stride overflow")?;
    let stride = row_bits.div_ceil(32) * 4;
    let needed = pixel_offset
        .checked_add(stride.saturating_mul(height as usize))
        .ok_or("DIB size overflow")?;
    if raw.len() < needed {
        return Err(format!(
            "DIB pixel buffer truncated: have {}, need {}",
            raw.len(),
            needed
        ));
    }

    let r_ch = ChannelMask::from_mask(r_mask);
    let g_ch = ChannelMask::from_mask(g_mask);
    let b_ch = ChannelMask::from_mask(b_mask);
    let a_ch = ChannelMask::from_mask(a_mask);

    let mut rgba = RgbaImage::new(width, height);
    let mut any_nonzero_alpha = false;

    for y in 0..height {
        let src_row_idx = if top_down { y } else { height - 1 - y } as usize;
        let row =
            &raw[pixel_offset + src_row_idx * stride..pixel_offset + (src_row_idx + 1) * stride];

        for x in 0..width {
            let xi = x as usize;
            let pix = match bit_count {
                32 => {
                    let o = xi * 4;
                    let val = u32::from_le_bytes([row[o], row[o + 1], row[o + 2], row[o + 3]]);
                    if compression == 0 {
                        let b = row[o];
                        let g = row[o + 1];
                        let r = row[o + 2];
                        let a = row[o + 3];
                        if a != 0 {
                            any_nonzero_alpha = true;
                        }
                        Rgba([r, g, b, a])
                    } else {
                        let r = r_ch.extract(val);
                        let g = g_ch.extract(val);
                        let b = b_ch.extract(val);
                        let a = if a_mask != 0 {
                            let av = a_ch.extract(val);
                            if av != 0 {
                                any_nonzero_alpha = true;
                            }
                            av
                        } else {
                            any_nonzero_alpha = true;
                            255
                        };
                        Rgba([r, g, b, a])
                    }
                }
                24 => {
                    any_nonzero_alpha = true;
                    let o = xi * 3;
                    Rgba([row[o + 2], row[o + 1], row[o], 255])
                }
                16 => {
                    any_nonzero_alpha = true;
                    let o = xi * 2;
                    let val = u16::from_le_bytes([row[o], row[o + 1]]) as u32;
                    Rgba([r_ch.extract(val), g_ch.extract(val), b_ch.extract(val), 255])
                }
                8 | 4 | 1 => {
                    any_nonzero_alpha = true;
                    let idx = match bit_count {
                        8 => row[xi] as usize,
                        4 => {
                            let byte = row[xi / 2];
                            (if xi.is_multiple_of(2) {
                                byte >> 4
                            } else {
                                byte & 0x0F
                            }) as usize
                        }
                        _ => ((row[xi / 8] >> (7 - (xi % 8))) & 1) as usize,
                    };
                    if idx < palette_entries {
                        let po = palette_offset + idx * 4;
                        Rgba([raw[po + 2], raw[po + 1], raw[po], 255])
                    } else {
                        Rgba([0, 0, 0, 255])
                    }
                }
                other => return Err(format!("Unsupported DIB bit depth: {other}")),
            };
            rgba.put_pixel(x, y, pix);
        }
    }

    // Classic Win32 GDI 32-bit DIBs leave all alpha bytes as 0x00; normalize to opaque!
    if bit_count == 32 && !any_nonzero_alpha {
        for p in rgba.pixels_mut() {
            p.0[3] = 255;
        }
    }

    encode_rgba_and_thumbnail(rgba)
}

/// Encodes lossless PNG bytes back into a standard 32-bit bottom-up BGRA `CF_DIB` buffer for universal Win32 paste.
pub fn encode_png_to_cf_dib(png_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let rgba = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)
        .map_err(|e| format!("PNG load for DIB failed: {e}"))?
        .to_rgba8();
    let (w, h) = rgba.dimensions();
    let img_bytes = (w as usize)
        .checked_mul(h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or("DIB output overflow")?;

    let mut out = Vec::with_capacity(40 + img_bytes);
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(w as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&(h as i32).to_le_bytes()); // biHeight (bottom-up)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(img_bytes as u32).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&[0u8; 16]); // remaining fields

    for y in (0..h).rev() {
        for x in 0..w {
            let [r, g, b, a] = rgba.get_pixel(x, y).0;
            out.extend_from_slice(&[b, g, r, a]);
        }
    }
    Ok(out)
}

/// Parses a `CF_HDROP` (`DROPFILES` header + double-NUL list) safely from raw bytes.
pub fn parse_cf_hdrop(raw: &[u8], max_files: usize) -> Result<Vec<PathBuf>, String> {
    if raw.len() < 20 {
        return Err("CF_HDROP buffer smaller than DROPFILES header".to_string());
    }
    let p_files = read_u32_le(raw, 0)? as usize;
    let f_wide = read_i32_le(raw, 16)? != 0;
    if p_files < 20 || p_files >= raw.len() {
        return Err(format!("Invalid DROPFILES.pFiles offset: {p_files}"));
    }

    let body = &raw[p_files..];
    let mut paths = Vec::new();

    if f_wide {
        let mut cur = Vec::new();
        for &chunk in body.as_chunks::<2>().0 {
            let u = u16::from_le_bytes(chunk);
            if u == 0 {
                if cur.is_empty() {
                    break; // Double NUL
                }
                let s = String::from_utf16_lossy(&cur);
                paths.push(PathBuf::from(s));
                cur.clear();
                if paths.len() >= max_files {
                    break;
                }
            } else {
                cur.push(u);
            }
        }
    } else {
        let mut cur = Vec::new();
        for &b in body {
            if b == 0 {
                if cur.is_empty() {
                    break;
                }
                let s = String::from_utf8_lossy(&cur).into_owned();
                paths.push(PathBuf::from(s));
                cur.clear();
                if paths.len() >= max_files {
                    break;
                }
            } else {
                cur.push(b);
            }
        }
    }

    if paths.is_empty() {
        return Err("CF_HDROP contained zero file paths".to_string());
    }
    Ok(paths)
}

/// Builds a spec-compliant wide UTF-16LE `DROPFILES` buffer for `CF_HDROP` clipboard restoration.
pub fn build_cf_hdrop(paths: &[PathBuf]) -> Vec<u8> {
    let mut out = Vec::with_capacity(24 + paths.len() * 64);
    out.extend_from_slice(&20u32.to_le_bytes()); // pFiles = 20
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    out.extend_from_slice(&0i32.to_le_bytes()); // fNC = FALSE
    out.extend_from_slice(&1i32.to_le_bytes()); // fWide = TRUE

    for p in paths {
        for u in p.as_os_str().to_string_lossy().encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes()); // Terminating double-NUL
    out
}

pub const IMAGE_FILE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "jpe", "jfif", "webp", "gif", "bmp", "dib", "ico", "cur", "tif", "tiff",
    "avif", "heic", "heif", "hif", "jxl", "tga", "svg", "svgz",
];

pub fn is_video_extension(ext: &str) -> bool {
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" | "m4v" | "flv" | "mpg" | "mpeg" | "ts"
    )
}

pub fn is_image_extension(ext: &str) -> bool {
    let lower = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    IMAGE_FILE_EXTENSIONS.contains(&lower.as_str())
}

/// Identifies common raster/vector/container image formats from leading file header bytes.
pub fn sniff_image_magic(header: &[u8]) -> Option<&'static str> {
    if header.len() >= 8 && &header[..8] == b"\x89PNG\r\n\x1a\n" {
        return Some("png");
    }
    if header.len() >= 3 && header[0] == 0xFF && header[1] == 0xD8 && header[2] == 0xFF {
        return Some("jpeg");
    }
    if header.len() >= 6 && (&header[..6] == b"GIF87a" || &header[..6] == b"GIF89a") {
        return Some("gif");
    }
    if header.len() >= 12 && &header[..4] == b"RIFF" && &header[8..12] == b"WEBP" {
        return Some("webp");
    }
    if header.len() >= 14 && &header[..2] == b"BM" {
        return Some("bmp");
    }
    if header.len() >= 4 && (&header[..4] == b"II*\0" || &header[..4] == b"MM\0*") {
        return Some("tiff");
    }
    if header.len() >= 6 && (&header[..4] == b"\0\0\x01\0" || &header[..4] == b"\0\0\x02\0") {
        let count = u16::from_le_bytes([header[4], header[5]]);
        if count > 0 {
            return Some("ico");
        }
    }
    if header.len() >= 12 && &header[4..8] == b"ftyp" {
        let brand = &header[8..12];
        if matches!(
            brand,
            b"avif" | b"avis" | b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1"
        ) {
            return Some("heif");
        }
    }
    if (header.len() >= 2 && header[0] == 0xFF && header[1] == 0x0A)
        || (header.len() >= 12 && &header[..12] == b"\0\0\0\x0CJXL \x0D\x0A\x87\x0A")
    {
        return Some("jxl");
    }
    if let Ok(text) = std::str::from_utf8(header) {
        let trimmed = text.trim_start_matches(['\u{feff}', ' ', '\t', '\r', '\n']);
        if trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && trimmed.contains("<svg"))
        {
            return Some("svg");
        }
    }
    None
}

fn read_header_prefix(path: &Path) -> Option<Vec<u8>> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 512];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    Some(buf)
}

pub fn is_image_file(path: &Path, extension: &str, is_dir: bool, exists: bool) -> bool {
    if is_dir {
        return false;
    }
    if is_image_extension(extension) {
        return true;
    }
    if exists {
        if let Some(hdr) = read_header_prefix(path) {
            return sniff_image_magic(&hdr).is_some();
        }
    }
    false
}

fn sniff_dimensions_fallback(header: &[u8]) -> (u32, u32) {
    if header.len() >= 10 && (&header[..6] == b"GIF87a" || &header[..6] == b"GIF89a") {
        let w = u16::from_le_bytes([header[6], header[7]]) as u32;
        let h = u16::from_le_bytes([header[8], header[9]]) as u32;
        return (w, h);
    }
    if header.len() >= 30 && &header[..4] == b"RIFF" && &header[8..12] == b"WEBP" {
        match &header[12..16] {
            b"VP8X" if header.len() >= 30 => {
                let w = 1 + u32::from_le_bytes([header[24], header[25], header[26], 0]);
                let h = 1 + u32::from_le_bytes([header[27], header[28], header[29], 0]);
                return (w, h);
            }
            b"VP8L" if header.len() >= 25 => {
                let b0 = header[21] as u32;
                let b1 = header[22] as u32;
                let b2 = header[23] as u32;
                let b3 = header[24] as u32;
                let bits = b0 | (b1 << 8) | (b2 << 16) | (b3 << 24);
                let w = (bits & 0x3FFF) + 1;
                let h = ((bits >> 14) & 0x3FFF) + 1;
                return (w, h);
            }
            b"VP8 " if header.len() >= 30 && &header[23..26] == b"\x9d\x01\x2a" => {
                let w = (u16::from_le_bytes([header[26], header[27]]) & 0x3FFF) as u32;
                let h = (u16::from_le_bytes([header[28], header[29]]) & 0x3FFF) as u32;
                return (w, h);
            }
            _ => {}
        }
    }
    (0, 0)
}

/// Extracts bounded `(width, height, thumb_png)` for a copied local image file without retaining full-res pixels.
pub fn extract_image_file_preview(path: &Path, max_bytes: usize) -> Option<(u32, u32, Vec<u8>)> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.is_dir() || meta.len() == 0 || meta.len() > max_bytes as u64 {
        return None;
    }

    if let Ok(dim_reader) = ImageReader::open(path).and_then(|r| r.with_guessed_format()) {
        if let Ok((w, h)) = dim_reader.into_dimensions() {
            if w > 0
                && h > 0
                && w <= MAX_IMAGE_DIM
                && h <= MAX_IMAGE_DIM
                && (w as u64) * (h as u64) <= MAX_IMAGE_PIXELS
            {
                if let Ok(dec_reader) =
                    ImageReader::open(path).and_then(|r| r.with_guessed_format())
                {
                    if let Ok(dyn_img) = dec_reader.decode() {
                        if let Ok(preview) = encode_thumbnail_only(dyn_img.to_rgba8()) {
                            return Some(preview);
                        }
                    }
                }
            }
        }
    }

    // Fallback to Windows Shell (WebP, GIF, HEIC, AVIF, SVG, TIFF, RAW) + lightweight header dimensions
    let (w, h) = read_header_prefix(path)
        .map(|hdr| sniff_dimensions_fallback(&hdr))
        .unwrap_or((0, 0));
    crate::shell_thumb::extract_shell_thumbnail_png(path, THUMB_MAX_W as i32, THUMB_MAX_H as i32)
        .ok()
        .map(|thumb| (w, h, thumb))
}

pub fn inspect_file_entries(paths: &[PathBuf]) -> (ContentCategory, Vec<CapturedFileEntry>) {
    let mut entries = Vec::with_capacity(paths.len());
    let mut all_videos = !paths.is_empty();
    let mut all_images = !paths.is_empty();

    for p in paths {
        let orig = p.to_string_lossy().into_owned();
        let file_name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&orig)
            .to_string();
        let extension = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        let (exists, is_dir, file_size, modified_at_ms) = match std::fs::metadata(p) {
            Ok(m) => {
                let mtime = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                (
                    true,
                    m.is_dir(),
                    if m.is_dir() { 0 } else { m.len() },
                    mtime,
                )
            }
            Err(_) => (false, false, 0, 0),
        };

        let is_video = !is_dir && is_video_extension(&extension);
        if !is_video {
            all_videos = false;
        }
        let is_img = !is_video && is_image_file(p, &extension, is_dir, exists);
        if !is_img {
            all_images = false;
        }

        entries.push(CapturedFileEntry {
            original_path: orig,
            file_name,
            extension,
            is_dir,
            is_video,
            file_size,
            modified_at_ms,
            exists,
            staged_snapshot_path: None,
        });
    }

    let cat = if all_videos {
        ContentCategory::Videos
    } else if all_images {
        ContentCategory::Image
    } else {
        ContentCategory::Files
    };
    (cat, entries)
}

fn is_windows_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Sanitizes an untrusted virtual filename (`FILEDESCRIPTORW::cFileName`) against path traversal,
/// reserved Windows DOS device names, and invalid Win32 characters.
pub fn sanitize_virtual_filename(raw_name: &str, fallback_index: usize) -> String {
    let normalized = raw_name.replace('/', "\\");
    let leaf = normalized
        .rsplit('\\')
        .find(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .unwrap_or("");

    let cleaned: String = leaf
        .chars()
        .filter(|&c| {
            !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        })
        .take(180)
        .collect();

    let trimmed = cleaned.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        format!("virtual_file_{fallback_index}.bin")
    } else if is_windows_reserved_device_name(trimmed) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16le_parser_handles_nul_termination_and_odd_trailing_byte() {
        let s = "Hello தமிழ் हिन्दी 🚀";
        let mut bytes: Vec<u8> = s
            .encode_utf16()
            .chain(std::iter::once(0u16))
            .chain("ignored_garbage".encode_utf16())
            .flat_map(|u| u.to_le_bytes())
            .collect();
        bytes.push(0xFF);
        let parsed = parse_utf16le_bytes(&bytes, 1024).expect("should parse utf16");
        assert_eq!(parsed, s);
    }

    #[test]
    fn cf_html_roundtrips_with_exact_byte_offsets_and_source_url() {
        let html = "<b>Fluent Clipboard</b> <span>தமிழ்</span>";
        let url = "https://learn.microsoft.com/en-us/windows/win32/dataxchg/html-clipboard-format";
        let payload = build_cf_html(html, Some(url));
        let parsed = parse_cf_html(&payload).expect("should parse built CF_HTML");
        assert_eq!(parsed.source_url.as_deref(), Some(url));
        assert_eq!(parsed.fragment, html);
    }

    #[test]
    fn classifies_urls_separately_from_multiline_text() {
        let (cat1, title1, _) = classify_text("https://rust-lang.org/learn", None);
        assert_eq!(cat1, ContentCategory::Links);
        assert_eq!(title1, "https://rust-lang.org/learn");

        let (cat2, title2, _) = classify_text("https://a.com\nhttps://b.com", None);
        assert_eq!(cat2, ContentCategory::Text);
        assert_eq!(title2, "https://a.com");
    }

    #[test]
    fn dib_decoder_handles_32bit_zero_alpha_gdi_and_rejects_oversized_headers() {
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&4i32.to_le_bytes());
        dib.extend_from_slice(&4i32.to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        dib.extend_from_slice(&(64u32).to_le_bytes());
        dib.extend_from_slice(&[0u8; 16]);
        for _ in 0..16 {
            dib.extend_from_slice(&[0x40, 0x80, 0xFF, 0x00]);
        }
        let decoded = decode_dib_bytes(&dib, 1024 * 1024).expect("should decode 32-bit DIB");
        assert_eq!(decoded.width, 4);
        assert_eq!(decoded.height, 4);
        let check_img = image::load_from_memory(&decoded.png_bytes)
            .unwrap()
            .to_rgba8();
        assert_eq!(check_img.get_pixel(0, 0).0, [0xFF, 0x80, 0x40, 0xFF]);

        let rebuilt_dib = encode_png_to_cf_dib(&decoded.png_bytes).expect("encode to DIB");
        let redecoded = decode_dib_bytes(&rebuilt_dib, 1024 * 1024).expect("redecode DIB");
        assert_eq!(redecoded.width, 4);
        assert_eq!(redecoded.height, 4);

        let mut bad = dib.clone();
        bad[4..8].copy_from_slice(&50_000i32.to_le_bytes());
        bad[8..12].copy_from_slice(&50_000i32.to_le_bytes());
        assert!(decode_dib_bytes(&bad, 64 * 1024 * 1024).is_err());
    }

    #[test]
    fn hdrop_roundtrips_multiple_files_folders_and_videos() {
        let dir = std::env::temp_dir().join("fluent_clipboard_test_hdrop_unit");
        let _ = std::fs::remove_dir_all(&dir);
        let sub = dir.join("SubFolder");
        std::fs::create_dir_all(&sub).unwrap();
        let txt = dir.join("notes.txt");
        let vid = dir.join("demo_clip.mp4");
        std::fs::write(&txt, b"hello").unwrap();
        std::fs::write(&vid, b"fake_mp4_header_only").unwrap();

        let paths = vec![txt.clone(), vid.clone(), sub.clone()];
        let raw_hdrop = build_cf_hdrop(&paths);
        let parsed = parse_cf_hdrop(&raw_hdrop, 100).expect("should parse DROPFILES");
        assert_eq!(parsed, paths);

        let (cat, entries) = inspect_file_entries(&parsed);
        assert_eq!(entries.len(), 3);
        assert!(entries[0].exists && !entries[0].is_dir && !entries[0].is_video);
        assert!(entries[1].exists && entries[1].is_video);
        assert!(entries[2].exists && entries[2].is_dir);
        assert_eq!(cat, ContentCategory::Files);
        let (vid_cat, _) = inspect_file_entries(&[vid]);
        assert_eq!(vid_cat, ContentCategory::Videos);

        assert_eq!(
            sanitize_virtual_filename(r"..\..\Windows\System32\evil:stream.exe", 0),
            "evilstream.exe"
        );
        assert_eq!(sanitize_virtual_filename("CON.txt", 0), "_CON.txt");
        assert_eq!(sanitize_virtual_filename("nul", 1), "_nul");
        assert_eq!(sanitize_virtual_filename(r"..\..\COM1.pdf", 2), "_COM1.pdf");
        assert_eq!(sanitize_virtual_filename("LPT9.bin", 3), "_LPT9.bin");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dib_decoder_handles_full_32bit_and_non_contiguous_bitfield_masks_without_panic() {
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
        dib.extend_from_slice(&2i32.to_le_bytes()); // biWidth
        dib.extend_from_slice(&2i32.to_le_bytes()); // biHeight
        dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
        dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
        dib.extend_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
        dib.extend_from_slice(&16u32.to_le_bytes()); // biSizeImage
        dib.extend_from_slice(&[0u8; 16]);
        // Malicious masks: full 32-bit 0xFFFF_FFFF (previously panicked with 1u32 << 32) and non-contiguous 0xA5A5_0000
        dib.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        dib.extend_from_slice(&0xA5A5_0000u32.to_le_bytes());
        dib.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
        for _ in 0..4 {
            dib.extend_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        }
        let decoded =
            decode_dib_bytes(&dib, 1024 * 1024).expect("32-bit bitfield masks must not panic");
        assert_eq!(decoded.width, 2);
        assert_eq!(decoded.height, 2);

        // Unsupported bit depth must fail immediately before pixel allocation
        let mut bad_bpp = dib.clone();
        bad_bpp[14..16].copy_from_slice(&17u16.to_le_bytes());
        assert!(decode_dib_bytes(&bad_bpp, 1024 * 1024).is_err());
    }

    #[test]
    fn hdrop_classifies_single_and_multi_image_files_separately_from_mixed_files() {
        let dir = std::env::temp_dir().join("fluent_clipboard_test_hdrop_images");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let png_path = dir.join("photo.png");
        let img = image::RgbaImage::from_pixel(12, 8, image::Rgba([10, 140, 240, 255]));
        img.save(&png_path).unwrap();

        let webp_path = dir.join("banner.webp");
        std::fs::write(&webp_path, b"RIFF\x24\x00\x00\x00WEBPVP8 ").unwrap();

        // Extensionless file containing real PNG magic bytes must also be recognized as an image
        let no_ext_png = dir.join("unnamed_capture");
        std::fs::copy(&png_path, &no_ext_png).unwrap();

        let txt_path = dir.join("notes.txt");
        std::fs::write(&txt_path, b"plain text").unwrap();

        let (single_cat, single_entries) = inspect_file_entries(std::slice::from_ref(&png_path));
        assert_eq!(single_cat, ContentCategory::Image);
        assert_eq!(single_entries.len(), 1);
        assert!(!single_entries[0].is_video);

        let (multi_cat, _) =
            inspect_file_entries(&[png_path.clone(), webp_path.clone(), no_ext_png.clone()]);
        assert_eq!(multi_cat, ContentCategory::Image);

        // Mixed image + non-image stays Files
        let (mixed_cat, _) = inspect_file_entries(&[png_path, txt_path]);
        assert_eq!(mixed_cat, ContentCategory::Files);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
