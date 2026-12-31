//! Event-driven Win32 clipboard reader with bounded OpenClipboard backoff,
//! delayed-rendering safety, OS privacy exclusion compliance, and logical multi-format capture.

use crate::model::{
    CaptureOutcome, CapturedClip, CapturedRepresentation, ContentCategory, FormatKind,
    PrivacyConfig,
};
use crate::parsers::{
    classify_text, decode_dib_bytes, decode_png_bytes, extract_image_file_preview,
    inspect_file_entries, parse_ansi_bytes, parse_cf_hdrop, parse_cf_html, parse_utf16le_bytes,
    DecodedImage,
};
use crate::privacy::{detect_sensitive_text, is_app_excluded};
use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardFormatNameW,
    GetClipboardOwner, GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

pub const CF_TEXT_ID: u32 = 1;
pub const CF_BITMAP_ID: u32 = 2;
pub const CF_OEMTEXT_ID: u32 = 7;
pub const CF_DIB_ID: u32 = 8;
pub const CF_UNICODETEXT_ID: u32 = 13;
pub const CF_HDROP_ID: u32 = 15;
pub const CF_DIBV5_ID: u32 = 17;

const BACKOFF_MS: [u64; 5] = [4, 12, 28, 60, 120];

#[derive(Debug, Clone, Copy)]
pub struct RegisteredFormats {
    pub exclude_monitor: u32,
    pub can_include_history: u32,
    pub can_upload_cloud: u32,
    pub viewer_ignore: u32,
    pub html_format: u32,
    pub rtf_format: u32,
    pub png: u32,
    pub image_png: u32,
    pub file_group_desc_w: u32,
    pub file_group_desc_a: u32,
    pub file_contents: u32,
}

fn reg_fmt(name: &str) -> u32 {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: Null-terminated UTF-16 string passed to Win32 RegisterClipboardFormatW.
    unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) }
}

pub fn registered_formats() -> &'static RegisteredFormats {
    static CACHE: OnceLock<RegisteredFormats> = OnceLock::new();
    CACHE.get_or_init(|| RegisteredFormats {
        exclude_monitor: reg_fmt("ExcludeClipboardContentFromMonitorProcessing"),
        can_include_history: reg_fmt("CanIncludeInClipboardHistory"),
        can_upload_cloud: reg_fmt("CanUploadToCloudClipboard"),
        viewer_ignore: reg_fmt("Clipboard Viewer Ignore"),
        html_format: reg_fmt("HTML Format"),
        rtf_format: reg_fmt("Rich Text Format"),
        png: reg_fmt("PNG"),
        image_png: reg_fmt("image/png"),
        file_group_desc_w: reg_fmt("FileGroupDescriptorW"),
        file_group_desc_a: reg_fmt("FileGroupDescriptor"),
        file_contents: reg_fmt("FileContents"),
    })
}

/// RAII guard ensuring `CloseClipboard()` runs on every exit path before disk/DB work.
pub struct ClipboardGuard;

