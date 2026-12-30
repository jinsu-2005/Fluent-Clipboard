#![windows_subsystem = "windows"]
//! On-demand ClipVault Fluent Slint UI executable (`clipvault-ui.exe`).
//! Supports `--mode widget`, `--mode library`, and `--mode settings`.
//! Opens a bounded read-only SQLite WAL cache (`cache_size = -512; mmap_size = 0`) only while running,
//! decodes thumbnails and full previews asynchronously off the UI thread, and exits completely on dismiss.

use clipvault_core::blob_store::BlobStore;
use clipvault_core::i18n;
use clipvault_core::model::ContentCategory;
use clipvault_core::storage::{
    CollectionRecord, HistoryItemDetail, HistoryItemSummary, SidebarFilter, VaultStorage,
};
use clipvault_ipc::{
    call_ipc, default_pipe_name, normalize_shortcut_display, BootstrapState, IpcRequest,
    IpcResponse, UiLaunchMode,
};
use clipvault_ui::updates::{
    check_github_release_manual, detect_install_channel, InstallChannel, UpdateCheckOutcome,
    APP_VERSION, STORE_UPDATES_URI,
};
use clipvault_ui::{
    decode_rgba_bytes_bounded, decode_rgba_file_bounded, extract_url_host, format_bytes_clean,
    format_relative_time, friendly_source_app, now_epoch_ms, parse_hex_color,
    BoundedThumbnailCache, DecodedRgba, MainWindow, UiCollectionItem, UiFileRow, UiHistoryItem,
    UiMetaRow, WidgetWindow, INSPECTOR_IMAGE_MAX_H, INSPECTOR_IMAGE_MAX_W, MAX_CACHED_THUMBNAILS,
    PAGE_SIZE, THUMB_MAX_H, THUMB_MAX_W,
};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, EnumThreadWindows, GetCursorPos, GetWindowLongPtrW, GetWindowTextW,
    GetWindowThreadProcessId, IsZoomed, LoadImageW, SendMessageW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, GWLP_WNDPROC, GWL_STYLE, HTCLIENT, HWND_TOPMOST, ICON_BIG,
    ICON_SMALL, IMAGE_ICON, LR_SHARED, NCCALCSIZE_PARAMS, SM_CXPADDEDBORDER, SM_CXSIZEFRAME,
    SM_CYSIZEFRAME, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SW_SHOWNORMAL, WM_ACTIVATE, WM_NCCALCSIZE, WM_NCHITTEST, WM_SETICON, WNDPROC,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};

static ORIG_WIDGET_WNDPROC: AtomicIsize = AtomicIsize::new(0);
static ORIG_MAIN_WNDPROC: AtomicIsize = AtomicIsize::new(0);
static WIDGET_SHOWN_EPOCH_MS: AtomicU64 = AtomicU64::new(0);

struct CliArgs {
    pipe: String,
    mode: UiLaunchMode,
    bench_scroll_pages: Option<usize>,
    bench_resize_sweep: bool,
}

fn parse_args() -> CliArgs {
    let mut pipe = default_pipe_name();
    let mut mode = UiLaunchMode::Library;
    let mut bench_scroll_pages = None;
    let mut bench_resize_sweep = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--pipe" => {
                if let Some(v) = args.next() {
                    pipe = v;
                }
            }
            "--mode" => {
                if let Some(v) = args.next() {
                    mode = UiLaunchMode::from_cli_arg(&v);
                }
            }
            "--bench-scroll-pages" => {
                if let Some(v) = args.next() {
                    bench_scroll_pages = v.parse().ok();
                }
            }
            "--bench-resize-sweep" => {
                bench_resize_sweep = true;
            }
            _ => {}
        }
    }
    CliArgs {
        pipe,
        mode,
        bench_scroll_pages,
        bench_resize_sweep,
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Finds our top-level ClipVault window on the current UI thread without failing if winit hasn't finished initial paint.
fn find_current_thread_hwnd() -> Option<HWND> {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let mut title = [0u16; 64];
        let len = GetWindowTextW(hwnd, &mut title);
        if len > 0 {
            let text = String::from_utf16_lossy(&title[..len as usize]);
            if text == "ClipVault" {
                let slot = &mut *(lparam.0 as *mut Option<HWND>);
                *slot = Some(hwnd);
                return BOOL(0);
            }
        }
        BOOL(1)
    }

    let mut found: Option<HWND> = None;
    // SAFETY: Enumerates windows owned by the current UI thread only.
    unsafe {
        let tid = GetCurrentThreadId();
        let _ = EnumThreadWindows(
            tid,
            Some(enum_proc),
            LPARAM((&mut found as *mut Option<HWND>) as isize),
        );
    }
    found
}

fn apply_embedded_window_icon(hwnd: HWND) {
    // SAFETY: Loads our embedded Win32 clipboard icon resource ID 1 and assigns ICON_SMALL & ICON_BIG.
    unsafe {
        let Ok(hmod) = GetModuleHandleW(None) else {
            return;
        };
        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi > 0 { dpi as f64 / 96.0 } else { 1.0 };
        let small_sz = (16.0 * scale).round().max(16.0) as i32;
        let big_sz = (32.0 * scale).round().max(32.0) as i32;

        if let Ok(hsmall) = LoadImageW(
            Some(hmod.into()),
            PCWSTR(std::ptr::without_provenance(1)),
            IMAGE_ICON,
            small_sz,
            small_sz,
            LR_SHARED,
        ) {
            if !hsmall.is_invalid() {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(ICON_SMALL as usize)),
                    Some(LPARAM(hsmall.0 as isize)),
                );
            }
        }
        if let Ok(hbig) = LoadImageW(
            Some(hmod.into()),
            PCWSTR(std::ptr::without_provenance(1)),
            IMAGE_ICON,
            big_sz,
            big_sz,
            LR_SHARED,
        ) {
            if !hbig.is_invalid() {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(ICON_BIG as usize)),
                    Some(LPARAM(hbig.0 as isize)),
                );
            }
        }
    }
}

fn apply_dwm_rounded_and_theme(hwnd: HWND, dark: bool) {
    // SAFETY: Applies Windows 11 DWM rounded corners, dark frame, and 1px shadow margin.
    unsafe {
        let margins = MARGINS {
            cxLeftWidth: 1,
            cxRightWidth: 1,
            cyTopHeight: 1,
            cyBottomHeight: 1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            std::ptr::from_ref(&corner).cast(),
            std::mem::size_of_val(&corner) as u32,
        );
        let dark_val: i32 = i32::from(dark);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            std::ptr::from_ref(&dark_val).cast(),
            std::mem::size_of_val(&dark_val) as u32,
        );
    }
}

/// Positions the 380x520 Compact Quick-Paste Widget near the cursor (or bottom-right above the taskbar
/// if cursor is near origin), strictly clamped inside the active monitor's `rcWork`.
fn position_widget_in_work_area(hwnd: HWND) {
    // SAFETY: Queries cursor monitor work area & DPI to clamp the widget neatly inside `rcWork`.
    unsafe {
        let mut pt = POINT::default();
        let has_cursor = GetCursorPos(&mut pt).is_ok();
        let hmon = if has_cursor {
            MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST)
        };
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return;
        }
        let work = mi.rcWork;
        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi > 0 { dpi as f64 / 96.0 } else { 1.0 };
        let phys_w = (380.0 * scale).round() as i32;
        let phys_h = (520.0 * scale).round() as i32;
        let margin = (14.0 * scale).round() as i32;

        let max_x = (work.right - phys_w - margin).max(work.left + margin);
        let max_y = (work.bottom - phys_h - margin).max(work.top + margin);

        let (x, y) = if !has_cursor || (pt.x <= work.left + 8 && pt.y <= work.top + 8) {
            // Default clean bottom-right position just above the taskbar
            (max_x, max_y)
        } else {
            let desired_x = pt.x - phys_w / 2;
            let desired_y = pt.y - (28.0 * scale).round() as i32;
            (
                desired_x.clamp(work.left + margin, max_x),
                desired_y.clamp(work.top + margin, max_y),
            )
        };

        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            phys_w,
            phys_h,
            SWP_FRAMECHANGED | SWP_SHOWWINDOW,
        );
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
}

unsafe extern "system" fn widget_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Borderless-caption Win11 DWM rounded corners: eliminate non-client chrome while keeping WS_THICKFRAME
    if msg == WM_NCCALCSIZE && wparam.0 != 0 {
        return LRESULT(0);
    }
    // Keep Widget fixed-size (no accidental resize borders from WS_THICKFRAME)
    if msg == WM_NCHITTEST {
        return LRESULT(HTCLIENT as isize);
    }
    if msg == WM_ACTIVATE && (wparam.0 & 0xFFFF) == 0 {
        let now_ms = now_epoch_ms().max(0) as u64;
        let shown_ms = WIDGET_SHOWN_EPOCH_MS.load(Ordering::Relaxed);
        if now_ms.saturating_sub(shown_ms) > 200 {
            let mut other_same_pid = false;
            if lparam.0 != 0 {
                let mut pid = 0u32;
                GetWindowThreadProcessId(HWND(lparam.0 as *mut _), Some(&mut pid));
                if pid == std::process::id() {
                    other_same_pid = true;
                }
            }
            if !other_same_pid {
                let _ = slint::invoke_from_event_loop(|| {
                    let _ = slint::quit_event_loop();
                });
            }
        }
    }

    let orig = ORIG_WIDGET_WNDPROC.load(Ordering::Relaxed);
    if orig != 0 {
        let orig_fn: WNDPROC = Some(std::mem::transmute::<
            isize,
            unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        >(orig));
        CallWindowProcW(orig_fn, hwnd, msg, wparam, lparam)
    } else {
        LRESULT(0)
    }
}

unsafe extern "system" fn main_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCALCSIZE && wparam.0 != 0 {
        // When maximized with WS_THICKFRAME, inset by the invisible DWM resize border so content aligns with rcWork
        if IsZoomed(hwnd).as_bool() {
            let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
            let dpi = GetDpiForWindow(hwnd).max(96);
            let pad = GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
            let fx = GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + pad;
            let fy = GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + pad;
            params.rgrc[0].left += fx;
            params.rgrc[0].top += fy;
            params.rgrc[0].right -= fx;
            params.rgrc[0].bottom -= fy;
        }
        return LRESULT(0);
    }

    let orig = ORIG_MAIN_WNDPROC.load(Ordering::Relaxed);
    if orig != 0 {
        let orig_fn: WNDPROC = Some(std::mem::transmute::<
            isize,
            unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        >(orig));
        CallWindowProcW(orig_fn, hwnd, msg, wparam, lparam)
    } else {
        LRESULT(0)
    }
}

