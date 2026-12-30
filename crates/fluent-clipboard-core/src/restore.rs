//! Clipboard restoration (Text/HTML/RTF, PNG+DIB images, multi-file CF_HDROP & managed snapshots)
//! and explicitly separated foreground paste injection.

use crate::clipboard_win32::{
    registered_formats, ClipboardGuard, CF_DIB_ID, CF_HDROP_ID, CF_UNICODETEXT_ID,
};
use crate::model::{ContentCategory, FormatKind};
use crate::parsers::{build_cf_hdrop, encode_png_to_cf_dib};
use crate::storage::{HistoryItemDetail, VaultStorage};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND};
use windows::Win32::System::DataExchange::{
    EmptyClipboard, GetClipboardSequenceNumber, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VIRTUAL_KEY, VK_CONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RMENU, VK_RSHIFT, VK_RWIN,
    VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, IsWindow, SetForegroundWindow,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreReport {
    pub item_id: i64,
    pub new_clipboard_seq: u32,
    pub restored_formats: Vec<String>,
    pub missing_files: Vec<String>,
    pub used_managed_snapshot: bool,
    #[serde(default)]
    pub pasted_to_window: bool,
}

fn window_class_name(hwnd: HWND) -> Option<String> {
    if hwnd.is_invalid() || hwnd.0.is_null() {
        return None;
    }
    let mut buf = [0u16; 128];
    // SAFETY: Standard Win32 GetClassNameW into fixed-size stack UTF-16 buffer.
    let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    if len == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len.min(buf.len())]))
}

/// Returns `true` if `hwnd` is the Windows Explorer desktop surface (`Progman` / `WorkerW`),
/// which accepts pasted files (`CF_HDROP`) but ignores text/image `Ctrl+V`.
pub fn is_desktop_window(hwnd: HWND) -> bool {
    matches!(
        window_class_name(hwnd).as_deref(),
        Some("Progman") | Some("WorkerW")
    )
}

/// Returns `true` if `hwnd` is the Windows Taskbar (`Shell_TrayWnd` / `Shell_SecondaryTrayWnd`),
/// which never accepts clipboard paste input.
pub fn is_taskbar_window(hwnd: HWND) -> bool {
    matches!(
        window_class_name(hwnd).as_deref(),
        Some("Shell_TrayWnd") | Some("Shell_SecondaryTrayWnd")
    )
}

fn set_clipboard_hglobal(cf: u32, bytes: &[u8]) -> Result<(), String> {
    let alloc_len = bytes.len().max(1);
    // SAFETY: Caller holds ClipboardGuard + EmptyClipboard; ownership transfers to Windows on SetClipboardData success.
    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, alloc_len)
            .map_err(|e| format!("GlobalAlloc({alloc_len}) failed: {e}"))?;
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            return Err("GlobalLock returned null".into());
        }
        if !bytes.is_empty() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
        } else {
            *ptr.cast::<u8>() = 0;
        }
        let _ = GlobalUnlock(hmem);
        if let Err(e) = SetClipboardData(cf, Some(HANDLE(hmem.0))) {
            let _ = GlobalFree(Some(hmem));
            return Err(format!("SetClipboardData({cf}) failed: {e}"));
        }
        Ok(())
    }
}

fn preferred_drop_effect_format() -> u32 {
    let wide: Vec<u16> = "Preferred DropEffect"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe { RegisterClipboardFormatW(PCWSTR(wide.as_ptr())) }
}

/// Restores a stored logical `ClipboardItem` back onto the Windows clipboard without injecting keystrokes.
pub fn restore_item_to_clipboard(
    storage: &VaultStorage,
    item_id: i64,
    plain_text_only: bool,
    owner_hwnd: Option<HWND>,
) -> Result<RestoreReport, String> {
    restore_item_to_clipboard_internal(storage, item_id, plain_text_only, owner_hwnd, false)
}

#[cfg(test)]
pub(crate) fn restore_item_to_clipboard_for_test(
    storage: &VaultStorage,
    item_id: i64,
    plain_text_only: bool,
    owner_hwnd: Option<HWND>,
) -> Result<RestoreReport, String> {
    restore_item_to_clipboard_internal(storage, item_id, plain_text_only, owner_hwnd, true)
}