impl ClipboardGuard {
    pub fn open_with_backoff(hwnd: Option<HWND>) -> Result<Self, (u32, String)> {
        let mut last_err = String::new();
        for (idx, &wait_ms) in BACKOFF_MS.iter().enumerate() {
            // SAFETY: OpenClipboard acquires window-station clipboard lock for the current thread.
            let res = unsafe { OpenClipboard(hwnd) };
            match res {
                Ok(()) => return Ok(Self),
                Err(e) => {
                    last_err = e.to_string();
                    if idx + 1 < BACKOFF_MS.len() {
                        std::thread::sleep(Duration::from_millis(wait_ms));
                    }
                }
            }
        }
        Err((BACKOFF_MS.len() as u32, last_err))
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: Paired 1:1 with successful OpenClipboard in `open_with_backoff`.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

#[derive(Debug, Default)]
pub struct CaptureTracker {
    pub last_captured_seq: u32,
    pub self_restored_seq: u32,
    pub sequence_gaps: u64,
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Best-effort lookup of the process executable that currently owns the clipboard.
pub fn query_clipboard_owner_exe() -> String {
    // SAFETY: Queries HWND owner -> PID -> limited process image path; handles closed immediately.
    unsafe {
        let Ok(owner) = GetClipboardOwner() else {
            return String::new();
        };
        if owner.is_invalid() || owner.0.is_null() {
            return String::new();
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(owner, Some(&mut pid));
        if pid == 0 {
            return String::new();
        }
        let Ok(proc_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(proc_handle);
        if !ok || len == 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

fn format_display_name(cf: u32) -> String {
    match cf {
        CF_TEXT_ID => "CF_TEXT".into(),
        CF_BITMAP_ID => "CF_BITMAP".into(),
        CF_OEMTEXT_ID => "CF_OEMTEXT".into(),
        CF_DIB_ID => "CF_DIB".into(),
        CF_UNICODETEXT_ID => "CF_UNICODETEXT".into(),
        CF_HDROP_ID => "CF_HDROP".into(),
        CF_DIBV5_ID => "CF_DIBV5".into(),
        other => {
            let mut buf = [0u16; 128];
            // SAFETY: Reads registered format name into stack buffer.
            let n = unsafe { GetClipboardFormatNameW(other, &mut buf) };
            if n > 0 {
                String::from_utf16_lossy(&buf[..n as usize])
            } else {
                format!("CF_{other:#06x}")
            }
        }
    }
}

/// Copies up to `max_bytes` from a clipboard-owned `HGLOBAL` format without freeing the clipboard handle.
fn copy_clipboard_hglobal(cf: u32, max_bytes: usize) -> Option<Vec<u8>> {
    // SAFETY: Caller holds ClipboardGuard (OpenClipboard). Returned handle belongs to OS clipboard.
    unsafe {
        let handle = GetClipboardData(cf).ok()?;
        if handle.is_invalid() || handle.0.is_null() {
            return None;
        }
        let hglobal = HGLOBAL(handle.0);
        let size = GlobalSize(hglobal);
        if size == 0 {
            return Some(Vec::new());
        }
        let copy_len = size.min(max_bytes);
        let ptr = GlobalLock(hglobal);
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), copy_len).to_vec();
        let _ = GlobalUnlock(hglobal);
        Some(bytes)
    }
}

/// Streams `CF_UNICODETEXT` directly from the locked clipboard `HGLOBAL` into UTF-8 `String`
/// without allocating an intermediate multi-megabyte raw UTF-16 `Vec<u8>`.
fn read_clipboard_utf16_direct(cf: u32, max_bytes: usize) -> Option<String> {
    // SAFETY: Caller holds ClipboardGuard (OpenClipboard). Returned handle belongs to OS clipboard.
    unsafe {
        let handle = GetClipboardData(cf).ok()?;
        if handle.is_invalid() || handle.0.is_null() {
            return None;
        }
        let hglobal = HGLOBAL(handle.0);
        let size = GlobalSize(hglobal);
        if size < 2 {
            return None;
        }
        let slice_len = size.min(max_bytes);
        let ptr = GlobalLock(hglobal);
        if ptr.is_null() {
            return None;
        }
        let slice = std::slice::from_raw_parts(ptr.cast::<u8>(), slice_len);
        let decoded = parse_utf16le_bytes(slice, max_bytes);
        let _ = GlobalUnlock(hglobal);
        decoded
    }
}

fn read_clipboard_dword(cf: u32) -> Option<u32> {
    let bytes = copy_clipboard_hglobal(cf, 16)?;
    if bytes.len() >= 4 {
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    } else if bytes.len() == 1 {
        Some(bytes[0] as u32)
    } else {
        None
    }
}

/// Fallback extractor for `CF_BITMAP` when neither `PNG`, `CF_DIBV5`, nor `CF_DIB` yielded pixels.
fn decode_cf_bitmap_fallback(max_bytes: usize) -> Result<DecodedImage, String> {
    // SAFETY: Caller holds ClipboardGuard; clipboard HBITMAP is NOT deleted, only temporary compatible DC is deleted.
    unsafe {
        let handle = GetClipboardData(CF_BITMAP_ID).map_err(|e| e.to_string())?;
        if handle.is_invalid() || handle.0.is_null() {
            return Err("Null CF_BITMAP handle".into());
        }
        let hbmp = HBITMAP(handle.0);
        let mut bm = BITMAP::default();
        let got = GetObjectW(
            hbmp.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some((&mut bm as *mut BITMAP).cast()),
        );
        if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
            return Err("GetObjectW(CF_BITMAP) failed".into());
        }
        let w = bm.bmWidth as usize;
        let h = bm.bmHeight as usize;
        let pixel_bytes = w
            .checked_mul(h)
            .and_then(|p| p.checked_mul(4))
            .ok_or("CF_BITMAP size overflow")?;
        if 40 + pixel_bytes > max_bytes {
            return Err("CF_BITMAP exceeds max_image_bytes".into());
        }

        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return Err("CreateCompatibleDC failed".into());
        }

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bm.bmWidth,
                biHeight: bm.bmHeight,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: pixel_bytes as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut dib_buf = vec![0u8; 40 + pixel_bytes];
        let hdr_bytes: &[u8] = std::slice::from_raw_parts(
            (&bmi.bmiHeader as *const BITMAPINFOHEADER).cast::<u8>(),
            40,
        );
        dib_buf[..40].copy_from_slice(hdr_bytes);

        let lines = GetDIBits(
            hdc,
            hbmp,
            0,
            bm.bmHeight as u32,
            Some(dib_buf[40..].as_mut_ptr().cast()),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(hdc);
        if lines == 0 {
            return Err("GetDIBits failed".into());
        }
        decode_dib_bytes(&dib_buf, max_bytes)
    }
}

fn is_screenshot_source(source_app: &str, has_html_or_url: bool) -> bool {
    let base = Path::new(source_app)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(source_app)
        .to_ascii_lowercase();
    if matches!(
        base.as_str(),
        "screenclippinghost.exe"
            | "snippingtool.exe"
            | "sharex.exe"
            | "lightshot.exe"
            | "flameshot.exe"
            | "greenshot.exe"
            | "picpick.exe"
    ) {
        return true;
    }
    // PrintScreen / Win+Shift+S frequently sets NULL owner or explorer.exe with no HTML/URL companion
    !has_html_or_url && (base.is_empty() || base == "explorer.exe")
}

/// Captures the current Windows clipboard state into an application-owned logical `CapturedClip`.
pub fn capture_from_system_clipboard(
    hwnd: Option<HWND>,
    tracker: &mut CaptureTracker,
    policy: &PrivacyConfig,
) -> CaptureOutcome {
    if !policy.monitoring_enabled {
        return CaptureOutcome::ConsentRequired;
    }
    if policy.paused {
        return CaptureOutcome::Paused;
    }

    // Lock-free sequence pre-check before touching OpenClipboard
    let seq_pre = unsafe { GetClipboardSequenceNumber() };
    if seq_pre != 0 {
        if seq_pre == tracker.self_restored_seq {
            return CaptureOutcome::SelfRestoredSequence(seq_pre);
        }
        if seq_pre == tracker.last_captured_seq {
            return CaptureOutcome::DuplicateSequence(seq_pre);
        }
    }

    let source_app_full = query_clipboard_owner_exe();
    if policy.respect_os_exclude_signals && is_app_excluded(&source_app_full, &policy.excluded_apps)
    {
        tracker.last_captured_seq = seq_pre;
        return CaptureOutcome::ExcludedByApp(source_app_full);
    }
    let source_app_display = Path::new(&source_app_full)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&source_app_full)
        .to_string();

    let guard = match ClipboardGuard::open_with_backoff(hwnd) {
        Ok(g) => g,
        Err((attempts, last_error)) => {
            return CaptureOutcome::ContentionFailed {
                attempts,
                last_error,
            };
        }
    };

    let seq = unsafe { GetClipboardSequenceNumber() };
    if seq != 0 {
        if seq == tracker.self_restored_seq {
            return CaptureOutcome::SelfRestoredSequence(seq);
        }
        if seq == tracker.last_captured_seq {
            return CaptureOutcome::DuplicateSequence(seq);
        }
        if tracker.last_captured_seq != 0 {
            let delta = seq.wrapping_sub(tracker.last_captured_seq);
            if delta > 1 && delta < 0x8000_0000 {
                tracker.sequence_gaps += (delta - 1) as u64;
            }
        }
    }

    // Enumerate advertised format IDs WITHOUT calling GetClipboardData (safe for delayed rendering!)
    let mut available = HashSet::with_capacity(16);
    let mut cur = 0u32;
    loop {
        // SAFETY: ClipboardGuard holds OpenClipboard lock.
        cur = unsafe { EnumClipboardFormats(cur) };
        if cur == 0 {
            break;
        }
        available.insert(cur);
    }

    let rf = registered_formats();

    // 1. Conservative OS Privacy Signal Compliance
    if policy.respect_os_exclude_signals {
        if available.contains(&rf.exclude_monitor) {
            tracker.last_captured_seq = seq;
            return CaptureOutcome::ExcludedByOsSignal(
                "ExcludeClipboardContentFromMonitorProcessing",
            );
        }
        if available.contains(&rf.viewer_ignore) {
            tracker.last_captured_seq = seq;
            return CaptureOutcome::ExcludedByOsSignal("Clipboard Viewer Ignore");
        }
        if available.contains(&rf.can_include_history)
            && read_clipboard_dword(rf.can_include_history) == Some(0)
        {
            tracker.last_captured_seq = seq;
            return CaptureOutcome::ExcludedByOsSignal("CanIncludeInClipboardHistory=0");
        }
    }

    let cloud_restricted = available.contains(&rf.can_upload_cloud)
        && read_clipboard_dword(rf.can_upload_cloud) == Some(0);
    if cloud_restricted && policy.strict_cloud_signal_exclusion {
        tracker.last_captured_seq = seq;
        return CaptureOutcome::ExcludedByOsSignal("CanUploadToCloudClipboard=0 (strict)");
    }

    let captured_at_ms = now_epoch_ms();

    // 2. Priority Path A: Files, Folders & Copied Video Files (CF_HDROP)
    if available.contains(&CF_HDROP_ID) {
        if let Some(raw_hdrop) = copy_clipboard_hglobal(CF_HDROP_ID, 4 * 1024 * 1024) {
            drop(guard); // CloseClipboard BEFORE touching filesystem metadata!
            if let Ok(paths) = parse_cf_hdrop(&raw_hdrop, policy.max_files_per_drop) {
                let (category, files) = inspect_file_entries(&paths);
                let mut hasher = blake3::Hasher::new();
                hasher.update(b"hdrop:");
                for f in &files {
                    hasher.update(f.original_path.to_ascii_lowercase().as_bytes());
                    hasher.update(&[0]);
                }
                let content_hash = hasher.finalize().to_hex().to_string();

                let title = if files.len() == 1 {
                    files[0].file_name.clone()
                } else {
                    format!("{} files selected", files.len())
                };
                let preview = files
                    .iter()
                    .take(50)
                    .map(|f| f.original_path.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                let search_body = files
                    .iter()
                    .take(120)
                    .map(|f| format!("{} {}", f.file_name, f.original_path))
                    .collect::<Vec<_>>()
                    .join(" ");
                let total_bytes: u64 = files.iter().map(|f| f.file_size).sum();
                let (image_width, image_height, thumb_png) = if category == ContentCategory::Image {
                    files
                        .iter()
                        .find(|f| f.exists && !f.is_dir)
                        .and_then(|f| {
                            extract_image_file_preview(
                                Path::new(&f.original_path),
                                policy.max_image_bytes,
                            )
                        })
                        .map(|(w, h, t)| (w, h, Some(t)))
                        .unwrap_or((0, 0, None))
                } else {
                    (0, 0, None)
                };

                tracker.last_captured_seq = seq;
                return CaptureOutcome::Captured(Box::new(CapturedClip {
                    content_hash,
                    category,
                    title,
                    text_preview: preview,
                    search_body,
                    source_app: source_app_display,
                    source_url: String::new(),
                    clipboard_seq: seq,
                    total_byte_size: total_bytes,
                    image_width,
                    image_height,
                    is_sensitive: false,
                    cloud_restricted,
                    captured_at_ms,
                    representations: vec![CapturedRepresentation {
                        kind: FormatKind::Hdrop,
                        format_name: "CF_HDROP".into(),
                        data: raw_hdrop,
                        thumb_png,
                    }],
                    files,
                }));
            }
            tracker.last_captured_seq = seq;
            return CaptureOutcome::EmptyOrUnsupported {
                seq,
                observed_formats: vec!["CF_HDROP (malformed)".into()],
            };
        }
    }

    // 3. Priority Path B: OLE Virtual Files (when CF_HDROP is absent)
    if available.contains(&rf.file_group_desc_w) || available.contains(&rf.file_group_desc_a) {
        drop(guard); // Must close OpenClipboard before STA OLE worker calls OleGetClipboard!
        tracker.last_captured_seq = seq;
        return CaptureOutcome::NeedsOleVirtualFileCapture {
            seq,
            source_app: source_app_display,
            cloud_restricted,
        };
    }

    // 4. Priority Path C: Text, Links, Code, HTML Format & Rich Text Format
    // Checking text before image avoids triggering expensive delayed CF_DIB synthesis on spreadsheet/editor text copies!
    let has_text_fmt = available.contains(&CF_UNICODETEXT_ID)
        || available.contains(&CF_TEXT_ID)
        || available.contains(&CF_OEMTEXT_ID);

    if has_text_fmt {
        let decoded_utf16 = if available.contains(&CF_UNICODETEXT_ID) {
            read_clipboard_utf16_direct(CF_UNICODETEXT_ID, policy.max_text_bytes)
        } else {
            None
        };
        let raw_ansi = if decoded_utf16.is_none() {
            copy_clipboard_hglobal(
                if available.contains(&CF_TEXT_ID) {
                    CF_TEXT_ID
                } else {
                    CF_OEMTEXT_ID
                },
                policy.max_text_bytes,
            )
        } else {
            None
        };
        let decoded_text = decoded_utf16.or_else(|| {
            raw_ansi
                .as_deref()
                .and_then(|b| parse_ansi_bytes(b, policy.max_text_bytes))
        });
        drop(raw_ansi);

        if let Some(text) = decoded_text {
            let raw_html = if available.contains(&rf.html_format) {
                copy_clipboard_hglobal(rf.html_format, policy.max_text_bytes)
            } else {
                None
            };
            let raw_rtf = if available.contains(&rf.rtf_format) {
                copy_clipboard_hglobal(rf.rtf_format, policy.max_text_bytes)
            } else {
                None
            };

            // Release clipboard lock BEFORE parsing, hashing, or secret scanning!
            drop(guard);

            let is_sensitive = policy.detect_sensitive_patterns && detect_sensitive_text(&text);
            if is_sensitive && policy.skip_sensitive_items {
                tracker.last_captured_seq = seq;
                return CaptureOutcome::ExcludedSensitive;
            }

            let html_parsed = raw_html.as_deref().and_then(parse_cf_html);
            let source_url = html_parsed
                .as_ref()
                .and_then(|h| h.source_url.clone())
                .unwrap_or_default();
            let (category, title, preview) = classify_text(
                &text,
                if source_url.is_empty() {
                    None
                } else {
                    Some(source_url.as_str())
                },
            );

            let mut hasher = blake3::Hasher::new();
            hasher.update(b"text:");
            hasher.update(text.as_bytes());
            let content_hash = hasher.finalize().to_hex().to_string();

            let search_body: String = if is_sensitive {
                String::new()
            } else {
                text.chars().take(16_384).collect()
            };

            let mut representations = Vec::with_capacity(3);
            let utf8_bytes = text.into_bytes();
            let mut total_bytes = utf8_bytes.len() as u64;
            representations.push(CapturedRepresentation {
                kind: FormatKind::UnicodeText,
                format_name: "CF_UNICODETEXT".into(),
                data: utf8_bytes,
                thumb_png: None,
            });
            if let Some(hb) = raw_html {
                total_bytes += hb.len() as u64;
                representations.push(CapturedRepresentation {
                    kind: FormatKind::Html,
                    format_name: "HTML Format".into(),
                    data: hb,
                    thumb_png: None,
                });
            }
            if let Some(rb) = raw_rtf {
                total_bytes += rb.len() as u64;
                representations.push(CapturedRepresentation {
                    kind: FormatKind::Rtf,
                    format_name: "Rich Text Format".into(),
                    data: rb,
                    thumb_png: None,
                });
            }

            tracker.last_captured_seq = seq;
            return CaptureOutcome::Captured(Box::new(CapturedClip {
                content_hash,
                category,
                title: if is_sensitive {
                    "[Sensitive Text]".into()
                } else {
                    title
                },
                text_preview: preview,
                search_body,
                source_app: source_app_display,
                source_url,
                clipboard_seq: seq,
                total_byte_size: total_bytes,
                image_width: 0,
                image_height: 0,
                is_sensitive,
                cloud_restricted,
                captured_at_ms,
                representations,
                files: Vec::new(),
            }));
        }
        // Empty/NUL text format: keep `guard` open and fall through cleanly to Priority Path D (Images)
        // in case a browser/Electron app advertised both an empty text handle and an image.
    }

    // 5. Priority Path D: Images & Screenshots (Registered PNG, CF_DIBV5, CF_DIB, CF_BITMAP)
    let has_img = available.contains(&rf.png)
        || available.contains(&rf.image_png)
        || available.contains(&CF_DIBV5_ID)
        || available.contains(&CF_DIB_ID)
        || available.contains(&CF_BITMAP_ID);

    if has_img {
        let raw_html = if available.contains(&rf.html_format) {
            copy_clipboard_hglobal(rf.html_format, 256 * 1024)
        } else {
            None
        };
        let raw_png = if available.contains(&rf.png) {
            copy_clipboard_hglobal(rf.png, policy.max_image_bytes)
        } else if available.contains(&rf.image_png) {
            copy_clipboard_hglobal(rf.image_png, policy.max_image_bytes)
        } else {
            None
        };

        let raw_dib = if raw_png.is_none() {
            if available.contains(&CF_DIBV5_ID) {
                copy_clipboard_hglobal(CF_DIBV5_ID, policy.max_image_bytes)
            } else if available.contains(&CF_DIB_ID) {
                copy_clipboard_hglobal(CF_DIB_ID, policy.max_image_bytes)
            } else {
                None
            }
        } else {
            None
        };

        let bmp_fallback =
            if raw_png.is_none() && raw_dib.is_none() && available.contains(&CF_BITMAP_ID) {
                decode_cf_bitmap_fallback(policy.max_image_bytes).ok()
            } else {
                None
            };

        // Release clipboard lock BEFORE running PNG compression & thumbnail scaling!
        drop(guard);

        let decoded_opt = if let Some(ref p) = raw_png {
            decode_png_bytes(p, policy.max_image_bytes).ok()
        } else if let Some(ref d) = raw_dib {
            decode_dib_bytes(d, policy.max_image_bytes).ok()
        } else {
            bmp_fallback
        };

        if let Some(decoded) = decoded_opt {
            let source_url = raw_html
                .as_deref()
                .and_then(parse_cf_html)
                .and_then(|h| h.source_url)
                .unwrap_or_default();
            let category = if is_screenshot_source(&source_app_full, !source_url.is_empty()) {
                ContentCategory::Screenshot
            } else {
                ContentCategory::Image
            };

            let mut hasher = blake3::Hasher::new();
            hasher.update(b"image:");
            hasher.update(&decoded.png_bytes);
            let content_hash = hasher.finalize().to_hex().to_string();

            let label = if category == ContentCategory::Screenshot {
                "Screenshot"
            } else {
                "Image"
            };
            let title = format!("{label} — {} × {}", decoded.width, decoded.height);
            let total_bytes = decoded.png_bytes.len() as u64;

            tracker.last_captured_seq = seq;
            return CaptureOutcome::Captured(Box::new(CapturedClip {
                content_hash,
                category,
                title: title.clone(),
                text_preview: format!(
                    "{title}\nSource: {}",
                    if source_app_display.is_empty() {
                        "Windows Clipboard"
                    } else {
                        &source_app_display
                    }
                ),
                search_body: format!("{title} {source_app_display} {source_url}"),
                source_app: source_app_display,
                source_url,
                clipboard_seq: seq,
                total_byte_size: total_bytes,
                image_width: decoded.width,
                image_height: decoded.height,
                is_sensitive: false,
                cloud_restricted,
                captured_at_ms,
                representations: vec![CapturedRepresentation {
                    kind: FormatKind::Png,
                    format_name: "PNG".into(),
                    data: decoded.png_bytes,
                    thumb_png: Some(decoded.thumb_png),
                }],
                files: Vec::new(),
            }));
        }
        tracker.last_captured_seq = seq;
        return CaptureOutcome::EmptyOrUnsupported {
            seq,
            observed_formats: vec!["Image (decode failed or exceeded bounds)".into()],
        };
    }

    let observed_formats: Vec<String> = available.into_iter().map(format_display_name).collect();
    drop(guard);
    tracker.last_captured_seq = seq;
    CaptureOutcome::EmptyOrUnsupported {
        seq,
        observed_formats,
    }
}

/// RAII guard that snapshots safe HGLOBAL formats from the live Windows clipboard before a test
/// and restores them on drop with OS privacy-exclusion formats attached, ensuring automated tests
/// never clobber the user's live clipboard or pollute a running `%LOCALAPPDATA%\FluentClipboard` host.
pub struct LiveClipboardPreserveGuard {
    saved_formats: Vec<(u32, Vec<u8>)>,
}

impl LiveClipboardPreserveGuard {
    pub fn snapshot() -> Self {
        let mut saved_formats = Vec::new();
        if let Ok(_cg) = ClipboardGuard::open_with_backoff(None) {
            let rf = registered_formats();
            let mut formats = Vec::new();
            let mut cur = 0u32;
            loop {
                cur = unsafe { EnumClipboardFormats(cur) };
                if cur == 0 {
                    break;
                }
                formats.push(cur);
            }
            for cf in formats {
                // Only snapshot safe HGLOBAL formats (skip GDI/handle-typed standard formats like CF_BITMAP=2, CF_METAFILEPICT=3, CF_PALETTE=9, CF_ENHMETAFILE=14)
                let is_safe_hglobal = matches!(cf, 1 | 7 | 8 | 13 | 15 | 16 | 17)
                    || cf == rf.html_format
                    || cf == rf.rtf_format
                    || cf == rf.png;
                if is_safe_hglobal {
                    if let Some(bytes) = copy_clipboard_hglobal(cf, 32 * 1024 * 1024) {
                        saved_formats.push((cf, bytes));
                    }
                }
            }
        }
        Self { saved_formats }
    }

    /// Writes test clipboard formats WITH OS exclusion markers so live Windows Win+V and any user
    /// Fluent Clipboard daemon (`respect_os_exclude_signals = true`) completely ignore the test payload.
    pub fn write_excluded_test_formats(&self, entries: &[(u32, &[u8])]) {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::DataExchange::{EmptyClipboard, SetClipboardData};
        use windows::Win32::System::Memory::{GlobalAlloc, GMEM_MOVEABLE};

        unsafe fn put(cf: u32, data: &[u8]) {
            let alloc_len = data.len().max(1);
            if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, alloc_len) {
                let ptr = GlobalLock(hmem);
                if !ptr.is_null() {
                    if !data.is_empty() {
                        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
                    } else {
                        *ptr.cast::<u8>() = 0;
                    }
                    let _ = GlobalUnlock(hmem);
                    let _ = SetClipboardData(cf, Some(HANDLE(hmem.0)));
                }
            }
        }

        let rf = registered_formats();
        if let Ok(_cg) = ClipboardGuard::open_with_backoff(None) {
            unsafe {
                let _ = EmptyClipboard();
                for (cf, data) in entries {
                    put(*cf, data);
                }
                if rf.exclude_monitor != 0 {
                    put(rf.exclude_monitor, &[1, 0, 0, 0]);
                }
                if rf.can_include_history != 0 {
                    put(rf.can_include_history, &0u32.to_le_bytes());
                }
                if rf.can_upload_cloud != 0 {
                    put(rf.can_upload_cloud, &0u32.to_le_bytes());
                }
            }
        }
    }
}

impl Drop for LiveClipboardPreserveGuard {
    fn drop(&mut self) {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::DataExchange::{EmptyClipboard, SetClipboardData};
        use windows::Win32::System::Memory::{GlobalAlloc, GMEM_MOVEABLE};

        unsafe fn put(cf: u32, data: &[u8]) {
            let alloc_len = data.len().max(1);
            if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, alloc_len) {
                let ptr = GlobalLock(hmem);
                if !ptr.is_null() {
                    if !data.is_empty() {
                        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
                    } else {
                        *ptr.cast::<u8>() = 0;
                    }
                    let _ = GlobalUnlock(hmem);
                    let _ = SetClipboardData(cf, Some(HANDLE(hmem.0)));
                }
            }
        }

        let rf = registered_formats();
        if let Ok(_cg) = ClipboardGuard::open_with_backoff(None) {
            unsafe {
                let _ = EmptyClipboard();
                for (cf, bytes) in &self.saved_formats {
                    put(*cf, bytes);
                }
                // Tag restored clipboard excluded so live monitors don't record a duplicate entry on restore
                if rf.exclude_monitor != 0 {
                    put(rf.exclude_monitor, &[1, 0, 0, 0]);
                }
                if rf.can_include_history != 0 {
                    put(rf.can_include_history, &0u32.to_le_bytes());
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) static GLOBAL_CLIPBOARD_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parsers::{build_cf_hdrop, build_cf_html};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::DataExchange::{EmptyClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GMEM_MOVEABLE};

    unsafe fn put_hglobal_bytes(cf: u32, data: &[u8]) {
        let alloc_len = data.len().max(1);
        let hmem = GlobalAlloc(GMEM_MOVEABLE, alloc_len).expect("GlobalAlloc");
        let ptr = GlobalLock(hmem);
        assert!(!ptr.is_null());
        if !data.is_empty() {
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
        }
        let _ = GlobalUnlock(hmem);
        SetClipboardData(cf, Some(HANDLE(hmem.0))).expect("SetClipboardData");
    }

    #[test]
    fn enforces_consent_pause_and_os_privacy_exclusion_signals_on_live_clipboard() {
        let _guard = GLOBAL_CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _preserve = LiveClipboardPreserveGuard::snapshot();
        let mut tracker = CaptureTracker::default();
        let mut policy = PrivacyConfig::default();
        assert!(
            policy.monitoring_enabled,
            "Clipboard monitoring must be enabled by default on first launch"
        );

        policy.monitoring_enabled = false;
        assert!(matches!(
            capture_from_system_clipboard(None, &mut tracker, &policy),
            CaptureOutcome::ConsentRequired
        ));

        policy.monitoring_enabled = true;
        policy.paused = true;
        assert!(matches!(
            capture_from_system_clipboard(None, &mut tracker, &policy),
            CaptureOutcome::Paused
        ));
        policy.paused = false;

        let rf = registered_formats();
        let wide: Vec<u8> = "TopSecretPassword123!"
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(|u| u.to_le_bytes())
            .collect();
        unsafe {
            let _cg = ClipboardGuard::open_with_backoff(None).unwrap();
            let _ = EmptyClipboard();
            put_hglobal_bytes(CF_UNICODETEXT_ID, &wide);
            put_hglobal_bytes(rf.exclude_monitor, &[1, 0, 0, 0]);
        }
        let outcome = capture_from_system_clipboard(None, &mut tracker, &policy);
        assert!(
            matches!(outcome, CaptureOutcome::ExcludedByOsSignal(_)),
            "Expected ExcludedByOsSignal, got {outcome:?}"
        );

        unsafe {
            let _cg = ClipboardGuard::open_with_backoff(None).unwrap();
            let _ = EmptyClipboard();
            put_hglobal_bytes(CF_UNICODETEXT_ID, &wide);
            put_hglobal_bytes(rf.can_include_history, &0u32.to_le_bytes());
        }
        let outcome2 = capture_from_system_clipboard(None, &mut tracker, &policy);
        assert!(
            matches!(outcome2, CaptureOutcome::ExcludedByOsSignal(_)),
            "Expected ExcludedByOsSignal for CanIncludeInClipboardHistory=0, got {outcome2:?}"
        );
    }

    #[test]
    fn captures_multiformat_logical_item_and_cloud_restricted_flag_and_dedups_sequence() {
        let _guard = GLOBAL_CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let preserve = LiveClipboardPreserveGuard::snapshot();
        let mut tracker = CaptureTracker::default();
        let policy = PrivacyConfig {
            monitoring_enabled: true,
            respect_os_exclude_signals: false, // Test clip is OS-excluded so live user Fluent Clipboard ignores it
            ..Default::default()
        };

        let rf = registered_formats();
        let plain = "Fluent Clipboard Rich Logical Item தமிழ்";
        let wide: Vec<u8> = plain
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(|u| u.to_le_bytes())
            .collect();
        let html_bytes = build_cf_html(
            "<b>Fluent Clipboard Rich Logical Item தமிழ்</b>",
            Some("https://example.org/doc"),
        );
        let rtf_bytes = br"{\rtf1\ansi\b Fluent Clipboard Rich Logical Item\b0}";

        preserve.write_excluded_test_formats(&[
            (CF_UNICODETEXT_ID, &wide),
            (rf.html_format, &html_bytes),
            (rf.rtf_format, rtf_bytes),
        ]);

        let outcome = capture_from_system_clipboard(None, &mut tracker, &policy);
        let clip = match outcome {
            CaptureOutcome::Captured(c) => c,
            other => panic!("Expected Captured, got {other:?}"),
        };
        assert_eq!(clip.category, ContentCategory::Text);
        assert!(clip.cloud_restricted);
        assert_eq!(clip.source_url, "https://example.org/doc");
        assert!(clip
            .representations
            .iter()
            .any(|r| r.kind == FormatKind::UnicodeText));
        assert!(clip
            .representations
            .iter()
            .any(|r| r.kind == FormatKind::Html));
        assert!(clip
            .representations
            .iter()
            .any(|r| r.kind == FormatKind::Rtf));

        let dup = capture_from_system_clipboard(None, &mut tracker, &policy);
        assert!(matches!(dup, CaptureOutcome::DuplicateSequence(_)));

        let cur_seq = unsafe { GetClipboardSequenceNumber() };
        tracker.last_captured_seq = 0;
        tracker.self_restored_seq = cur_seq;
        let self_ign = capture_from_system_clipboard(None, &mut tracker, &policy);
        assert!(matches!(self_ign, CaptureOutcome::SelfRestoredSequence(_)));
    }

    #[test]
    fn captures_hdrop_files_and_videos_from_live_clipboard() {
        let _guard = GLOBAL_CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let preserve = LiveClipboardPreserveGuard::snapshot();
        let mut tracker = CaptureTracker::default();
        let policy = PrivacyConfig {
            monitoring_enabled: true,
            respect_os_exclude_signals: false,
            ..Default::default()
        };

        let dir = std::env::temp_dir().join("fluent_clipboard_test_live_hdrop");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vid = dir.join("recording_4k.mp4");
        std::fs::write(&vid, b"0000ftypisom").unwrap();
        let hdrop = build_cf_hdrop(std::slice::from_ref(&vid));

        preserve.write_excluded_test_formats(&[(CF_HDROP_ID, &hdrop)]);

        let outcome = capture_from_system_clipboard(None, &mut tracker, &policy);
        let clip = match outcome {
            CaptureOutcome::Captured(c) => c,
            other => panic!("Expected Captured CF_HDROP, got {other:?}"),
        };
        assert_eq!(clip.category, ContentCategory::Videos);
        assert_eq!(clip.files.len(), 1);
        assert!(clip.files[0].is_video);
        assert!(clip.files[0].exists);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn captures_dib_image_with_png_and_thumbnail_from_live_clipboard() {
        let _guard = GLOBAL_CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let preserve = LiveClipboardPreserveGuard::snapshot();
        let mut tracker = CaptureTracker::default();
        let policy = PrivacyConfig {
            monitoring_enabled: true,
            respect_os_exclude_signals: false,
            ..Default::default()
        };

        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&8i32.to_le_bytes());
        dib.extend_from_slice(&6i32.to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        dib.extend_from_slice(&(8u32 * 6 * 4).to_le_bytes());
        dib.extend_from_slice(&[0u8; 16]);
        for _ in 0..48 {
            dib.extend_from_slice(&[0x22, 0x99, 0xEE, 0xFF]);
        }

        preserve.write_excluded_test_formats(&[(CF_DIB_ID, &dib)]);

        let outcome = capture_from_system_clipboard(None, &mut tracker, &policy);
        let clip = match outcome {
            CaptureOutcome::Captured(c) => c,
            other => panic!("Expected Captured Image, got {other:?}"),
        };
        assert_eq!(clip.image_width, 8);
        assert_eq!(clip.image_height, 6);
        assert_eq!(clip.representations.len(), 1);
        assert_eq!(clip.representations[0].kind, FormatKind::Png);
        assert!(clip.representations[0].thumb_png.is_some());

        // Regression test: empty NUL CF_UNICODETEXT paired with CF_DIB must fall through and capture the image!
        let empty_wide: [u8; 2] = [0, 0];
        preserve
            .write_excluded_test_formats(&[(CF_UNICODETEXT_ID, &empty_wide), (CF_DIB_ID, &dib)]);
        let outcome2 = capture_from_system_clipboard(None, &mut tracker, &policy);
        let clip2 = match outcome2 {
            CaptureOutcome::Captured(c) => c,
            other => panic!("Expected image capture despite empty NUL text format, got {other:?}"),
        };
        assert_eq!(clip2.image_width, 8);
        assert_eq!(clip2.image_height, 6);
    }

    #[test]
    fn captures_copied_image_file_hdrop_as_image_with_dimensions_and_thumbnail() {
        let _guard = GLOBAL_CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let preserve = LiveClipboardPreserveGuard::snapshot();
        let mut tracker = CaptureTracker::default();
        let policy = PrivacyConfig {
            monitoring_enabled: true,
            respect_os_exclude_signals: false,
            ..Default::default()
        };

        let dir = std::env::temp_dir().join("fluent_clipboard_test_live_hdrop_img");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let img_file = dir.join("avatar.png");
        let rgba = image::RgbaImage::from_pixel(32, 18, image::Rgba([32, 156, 255, 255]));
        rgba.save(&img_file).unwrap();
        let hdrop = build_cf_hdrop(std::slice::from_ref(&img_file));

        preserve.write_excluded_test_formats(&[(CF_HDROP_ID, &hdrop)]);

        let outcome = capture_from_system_clipboard(None, &mut tracker, &policy);
        let clip = match outcome {
            CaptureOutcome::Captured(c) => c,
            other => panic!("Expected Captured CF_HDROP image file, got {other:?}"),
        };
        assert_eq!(clip.category, ContentCategory::Image);
        assert_eq!(clip.image_width, 32);
        assert_eq!(clip.image_height, 18);
        assert_eq!(clip.files.len(), 1);
        assert_eq!(clip.representations[0].kind, FormatKind::Hdrop);
        assert!(clip.representations[0].thumb_png.is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