fn configure_widget_hwnd(hwnd: HWND, dark: bool, enable_focus_dismiss: bool) {
    WIDGET_SHOWN_EPOCH_MS.store(now_epoch_ms().max(0) as u64, Ordering::SeqCst);
    // SAFETY: Adds WS_THICKFRAME so Windows 11 DWM honors DWMWCP_ROUND, then strips non-client chrome via WM_NCCALCSIZE.
    unsafe {
        if ORIG_WIDGET_WNDPROC.load(Ordering::Relaxed) == 0 {
            let prev = SetWindowLongPtrW(
                hwnd,
                GWLP_WNDPROC,
                widget_subclass_proc as *const () as isize,
            );
            if prev != 0 {
                ORIG_WIDGET_WNDPROC.store(prev, Ordering::SeqCst);
            }
        }
        let cur_style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let new_style = cur_style | (WS_POPUP.0 as isize) | (WS_THICKFRAME.0 as isize);
        let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, new_style);
        apply_embedded_window_icon(hwnd);
        apply_dwm_rounded_and_theme(hwnd, dark);
        position_widget_in_work_area(hwnd);
        if !enable_focus_dismiss {
            // Keep shown timestamp far in future during automated benchmarks
            WIDGET_SHOWN_EPOCH_MS.store(u64::MAX / 2, Ordering::SeqCst);
        }
    }
}

fn configure_main_hwnd(hwnd: HWND, dark: bool) {
    // SAFETY: Enables WS_THICKFRAME + Snap/Maximize styles with zero-chrome WM_NCCALCSIZE for true Win11 DWM rounded corners.
    unsafe {
        if ORIG_MAIN_WNDPROC.load(Ordering::Relaxed) == 0 {
            let prev =
                SetWindowLongPtrW(hwnd, GWLP_WNDPROC, main_subclass_proc as *const () as isize);
            if prev != 0 {
                ORIG_MAIN_WNDPROC.store(prev, Ordering::SeqCst);
            }
        }
        let cur_style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let new_style = cur_style
            | (WS_THICKFRAME.0 as isize)
            | (WS_MAXIMIZEBOX.0 as isize)
            | (WS_MINIMIZEBOX.0 as isize)
            | (WS_SYSMENU.0 as isize);
        let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, new_style);
        apply_embedded_window_icon(hwnd);
        apply_dwm_rounded_and_theme(hwnd, dark);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = SetForegroundWindow(hwnd);
    }
}

fn shell_open_target(target: &str) {
    if target.is_empty() || target.starts_with("virtual://") {
        return;
    }
    let wide = to_wide(target);
    // SAFETY: Invokes standard Windows shell handler for opening files or URLs.
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn shell_open_folder_select(path: &str) {
    if path.is_empty() || path.starts_with("virtual://") {
        return;
    }
    let arg = format!("/select,\"{path}\"");
    let wide_arg = to_wide(&arg);
    // SAFETY: Opens File Explorer highlighting the selected file or folder.
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            w!("explorer.exe"),
            PCWSTR(wide_arg.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

// =============================================================================
// BACKGROUND WORKER CHANNELS (ZERO UI-THREAD STALLS)
// =============================================================================

enum AsyncDecodeJob {
    CardThumb {
        generation: u64,
        item_id: i64,
        path: String,
    },
    VideoThumbIpc {
        generation: u64,
        item_id: i64,
        pipe: String,
    },
    InspectorFull {
        generation: u64,
        item_id: i64,
        vault_dir: PathBuf,
        primary_path: Option<String>,
        blob_hash: Option<String>,
        encrypted: bool,
        thumb_path: Option<String>,
    },
}

struct AsyncIpcDispatcher {
    tx: mpsc::Sender<IpcRequest>,
}

impl AsyncIpcDispatcher {
    fn spawn(pipe: String) -> Self {
        let (tx, rx) = mpsc::channel::<IpcRequest>();
        let _ = std::thread::Builder::new()
            .name("clipvault-ui-ipc".into())
            .stack_size(128 * 1024)
            .spawn(move || {
                while let Ok(req) = rx.recv() {
                    let _ = call_ipc(&pipe, &req, Duration::from_secs(2));
                }
            });
        Self { tx }
    }

    fn send(&self, req: IpcRequest) {
        let _ = self.tx.send(req);
    }
}

struct PolledStateDelta {
    should_close: bool,
    switch_mode: Option<UiLaunchMode>,
    seq_changed: bool,
    paused: bool,
    dark_theme: bool,
    language: String,
}

fn spawn_background_poller<F>(
    pipe: String,
    stop: Arc<AtomicBool>,
    init_seq: u32,
    init_paused: bool,
    init_dark: bool,
    init_lang: String,
    on_change: F,
) where
    F: Fn(PolledStateDelta) + Send + 'static,
{
    let _ = std::thread::Builder::new()
        .name("clipvault-ui-poll".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            let mut last_seq = init_seq;
            let mut last_paused = init_paused;
            let mut last_dark = init_dark;
            let mut last_lang = init_lang;

            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(240));
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(IpcResponse::UiPollState {
                    should_close,
                    switch_mode,
                    last_clipboard_seq,
                    paused,
                    dark_theme,
                    language,
                }) = call_ipc(&pipe, &IpcRequest::PollUiState, Duration::from_millis(450))
                {
                    let seq_changed = last_clipboard_seq != last_seq;
                    let changed = should_close
                        || switch_mode.is_some()
                        || seq_changed
                        || paused != last_paused
                        || dark_theme != last_dark
                        || language != last_lang;
                    if changed {
                        last_seq = last_clipboard_seq;
                        last_paused = paused;
                        last_dark = dark_theme;
                        last_lang = language.clone();
                        on_change(PolledStateDelta {
                            should_close,
                            switch_mode,
                            seq_changed,
                            paused,
                            dark_theme,
                            language,
                        });
                        if should_close {
                            break;
                        }
                    }
                }
            }
        });
}

// =============================================================================
// SHARED UI CONTROLLER & ITEM BUILDERS
// =============================================================================

struct UiController {
    pipe: String,
    vault_dir: PathBuf,
    ro_storage: Option<VaultStorage>,
    ipc_tx: AsyncIpcDispatcher,
    decode_tx: mpsc::Sender<AsyncDecodeJob>,
    active_filter: SidebarFilter,
    search: String,
    language: String,
    total_matching: usize,
    current_items: Vec<HistoryItemSummary>,
    model: Rc<VecModel<UiHistoryItem>>,
    generation: u64,
    loading_more: bool,
    selected_id: i64,
    selected_primary_path: String,
    selected_image_blob_hash: Option<String>,
    selected_image_encrypted: bool,
    selected_image_path: Option<String>,
    close_after_pasting: bool,
    thumbs: BoundedThumbnailCache,
    in_flight_thumbs: HashSet<i64>,
    requested_video_thumbs: HashSet<i64>,
    hwnd: Option<HWND>,
}

impl UiController {
    fn query_page(
        &self,
        filter: SidebarFilter,
        search: &str,
        offset: usize,
        limit: usize,
    ) -> (usize, Vec<HistoryItemSummary>) {
        if let Some(ref ro) = self.ro_storage {
            if let Ok(res) = ro.query_items_page(filter, search, offset, limit) {
                return res;
            }
        }
        match call_ipc(
            &self.pipe,
            &IpcRequest::QueryItems {
                filter,
                search: search.to_string(),
                offset,
                limit,
            },
            Duration::from_secs(2),
        ) {
            Ok(IpcResponse::ItemsPage {
                total_matching,
                items,
            }) => (total_matching, items),
            _ => (0, Vec::new()),
        }
    }

    fn load_detail(&self, item_id: i64) -> Option<HistoryItemDetail> {
        if let Some(ref ro) = self.ro_storage {
            if let Ok(d) = ro.get_item_detail(item_id) {
                return Some(d);
            }
        }
        match call_ipc(
            &self.pipe,
            &IpcRequest::GetItemDetail { item_id },
            Duration::from_secs(2),
        ) {
            Ok(IpcResponse::ItemDetail(d)) => Some(*d),
            _ => None,
        }
    }

    fn primary_file_path_for_item(&self, item_id: i64) -> Option<String> {
        let d = self.load_detail(item_id)?;
        d.files.first().map(|f| f.original_path.clone())
    }

    fn open_selected_preview_or_file(&self) {
        if !self.selected_primary_path.is_empty() {
            shell_open_target(&self.selected_primary_path);
            return;
        }
        // For screenshots / images stored as `.bin` or DPAPI-encrypted blobs, materialize to a temp `.png` for Photos
        let png_bytes_opt = if self.selected_image_encrypted {
            if let (Some(ref ro), Some(ref hash)) =
                (&self.ro_storage, &self.selected_image_blob_hash)
            {
                ro.blobs().get_blob(hash, true).ok()
            } else {
                None
            }
        } else if let Some(ref path) = self.selected_image_path {
            std::fs::read(path).ok()
        } else {
            None
        };
        if let Some(bytes) = png_bytes_opt {
            let preview_png = std::env::temp_dir().join("clipvault_preview.png");
            if std::fs::write(&preview_png, bytes).is_ok() {
                shell_open_target(&preview_png.to_string_lossy());
            }
        }
    }
}

fn filter_from_key(key: &str, col_id: i32) -> SidebarFilter {
    match key {
        "text" => SidebarFilter::Text,
        "images" => SidebarFilter::Images,
        "screenshots" => SidebarFilter::Screenshots,
        "files" => SidebarFilter::Files,
        "videos" => SidebarFilter::Videos,
        "links" => SidebarFilter::Links,
        "favorites" => SidebarFilter::Favorites,
        "pinned" => SidebarFilter::Pinned,
        "collections" if col_id >= 0 => SidebarFilter::Collection(col_id as i64),
        _ => SidebarFilter::All,
    }
}