fn attach_test_exclusion_markers() {
    let rf = registered_formats();
    if rf.exclude_monitor != 0 {
        let _ = set_clipboard_hglobal(rf.exclude_monitor, &[1, 0, 0, 0]);
    }
    if rf.can_include_history != 0 {
        let _ = set_clipboard_hglobal(rf.can_include_history, &0u32.to_le_bytes());
    }
    if rf.can_upload_cloud != 0 {
        let _ = set_clipboard_hglobal(rf.can_upload_cloud, &0u32.to_le_bytes());
    }
}

fn restore_file_selection(
    detail: &HistoryItemDetail,
    item_id: i64,
    storage: &VaultStorage,
    owner_hwnd: Option<HWND>,
    mark_os_excluded: bool,
) -> Result<RestoreReport, String> {
    let mut restored_formats = Vec::new();
    let mut missing_files = Vec::new();
    let mut used_managed_snapshot = false;

    // Pre-materialize any needed snapshots BEFORE locking OpenClipboard!
    let _ = storage
        .blobs()
        .prune_materialized_older_than(Duration::from_secs(24 * 3600));

    let mut target_paths: Vec<PathBuf> = Vec::with_capacity(detail.files.len());
    for f in &detail.files {
        if f.exists_now && !f.original_path.starts_with("virtual://") {
            target_paths.push(PathBuf::from(&f.original_path));
        } else {
            if !f.original_path.starts_with("virtual://") {
                missing_files.push(f.original_path.clone());
            }
            if let Some(ref snap_hash) = f.snapshot_blob_hash {
                let mat = storage.blobs().materialize_snapshot(
                    item_id,
                    &f.file_name,
                    snap_hash,
                    f.snapshot_encrypted,
                )?;
                used_managed_snapshot = true;
                target_paths.push(mat);
            }
        }
    }

    if target_paths.is_empty() {
        return Err(format!(
            "Cannot restore file selection: all {} original path(s) are missing and no managed snapshot is stored.",
            missing_files.len()
        ));
    }

    let hdrop_bytes = build_cf_hdrop(&target_paths);
    let _guard = ClipboardGuard::open_with_backoff(owner_hwnd)
        .map_err(|(_, e)| format!("OpenClipboard contention failed: {e}"))?;
    unsafe {
        EmptyClipboard().map_err(|e| format!("EmptyClipboard failed: {e}"))?;
    }
    set_clipboard_hglobal(CF_HDROP_ID, &hdrop_bytes)?;
    restored_formats.push("CF_HDROP".into());

    // DROPEFFECT_COPY = 1
    let cf_effect = preferred_drop_effect_format();
    if cf_effect != 0 {
        let _ = set_clipboard_hglobal(cf_effect, &1u32.to_le_bytes());
        restored_formats.push("Preferred DropEffect".into());
    }
    if mark_os_excluded {
        attach_test_exclusion_markers();
    }

    let new_clipboard_seq = unsafe { GetClipboardSequenceNumber() };
    Ok(RestoreReport {
        item_id,
        new_clipboard_seq,
        restored_formats,
        missing_files,
        used_managed_snapshot,
        pasted_to_window: false,
    })
}

