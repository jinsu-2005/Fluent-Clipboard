#![windows_subsystem = "windows"]
//! On-demand ClipVault Fluent Slint UI executable (`clipvault-ui.exe`).
//! Supports `--mode widget`, `--mode library`, and `--mode settings`.
//! Opens a bounded read-only SQLite WAL cache (`cache_size = -512; mmap_size = 0`) only while running
//! and exits completely on dismiss so 100% of UI memory returns to Windows.

use clipvault_core::model::{ContentCategory, FormatKind};
use clipvault_core::storage::{HistoryItemDetail, HistoryItemSummary, SidebarFilter, VaultStorage};
use clipvault_ipc::{
    call_ipc, default_pipe_name, normalize_shortcut_display, BootstrapState, IpcRequest,
    IpcResponse, UiLaunchMode,
};
use clipvault_ui::{
    decode_image_bytes_bounded, decode_image_file_bounded, extract_url_host, format_bytes_clean,
    format_relative_time, friendly_app_chip_label, friendly_source_app, now_epoch_ms,
    BoundedThumbnailCache, MainWindow, UiCollectionItem, UiExcludedApp, UiFileRow, UiGridRow,
    UiHistoryItem, UiMetaRow, WidgetWindow, INSPECTOR_IMAGE_MAX_H, INSPECTOR_IMAGE_MAX_W,
    MAX_CACHED_THUMBNAILS, PAGE_SIZE,
};
use slint::{ComponentHandle, Image, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::time::Duration;
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, EnumThreadWindows, GetCursorPos, GetWindowThreadProcessId, IsWindowVisible,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, GWLP_WNDPROC, HWND_TOPMOST,
    SWP_SHOWWINDOW, SW_SHOWNORMAL, WM_ACTIVATE, WNDPROC,
};

static ORIG_WIDGET_WNDPROC: AtomicIsize = AtomicIsize::new(0);
static WIDGET_SHOWN_EPOCH_MS: AtomicU64 = AtomicU64::new(0);

struct CliArgs {
    pipe: String,
    mode: UiLaunchMode,
    bench_scroll_pages: Option<usize>,
}