fn heading_for_filter(
    key: &str,
    col_id: i32,
    collections: &[CollectionRecord],
    items: &[HistoryItemSummary],
) -> String {
    match key {
        "images" => "Images".into(),
        "videos" => "Videos".into(),
        "files" => "Files".into(),
        "text" => "Text".into(),
        "links" => "Links".into(),
        "pinned" => "Pinned".into(),
        "collections" => collections
            .iter()
            .find(|c| c.id == col_id as i64)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "Collections".to_string()),
        _ => items
            .first()
            .map(|i| {
                if i.date_group == "Pinned" {
                    "Today".to_string()
                } else {
                    i.date_group.clone()
                }
            })
            .unwrap_or_else(|| "Today".to_string()),
    }
}

fn collections_to_ui(cols: &[CollectionRecord]) -> Vec<UiCollectionItem> {
    cols.iter()
        .map(|c| UiCollectionItem {
            id: c.id as i32,
            name: SharedString::from(c.name.as_str()),
            color: parse_hex_color(&c.color),
            count: c.item_count as i32,
        })
        .collect()
}

/// Converts summaries into `UiHistoryItem` WITHOUT blocking the UI thread on disk image decoding.
/// Uses cached `slint::Image` hits immediately and queues cache misses to the background decode worker.
fn build_ui_history_items_nonblocking(
    ctrl: &mut UiController,
    items: &[HistoryItemSummary],
) -> Vec<UiHistoryItem> {
    let now_ms = now_epoch_ms();
    let gen = ctrl.generation;
    let mut out = Vec::with_capacity(items.len());

    for item in items {
        let kind = match item.category {
            ContentCategory::Screenshot => "screenshot",
            ContentCategory::Image => "image",
            ContentCategory::Videos => "video",
            ContentCategory::Files => "files",
            ContentCategory::Links => "link",
            ContentCategory::Text => "text",
        };

        // Fast LRU cache lookup ONLY — never decode images synchronously on the UI thread!
        let mut thumb_img: Option<Image> = None;
        if let Some(ref tp) = item.thumb_path {
            if let Some(hit) = ctrl.thumbs.get_cached(tp) {
                thumb_img = Some(hit);
            } else if ctrl.in_flight_thumbs.insert(item.id) {
                let _ = ctrl.decode_tx.send(AsyncDecodeJob::CardThumb {
                    generation: gen,
                    item_id: item.id,
                    path: tp.clone(),
                });
            }
        } else if item.category == ContentCategory::Videos
            && ctrl.requested_video_thumbs.insert(item.id)
        {
            let _ = ctrl.decode_tx.send(AsyncDecodeJob::VideoThumbIpc {
                generation: gen,
                item_id: item.id,
                pipe: ctrl.pipe.clone(),
            });
        }

        let has_thumb = thumb_img.is_some();
        let rel_time = format_relative_time(&ctrl.language, item.last_copied_at_ms, now_ms);
        let size_clean = format_bytes_clean(item.byte_size);
        let app_clean = friendly_source_app(&item.source_app);

        let (title, line2, card_footer_title, card_footer_sub, preview_body) = match item.category {
            ContentCategory::Screenshot | ContentCategory::Image => {
                let tag = if item.category == ContentCategory::Screenshot {
                    "Screenshot"
                } else {
                    "Image"
                };
                let dims_size = if item.image_width > 0 && item.image_height > 0 {
                    format!(
                        "{}×{} · {}",
                        item.image_width, item.image_height, size_clean
                    )
                } else {
                    size_clean.clone()
                };
                let footer_t = if item.source_app.is_empty() {
                    format!("{tag} · {rel_time}")
                } else {
                    format!("{tag} · {rel_time} · {app_clean}")
                };
                (
                    tag.to_string(),
                    dims_size,
                    footer_t,
                    String::new(),
                    String::new(),
                )
            }
            ContentCategory::Videos => (
                item.title.clone(),
                format!("{size_clean} · Video file"),
                item.title.clone(),
                format!("{size_clean} · {rel_time}"),
                String::new(),
            ),
            ContentCategory::Files => {
                let names_preview: String = item
                    .text_preview
                    .lines()
                    .take(3)
                    .map(|p| {
                        Path::new(p)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(p)
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let title_str = if item.file_count > 1 {
                    format!("{} files selected", item.file_count)
                } else {
                    item.title.clone()
                };
                let l2 = if names_preview.is_empty() {
                    size_clean.clone()
                } else {
                    format!("{names_preview} · {size_clean}")
                };
                (
                    title_str,
                    l2,
                    item.title.clone(),
                    format!("{size_clean} · {rel_time}"),
                    String::new(),
                )
            }
            ContentCategory::Links => {
                let host = extract_url_host(&item.title);
                (
                    item.title.clone(),
                    host.clone(),
                    item.title.clone(),
                    format!("{host} · {rel_time}"),
                    item.text_preview.chars().take(220).collect(),
                )
            }
            ContentCategory::Text => {
                let mut lines = item
                    .text_preview
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty());
                let l1 = lines.next().unwrap_or(&item.title).to_string();
                let l2 = lines.next().unwrap_or("").to_string();
                let footer_t = if item.source_app.is_empty() {
                    format!("Text · {rel_time}")
                } else {
                    format!("{app_clean} · {rel_time}")
                };
                (
                    l1,
                    l2,
                    footer_t,
                    String::new(),
                    item.text_preview.chars().take(260).collect(),
                )
            }
        };

        let mut badges: Vec<String> = Vec::new();
        if item.category == ContentCategory::Files {
            for line in item.text_preview.lines().take(4) {
                let ext = Path::new(line)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("FILE")
                    .to_ascii_uppercase();
                badges.push(ext.chars().take(4).collect());
            }
            if badges.is_empty() {
                badges.push("FILE".into());
            }
        }
        let file_count_label = if item.file_count > 1 {
            format!("{} files selected", item.file_count)
        } else if item.file_count == 1 {
            "1 file".into()
        } else {
            String::new()
        };

        out.push(UiHistoryItem {
            id: item.id as i32,
            kind: SharedString::from(kind),
            title: SharedString::from(title),
            line2: SharedString::from(line2),
            time_label: SharedString::from(rel_time),
            card_footer_title: SharedString::from(card_footer_title),
            card_footer_sub: SharedString::from(card_footer_sub),
            preview_body: SharedString::from(preview_body),
            file_badge_1: SharedString::from(badges.first().map(String::as_str).unwrap_or("")),
            file_badge_2: SharedString::from(badges.get(1).map(String::as_str).unwrap_or("")),
            file_badge_3: SharedString::from(badges.get(2).map(String::as_str).unwrap_or("")),
            file_badge_4: SharedString::from(badges.get(3).map(String::as_str).unwrap_or("")),
            file_count_label: SharedString::from(file_count_label),
            collection_id: item.collection_id.map(|v| v as i32).unwrap_or(-1),
            is_pinned: item.is_pinned,
            is_sensitive: item.is_sensitive,
            has_rich_text: matches!(
                item.category,
                ContentCategory::Text | ContentCategory::Links
            ),
            has_thumb,
            thumb: thumb_img.unwrap_or_default(),
        });
    }

    out
}

fn patch_card_thumbnail(
    ctrl: &mut UiController,
    generation: u64,
    item_id: i64,
    cache_key: String,
    rgba: DecodedRgba,
) {
    ctrl.in_flight_thumbs.remove(&item_id);
    let img = rgba.into_slint_image();
    ctrl.thumbs.insert_decoded(cache_key, img.clone());
    if ctrl.generation != generation {
        return;
    }
    let count = ctrl.model.row_count();
    for idx in 0..count {
        if let Some(mut row) = ctrl.model.row_data(idx) {
            if row.id == item_id as i32 {
                row.has_thumb = true;
                row.thumb = img;
                ctrl.model.set_row_data(idx, row);
                break;
            }
        }
    }
}

fn fetch_bootstrap(pipe: &str) -> Option<BootstrapState> {
    match call_ipc(pipe, &IpcRequest::GetBootstrapState, Duration::from_secs(2)) {
        Ok(IpcResponse::Bootstrap(b)) => Some(*b),
        _ => None,
    }
}

fn spawn_async_decoder_thread<FThumb, FInsp>(
    on_thumb_ready: FThumb,
    on_inspector_ready: FInsp,
) -> mpsc::Sender<AsyncDecodeJob>
where
    FThumb: Fn(u64, i64, String, DecodedRgba) + Send + 'static,
    FInsp: Fn(u64, i64, DecodedRgba) + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<AsyncDecodeJob>();
    let _ = std::thread::Builder::new()
        .name("clipvault-ui-img".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            while let Ok(job) = rx.recv() {
                match job {
                    AsyncDecodeJob::CardThumb {
                        generation,
                        item_id,
                        path,
                    } => {
                        if let Some(rgba) =
                            decode_rgba_file_bounded(Path::new(&path), THUMB_MAX_W, THUMB_MAX_H)
                        {
                            on_thumb_ready(generation, item_id, path, rgba);
                        }
                    }
                    AsyncDecodeJob::VideoThumbIpc {
                        generation,
                        item_id,
                        pipe,
                    } => {
                        if let Ok(IpcResponse::VideoThumbnail {
                            thumb_path: Some(tp),
                        }) = call_ipc(
                            &pipe,
                            &IpcRequest::RequestVideoThumbnail { item_id },
                            Duration::from_secs(2),
                        ) {
                            if let Some(rgba) =
                                decode_rgba_file_bounded(Path::new(&tp), THUMB_MAX_W, THUMB_MAX_H)
                            {
                                on_thumb_ready(generation, item_id, tp, rgba);
                            }
                        }
                    }
                    AsyncDecodeJob::InspectorFull {
                        generation,
                        item_id,
                        vault_dir,
                        primary_path,
                        blob_hash,
                        encrypted,
                        thumb_path,
                    } => {
                        let mut decoded: Option<DecodedRgba> = None;
                        if encrypted {
                            if let (Ok(blobs), Some(ref h)) =
                                (BlobStore::new(&vault_dir), &blob_hash)
                            {
                                if let Ok(plain) = blobs.get_blob(h, true) {
                                    decoded = decode_rgba_bytes_bounded(
                                        &plain,
                                        INSPECTOR_IMAGE_MAX_W,
                                        INSPECTOR_IMAGE_MAX_H,
                                    );
                                }
                            }
                        }
                        if decoded.is_none() {
                            if let Some(ref p) = primary_path {
                                decoded = decode_rgba_file_bounded(
                                    Path::new(p),
                                    INSPECTOR_IMAGE_MAX_W,
                                    INSPECTOR_IMAGE_MAX_H,
                                );
                            }
                        }
                        if decoded.is_none() {
                            if let Some(ref tp) = thumb_path {
                                decoded = decode_rgba_file_bounded(
                                    Path::new(tp),
                                    INSPECTOR_IMAGE_MAX_W,
                                    INSPECTOR_IMAGE_MAX_H,
                                );
                            }
                        }
                        if let Some(rgba) = decoded {
                            on_inspector_ready(generation, item_id, rgba);
                        }
                    }
                }
            }
        });
    tx
}