fn restore_item_to_clipboard_internal(
    storage: &VaultStorage,
    item_id: i64,
    plain_text_only: bool,
    owner_hwnd: Option<HWND>,
    mark_os_excluded: bool,
) -> Result<RestoreReport, String> {
    let detail = storage.get_item_detail(item_id)?;
    let rf = registered_formats();
    let mut restored_formats = Vec::new();
    let missing_files = Vec::new();
    let used_managed_snapshot = false;

    let has_file_payload = !detail.files.is_empty()
        || detail
            .representations
            .iter()
            .any(|r| r.kind == FormatKind::Hdrop);

    match detail.summary.category {
        ContentCategory::Files | ContentCategory::Videos => {
            restore_file_selection(&detail, item_id, storage, owner_hwnd, mark_os_excluded)
        }

        ContentCategory::Image | ContentCategory::Screenshot if has_file_payload => {
            restore_file_selection(&detail, item_id, storage, owner_hwnd, mark_os_excluded)
        }

        ContentCategory::Image | ContentCategory::Screenshot => {
            let png_rep = detail
                .representations
                .iter()
                .find(|r| r.kind == FormatKind::Png)
                .ok_or("Stored image item has no PNG representation")?;
            let png_bytes = storage.read_representation_bytes(png_rep)?;
            let dib_bytes = encode_png_to_cf_dib(&png_bytes)?;

            let _guard = ClipboardGuard::open_with_backoff(owner_hwnd)
                .map_err(|(_, e)| format!("OpenClipboard contention failed: {e}"))?;
            unsafe {
                EmptyClipboard().map_err(|e| format!("EmptyClipboard failed: {e}"))?;
            }
            set_clipboard_hglobal(rf.png, &png_bytes)?;
            restored_formats.push("PNG".into());
            set_clipboard_hglobal(CF_DIB_ID, &dib_bytes)?;
            restored_formats.push("CF_DIB".into());
            if mark_os_excluded {
                attach_test_exclusion_markers();
            }

            let new_clipboard_seq = unsafe { GetClipboardSequenceNumber() };
            Ok(RestoreReport {
                item_id,
                new_clipboard_seq,
                restored_formats,
                missing_files,
                used_managed_snapshot,
                pasted_to_window: false,
            })
        }

        ContentCategory::Text | ContentCategory::Links => {
            let mut utf16_payload: Option<Vec<u8>> = None;
            let mut html_payload: Option<Vec<u8>> = None;
            let mut rtf_payload: Option<Vec<u8>> = None;

            for rep in &detail.representations {
                match rep.kind {
                    FormatKind::UnicodeText | FormatKind::AnsiText if utf16_payload.is_none() => {
                        let utf8 = storage.read_representation_bytes(rep)?;
                        let s = String::from_utf8_lossy(&utf8);
                        let mut wide_bytes: Vec<u8> = s
                            .encode_utf16()
                            .chain(std::iter::once(0u16))
                            .flat_map(|u| u.to_le_bytes())
                            .collect();
                        if wide_bytes.is_empty() {
                            wide_bytes.extend_from_slice(&[0, 0]);
                        }
                        utf16_payload = Some(wide_bytes);
                    }
                    FormatKind::Html if !plain_text_only => {
                        let mut hb = storage.read_representation_bytes(rep)?;
                        if !hb.ends_with(&[0]) {
                            hb.push(0);
                        }
                        html_payload = Some(hb);
                    }
                    FormatKind::Rtf if !plain_text_only => {
                        let mut rb = storage.read_representation_bytes(rep)?;
                        if !rb.ends_with(&[0]) {
                            rb.push(0);
                        }
                        rtf_payload = Some(rb);
                    }
                    _ => {}
                }
            }

            let utf16 = utf16_payload.ok_or("Stored text item has no text representation")?;

            let _guard = ClipboardGuard::open_with_backoff(owner_hwnd)
                .map_err(|(_, e)| format!("OpenClipboard contention failed: {e}"))?;
            unsafe {
                EmptyClipboard().map_err(|e| format!("EmptyClipboard failed: {e}"))?;
            }
            set_clipboard_hglobal(CF_UNICODETEXT_ID, &utf16)?;
            restored_formats.push("CF_UNICODETEXT".into());

            if let Some(hb) = html_payload {
                let _ = set_clipboard_hglobal(rf.html_format, &hb);
                restored_formats.push("HTML Format".into());
            }
            if let Some(rb) = rtf_payload {
                let _ = set_clipboard_hglobal(rf.rtf_format, &rb);
                restored_formats.push("Rich Text Format".into());
            }
            if mark_os_excluded {
                attach_test_exclusion_markers();
            }

            let new_clipboard_seq = unsafe { GetClipboardSequenceNumber() };
            Ok(RestoreReport {
                item_id,
                new_clipboard_seq,
                restored_formats,
                missing_files,
                used_managed_snapshot,
                pasted_to_window: false,
            })
        }
    }
}