fn parse_args() -> CliArgs {
    let mut pipe = default_pipe_name();
    let mut mode = UiLaunchMode::Library;
    let mut bench_scroll_pages = None;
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
            _ => {}
        }
    }
    CliArgs {
        pipe,
        mode,
        bench_scroll_pages,
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn find_current_thread_hwnd() -> Option<HWND> {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if IsWindowVisible(hwnd).as_bool() {
            let slot = &mut *(lparam.0 as *mut Option<HWND>);
            if slot.is_none() {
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

fn apply_dwm_rounded_and_theme(hwnd: HWND, dark: bool) {
    // SAFETY: Applies standard Windows 11 DWM rounded corners and dark mode frame hint.
    unsafe {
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

fn position_widget_in_work_area(hwnd: HWND) {
    // SAFETY: Queries cursor monitor work area & DPI to clamp the 380x520 widget neatly on screen.
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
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

        let desired_x = pt.x - phys_w / 2;
        let desired_y = pt.y - (32.0 * scale).round() as i32;
        let max_x = (work.right - phys_w - margin).max(work.left + margin);
        let max_y = (work.bottom - phys_h - margin).max(work.top + margin);

        let x = desired_x.clamp(work.left + margin, max_x);
        let y = desired_y.clamp(work.top + margin, max_y);

        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            phys_w,
            phys_h,
            SWP_SHOWWINDOW,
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
    if msg == WM_ACTIVATE && (wparam.0 & 0xFFFF) == 0 {
        // WA_INACTIVE: close immediately when focus moves to an external window (ignore internal PopupWindow)
        let now_ms = now_epoch_ms().max(0) as u64;
        let shown_ms = WIDGET_SHOWN_EPOCH_MS.load(Ordering::Relaxed);
        if now_ms.saturating_sub(shown_ms) > 180 {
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

fn install_widget_focus_dismiss(hwnd: HWND) {
    WIDGET_SHOWN_EPOCH_MS.store(now_epoch_ms().max(0) as u64, Ordering::SeqCst);
    // SAFETY: Subclasses our own winit HWND on the UI thread to catch WM_ACTIVATE(WA_INACTIVE).
    unsafe {
        let prev = SetWindowLongPtrW(
            hwnd,
            GWLP_WNDPROC,
            widget_subclass_proc as *const () as isize,
        );
        if prev != 0 {
            ORIG_WIDGET_WNDPROC.store(prev, Ordering::SeqCst);
        }
    }
}

fn shell_open_file(path: &str) {
    if path.is_empty() || path.starts_with("virtual://") {
        return;
    }
    let wide = to_wide(path);
    // SAFETY: Invokes standard Windows shell handler for opening the file.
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

struct UiController {
    pipe: String,
    ro_storage: Option<VaultStorage>,
    active_filter: SidebarFilter,
    search: String,
    page_offset: usize,
    total_matching: usize,
    current_items: Vec<HistoryItemSummary>,
    selected_id: i64,
    selected_primary_path: String,
    close_after_pasting: bool,
    last_clipboard_seq: u32,
    thumbs: BoundedThumbnailCache,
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

    fn decode_inspector_image(&self, detail: &HistoryItemDetail) -> Option<Image> {
        // 1. If PNG blob is DPAPI-encrypted, decrypt in memory directly via BlobStore and decode
        if detail.primary_image_encrypted {
            if let (Some(ref ro), Some(ref hash)) =
                (&self.ro_storage, &detail.primary_image_blob_hash)
            {
                if let Ok(plain_bytes) = ro.blobs().get_blob(hash, true) {
                    if let Some(img) = decode_image_bytes_bounded(
                        &plain_bytes,
                        INSPECTOR_IMAGE_MAX_W,
                        INSPECTOR_IMAGE_MAX_H,
                    ) {
                        return Some(img);
                    }
                }
            }
        }
        // 2. Unencrypted PNG blob (`.bin` handled via magic-byte header detection)
        if let Some(ref p) = detail.primary_image_path {
            if let Some(img) = decode_image_file_bounded(
                Path::new(p),
                INSPECTOR_IMAGE_MAX_W,
                INSPECTOR_IMAGE_MAX_H,
            ) {
                return Some(img);
            }
        }
        // 3. Fallback to cached PNG thumbnail (images, screenshots, or video Shell thumbnails)
        if let Some(ref tp) = detail.summary.thumb_path {
            if let Some(img) = decode_image_file_bounded(
                Path::new(tp),
                INSPECTOR_IMAGE_MAX_W,
                INSPECTOR_IMAGE_MAX_H,
            ) {
                return Some(img);
            }
        }
        None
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

fn heading_for_filter(key: &str, items: &[HistoryItemSummary]) -> String {
    match key {
        "images" => "Images".into(),
        "videos" => "Videos".into(),
        "files" => "Files".into(),
        "text" => "Text".into(),
        "links" => "Links".into(),
        "pinned" => "Pinned".into(),
        "collections" => "Collections".into(),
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

fn empty_ui_item() -> UiHistoryItem {
    UiHistoryItem {
        id: -1,
        kind: SharedString::default(),
        title: SharedString::default(),
        line2: SharedString::default(),
        time_label: SharedString::default(),
        card_footer_title: SharedString::default(),
        card_footer_sub: SharedString::default(),
        preview_body: SharedString::default(),
        file_badge_1: SharedString::default(),
        file_badge_2: SharedString::default(),
        file_badge_3: SharedString::default(),
        file_badge_4: SharedString::default(),
        file_count_label: SharedString::default(),
        is_pinned: false,
        is_sensitive: false,
        has_rich_text: false,
        has_thumb: false,
        thumb: Image::default(),
    }
}

fn build_ui_history_items(
    ctrl: &mut UiController,
    items: &[HistoryItemSummary],
) -> Vec<UiHistoryItem> {
    let now_ms = now_epoch_ms();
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

        // Opportunistically fetch Shell thumbnail once for visible videos missing a thumb
        let mut thumb_path_opt = item.thumb_path.clone();
        if item.category == ContentCategory::Videos
            && thumb_path_opt.is_none()
            && !ctrl.requested_video_thumbs.contains(&item.id)
        {
            ctrl.requested_video_thumbs.insert(item.id);
            if let Ok(IpcResponse::VideoThumbnail {
                thumb_path: Some(tp),
            }) = call_ipc(
                &ctrl.pipe,
                &IpcRequest::RequestVideoThumbnail { item_id: item.id },
                Duration::from_millis(800),
            ) {
                thumb_path_opt = Some(tp);
            }
        }

        let thumb_img = thumb_path_opt
            .as_deref()
            .and_then(|p| ctrl.thumbs.get_or_load_disk(p));
        let has_thumb = thumb_img.is_some();

        let rel_time = format_relative_time(item.last_copied_at_ms, now_ms);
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
                    title_str.clone(),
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

        // Extract up to 4 crisp file extension badges for multi-file grid cards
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
            is_pinned: item.is_pinned,
            is_sensitive: item.is_sensitive,
            has_rich_text: false,
            has_thumb,
            thumb: thumb_img.unwrap_or_default(),
        });
    }

    out
}

fn fetch_bootstrap(pipe: &str) -> Option<BootstrapState> {
    match call_ipc(pipe, &IpcRequest::GetBootstrapState, Duration::from_secs(2)) {
        Ok(IpcResponse::Bootstrap(b)) => Some(*b),
        _ => None,
    }
}

// =============================================================================
// MODE A RUNNER: COMPACT QUICK-PASTE WIDGET
// =============================================================================

fn refresh_widget_items(win: &WidgetWindow, ctrl: &mut UiController) {
    let (total, items) = ctrl.query_page(ctrl.active_filter, &ctrl.search, 0, PAGE_SIZE);
    ctrl.total_matching = total;
    ctrl.current_items = items.clone();

    if !ctrl.current_items.iter().any(|i| i.id == ctrl.selected_id) {
        ctrl.selected_id = ctrl.current_items.first().map(|i| i.id).unwrap_or(-1);
    }
    win.set_selected_item_id(ctrl.selected_id as i32);

    let mut ui_items = build_ui_history_items(ctrl, &items);
    // Mark `has_rich_text` accurately for text cards if detail available
    if let Some(ref ro) = ctrl.ro_storage {
        for u in &mut ui_items {
            if u.kind == "text" || u.kind == "link" {
                if let Ok(d) = ro.get_item_detail(u.id as i64) {
                    u.has_rich_text = d.has_rich_text;
                }
            }
        }
    }
    win.set_items(ModelRc::from(Rc::new(VecModel::from(ui_items))));
}

fn run_widget_mode(cli: CliArgs) {
    let bootstrap = fetch_bootstrap(&cli.pipe);
    let ro_storage = bootstrap
        .as_ref()
        .and_then(|b| VaultStorage::open_read_only_bounded(Path::new(&b.vault_dir)).ok());

    let win = WidgetWindow::new().expect("Failed initializing ClipVault WidgetWindow");
    let dark_init = bootstrap.as_ref().map(|b| b.dark_theme).unwrap_or(true);
    let close_after = bootstrap
        .as_ref()
        .map(|b| b.close_after_pasting)
        .unwrap_or(true);
    let init_seq = bootstrap
        .as_ref()
        .map(|b| b.last_clipboard_seq)
        .unwrap_or(0);

    if let Some(ref b) = bootstrap {
        win.set_dark_theme(b.dark_theme);
        win.set_monitoring_enabled(b.monitoring_enabled);
        win.set_paused(b.paused);
        win.set_shortcut_label(SharedString::from(b.shortcut_spec.as_str()));
    }

    let ctrl = Rc::new(RefCell::new(UiController {
        pipe: cli.pipe.clone(),
        ro_storage,
        active_filter: SidebarFilter::All,
        search: String::new(),
        page_offset: 0,
        total_matching: 0,
        current_items: Vec::new(),
        selected_id: -1,
        selected_primary_path: String::new(),
        close_after_pasting: close_after,
        last_clipboard_seq: init_seq,
        thumbs: BoundedThumbnailCache::new(MAX_CACHED_THUMBNAILS),
        requested_video_thumbs: HashSet::new(),
        hwnd: None,
    }));

    refresh_widget_items(&win, &mut ctrl.borrow_mut());

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_select_filter(move |key| {
            if let Some(w) = weak.upgrade() {
                w.set_active_filter_key(key.clone());
                let mut c = ctrl.borrow_mut();
                c.active_filter = filter_from_key(key.as_str(), -1);
                refresh_widget_items(&w, &mut c);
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
                refresh_widget_items(&w, &mut c);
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
            let pipe = ctrl.borrow().pipe.clone();
            if id >= 0 {
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::RestoreItem {
                        item_id: id as i64,
                        plain_text_only: plain_only,
                        quick_paste: false,
                    },
                    Duration::from_secs(3),
                );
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
                    refresh_widget_items(&w, &mut ctrl.borrow_mut());
                }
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
                    refresh_widget_items(&w, &mut ctrl.borrow_mut());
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
        let pipe = cli.pipe.clone();
        win.on_toggle_pause_requested(move || {
            if let Some(w) = weak.upgrade() {
                let next = !w.get_paused();
                w.set_paused(next);
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::SetPaused { paused: next },
                    Duration::from_secs(2),
                );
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
                let _ = call_ipc(
                    &c.pipe,
                    &IpcRequest::UpdateTheme { dark_theme: next },
                    Duration::from_secs(2),
                );
            }
        });
    }

    {
        let weak = win.as_weak();
        let pipe = cli.pipe.clone();
        win.on_accept_privacy_consent(move |enable| {
            if let Some(w) = weak.upgrade() {
                w.set_monitoring_enabled(enable);
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::AcceptPrivacyConsent {
                        enable_monitoring: enable,
                    },
                    Duration::from_secs(2),
                );
            }
        });
    }

    win.on_dismiss_requested(|| {
        let _ = slint::quit_event_loop();
    });

    win.show().expect("Failed showing WidgetWindow");
    if let Some(hwnd) = find_current_thread_hwnd() {
        ctrl.borrow_mut().hwnd = Some(hwnd);
        apply_dwm_rounded_and_theme(hwnd, dark_init);
        position_widget_in_work_area(hwnd);
        if cli.bench_scroll_pages.is_none() {
            install_widget_focus_dismiss(hwnd);
        }
    }

    let _ = call_ipc(
        &cli.pipe,
        &IpcRequest::NotifyUiReady {
            ui_pid: std::process::id(),
        },
        Duration::from_secs(2),
    );

    let poll_timer = Timer::default();
    let weak = win.as_weak();
    let ctrl_poll = Rc::clone(&ctrl);
    poll_timer.start(TimerMode::Repeated, Duration::from_millis(120), move || {
        let pipe = ctrl_poll.borrow().pipe.clone();
        if let Ok(IpcResponse::UiPollState {
            should_close,
            last_clipboard_seq,
            paused,
            dark_theme,
            ..
        }) = call_ipc(&pipe, &IpcRequest::PollUiState, Duration::from_millis(350))
        {
            if should_close {
                let _ = slint::quit_event_loop();
                return;
            }
            if let Some(w) = weak.upgrade() {
                if w.get_paused() != paused {
                    w.set_paused(paused);
                }
                if w.get_dark_theme() != dark_theme {
                    w.set_dark_theme(dark_theme);
                }
                let mut c = ctrl_poll.borrow_mut();
                if last_clipboard_seq != c.last_clipboard_seq {
                    c.last_clipboard_seq = last_clipboard_seq;
                    refresh_widget_items(&w, &mut c);
                }
            }
        }
    });

    let _ = win.run();
    let _ = call_ipc(
        &cli.pipe,
        &IpcRequest::NotifyUiClosing {
            ui_pid: std::process::id(),
        },
        Duration::from_millis(500),
    );
}

// =============================================================================
// MODE B & C RUNNER: FULL LIBRARY & ZERO-CAPTION SETTINGS WINDOW
// =============================================================================

fn apply_bootstrap_to_main(win: &MainWindow, b: &BootstrapState, ctrl: &mut UiController) {
    win.set_monitoring_enabled(b.monitoring_enabled);
    win.set_paused(b.paused);
    win.set_dark_theme(b.dark_theme);
    win.set_show_consent_modal(!b.monitoring_enabled);
    win.set_user_sidebar_expanded(b.sidebar_expanded);
    win.set_inspector_visible(b.inspector_visible);
    win.set_grid_mode(b.grid_mode);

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
    ctrl.last_clipboard_seq = b.last_clipboard_seq;

    let app_chips: Vec<UiExcludedApp> = b
        .privacy
        .excluded_apps
        .iter()
        .map(|raw| UiExcludedApp {
            raw_name: SharedString::from(raw.as_str()),
            display_name: SharedString::from(friendly_app_chip_label(raw)),
        })
        .collect();
    win.set_excluded_apps(ModelRc::from(Rc::new(VecModel::from(app_chips))));

    let cols: Vec<UiCollectionItem> = b
        .collections
        .iter()
        .map(|c| UiCollectionItem {
            id: c.id as i32,
            name: SharedString::from(c.name.as_str()),
            count: c.item_count as i32,
        })
        .collect();
    win.set_collections(ModelRc::from(Rc::new(VecModel::from(cols))));
}

fn update_inspector_for_selected(win: &MainWindow, ctrl: &mut UiController) {
    if ctrl.selected_id < 0 {
        win.set_has_selection(false);
        ctrl.selected_primary_path.clear();
        return;
    }

    let Some(mut detail) = ctrl.load_detail(ctrl.selected_id) else {
        win.set_has_selection(false);
        ctrl.selected_primary_path.clear();
        return;
    };

    // Auto-load Shell thumbnail for selected video if not yet generated
    if detail.summary.category == ContentCategory::Videos
        && detail.summary.thumb_path.is_none()
        && !ctrl.requested_video_thumbs.contains(&detail.summary.id)
    {
        ctrl.requested_video_thumbs.insert(detail.summary.id);
        if let Ok(IpcResponse::VideoThumbnail {
            thumb_path: Some(tp),
        }) = call_ipc(
            &ctrl.pipe,
            &IpcRequest::RequestVideoThumbnail {
                item_id: detail.summary.id,
            },
            Duration::from_secs(3),
        ) {
            detail.summary.thumb_path = Some(tp.clone());
            if detail.primary_image_path.is_none() {
                detail.primary_image_path = Some(tp);
            }
        }
    }

    let s = &detail.summary;
    let now_ms = now_epoch_ms();
    let rel_time = format_relative_time(s.last_copied_at_ms, now_ms);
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
        ContentCategory::Screenshot if s.image_width > 0 => {
            format!("Screenshot - {} × {}", s.image_width, s.image_height)
        }
        ContentCategory::Image if s.image_width > 0 => {
            format!("Image - {} × {}", s.image_width, s.image_height)
        }
        ContentCategory::Files if s.file_count > 1 => format!("{} files selected", s.file_count),
        _ => s.title.clone(),
    };

    let format_label = match s.category {
        ContentCategory::Screenshot | ContentCategory::Image => "Portable Network Graphics",
        ContentCategory::Videos => "Video File",
        ContentCategory::Files => "File Selection",
        ContentCategory::Links => "Web Link",
        ContentCategory::Text => {
            if detail
                .representations
                .iter()
                .any(|r| r.kind == FormatKind::Html)
            {
                "Rich Text (HTML)"
            } else if detail
                .representations
                .iter()
                .any(|r| r.kind == FormatKind::Rtf)
            {
                "Rich Text (RTF)"
            } else {
                "Plain Text"
            }
        }
    };

    let subtitle = if s.source_app.is_empty() {
        format!("{}, {}", s.date_group, rel_time)
    } else {
        format!("{}, {} · {}", s.date_group, rel_time, app_clean)
    };

    let summary_line = match s.category {
        ContentCategory::Screenshot | ContentCategory::Image => {
            if s.source_app.is_empty() {
                format!("Size: {size_clean} · PNG Format")
            } else {
                format!("Size: {size_clean} · PNG Format · Source: {}", s.source_app)
            }
        }
        _ => String::new(),
    };

    let primary_path = detail
        .files
        .first()
        .map(|f| f.original_path.clone())
        .unwrap_or_default();
    ctrl.selected_primary_path = primary_path.clone();

    win.set_has_selection(true);
    win.set_detail_kind(SharedString::from(kind_str));
    win.set_detail_title(SharedString::from(title_display));
    win.set_detail_subtitle(SharedString::from(subtitle));
    win.set_detail_summary_line(SharedString::from(summary_line));
    win.set_detail_text_body(SharedString::from(if s.is_sensitive {
        "Protected item (encrypted on disk)"
    } else {
        s.text_preview.as_str()
    }));
    win.set_detail_primary_path(SharedString::from(primary_path.as_str()));
    win.set_detail_is_pinned(s.is_pinned);
    win.set_detail_has_rich_text(detail.has_rich_text);
    win.set_detail_has_snapshot(s.has_snapshot);

    let preview_img = match s.category {
        ContentCategory::Screenshot | ContentCategory::Image | ContentCategory::Videos => {
            ctrl.decode_inspector_image(&detail)
        }
        _ => None,
    };
    win.set_detail_has_image(preview_img.is_some());
    win.set_detail_image(preview_img.unwrap_or_default());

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

    let mut meta_rows: Vec<UiMetaRow> = Vec::new();
    if s.image_width > 0 && s.image_height > 0 {
        meta_rows.push(UiMetaRow {
            label: SharedString::from("Dimensions:"),
            value: SharedString::from(format!("{} × {} px", s.image_width, s.image_height)),
        });
    }
    meta_rows.push(UiMetaRow {
        label: SharedString::from("Format:"),
        value: SharedString::from(format_label),
    });
    meta_rows.push(UiMetaRow {
        label: SharedString::from("Size:"),
        value: SharedString::from(size_clean),
    });
    if !s.source_app.is_empty() {
        meta_rows.push(UiMetaRow {
            label: SharedString::from("Source:"),
            value: SharedString::from(s.source_app.as_str()),
        });
    }
    if !primary_path.is_empty() {
        meta_rows.push(UiMetaRow {
            label: SharedString::from("Path:"),
            value: SharedString::from(primary_path.as_str()),
        });
    } else if !s.source_url.is_empty() {
        meta_rows.push(UiMetaRow {
            label: SharedString::from("URL:"),
            value: SharedString::from(s.source_url.as_str()),
        });
    }
    meta_rows.push(UiMetaRow {
        label: SharedString::from("Times copied:"),
        value: SharedString::from(s.copy_count.to_string()),
    });
    win.set_detail_meta_rows(ModelRc::from(Rc::new(VecModel::from(meta_rows))));
}

fn refresh_library_items(win: &MainWindow, ctrl: &mut UiController) {
    let (total_matching, items) = ctrl.query_page(
        ctrl.active_filter,
        &ctrl.search,
        ctrl.page_offset,
        PAGE_SIZE,
    );
    ctrl.total_matching = total_matching;
    ctrl.current_items = items.clone();

    if !ctrl.current_items.iter().any(|i| i.id == ctrl.selected_id) {
        ctrl.selected_id = ctrl.current_items.first().map(|i| i.id).unwrap_or(-1);
    }
    win.set_selected_item_id(ctrl.selected_id as i32);

    let filter_key = win.get_active_filter_key();
    win.set_section_heading(SharedString::from(heading_for_filter(
        filter_key.as_str(),
        &ctrl.current_items,
    )));
    win.set_item_count_label(SharedString::from(if total_matching == 1 {
        "1 item".to_string()
    } else {
        format!("{total_matching} items")
    }));
    win.set_can_prev_page(ctrl.page_offset > 0);
    win.set_can_next_page(ctrl.page_offset + ctrl.current_items.len() < total_matching);

    let ui_items = build_ui_history_items(ctrl, &items);

    // Pack into 3-column grid rows matching Mockups 2 & 3
    let mut rows = Vec::with_capacity(ui_items.len().div_ceil(3));
    for chunk in ui_items.chunks(3) {
        let c0 = chunk[0].clone();
        let (has_c1, c1) = if chunk.len() > 1 {
            (true, chunk[1].clone())
        } else {
            (false, empty_ui_item())
        };
        let (has_c2, c2) = if chunk.len() > 2 {
            (true, chunk[2].clone())
        } else {
            (false, empty_ui_item())
        };
        rows.push(UiGridRow {
            c0,
            has_c1,
            c1,
            has_c2,
            c2,
        });
    }

    win.set_history_items(ModelRc::from(Rc::new(VecModel::from(ui_items))));
    win.set_grid_rows(ModelRc::from(Rc::new(VecModel::from(rows))));

    update_inspector_for_selected(win, ctrl);
}

fn run_main_window_mode(cli: CliArgs) {
    let bootstrap = fetch_bootstrap(&cli.pipe);
    let ro_storage = bootstrap
        .as_ref()
        .and_then(|b| VaultStorage::open_read_only_bounded(Path::new(&b.vault_dir)).ok());

    let win = MainWindow::new().expect("Failed initializing ClipVault MainWindow");
    if cli.mode == UiLaunchMode::Settings {
        win.set_active_view(SharedString::from("settings"));
    } else {
        win.set_active_view(SharedString::from("library"));
    }

    let ctrl = Rc::new(RefCell::new(UiController {
        pipe: cli.pipe.clone(),
        ro_storage,
        active_filter: SidebarFilter::All,
        search: String::new(),
        page_offset: 0,
        total_matching: 0,
        current_items: Vec::new(),
        selected_id: -1,
        selected_primary_path: String::new(),
        close_after_pasting: true,
        last_clipboard_seq: 0,
        thumbs: BoundedThumbnailCache::new(MAX_CACHED_THUMBNAILS),
        requested_video_thumbs: HashSet::new(),
        hwnd: None,
    }));

    let dark_init = bootstrap.as_ref().map(|b| b.dark_theme).unwrap_or(true);
    if let Some(ref b) = bootstrap {
        apply_bootstrap_to_main(&win, b, &mut ctrl.borrow_mut());
    }
    refresh_library_items(&win, &mut ctrl.borrow_mut());

    // Wire Callbacks
    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_select_filter(move |key, col_id| {
            if let Some(w) = weak.upgrade() {
                w.set_active_filter_key(key.clone());
                w.set_active_collection_id(col_id);
                let mut c = ctrl.borrow_mut();
                c.active_filter = filter_from_key(key.as_str(), col_id);
                c.page_offset = 0;
                refresh_library_items(&w, &mut c);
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
                c.page_offset = 0;
                refresh_library_items(&w, &mut c);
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
                let next_idx = cur_idx + delta as isize;
                if next_idx >= 0 && (next_idx as usize) < c.current_items.len() {
                    let new_id = c.current_items[next_idx as usize].id;
                    c.selected_id = new_id;
                    w.set_selected_item_id(new_id as i32);
                    update_inspector_for_selected(&w, &mut c);
                } else if next_idx >= c.current_items.len() as isize
                    && c.page_offset + c.current_items.len() < c.total_matching
                {
                    c.page_offset += PAGE_SIZE;
                    refresh_library_items(&w, &mut c);
                } else if next_idx < 0 && c.page_offset >= PAGE_SIZE {
                    c.page_offset -= PAGE_SIZE;
                    refresh_library_items(&w, &mut c);
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_prev_page(move || {
            if let Some(w) = weak.upgrade() {
                let mut c = ctrl.borrow_mut();
                c.page_offset = c.page_offset.saturating_sub(PAGE_SIZE);
                refresh_library_items(&w, &mut c);
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_next_page(move || {
            if let Some(w) = weak.upgrade() {
                let mut c = ctrl.borrow_mut();
                if c.page_offset + PAGE_SIZE < c.total_matching {
                    c.page_offset += PAGE_SIZE;
                    refresh_library_items(&w, &mut c);
                }
            }
        });
    }

    {
        let ctrl = Rc::clone(&ctrl);
        win.on_paste_selected(move |plain_only| {
            let (id, pipe, close_after) = {
                let c = ctrl.borrow();
                (c.selected_id, c.pipe.clone(), c.close_after_pasting)
            };
            if id >= 0
                && matches!(
                    call_ipc(
                        &pipe,
                        &IpcRequest::RestoreItem {
                            item_id: id,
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
        win.on_copy_selected(move |plain_only| {
            let (id, pipe) = {
                let c = ctrl.borrow();
                (c.selected_id, c.pipe.clone())
            };
            if id >= 0 {
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::RestoreItem {
                        item_id: id,
                        plain_text_only: plain_only,
                        quick_paste: false,
                    },
                    Duration::from_secs(3),
                );
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_toggle_pin_selected(move || {
            if let Some(w) = weak.upgrade() {
                let (id, pipe, next_pin) = {
                    let c = ctrl.borrow();
                    (c.selected_id, c.pipe.clone(), !w.get_detail_is_pinned())
                };
                if id >= 0 {
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::TogglePin {
                            item_id: id,
                            pinned: next_pin,
                        },
                        Duration::from_secs(2),
                    );
                    refresh_library_items(&w, &mut ctrl.borrow_mut());
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_delete_selected(move || {
            if let Some(w) = weak.upgrade() {
                let (id, pipe) = {
                    let c = ctrl.borrow();
                    (c.selected_id, c.pipe.clone())
                };
                if id >= 0 {
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::DeleteItem { item_id: id },
                        Duration::from_secs(2),
                    );
                    refresh_library_items(&w, &mut ctrl.borrow_mut());
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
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
                    refresh_library_items(&w, &mut ctrl.borrow_mut());
                }
            }
        });
    }

    {
        let ctrl = Rc::clone(&ctrl);
        win.on_open_selected_file(move || {
            let p = ctrl.borrow().selected_primary_path.clone();
            shell_open_file(&p);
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
        win.on_create_collection_requested(move |name| {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::CreateCollection {
                        name: name.to_string(),
                    },
                    Duration::from_secs(2),
                );
                if let Some(b) = fetch_bootstrap(&pipe) {
                    apply_bootstrap_to_main(&w, &b, &mut ctrl.borrow_mut());
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_assign_selected_to_collection(move |col_id| {
            if let Some(w) = weak.upgrade() {
                let (id, pipe) = {
                    let c = ctrl.borrow();
                    (c.selected_id, c.pipe.clone())
                };
                if id >= 0 && col_id >= 0 {
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::AssignCollection {
                            item_id: id,
                            collection_id: Some(col_id as i64),
                        },
                        Duration::from_secs(2),
                    );
                    if let Some(b) = fetch_bootstrap(&pipe) {
                        apply_bootstrap_to_main(&w, &b, &mut ctrl.borrow_mut());
                    }
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let pipe = cli.pipe.clone();
        win.on_toggle_pause_requested(move || {
            if let Some(w) = weak.upgrade() {
                let next = !w.get_paused();
                w.set_paused(next);
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::SetPaused { paused: next },
                    Duration::from_secs(2),
                );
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
                let _ = call_ipc(
                    &c.pipe,
                    &IpcRequest::UpdateTheme { dark_theme: next },
                    Duration::from_secs(2),
                );
            }
        });
    }

    {
        let pipe = cli.pipe.clone();
        win.on_layout_prefs_changed(move |sidebar_expanded, inspector_visible, grid_mode| {
            let _ = call_ipc(
                &pipe,
                &IpcRequest::UpdateUiLayoutPrefs {
                    sidebar_expanded,
                    inspector_visible,
                    grid_mode,
                },
                Duration::from_secs(2),
            );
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
            let pipe = {
                let mut c = ctrl.borrow_mut();
                c.close_after_pasting = close_after;
                c.pipe.clone()
            };
            let _ = call_ipc(
                &pipe,
                &IpcRequest::UpdatePopupPrefs {
                    compact_widget_on_shortcut: compact,
                    close_after_pasting: close_after,
                },
                Duration::from_secs(2),
            );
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
            if let Some(b) = fetch_bootstrap(&pipe) {
                let mut cfg = b.privacy;
                cfg.respect_os_exclude_signals = ignore_pw;
                cfg.encrypt_blobs_dpapi = encrypt;
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::UpdatePrivacyConfig { config: cfg },
                    Duration::from_secs(2),
                );
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_add_excluded_app(move |app_name| {
            let trimmed = app_name.trim().to_string();
            if trimmed.is_empty() {
                return;
            }
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                if let Some(b) = fetch_bootstrap(&pipe) {
                    let mut cfg = b.privacy;
                    if !cfg
                        .excluded_apps
                        .iter()
                        .any(|e| e.eq_ignore_ascii_case(&trimmed))
                    {
                        cfg.excluded_apps.push(trimmed);
                        let _ = call_ipc(
                            &pipe,
                            &IpcRequest::UpdatePrivacyConfig { config: cfg },
                            Duration::from_secs(2),
                        );
                    }
                }
                if let Some(b2) = fetch_bootstrap(&pipe) {
                    apply_bootstrap_to_main(&w, &b2, &mut ctrl.borrow_mut());
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_remove_excluded_app(move |raw_name| {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                if let Some(b) = fetch_bootstrap(&pipe) {
                    let mut cfg = b.privacy;
                    cfg.excluded_apps
                        .retain(|e| !e.eq_ignore_ascii_case(raw_name.as_str()));
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::UpdatePrivacyConfig { config: cfg },
                        Duration::from_secs(2),
                    );
                }
                if let Some(b2) = fetch_bootstrap(&pipe) {
                    apply_bootstrap_to_main(&w, &b2, &mut ctrl.borrow_mut());
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_clear_unpinned_requested(move || {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::ClearUnpinnedHistory,
                    Duration::from_secs(3),
                );
                refresh_library_items(&w, &mut ctrl.borrow_mut());
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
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
                    apply_bootstrap_to_main(&w, &b, &mut ctrl.borrow_mut());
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
        apply_dwm_rounded_and_theme(hwnd, dark_init);
        unsafe {
            let _ = SetForegroundWindow(hwnd);
        }
    }

    let _ = call_ipc(
        &cli.pipe,
        &IpcRequest::NotifyUiReady {
            ui_pid: std::process::id(),
        },
        Duration::from_secs(2),
    );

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
                    let mut c = ctrl.borrow_mut();
                    c.page_offset = cur * PAGE_SIZE;
                    refresh_library_items(&w, &mut c);
                }
                *step.borrow_mut() = cur + 1;
            }
        });
    }

    let poll_timer = Timer::default();
    let weak = win.as_weak();
    let ctrl_poll = Rc::clone(&ctrl);
    poll_timer.start(TimerMode::Repeated, Duration::from_millis(120), move || {
        let pipe = ctrl_poll.borrow().pipe.clone();
        if let Ok(IpcResponse::UiPollState {
            should_close,
            switch_mode,
            last_clipboard_seq,
            paused,
            dark_theme,
        }) = call_ipc(&pipe, &IpcRequest::PollUiState, Duration::from_millis(350))
        {
            if should_close {
                let _ = slint::quit_event_loop();
                return;
            }
            if let Some(w) = weak.upgrade() {
                if let Some(m) = switch_mode {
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
                if w.get_paused() != paused {
                    w.set_paused(paused);
                }
                if w.get_dark_theme() != dark_theme {
                    w.set_dark_theme(dark_theme);
                }
                let mut c = ctrl_poll.borrow_mut();
                if last_clipboard_seq != c.last_clipboard_seq {
                    c.last_clipboard_seq = last_clipboard_seq;
                    refresh_library_items(&w, &mut c);
                }
            }
        }
    });

    let _ = win.run();
    let _ = call_ipc(
        &cli.pipe,
        &IpcRequest::NotifyUiClosing {
            ui_pid: std::process::id(),
        },
        Duration::from_millis(500),
    );
}

fn main() {
    std::env::set_var("SLINT_BACKEND", "winit-software");
    let cli = parse_args();
    match cli.mode {
        UiLaunchMode::Widget => run_widget_mode(cli),
        UiLaunchMode::Library | UiLaunchMode::Settings => run_main_window_mode(cli),
    }
}