// =============================================================================
// MODE A RUNNER: COMPACT QUICK-PASTE WIDGET
// =============================================================================

fn reload_widget_items(win: &WidgetWindow, ctrl: &mut UiController) {
    ctrl.generation = ctrl.generation.wrapping_add(1);
    ctrl.in_flight_thumbs.clear();
    ctrl.loading_more = false;

    let (total, items) = ctrl.query_page(ctrl.active_filter, &ctrl.search, 0, PAGE_SIZE);
    ctrl.total_matching = total;
    ctrl.current_items = items.clone();

    if !ctrl.current_items.iter().any(|i| i.id == ctrl.selected_id) {
        ctrl.selected_id = ctrl.current_items.first().map(|i| i.id).unwrap_or(-1);
    }
    win.set_selected_item_id(ctrl.selected_id as i32);
    win.set_has_more_items(ctrl.current_items.len() < total);

    let ui_items = build_ui_history_items_nonblocking(ctrl, &items);
    ctrl.model.set_vec(ui_items);
}

fn load_more_widget_items(win: &WidgetWindow, ctrl: &mut UiController) {
    if ctrl.loading_more || ctrl.current_items.len() >= ctrl.total_matching {
        return;
    }
    ctrl.loading_more = true;
    let offset = ctrl.current_items.len();
    let (total, next_items) = ctrl.query_page(ctrl.active_filter, &ctrl.search, offset, PAGE_SIZE);
    ctrl.total_matching = total;
    if !next_items.is_empty() {
        let ui_more = build_ui_history_items_nonblocking(ctrl, &next_items);
        ctrl.current_items.extend(next_items);
        for u in ui_more {
            ctrl.model.push(u);
        }
    }
    win.set_has_more_items(ctrl.current_items.len() < ctrl.total_matching);
    ctrl.loading_more = false;
}