/// Explicitly separated paste action: verifies `target_hwnd` is still valid, focuses it,
/// releases any lingering global-hotkey modifiers, and synthesizes `Ctrl + V`.
pub fn send_paste_shortcut_to_window(target_hwnd: HWND) -> Result<(), String> {
    if target_hwnd.is_invalid() || target_hwnd.0.is_null() {
        return Err("No valid target foreground window recorded".into());
    }
    // SAFETY: Standard Win32 IsWindow / SetForegroundWindow / GetAsyncKeyState / SendInput synthesis.
    unsafe {
        if !IsWindow(Some(target_hwnd)).as_bool() {
            return Err("Target window is no longer open".into());
        }
        let _ = SetForegroundWindow(target_hwnd);

        // Wait briefly (up to 120 ms) for focus transfer before injecting Ctrl+V so we never paste into the wrong window.
        let mut focused = GetForegroundWindow() == target_hwnd;
        if !focused {
            for _ in 0..12 {
                std::thread::sleep(Duration::from_millis(10));
                if GetForegroundWindow() == target_hwnd {
                    focused = true;
                    break;
                }
            }
        }
        if !focused {
            return Err("Could not focus previous window; item copied to clipboard".into());
        }

        let mut inputs: Vec<INPUT> = Vec::with_capacity(12);
        // Release any still-held Alt/Shift/Win modifiers from the user's global trigger hotkey
        // so synthesized Ctrl+V never turns into Ctrl+Alt+V or Ctrl+Shift+V.
        for vk in [
            VK_MENU, VK_LMENU, VK_RMENU, VK_SHIFT, VK_LSHIFT, VK_RSHIFT, VK_LWIN, VK_RWIN,
        ] {
            if (GetAsyncKeyState(i32::from(vk.0)) as u16 & 0x8000) != 0 {
                inputs.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: vk,
                            dwFlags: KEYEVENTF_KEYUP,
                            ..Default::default()
                        },
                    },
                });
            }
        }

        let vk_v = VIRTUAL_KEY(b'V' as u16);
        inputs.extend_from_slice(&[
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_CONTROL,
                        ..Default::default()
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk_v,
                        ..Default::default()
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk_v,
                        dwFlags: KEYEVENTF_KEYUP,
                        ..Default::default()
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_CONTROL,
                        dwFlags: KEYEVENTF_KEYUP,
                        ..Default::default()
                    },
                },
            },
        ]);

        let expected = inputs.len() as u32;
        let sent = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        if sent != expected {
            return Err(format!("SendInput sent {sent}/{expected} events"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard_win32::{
        capture_from_system_clipboard, CaptureTracker, LiveClipboardPreserveGuard,
        GLOBAL_CLIPBOARD_TEST_LOCK,
    };
    use crate::model::{
        CaptureOutcome, CapturedClip, CapturedRepresentation, FormatKind, PrivacyConfig,
    };
    use crate::parsers::{build_cf_hdrop, build_cf_html, inspect_file_entries};
    use crate::storage::{ConnectionMode, VaultStorage};

    #[test]
    fn restores_missing_deleted_file_via_managed_snapshot_to_live_windows_clipboard() {
        let _guard = GLOBAL_CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _preserve = LiveClipboardPreserveGuard::snapshot();
        let dir = std::env::temp_dir().join("fluent_clipboard_test_restore_snapshot");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let vault = VaultStorage::open(&dir.join("vault"), ConnectionMode::OpenOnDemand).unwrap();
        let policy = PrivacyConfig {
            monitoring_enabled: true,
            respect_os_exclude_signals: false,
            ..Default::default()
        };

        let f1 = dir.join("contract_v1.txt");
        let f2 = dir.join("diagram.png");
        std::fs::write(&f1, b"Signed contract contents").unwrap();
        std::fs::write(&f2, b"\x89PNG\r\n\x1a\nfake").unwrap();

        let paths = vec![f1.clone(), f2.clone()];
        let (cat, files) = inspect_file_entries(&paths);
        let clip = CapturedClip {
            content_hash: "hdrop_snap_test_01".into(),
            category: cat,
            title: "contract_v1.txt (+1 more items)".into(),
            text_preview: String::new(),
            search_body: "contract_v1.txt diagram.png".into(),
            source_app: "explorer.exe".into(),
            source_url: String::new(),
            clipboard_seq: 500,
            total_byte_size: 36,
            image_width: 0,
            image_height: 0,
            is_sensitive: false,
            cloud_restricted: false,
            captured_at_ms: 1_798_500_100_000,
            representations: vec![CapturedRepresentation {
                kind: FormatKind::Hdrop,
                format_name: "CF_HDROP".into(),
                data: build_cf_hdrop(&paths),
                thumb_png: None,
            }],
            files,
        };

        let item_id = vault
            .ingest_clip(&clip, &policy, true)
            .expect("ingest with snapshot");

        std::fs::remove_file(&f1).unwrap();
        std::fs::remove_file(&f2).unwrap();
        assert!(!f1.exists() && !f2.exists());

        let report = restore_item_to_clipboard_internal(&vault, item_id, false, None, true)
            .expect("restore via managed snapshot");
        assert!(report.used_managed_snapshot);
        assert_eq!(report.missing_files.len(), 2);

        let mut tracker = CaptureTracker::default();
        let captured_back = match capture_from_system_clipboard(None, &mut tracker, &policy) {
            CaptureOutcome::Captured(c) => c,
            other => panic!("Expected valid CF_HDROP on clipboard after restore, got {other:?}"),
        };
        assert_eq!(captured_back.files.len(), 2);
        assert!(captured_back.files[0].exists);
        assert!(captured_back.files[1].exists);
        assert_eq!(
            std::fs::read(&captured_back.files[0].original_path).unwrap(),
            b"Signed contract contents"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restores_rich_and_plain_text_and_images_to_live_clipboard() {
        let _guard = GLOBAL_CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _preserve = LiveClipboardPreserveGuard::snapshot();
        let dir = std::env::temp_dir().join("fluent_clipboard_test_restore_rich");
        let _ = std::fs::remove_dir_all(&dir);
        let vault = VaultStorage::open(&dir, ConnectionMode::OpenOnDemand).unwrap();
        let policy = PrivacyConfig {
            monitoring_enabled: true,
            ..Default::default()
        };

        let rich_clip = CapturedClip {
            content_hash: "rich_restore_01".into(),
            category: ContentCategory::Text,
            title: "Hello हिन्दी".into(),
            text_preview: "Hello हिन्दी".into(),
            search_body: "Hello हिन्दी".into(),
            source_app: "msedge.exe".into(),
            source_url: "https://example.com".into(),
            clipboard_seq: 600,
            total_byte_size: 64,
            image_width: 0,
            image_height: 0,
            is_sensitive: false,
            cloud_restricted: false,
            captured_at_ms: 1_798_500_200_000,
            representations: vec![
                CapturedRepresentation {
                    kind: FormatKind::UnicodeText,
                    format_name: "CF_UNICODETEXT".into(),
                    data: "Hello हिन्दी".as_bytes().to_vec(),
                    thumb_png: None,
                },
                CapturedRepresentation {
                    kind: FormatKind::Html,
                    format_name: "HTML Format".into(),
                    data: build_cf_html("<b>Hello हिन्दी</b>", Some("https://example.com")),
                    thumb_png: None,
                },
            ],
            files: Vec::new(),
        };
        let id = vault.ingest_clip(&rich_clip, &policy, false).unwrap();

        // Plain-text-only restore must omit HTML Format!
        let rep_plain = restore_item_to_clipboard_internal(&vault, id, true, None, true).unwrap();
        assert_eq!(rep_plain.restored_formats, vec!["CF_UNICODETEXT"]);

        // Full rich restore includes HTML Format!
        let rep_rich = restore_item_to_clipboard_internal(&vault, id, false, None, true).unwrap();
        assert!(rep_rich
            .restored_formats
            .contains(&"HTML Format".to_string()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restores_copied_image_file_category_image_back_to_hdrop() {
        let _guard = GLOBAL_CLIPBOARD_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _preserve = LiveClipboardPreserveGuard::snapshot();
        let dir = std::env::temp_dir().join("fluent_clipboard_test_restore_img_file");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vault = VaultStorage::open(&dir, ConnectionMode::OpenOnDemand).unwrap();
        let policy = PrivacyConfig {
            monitoring_enabled: true,
            ..Default::default()
        };

        let img_path = dir.join("wallpaper.png");
        let rgba = image::RgbaImage::from_pixel(16, 12, image::Rgba([0, 120, 212, 255]));
        rgba.save(&img_path).unwrap();
        let (_cat, files) = inspect_file_entries(std::slice::from_ref(&img_path));

        let clip = CapturedClip {
            content_hash: "img_file_restore_01".into(),
            category: ContentCategory::Image,
            title: "wallpaper.png".into(),
            text_preview: img_path.to_string_lossy().into_owned(),
            search_body: "wallpaper.png".into(),
            source_app: "explorer.exe".into(),
            source_url: String::new(),
            clipboard_seq: 700,
            total_byte_size: std::fs::metadata(&img_path).unwrap().len(),
            image_width: 16,
            image_height: 12,
            is_sensitive: false,
            cloud_restricted: false,
            captured_at_ms: 1_798_500_300_000,
            representations: vec![CapturedRepresentation {
                kind: FormatKind::Hdrop,
                format_name: "CF_HDROP".into(),
                data: build_cf_hdrop(std::slice::from_ref(&img_path)),
                thumb_png: None,
            }],
            files,
        };
        let id = vault.ingest_clip(&clip, &policy, false).unwrap();

        let report = restore_item_to_clipboard_internal(&vault, id, false, None, true)
            .expect("copied image file should restore via CF_HDROP");
        assert!(report.restored_formats.contains(&"CF_HDROP".to_string()));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