fn run_widget_mode(cli: CliArgs) {
    let bootstrap = fetch_bootstrap(&cli.pipe);
    let vault_dir = bootstrap
        .as_ref()
        .map(|b| PathBuf::from(&b.vault_dir))
        .unwrap_or_else(|| std::env::temp_dir().join("ClipVault"));
    let ro_storage = VaultStorage::open_read_only_bounded(&vault_dir).ok();

    let win = WidgetWindow::new().expect("Failed initializing ClipVault WidgetWindow");
    let dark_init = bootstrap.as_ref().map(|b| b.dark_theme).unwrap_or(true);
    let paused_init = bootstrap.as_ref().map(|b| b.paused).unwrap_or(false);
    let lang_init = bootstrap
        .as_ref()
        .map(|b| i18n::normalize_language(&b.language).to_string())
        .unwrap_or_else(|| "en".to_string());
    let close_after = bootstrap
        .as_ref()
        .map(|b| b.close_after_pasting)
        .unwrap_or(true);
    let init_seq = bootstrap
        .as_ref()
        .map(|b| b.last_clipboard_seq)
        .unwrap_or(0);

    let _ = slint::select_bundled_translation(&lang_init);

    if let Some(ref b) = bootstrap {
        win.set_dark_theme(b.dark_theme);
        win.set_monitoring_enabled(b.monitoring_enabled);
        win.set_paused(b.paused);
        win.set_shortcut_label(SharedString::from(b.shortcut_spec.as_str()));
        win.set_collections(ModelRc::from(Rc::new(VecModel::from(collections_to_ui(
            &b.collections,
        )))));
    }

    let model = Rc::new(VecModel::<UiHistoryItem>::default());
    win.set_items(ModelRc::from(Rc::clone(&model)));

    let ctrl_slot: Rc<RefCell<Option<Rc<RefCell<UiController>>>>> = Rc::new(RefCell::new(None));
    let ctrl_slot_thumb = Rc::clone(&ctrl_slot);
    // Keep a Send Weak pointer into event loop; we only touch `ctrl` on UI thread via invoke_from_event_loop!
    let (thumb_ready_tx, thumb_ready_rx) = mpsc::channel::<(u64, i64, String, DecodedRgba)>();
    let decode_tx = spawn_async_decoder_thread(
        move |gen, item_id, key, rgba| {
            let _ = thumb_ready_tx.send((gen, item_id, key, rgba));
        },
        |_gen, _item_id, _rgba| {},
    );

    let ctrl = Rc::new(RefCell::new(UiController {
        pipe: cli.pipe.clone(),
        vault_dir,
        ro_storage,
        ipc_tx: AsyncIpcDispatcher::spawn(cli.pipe.clone()),
        decode_tx,
        active_filter: SidebarFilter::All,
        search: String::new(),
        language: lang_init.clone(),
        total_matching: 0,
        current_items: Vec::new(),
        model,
        generation: 1,
        loading_more: false,
        selected_id: -1,
        selected_primary_path: String::new(),
        selected_image_blob_hash: None,
        selected_image_encrypted: false,
        selected_image_path: None,
        close_after_pasting: close_after,
        thumbs: BoundedThumbnailCache::new(MAX_CACHED_THUMBNAILS),
        in_flight_thumbs: HashSet::new(),
        requested_video_thumbs: HashSet::new(),
        hwnd: None,
    }));
    *ctrl_slot_thumb.borrow_mut() = Some(Rc::clone(&ctrl));

    // Lightweight UI-thread drain timer (16ms, non-blocking try_recv) to apply decoded thumbnails smoothly
    let thumb_drain_timer = Timer::default();
    {
        let ctrl_drain = Rc::clone(&ctrl);
        thumb_drain_timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            let mut processed = 0usize;
            while processed < 6 {
                match thumb_ready_rx.try_recv() {
                    Ok((gen, item_id, key, rgba)) => {
                        patch_card_thumbnail(&mut ctrl_drain.borrow_mut(), gen, item_id, key, rgba);
                        processed += 1;
                    }
                    Err(_) => break,
                }
            }
        });
    }

    reload_widget_items(&win, &mut ctrl.borrow_mut());

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_select_filter(move |key| {
            if let Some(w) = weak.upgrade() {
                w.set_active_filter_key(key.clone());
                let mut c = ctrl.borrow_mut();
                c.active_filter = filter_from_key(key.as_str(), -1);
                reload_widget_items(&w, &mut c);
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_search_changed(move |q| {
            if let Some(w) = weak.upgrade() {
                let mut c = ctrl.borrow_mut();
                c.search = q.to_string();
                reload_widget_items(&w, &mut c);
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_select_item(move |id| {
            if let Some(w) = weak.upgrade() {
                w.set_selected_item_id(id);
                ctrl.borrow_mut().selected_id = id as i64;
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_navigate_delta(move |delta| {
            if let Some(w) = weak.upgrade() {
                let mut c = ctrl.borrow_mut();
                if c.current_items.is_empty() {
                    return;
                }
                let cur_idx = c
                    .current_items
                    .iter()
                    .position(|i| i.id == c.selected_id)
                    .unwrap_or(0) as isize;
                let next_idx = (cur_idx + delta as isize)
                    .clamp(0, (c.current_items.len() as isize) - 1)
                    as usize;
                let new_id = c.current_items[next_idx].id;
                c.selected_id = new_id;
                w.set_selected_item_id(new_id as i32);
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_load_more_requested(move || {
            if let Some(w) = weak.upgrade() {
                load_more_widget_items(&w, &mut ctrl.borrow_mut());
            }
        });
    }

    {
        let ctrl = Rc::clone(&ctrl);
        win.on_paste_item(move |id, plain_only| {
            let (pipe, should_close) = {
                let c = ctrl.borrow();
                (c.pipe.clone(), c.close_after_pasting)
            };
            if id >= 0
                && matches!(
                    call_ipc(
                        &pipe,
                        &IpcRequest::RestoreItem {
                            item_id: id as i64,
                            plain_text_only: plain_only,
                            quick_paste: true,
                        },
                        Duration::from_secs(3),
                    ),
                    Ok(IpcResponse::Restored(_))
                )
                && should_close
            {
                let _ = slint::quit_event_loop();
            }
        });
    }

    {
        let ctrl = Rc::clone(&ctrl);
        win.on_copy_item(move |id, plain_only| {
            if id >= 0 {
                ctrl.borrow().ipc_tx.send(IpcRequest::RestoreItem {
                    item_id: id as i64,
                    plain_text_only: plain_only,
                    quick_paste: false,
                });
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_toggle_pin_item(move |id| {
            if let Some(w) = weak.upgrade() {
                let (pipe, currently_pinned) = {
                    let c = ctrl.borrow();
                    let p = c
                        .current_items
                        .iter()
                        .find(|i| i.id == id as i64)
                        .map(|i| i.is_pinned)
                        .unwrap_or(false);
                    (c.pipe.clone(), p)
                };
                if id >= 0 {
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::TogglePin {
                            item_id: id as i64,
                            pinned: !currently_pinned,
                        },
                        Duration::from_secs(2),
                    );
                    reload_widget_items(&w, &mut ctrl.borrow_mut());
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_assign_item_collection(move |id, col_id| {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                if id >= 0 {
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::AssignCollection {
                            item_id: id as i64,
                            collection_id: if col_id >= 0 {
                                Some(col_id as i64)
                            } else {
                                None
                            },
                        },
                        Duration::from_secs(2),
                    );
                    reload_widget_items(&w, &mut ctrl.borrow_mut());
                }
            }
        });
    }

    {
        let ctrl = Rc::clone(&ctrl);
        win.on_open_item_location(move |id| {
            if let Some(path) = ctrl.borrow().primary_file_path_for_item(id as i64) {
                shell_open_folder_select(&path);
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_delete_item(move |id| {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                if id >= 0 {
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::DeleteItem { item_id: id as i64 },
                        Duration::from_secs(2),
                    );
                    reload_widget_items(&w, &mut ctrl.borrow_mut());
                }
            }
        });
    }

    {
        let pipe = cli.pipe.clone();
        win.on_expand_to_library(move || {
            let _ = call_ipc(
                &pipe,
                &IpcRequest::OpenUiMode {
                    mode: UiLaunchMode::Library,
                },
                Duration::from_secs(2),
            );
            let _ = slint::quit_event_loop();
        });
    }

    {
        let pipe = cli.pipe.clone();
        win.on_open_settings(move || {
            let _ = call_ipc(
                &pipe,
                &IpcRequest::OpenUiMode {
                    mode: UiLaunchMode::Settings,
                },
                Duration::from_secs(2),
            );
            let _ = slint::quit_event_loop();
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_toggle_pause_requested(move || {
            if let Some(w) = weak.upgrade() {
                let next = !w.get_paused();
                w.set_paused(next);
                ctrl.borrow()
                    .ipc_tx
                    .send(IpcRequest::SetPaused { paused: next });
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_toggle_theme_requested(move || {
            if let Some(w) = weak.upgrade() {
                let next = !w.get_dark_theme();
                w.set_dark_theme(next);
                let c = ctrl.borrow();
                if let Some(hwnd) = c.hwnd {
                    apply_dwm_rounded_and_theme(hwnd, next);
                }
                c.ipc_tx.send(IpcRequest::UpdateTheme { dark_theme: next });
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_accept_privacy_consent(move |enable| {
            if let Some(w) = weak.upgrade() {
                w.set_monitoring_enabled(enable);
                ctrl.borrow().ipc_tx.send(IpcRequest::AcceptPrivacyConsent {
                    enable_monitoring: enable,
                });
            }
        });
    }

    win.on_dismiss_requested(|| {
        let _ = slint::quit_event_loop();
    });

    win.show().expect("Failed showing WidgetWindow");
    let enable_dismiss = cli.bench_scroll_pages.is_none() && !cli.bench_resize_sweep;
    if let Some(hwnd) = find_current_thread_hwnd() {
        ctrl.borrow_mut().hwnd = Some(hwnd);
        configure_widget_hwnd(hwnd, dark_init, enable_dismiss);
    } else {
        let ctrl_init = Rc::clone(&ctrl);
        Timer::single_shot(Duration::from_millis(10), move || {
            if let Some(hwnd) = find_current_thread_hwnd() {
                ctrl_init.borrow_mut().hwnd = Some(hwnd);
                configure_widget_hwnd(hwnd, dark_init, enable_dismiss);
            }
        });
    }

    ctrl.borrow().ipc_tx.send(IpcRequest::NotifyUiReady {
        ui_pid: std::process::id(),
    });

    // Background polling thread: zero UI-thread Named Pipe blocking!
    let poll_stop = Arc::new(AtomicBool::new(false));
    let (poll_tx, poll_rx) = mpsc::channel::<PolledStateDelta>();
    spawn_background_poller(
        cli.pipe.clone(),
        Arc::clone(&poll_stop),
        init_seq,
        paused_init,
        dark_init,
        lang_init,
        move |delta| {
            let _ = poll_tx.send(delta);
            let _ = slint::invoke_from_event_loop(|| {});
        },
    );

    let poll_drain_timer = Timer::default();
    {
        let weak = win.as_weak();
        let ctrl_poll = Rc::clone(&ctrl);
        poll_drain_timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            while let Ok(delta) = poll_rx.try_recv() {
                if delta.should_close {
                    let _ = slint::quit_event_loop();
                    return;
                }
                if let Some(w) = weak.upgrade() {
                    if w.get_paused() != delta.paused {
                        w.set_paused(delta.paused);
                    }
                    if w.get_dark_theme() != delta.dark_theme {
                        w.set_dark_theme(delta.dark_theme);
                        if let Some(hwnd) = ctrl_poll.borrow().hwnd {
                            apply_dwm_rounded_and_theme(hwnd, delta.dark_theme);
                        }
                    }
                    let mut c = ctrl_poll.borrow_mut();
                    let lang_changed = c.language != delta.language;
                    if lang_changed {
                        c.language = delta.language.clone();
                        let _ = slint::select_bundled_translation(&c.language);
                    }
                    if delta.seq_changed || lang_changed {
                        reload_widget_items(&w, &mut c);
                    }
                }
            }
        });
    }

    let _ = win.run();
    poll_stop.store(true, Ordering::SeqCst);
    let _ = call_ipc(
        &cli.pipe,
        &IpcRequest::NotifyUiClosing {
            ui_pid: std::process::id(),
        },
        Duration::from_millis(500),
    );
}

// =============================================================================
// MODE B, C & D RUNNER: FULL LIBRARY, SETTINGS & ABOUT WINDOW
// =============================================================================

fn apply_bootstrap_to_main(
    win: &MainWindow,
    b: &BootstrapState,
    ctrl: &mut UiController,
    collections_cache: &mut Vec<CollectionRecord>,
) {
    win.set_monitoring_enabled(b.monitoring_enabled);
    win.set_paused(b.paused);
    win.set_dark_theme(b.dark_theme);
    win.set_show_consent_modal(!b.monitoring_enabled);
    win.set_user_sidebar_expanded(b.sidebar_expanded);
    win.set_inspector_visible(b.inspector_visible);
    win.set_grid_mode(b.grid_mode);

    let lang = i18n::normalize_language(&b.language).to_string();
    ctrl.language = lang.clone();
    win.set_language_code(SharedString::from(lang.as_str()));
    win.set_language_label(SharedString::from(i18n::language_display_name(&lang)));
    let _ = slint::select_bundled_translation(&lang);

    win.set_shortcut_spec(SharedString::from(b.shortcut_spec.as_str()));
    win.set_shortcut_conflict_warning(SharedString::from(
        b.shortcut_conflict.as_deref().unwrap_or(""),
    ));
    win.set_compact_widget_on_shortcut(b.compact_widget_on_shortcut);
    win.set_close_after_pasting(b.close_after_pasting);
    win.set_start_with_windows(b.start_with_windows);
    win.set_ignore_password_managers(b.privacy.respect_os_exclude_signals);
    win.set_encrypt_saved_history(b.privacy.encrypt_blobs_dpapi);

    ctrl.close_after_pasting = b.close_after_pasting;
    *collections_cache = b.collections.clone();

    win.set_collections(ModelRc::from(Rc::new(VecModel::from(collections_to_ui(
        &b.collections,
    )))));
}

fn update_inspector_for_selected(win: &MainWindow, ctrl: &mut UiController) {
    if ctrl.selected_id < 0 {
        win.set_has_selection(false);
        ctrl.selected_primary_path.clear();
        ctrl.selected_image_blob_hash = None;
        ctrl.selected_image_encrypted = false;
        ctrl.selected_image_path = None;
        return;
    }

    let Some(detail) = ctrl.load_detail(ctrl.selected_id) else {
        win.set_has_selection(false);
        ctrl.selected_primary_path.clear();
        return;
    };

    let s = &detail.summary;
    let now_ms = now_epoch_ms();
    let rel_time = format_relative_time(&ctrl.language, s.last_copied_at_ms, now_ms);
    let size_clean = format_bytes_clean(s.byte_size);
    let app_clean = friendly_source_app(&s.source_app);

    let kind_str = match s.category {
        ContentCategory::Screenshot => "screenshot",
        ContentCategory::Image => "image",
        ContentCategory::Videos => "video",
        ContentCategory::Files => "files",
        ContentCategory::Links => "link",
        ContentCategory::Text => "text",
    };

    let title_display = match s.category {
        ContentCategory::Screenshot => "Screenshot".to_string(),
        ContentCategory::Image => "Image".to_string(),
        ContentCategory::Files if s.file_count > 1 => format!("{} files selected", s.file_count),
        _ => s.title.clone(),
    };

    // Single clean header subtitle: `Source · Time` (zero duplicated metadata line!)
    let subtitle = format!("{app_clean} · {rel_time}");

    let primary_path = detail
        .files
        .first()
        .map(|f| f.original_path.clone())
        .unwrap_or_default();
    ctrl.selected_primary_path = primary_path.clone();
    ctrl.selected_image_blob_hash = detail.primary_image_blob_hash.clone();
    ctrl.selected_image_encrypted = detail.primary_image_encrypted;
    ctrl.selected_image_path = detail.primary_image_path.clone();

    win.set_has_selection(true);
    win.set_detail_kind(SharedString::from(kind_str));
    win.set_detail_title(SharedString::from(title_display));
    win.set_detail_subtitle(SharedString::from(subtitle));
    win.set_detail_text_body(SharedString::from(if s.is_sensitive {
        "Protected item (encrypted on disk)"
    } else {
        s.text_preview.as_str()
    }));
    win.set_detail_primary_path(SharedString::from(primary_path.as_str()));
    win.set_detail_collection_id(s.collection_id.map(|v| v as i32).unwrap_or(-1));
    win.set_detail_is_pinned(s.is_pinned);
    win.set_detail_has_rich_text(detail.has_rich_text);
    win.set_detail_has_snapshot(s.has_snapshot);

    // Async full-resolution image load ONLY for the single selected item!
    // Show already-cached thumbnail immediately for zero flicker, then swap in full-res off UI thread.
    if matches!(
        s.category,
        ContentCategory::Screenshot | ContentCategory::Image | ContentCategory::Videos
    ) {
        let placeholder = s
            .thumb_path
            .as_deref()
            .and_then(|tp| ctrl.thumbs.get_cached(tp));
        win.set_detail_has_image(placeholder.is_some());
        win.set_detail_image(placeholder.unwrap_or_default());

        let _ = ctrl.decode_tx.send(AsyncDecodeJob::InspectorFull {
            generation: ctrl.generation,
            item_id: s.id,
            vault_dir: ctrl.vault_dir.clone(),
            primary_path: detail.primary_image_path.clone(),
            blob_hash: detail.primary_image_blob_hash.clone(),
            encrypted: detail.primary_image_encrypted,
            thumb_path: s.thumb_path.clone(),
        });

        if s.category == ContentCategory::Videos
            && s.thumb_path.is_none()
            && ctrl.requested_video_thumbs.insert(s.id)
        {
            let _ = ctrl.decode_tx.send(AsyncDecodeJob::VideoThumbIpc {
                generation: ctrl.generation,
                item_id: s.id,
                pipe: ctrl.pipe.clone(),
            });
        }
    } else {
        win.set_detail_has_image(false);
        win.set_detail_image(Image::default());
    }

    let file_rows: Vec<UiFileRow> = detail
        .files
        .iter()
        .map(|f| {
            let (status_label, status_kind) = if f.exists_now {
                ("Available", 0)
            } else if f.snapshot_blob_hash.is_some() {
                ("Saved copy", 1)
            } else {
                ("Missing", 2)
            };
            UiFileRow {
                file_name: SharedString::from(f.file_name.as_str()),
                original_path: SharedString::from(f.original_path.as_str()),
                size_label: SharedString::from(if f.is_dir {
                    "Folder".to_string()
                } else {
                    format_bytes_clean(f.file_size)
                }),
                status_label: SharedString::from(status_label),
                status_kind,
                is_dir: f.is_dir,
                is_video: f.is_video,
            }
        })
        .collect();
    win.set_detail_files(ModelRc::from(Rc::new(VecModel::from(file_rows))));

    // Non-duplicated 4-row metadata table: Size, Dimensions, Source, Copied
    let dimensions_value = if s.image_width > 0 && s.image_height > 0 {
        format!("{} × {} px", s.image_width, s.image_height)
    } else if s.file_count > 0 {
        if s.file_count == 1 {
            "1 file".to_string()
        } else {
            format!("{} files", s.file_count)
        }
    } else if !s.text_preview.is_empty() {
        format!("{} chars", s.text_preview.chars().count())
    } else {
        "—".to_string()
    };

    let copied_value = if s.copy_count > 1 {
        format!("{rel_time} ({}×)", s.copy_count)
    } else {
        rel_time
    };

    let meta_rows = vec![
        UiMetaRow {
            label: SharedString::from("Size"),
            value: SharedString::from(size_clean),
        },
        UiMetaRow {
            label: SharedString::from("Dimensions"),
            value: SharedString::from(dimensions_value),
        },
        UiMetaRow {
            label: SharedString::from("Source"),
            value: SharedString::from(app_clean),
        },
        UiMetaRow {
            label: SharedString::from("Copied"),
            value: SharedString::from(copied_value),
        },
    ];
    win.set_detail_meta_rows(ModelRc::from(Rc::new(VecModel::from(meta_rows))));
}

fn reload_library_items(
    win: &MainWindow,
    ctrl: &mut UiController,
    collections_cache: &[CollectionRecord],
) {
    ctrl.generation = ctrl.generation.wrapping_add(1);
    ctrl.in_flight_thumbs.clear();
    ctrl.loading_more = false;

    let filter_key = win.get_active_filter_key();
    let col_id = win.get_active_collection_id();

    // When in Collections view with no collection selected, show empty until a collection is chosen/created
    let (total_matching, items) = if filter_key == "collections" && col_id < 0 {
        (0, Vec::new())
    } else {
        ctrl.query_page(ctrl.active_filter, &ctrl.search, 0, PAGE_SIZE)
    };

    ctrl.total_matching = total_matching;
    ctrl.current_items = items.clone();

    if !ctrl.current_items.iter().any(|i| i.id == ctrl.selected_id) {
        ctrl.selected_id = ctrl.current_items.first().map(|i| i.id).unwrap_or(-1);
    }
    win.set_selected_item_id(ctrl.selected_id as i32);

    win.set_section_heading(SharedString::from(heading_for_filter(
        filter_key.as_str(),
        col_id,
        collections_cache,
        &ctrl.current_items,
    )));
    win.set_item_count_label(SharedString::from(i18n::format_item_count(
        &ctrl.language,
        total_matching,
    )));
    win.set_has_more_items(ctrl.current_items.len() < total_matching);

    let ui_items = build_ui_history_items_nonblocking(ctrl, &items);
    ctrl.model.set_vec(ui_items);
    update_inspector_for_selected(win, ctrl);
}

fn load_more_library_items(win: &MainWindow, ctrl: &mut UiController) {
    if ctrl.loading_more || ctrl.current_items.len() >= ctrl.total_matching {
        return;
    }
    ctrl.loading_more = true;
    let offset = ctrl.current_items.len();
    let (total, next_items) = ctrl.query_page(ctrl.active_filter, &ctrl.search, offset, PAGE_SIZE);
    ctrl.total_matching = total;
    if !next_items.is_empty() {
        let ui_more = build_ui_history_items_nonblocking(ctrl, &next_items);
        ctrl.current_items.extend(next_items);
        for u in ui_more {
            ctrl.model.push(u);
        }
    }
    win.set_has_more_items(ctrl.current_items.len() < ctrl.total_matching);
    ctrl.loading_more = false;
}

fn run_main_window_mode(cli: CliArgs) {
    let bootstrap = fetch_bootstrap(&cli.pipe);
    let vault_dir = bootstrap
        .as_ref()
        .map(|b| PathBuf::from(&b.vault_dir))
        .unwrap_or_else(|| std::env::temp_dir().join("ClipVault"));
    let ro_storage = VaultStorage::open_read_only_bounded(&vault_dir).ok();

    let win = MainWindow::new().expect("Failed initializing ClipVault MainWindow");
    if cli.mode == UiLaunchMode::Settings {
        win.set_active_view(SharedString::from("settings"));
    } else {
        win.set_active_view(SharedString::from("library"));
    }

    // Configure About page metadata (install channel via GetCurrentPackageFullName)
    let channel = detect_install_channel();
    win.set_app_version(SharedString::from(APP_VERSION));
    win.set_install_channel(SharedString::from(channel.label()));
    win.set_is_store_install(channel == InstallChannel::MicrosoftStore);

    let model = Rc::new(VecModel::<UiHistoryItem>::default());
    win.set_history_items(ModelRc::from(Rc::clone(&model)));

    let (thumb_ready_tx, thumb_ready_rx) = mpsc::channel::<(u64, i64, String, DecodedRgba)>();
    let (insp_ready_tx, insp_ready_rx) = mpsc::channel::<(u64, i64, DecodedRgba)>();
    let decode_tx = spawn_async_decoder_thread(
        move |gen, item_id, key, rgba| {
            let _ = thumb_ready_tx.send((gen, item_id, key, rgba));
        },
        move |gen, item_id, rgba| {
            let _ = insp_ready_tx.send((gen, item_id, rgba));
        },
    );

    let dark_init = bootstrap.as_ref().map(|b| b.dark_theme).unwrap_or(true);
    let paused_init = bootstrap.as_ref().map(|b| b.paused).unwrap_or(false);
    let init_seq = bootstrap
        .as_ref()
        .map(|b| b.last_clipboard_seq)
        .unwrap_or(0);
    let lang_init = bootstrap
        .as_ref()
        .map(|b| i18n::normalize_language(&b.language).to_string())
        .unwrap_or_else(|| "en".to_string());

    let ctrl = Rc::new(RefCell::new(UiController {
        pipe: cli.pipe.clone(),
        vault_dir,
        ro_storage,
        ipc_tx: AsyncIpcDispatcher::spawn(cli.pipe.clone()),
        decode_tx,
        active_filter: SidebarFilter::All,
        search: String::new(),
        language: lang_init.clone(),
        total_matching: 0,
        current_items: Vec::new(),
        model,
        generation: 1,
        loading_more: false,
        selected_id: -1,
        selected_primary_path: String::new(),
        selected_image_blob_hash: None,
        selected_image_encrypted: false,
        selected_image_path: None,
        close_after_pasting: true,
        thumbs: BoundedThumbnailCache::new(MAX_CACHED_THUMBNAILS),
        in_flight_thumbs: HashSet::new(),
        requested_video_thumbs: HashSet::new(),
        hwnd: None,
    }));
    let collections_cache: Rc<RefCell<Vec<CollectionRecord>>> = Rc::new(RefCell::new(Vec::new()));

    if let Some(ref b) = bootstrap {
        apply_bootstrap_to_main(
            &win,
            b,
            &mut ctrl.borrow_mut(),
            &mut collections_cache.borrow_mut(),
        );
    }
    reload_library_items(&win, &mut ctrl.borrow_mut(), &collections_cache.borrow());

    // Smooth non-blocking 16ms drain timer for background-decoded card thumbnails + full inspector image
    let img_drain_timer = Timer::default();
    {
        let weak = win.as_weak();
        let ctrl_drain = Rc::clone(&ctrl);
        img_drain_timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            let mut processed = 0usize;
            while processed < 6 {
                match thumb_ready_rx.try_recv() {
                    Ok((gen, item_id, key, rgba)) => {
                        patch_card_thumbnail(&mut ctrl_drain.borrow_mut(), gen, item_id, key, rgba);
                        processed += 1;
                    }
                    Err(_) => break,
                }
            }
            while let Ok((_gen, item_id, rgba)) = insp_ready_rx.try_recv() {
                if ctrl_drain.borrow().selected_id == item_id {
                    if let Some(w) = weak.upgrade() {
                        w.set_detail_has_image(true);
                        w.set_detail_image(rgba.into_slint_image());
                    }
                }
            }
        });
    }

    // Wire callbacks
    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        let cols_ref = Rc::clone(&collections_cache);
        win.on_select_filter(move |key, col_id| {
            if let Some(w) = weak.upgrade() {
                let effective_col = if key == "collections" && col_id < 0 {
                    cols_ref.borrow().first().map(|c| c.id as i32).unwrap_or(-1)
                } else {
                    col_id
                };
                w.set_active_filter_key(key.clone());
                w.set_active_collection_id(effective_col);
                let mut c = ctrl.borrow_mut();
                c.active_filter = filter_from_key(key.as_str(), effective_col);
                reload_library_items(&w, &mut c, &cols_ref.borrow());
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        let cols_ref = Rc::clone(&collections_cache);
        win.on_search_changed(move |q| {
            if let Some(w) = weak.upgrade() {
                let mut c = ctrl.borrow_mut();
                c.search = q.to_string();
                reload_library_items(&w, &mut c, &cols_ref.borrow());
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_select_item(move |id| {
            if let Some(w) = weak.upgrade() {
                w.set_selected_item_id(id);
                let mut c = ctrl.borrow_mut();
                c.selected_id = id as i64;
                update_inspector_for_selected(&w, &mut c);
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_navigate_delta(move |delta| {
            if let Some(w) = weak.upgrade() {
                let mut c = ctrl.borrow_mut();
                if c.current_items.is_empty() {
                    return;
                }
                let cur_idx = c
                    .current_items
                    .iter()
                    .position(|i| i.id == c.selected_id)
                    .unwrap_or(0) as isize;
                let next_idx = (cur_idx + delta as isize)
                    .clamp(0, (c.current_items.len() as isize) - 1)
                    as usize;
                let new_id = c.current_items[next_idx].id;
                c.selected_id = new_id;
                w.set_selected_item_id(new_id as i32);
                update_inspector_for_selected(&w, &mut c);
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_load_more_requested(move || {
            if let Some(w) = weak.upgrade() {
                load_more_library_items(&w, &mut ctrl.borrow_mut());
            }
        });
    }

    {
        let ctrl = Rc::clone(&ctrl);
        win.on_paste_item(move |id, plain_only| {
            let (pipe, close_after) = {
                let c = ctrl.borrow();
                (c.pipe.clone(), c.close_after_pasting)
            };
            if id >= 0
                && matches!(
                    call_ipc(
                        &pipe,
                        &IpcRequest::RestoreItem {
                            item_id: id as i64,
                            plain_text_only: plain_only,
                            quick_paste: true,
                        },
                        Duration::from_secs(3),
                    ),
                    Ok(IpcResponse::Restored(_))
                )
                && close_after
            {
                let _ = slint::quit_event_loop();
            }
        });
    }

    {
        let ctrl = Rc::clone(&ctrl);
        win.on_copy_item(move |id, plain_only| {
            if id >= 0 {
                ctrl.borrow().ipc_tx.send(IpcRequest::RestoreItem {
                    item_id: id as i64,
                    plain_text_only: plain_only,
                    quick_paste: false,
                });
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        let cols_ref = Rc::clone(&collections_cache);
        win.on_toggle_pin_item(move |id| {
            if let Some(w) = weak.upgrade() {
                let (pipe, cur_pinned) = {
                    let c = ctrl.borrow();
                    let p = c
                        .current_items
                        .iter()
                        .find(|i| i.id == id as i64)
                        .map(|i| i.is_pinned)
                        .unwrap_or(false);
                    (c.pipe.clone(), p)
                };
                if id >= 0 {
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::TogglePin {
                            item_id: id as i64,
                            pinned: !cur_pinned,
                        },
                        Duration::from_secs(2),
                    );
                    reload_library_items(&w, &mut ctrl.borrow_mut(), &cols_ref.borrow());
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        let cols_ref = Rc::clone(&collections_cache);
        win.on_assign_item_collection(move |id, col_id| {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                if id >= 0 {
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::AssignCollection {
                            item_id: id as i64,
                            collection_id: if col_id >= 0 {
                                Some(col_id as i64)
                            } else {
                                None
                            },
                        },
                        Duration::from_secs(2),
                    );
                    if let Some(b) = fetch_bootstrap(&pipe) {
                        apply_bootstrap_to_main(
                            &w,
                            &b,
                            &mut ctrl.borrow_mut(),
                            &mut cols_ref.borrow_mut(),
                        );
                    }
                    reload_library_items(&w, &mut ctrl.borrow_mut(), &cols_ref.borrow());
                }
            }
        });
    }

    {
        let ctrl = Rc::clone(&ctrl);
        win.on_open_item_location(move |id| {
            if let Some(path) = ctrl.borrow().primary_file_path_for_item(id as i64) {
                shell_open_folder_select(&path);
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        let cols_ref = Rc::clone(&collections_cache);
        win.on_delete_item(move |id| {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                if id >= 0 {
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::DeleteItem { item_id: id as i64 },
                        Duration::from_secs(2),
                    );
                    reload_library_items(&w, &mut ctrl.borrow_mut(), &cols_ref.borrow());
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        let cols_ref = Rc::clone(&collections_cache);
        win.on_snapshot_selected_files(move || {
            if let Some(w) = weak.upgrade() {
                let (id, pipe) = {
                    let c = ctrl.borrow();
                    (c.selected_id, c.pipe.clone())
                };
                if id >= 0 {
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::SnapshotFiles { item_id: id },
                        Duration::from_secs(5),
                    );
                    reload_library_items(&w, &mut ctrl.borrow_mut(), &cols_ref.borrow());
                }
            }
        });
    }

    {
        let ctrl = Rc::clone(&ctrl);
        win.on_open_selected_file(move || {
            ctrl.borrow().open_selected_preview_or_file();
        });
    }

    {
        let ctrl = Rc::clone(&ctrl);
        win.on_open_selected_folder(move || {
            let p = ctrl.borrow().selected_primary_path.clone();
            shell_open_folder_select(&p);
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        let cols_ref = Rc::clone(&collections_cache);
        win.on_create_collection_requested(move |name| {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                let created_id = match call_ipc(
                    &pipe,
                    &IpcRequest::CreateCollection {
                        name: name.to_string(),
                    },
                    Duration::from_secs(2),
                ) {
                    Ok(IpcResponse::CollectionCreated { collection_id }) => Some(collection_id),
                    _ => None,
                };
                if let Some(b) = fetch_bootstrap(&pipe) {
                    apply_bootstrap_to_main(
                        &w,
                        &b,
                        &mut ctrl.borrow_mut(),
                        &mut cols_ref.borrow_mut(),
                    );
                }
                if let Some(cid) = created_id {
                    w.set_active_collection_id(cid as i32);
                    let mut c = ctrl.borrow_mut();
                    c.active_filter = SidebarFilter::Collection(cid);
                    reload_library_items(&w, &mut c, &cols_ref.borrow());
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        let cols_ref = Rc::clone(&collections_cache);
        win.on_rename_collection_requested(move |col_id, new_name| {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::RenameCollection {
                        collection_id: col_id as i64,
                        name: new_name.to_string(),
                    },
                    Duration::from_secs(2),
                );
                if let Some(b) = fetch_bootstrap(&pipe) {
                    apply_bootstrap_to_main(
                        &w,
                        &b,
                        &mut ctrl.borrow_mut(),
                        &mut cols_ref.borrow_mut(),
                    );
                }
                reload_library_items(&w, &mut ctrl.borrow_mut(), &cols_ref.borrow());
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        let cols_ref = Rc::clone(&collections_cache);
        win.on_delete_collection_requested(move |col_id| {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::DeleteCollection {
                        collection_id: col_id as i64,
                    },
                    Duration::from_secs(2),
                );
                if let Some(b) = fetch_bootstrap(&pipe) {
                    apply_bootstrap_to_main(
                        &w,
                        &b,
                        &mut ctrl.borrow_mut(),
                        &mut cols_ref.borrow_mut(),
                    );
                }
                if w.get_active_collection_id() == col_id {
                    let next_cid = cols_ref.borrow().first().map(|c| c.id as i32).unwrap_or(-1);
                    w.set_active_collection_id(next_cid);
                    ctrl.borrow_mut().active_filter = filter_from_key("collections", next_cid);
                }
                reload_library_items(&w, &mut ctrl.borrow_mut(), &cols_ref.borrow());
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_toggle_pause_requested(move || {
            if let Some(w) = weak.upgrade() {
                let next = !w.get_paused();
                w.set_paused(next);
                ctrl.borrow()
                    .ipc_tx
                    .send(IpcRequest::SetPaused { paused: next });
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_toggle_theme_requested(move || {
            if let Some(w) = weak.upgrade() {
                let next = !w.get_dark_theme();
                w.set_dark_theme(next);
                let c = ctrl.borrow();
                if let Some(hwnd) = c.hwnd {
                    apply_dwm_rounded_and_theme(hwnd, next);
                }
                c.ipc_tx.send(IpcRequest::UpdateTheme { dark_theme: next });
            }
        });
    }

    {
        let ctrl = Rc::clone(&ctrl);
        win.on_layout_prefs_changed(move |sidebar_expanded, inspector_visible, grid_mode| {
            // Fire-and-forget off UI thread so toggling sidebar/inspector never stalls!
            ctrl.borrow().ipc_tx.send(IpcRequest::UpdateUiLayoutPrefs {
                sidebar_expanded,
                inspector_visible,
                grid_mode,
            });
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        let cols_ref = Rc::clone(&collections_cache);
        win.on_update_language_requested(move |code| {
            if let Some(w) = weak.upgrade() {
                let norm = i18n::normalize_language(code.as_str()).to_string();
                let _ = slint::select_bundled_translation(&norm);
                w.set_language_code(SharedString::from(norm.as_str()));
                w.set_language_label(SharedString::from(i18n::language_display_name(&norm)));
                let mut c = ctrl.borrow_mut();
                c.language = norm.clone();
                c.ipc_tx.send(IpcRequest::UpdateLanguage { language: norm });
                reload_library_items(&w, &mut c, &cols_ref.borrow());
            }
        });
    }

    {
        let weak = win.as_weak();
        let pipe = cli.pipe.clone();
        win.on_update_shortcut_requested(move |raw_spec| {
            if let Some(w) = weak.upgrade() {
                let normalized = normalize_shortcut_display(raw_spec.as_str());
                match call_ipc(
                    &pipe,
                    &IpcRequest::UpdateShortcut {
                        shortcut_spec: normalized.clone(),
                    },
                    Duration::from_secs(2),
                ) {
                    Ok(IpcResponse::Ok) => {
                        w.set_shortcut_spec(SharedString::from(normalized));
                        w.set_shortcut_conflict_warning(SharedString::default());
                    }
                    Ok(IpcResponse::Error(msg)) => {
                        w.set_shortcut_conflict_warning(SharedString::from(msg));
                    }
                    _ => {}
                }
            }
        });
    }

    {
        let ctrl = Rc::clone(&ctrl);
        win.on_update_popup_prefs(move |compact, close_after| {
            let mut c = ctrl.borrow_mut();
            c.close_after_pasting = close_after;
            c.ipc_tx.send(IpcRequest::UpdatePopupPrefs {
                compact_widget_on_shortcut: compact,
                close_after_pasting: close_after,
            });
        });
    }

    {
        let weak = win.as_weak();
        let pipe = cli.pipe.clone();
        win.on_set_start_with_windows(move |enabled| {
            if let Ok(IpcResponse::Error(_)) = call_ipc(
                &pipe,
                &IpcRequest::SetStartWithWindows { enabled },
                Duration::from_secs(2),
            ) {
                if let Some(w) = weak.upgrade() {
                    w.set_start_with_windows(!enabled);
                }
            }
        });
    }

    {
        let pipe = cli.pipe.clone();
        win.on_update_privacy_toggles(move |ignore_pw, encrypt| {
            let pipe_bg = pipe.clone();
            let _ = std::thread::Builder::new()
                .name("clipvault-ui-priv".into())
                .stack_size(128 * 1024)
                .spawn(move || {
                    if let Some(b) = fetch_bootstrap(&pipe_bg) {
                        let mut cfg = b.privacy;
                        cfg.respect_os_exclude_signals = ignore_pw;
                        cfg.encrypt_blobs_dpapi = encrypt;
                        let _ = call_ipc(
                            &pipe_bg,
                            &IpcRequest::UpdatePrivacyConfig { config: cfg },
                            Duration::from_secs(2),
                        );
                    }
                });
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        let cols_ref = Rc::clone(&collections_cache);
        win.on_clear_unpinned_requested(move || {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::ClearUnpinnedHistory,
                    Duration::from_secs(3),
                );
                reload_library_items(&w, &mut ctrl.borrow_mut(), &cols_ref.borrow());
            }
        });
    }

    {
        let weak = win.as_weak();
        win.on_check_updates_requested(move || {
            if channel == InstallChannel::MicrosoftStore {
                shell_open_target(STORE_UPDATES_URI);
                return;
            }
            let Some(w) = weak.upgrade() else { return };
            w.set_checking_updates(true);
            w.set_update_status_text(SharedString::from("Checking for updates..."));
            w.set_update_download_url(SharedString::default());
            let weak_bg = weak.clone();
            let _ = std::thread::Builder::new()
                .name("clipvault-ui-upd".into())
                .stack_size(192 * 1024)
                .spawn(move || {
                    let outcome = check_github_release_manual();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak_bg.upgrade() {
                            w.set_checking_updates(false);
                            match outcome {
                                UpdateCheckOutcome::UpToDate => {
                                    w.set_update_status_text(SharedString::from(
                                        "You're up to date.",
                                    ));
                                    w.set_update_download_url(SharedString::default());
                                }
                                UpdateCheckOutcome::UpdateAvailable { version, url } => {
                                    w.set_update_status_text(SharedString::from(format!(
                                        "Update available: {version}"
                                    )));
                                    w.set_update_download_url(SharedString::from(url));
                                }
                                UpdateCheckOutcome::Error(msg) => {
                                    w.set_update_status_text(SharedString::from(msg));
                                    w.set_update_download_url(SharedString::default());
                                }
                            }
                        }
                    });
                });
        });
    }

    win.on_open_external_url(|url| {
        shell_open_target(url.as_str());
    });

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        let cols_ref = Rc::clone(&collections_cache);
        win.on_accept_privacy_consent(move |enable| {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::AcceptPrivacyConsent {
                        enable_monitoring: enable,
                    },
                    Duration::from_secs(2),
                );
                if let Some(b) = fetch_bootstrap(&pipe) {
                    apply_bootstrap_to_main(
                        &w,
                        &b,
                        &mut ctrl.borrow_mut(),
                        &mut cols_ref.borrow_mut(),
                    );
                }
            }
        });
    }

    win.on_dismiss_requested(|| {
        let _ = slint::quit_event_loop();
    });

    win.show().expect("Failed showing MainWindow");
    if let Some(hwnd) = find_current_thread_hwnd() {
        ctrl.borrow_mut().hwnd = Some(hwnd);
        configure_main_hwnd(hwnd, dark_init);
    } else {
        let ctrl_init = Rc::clone(&ctrl);
        Timer::single_shot(Duration::from_millis(10), move || {
            if let Some(hwnd) = find_current_thread_hwnd() {
                ctrl_init.borrow_mut().hwnd = Some(hwnd);
                configure_main_hwnd(hwnd, dark_init);
            }
        });
    }

    ctrl.borrow().ipc_tx.send(IpcRequest::NotifyUiReady {
        ui_pid: std::process::id(),
    });

    // Optional automated benchmark paging mode (`--bench-scroll-pages N`)
    let bench_timer = Timer::default();
    if let Some(pages) = cli.bench_scroll_pages {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        let step = Rc::new(RefCell::new(1usize));
        bench_timer.start(TimerMode::Repeated, Duration::from_millis(45), move || {
            let cur = *step.borrow();
            if cur <= pages {
                if let Some(w) = weak.upgrade() {
                    load_more_library_items(&w, &mut ctrl.borrow_mut());
                }
                *step.borrow_mut() = cur + 1;
            }
        });
    }

    // Optional live drag-resize smoothness benchmark (`--bench-resize-sweep`)
    let resize_bench_timer = Timer::default();
    if cli.bench_resize_sweep {
        let ctrl_r = Rc::clone(&ctrl);
        let step = Rc::new(RefCell::new(0usize));
        let start_t = Rc::new(RefCell::new(None::<std::time::Instant>));
        let frame_times = Rc::new(RefCell::new(Vec::<f64>::with_capacity(64)));
        let last_t = Rc::new(RefCell::new(std::time::Instant::now()));
        resize_bench_timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            let mut s = step.borrow_mut();
            let now = std::time::Instant::now();
            if *s == 0 {
                *start_t.borrow_mut() = Some(now);
            } else {
                let dt_ms = now.duration_since(*last_t.borrow()).as_secs_f64() * 1000.0;
                frame_times.borrow_mut().push(dt_ms);
            }
            *last_t.borrow_mut() = now;

            if let Some(hwnd) = ctrl_r.borrow().hwnd {
                if *s < 60 {
                    // Smooth sweep from 820x560 up to 1720x1010 and back across 2/3/4 grid columns
                    let t = if *s < 30 {
                        *s as f64 / 29.0
                    } else {
                        (59 - *s) as f64 / 29.0
                    };
                    let w = (820.0 + t * 900.0).round() as i32;
                    let h = (560.0 + t * 450.0).round() as i32;
                    unsafe {
                        let _ = SetWindowPos(hwnd, None, 40, 40, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                    }
                    *s += 1;
                } else {
                    let mut times = frame_times.borrow().clone();
                    times.sort_by(|a, b| a.total_cmp(b));
                    let p50 = times.get(times.len() / 2).copied().unwrap_or(0.0);
                    let p95 = times
                        .get(((times.len() as f64) * 0.95) as usize)
                        .copied()
                        .unwrap_or(0.0);
                    let max_ms = times.last().copied().unwrap_or(0.0);
                    let total_ms = start_t
                        .borrow()
                        .map(|st| now.duration_since(st).as_secs_f64() * 1000.0)
                        .unwrap_or(0.0);
                    let out_path = std::env::temp_dir().join("clipvault_resize_bench.txt");
                    let _ = std::fs::write(
                        &out_path,
                        format!(
                            "backend={} steps={} total_ms={:.1} p50_ms={:.2} p95_ms={:.2} max_ms={:.2}\n",
                            std::env::var("SLINT_BACKEND").unwrap_or_default(),
                            times.len(),
                            total_ms,
                            p50,
                            p95,
                            max_ms
                        ),
                    );
                    let _ = slint::quit_event_loop();
                }
            }
        });
    }

    // Dedicated background polling thread: zero UI-thread Named Pipe blocking!
    let poll_stop = Arc::new(AtomicBool::new(false));
    let (poll_tx, poll_rx) = mpsc::channel::<PolledStateDelta>();
    spawn_background_poller(
        cli.pipe.clone(),
        Arc::clone(&poll_stop),
        init_seq,
        paused_init,
        dark_init,
        lang_init,
        move |delta| {
            let _ = poll_tx.send(delta);
            let _ = slint::invoke_from_event_loop(|| {});
        },
    );

    let poll_drain_timer = Timer::default();
    {
        let weak = win.as_weak();
        let ctrl_poll = Rc::clone(&ctrl);
        let cols_ref = Rc::clone(&collections_cache);
        poll_drain_timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            while let Ok(delta) = poll_rx.try_recv() {
                if delta.should_close {
                    let _ = slint::quit_event_loop();
                    return;
                }
                if let Some(w) = weak.upgrade() {
                    if let Some(m) = delta.switch_mode {
                        match m {
                            UiLaunchMode::Settings => {
                                w.set_active_view(SharedString::from("settings"));
                            }
                            UiLaunchMode::Library => {
                                w.set_active_view(SharedString::from("library"));
                            }
                            UiLaunchMode::Widget => {}
                        }
                        if let Some(hwnd) = ctrl_poll.borrow().hwnd {
                            unsafe {
                                let _ = SetForegroundWindow(hwnd);
                            }
                        }
                    }
                    if w.get_paused() != delta.paused {
                        w.set_paused(delta.paused);
                    }
                    if w.get_dark_theme() != delta.dark_theme {
                        w.set_dark_theme(delta.dark_theme);
                        if let Some(hwnd) = ctrl_poll.borrow().hwnd {
                            apply_dwm_rounded_and_theme(hwnd, delta.dark_theme);
                        }
                    }
                    let mut c = ctrl_poll.borrow_mut();
                    let lang_changed = c.language != delta.language;
                    if lang_changed {
                        c.language = delta.language.clone();
                        w.set_language_code(SharedString::from(c.language.as_str()));
                        w.set_language_label(SharedString::from(i18n::language_display_name(
                            &c.language,
                        )));
                        let _ = slint::select_bundled_translation(&c.language);
                    }
                    if delta.seq_changed || lang_changed {
                        reload_library_items(&w, &mut c, &cols_ref.borrow());
                    }
                }
            }
        });
    }

    let _ = win.run();
    poll_stop.store(true, Ordering::SeqCst);
    let _ = call_ipc(
        &cli.pipe,
        &IpcRequest::NotifyUiClosing {
            ui_pid: std::process::id(),
        },
        Duration::from_millis(500),
    );
}

fn main() {
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-software");
    }
    let cli = parse_args();
    match cli.mode {
        UiLaunchMode::Widget => run_widget_mode(cli),
        UiLaunchMode::Library | UiLaunchMode::Settings => run_main_window_mode(cli),
    }
}
