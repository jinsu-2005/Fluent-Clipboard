#![windows_subsystem = "windows"]
//! ClipVault Background Host (`clipvault.exe`):
//! Ultra-lightweight pure-Win32 event-driven clipboard monitor, system tray host, global hotkey handler,
//! and local Named Pipe IPC server. Links ZERO GUI framework dependencies.

use clipvault_core::clipboard_win32::{capture_from_system_clipboard, CaptureTracker};
use clipvault_core::model::{CaptureOutcome, PrivacyConfig};
use clipvault_core::ole::capture_ole_virtual_files_isolated;
use clipvault_core::restore::{restore_item_to_clipboard, send_paste_shortcut_to_window};
use clipvault_core::shell_thumb::extract_shell_thumbnail_png;
use clipvault_core::storage::{ConnectionMode, RetentionPolicy, SidebarFilter, VaultStorage};
use clipvault_ipc::{
    call_ipc, default_pipe_name, parse_and_validate_shortcut, serve_one_ipc, BootstrapState,
    HostDiagnostics, IpcRequest, IpcResponse,
};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, GetClipboardSequenceNumber, RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetForegroundWindow, GetMessageW, LoadIconW, PostMessageW,
    PostQuitMessage, RegisterClassW, SetForegroundWindow, TrackPopupMenu, TranslateMessage,
    IDI_APPLICATION, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WM_APP, WM_CLIPBOARDUPDATE,
    WM_CLOSE, WM_DESTROY, WM_HOTKEY, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_POPUP,
};

const WM_TRAYICON: u32 = WM_APP + 1;
const WM_REBIND_HOTKEY: u32 = WM_APP + 2;
const WM_SPAWN_UI_FROM_TRAY: u32 = WM_APP + 3;
const HOTKEY_ID: i32 = 0x4356; // 'CV'

const CMD_OPEN_UI: usize = 1001;
const CMD_TOGGLE_PAUSE: usize = 1002;
const CMD_CLEAR_UNPINNED: usize = 1003;
const CMD_QUIT: usize = 1004;

struct HostContext {
    storage: VaultStorage,
    pipe_name: String,
    ui_exe: PathBuf,
    ui_extra_args: Vec<String>,
    no_tray: bool,
    hwnd: AtomicUsize,
    last_external_hwnd: AtomicUsize,
    privacy: Mutex<PrivacyConfig>,
    retention: Mutex<RetentionPolicy>,
    dark_theme: AtomicBool,
    shortcut_spec: Mutex<String>,
    shortcut_conflict: Mutex<Option<String>>,
    tracker: Mutex<CaptureTracker>,
    capture_wake_mtx: Mutex<u64>,
    capture_wake_cv: Condvar,
    shutting_down: AtomicBool,
    ui_child: Mutex<Option<Child>>,
    ui_ready_pid: AtomicU32,
    ui_should_close: AtomicBool,
    captured_count: AtomicU64,
    unsupported_count: AtomicU64,
    last_seq: AtomicU32,
}

static GLOBAL_HOST: OnceLock<Arc<HostContext>> = OnceLock::new();

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct CliOptions {
    vault_dir: PathBuf,
    pipe_name: String,
    ui_exe: PathBuf,
    no_tray: bool,
    no_hotkey: bool,
    accept_privacy_for_bench: bool,
    open_on_start: bool,
    bench_scroll_pages: Option<usize>,
}

fn parse_cli() -> CliOptions {
    let default_vault = std::env::var("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("ClipVault"))
        .unwrap_or_else(|_| PathBuf::from(r"d:\ClipVault\.tools\tmp\default_vault"));
    let default_ui = std::env::current_exe()
        .unwrap_or_default()
        .with_file_name("clipvault-ui.exe");

    let mut opts = CliOptions {
        vault_dir: default_vault,
        pipe_name: default_pipe_name(),
        ui_exe: default_ui,
        no_tray: false,
        no_hotkey: false,
        accept_privacy_for_bench: false,
        open_on_start: false,
        bench_scroll_pages: None,
    };

    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--vault-dir" => {
                if let Some(v) = args.next() {
                    opts.vault_dir = PathBuf::from(v);
                }
            }
            "--pipe" => {
                if let Some(v) = args.next() {
                    opts.pipe_name = v;
                }
            }
            "--ui-exe" => {
                if let Some(v) = args.next() {
                    opts.ui_exe = PathBuf::from(v);
                }
            }
            "--no-tray" => opts.no_tray = true,
            "--no-hotkey" => opts.no_hotkey = true,
            "--accept-privacy-for-bench" => opts.accept_privacy_for_bench = true,
            "--open-on-start" => opts.open_on_start = true,
            "--bench-scroll-pages" => {
                if let Some(v) = args.next() {
                    opts.bench_scroll_pages = v.parse().ok();
                }
            }
            _ => {}
        }
    }
    opts
}

fn bind_global_hotkey(hwnd: HWND, ctx: &HostContext, disable_hotkey: bool) {
    if disable_hotkey {
        return;
    }
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
    }
    let spec = ctx.shortcut_spec.lock().unwrap().clone();
    match parse_and_validate_shortcut(&spec) {
        Ok(hk) => {
            // SAFETY: Called on the window-owning Win32 thread.
            let res = unsafe {
                RegisterHotKey(
                    Some(hwnd),
                    HOTKEY_ID,
                    HOT_KEY_MODIFIERS(hk.modifiers),
                    hk.vk,
                )
            };
            match res {
                Ok(()) => {
                    *ctx.shortcut_conflict.lock().unwrap() = None;
                }
                Err(e) => {
                    *ctx.shortcut_conflict.lock().unwrap() = Some(format!(
                        "Shortcut '{spec}' is currently claimed by another running application ({e}). Choose a different shortcut in Settings."
                    ));
                }
            }
        }
        Err(msg) => {
            *ctx.shortcut_conflict.lock().unwrap() = Some(msg);
        }
    }
}

fn launch_or_toggle_ui(ctx: &HostContext, toggle_if_open: bool) {
    // Capture current external foreground window BEFORE our UI steals focus!
    let fg = unsafe { GetForegroundWindow() };
    if !fg.is_invalid() && !fg.0.is_null() && (fg.0 as usize) != ctx.hwnd.load(Ordering::Relaxed) {
        ctx.last_external_hwnd
            .store(fg.0 as usize, Ordering::SeqCst);
    }

    let mut guard = ctx.ui_child.lock().unwrap();
    if let Some(ref mut child) = *guard {
        if let Ok(None) = child.try_wait() {
            if toggle_if_open {
                ctx.ui_should_close.store(true, Ordering::SeqCst);
            }
            return;
        }
        *guard = None;
        ctx.ui_ready_pid.store(0, Ordering::SeqCst);
    }

    ctx.ui_should_close.store(false, Ordering::SeqCst);
    ctx.ui_ready_pid.store(0, Ordering::SeqCst);

    let mut cmd = Command::new(&ctx.ui_exe);
    cmd.arg("--pipe").arg(&ctx.pipe_name);
    for extra in &ctx.ui_extra_args {
        cmd.arg(extra);
    }
    if let Ok(child) = cmd.spawn() {
        *guard = Some(child);
    }
}

fn close_ui_sync(ctx: &HostContext) {
    ctx.ui_should_close.store(true, Ordering::SeqCst);
    let child_opt = ctx.ui_child.lock().unwrap().take();
    if let Some(mut child) = child_opt {
        for _ in 0..80 {
            if let Ok(Some(_)) = child.try_wait() {
                ctx.ui_ready_pid.store(0, Ordering::SeqCst);
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    ctx.ui_ready_pid.store(0, Ordering::SeqCst);
}

unsafe fn show_tray_context_menu(hwnd: HWND, ctx: &HostContext) {
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    let spec = ctx.shortcut_spec.lock().unwrap().clone();
    let open_label = to_wide(&format!("Open ClipVault ({spec})"));
    let paused = ctx.privacy.lock().unwrap().paused;
    let pause_label = to_wide("Pause Monitoring");
    let clear_label = to_wide("Clear Unpinned History");
    let quit_label = to_wide("Quit ClipVault");

    let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_UI, PCWSTR(open_label.as_ptr()));
    let _ = AppendMenuW(
        menu,
        MF_STRING | if paused { MF_CHECKED } else { MF_UNCHECKED },
        CMD_TOGGLE_PAUSE,
        PCWSTR(pause_label.as_ptr()),
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_CLEAR_UNPINNED,
        PCWSTR(clear_label.as_ptr()),
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, PCWSTR(quit_label.as_ptr()));

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN,
        pt.x,
        pt.y,
        Some(0),
        hwnd,
        None,
    );
    let _ = DestroyMenu(menu);

    match cmd.0 as usize {
        CMD_OPEN_UI => launch_or_toggle_ui(ctx, false),
        CMD_TOGGLE_PAUSE => {
            let mut p = ctx.privacy.lock().unwrap();
            p.paused = !p.paused;
            let _ = ctx.storage.save_privacy_config(&p);
        }
        CMD_CLEAR_UNPINNED => {
            let _ = ctx.storage.clear_unpinned_history();
        }
        CMD_QUIT => {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        _ => {}
    }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            if let Some(ctx) = GLOBAL_HOST.get() {
                // Fast O(1) notification: never decode or query files inside WndProc!
                let seq = unsafe { GetClipboardSequenceNumber() };
                ctx.last_seq.store(seq, Ordering::Relaxed);
                let mut g = ctx.capture_wake_mtx.lock().unwrap();
                *g += 1;
                ctx.capture_wake_cv.notify_one();
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            if wparam.0 as i32 == HOTKEY_ID {
                if let Some(ctx) = GLOBAL_HOST.get() {
                    launch_or_toggle_ui(ctx, true);
                }
            }
            LRESULT(0)
        }
        WM_SPAWN_UI_FROM_TRAY => {
            if let Some(ctx) = GLOBAL_HOST.get() {
                launch_or_toggle_ui(ctx, false);
            }
            LRESULT(0)
        }
        WM_REBIND_HOTKEY => {
            if let Some(ctx) = GLOBAL_HOST.get() {
                bind_global_hotkey(hwnd, ctx, false);
            }
            LRESULT(0)
        }
        WM_TRAYICON => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if let Some(ctx) = GLOBAL_HOST.get() {
                if ev == WM_LBUTTONUP {
                    launch_or_toggle_ui(ctx, true);
                } else if ev == WM_RBUTTONUP {
                    unsafe { show_tray_context_menu(hwnd, ctx) };
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = unsafe { RemoveClipboardFormatListener(hwnd) };
            let _ = unsafe { UnregisterHotKey(Some(hwnd), HOTKEY_ID) };
            if let Some(ctx) = GLOBAL_HOST.get() {
                if !ctx.no_tray {
                    let nid = NOTIFYICONDATAW {
                        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                        hWnd: hwnd,
                        uID: 1,
                        ..Default::default()
                    };
                    let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
                }
            }
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn add_system_tray_icon(hwnd: HWND) {
    // SAFETY: Standard Win32 Shell_NotifyIconW NIM_ADD registration.
    unsafe {
        let icon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAYICON,
            hIcon: icon,
            ..Default::default()
        };
        let tip = "ClipVault — Clipboard Library (Ctrl+Shift+V)";
        for (i, u) in tip.encode_utf16().take(nid.szTip.len() - 1).enumerate() {
            nid.szTip[i] = u;
        }
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn run_capture_worker(ctx: Arc<HostContext>) {
    let mut seen_tick = 0u64;
    let staging_dir = ctx.storage.vault_dir().join("blobs").join("_staging");

    loop {
        {
            let mut guard = ctx.capture_wake_mtx.lock().unwrap();
            while *guard == seen_tick && !ctx.shutting_down.load(Ordering::SeqCst) {
                guard = ctx.capture_wake_cv.wait(guard).unwrap();
            }
            if ctx.shutting_down.load(Ordering::SeqCst) {
                return;
            }
            seen_tick = *guard;
        }

        let policy = ctx.privacy.lock().unwrap().clone();
        let outcome = {
            let mut tracker = ctx.tracker.lock().unwrap();
            let hwnd_opt = {
                let raw = ctx.hwnd.load(Ordering::Relaxed);
                if raw != 0 {
                    Some(HWND(raw as *mut _))
                } else {
                    None
                }
            };
            capture_from_system_clipboard(hwnd_opt, &mut tracker, &policy)
        };

        match outcome {
            CaptureOutcome::Captured(clip) => {
                if ctx.storage.ingest_clip(&clip, &policy, false).is_ok() {
                    let count = ctx.captured_count.fetch_add(1, Ordering::Relaxed) + 1;
                    if count.is_multiple_of(50) {
                        let ret = ctx.retention.lock().unwrap().clone();
                        let _ = ctx.storage.apply_retention(&ret);
                    }
                }
            }
            CaptureOutcome::NeedsOleVirtualFileCapture {
                seq,
                source_app,
                cloud_restricted,
            } => {
                if let Ok(clip) = capture_ole_virtual_files_isolated(
                    seq,
                    source_app,
                    cloud_restricted,
                    &staging_dir,
                    policy.max_snapshot_bytes,
                    Duration::from_secs(3),
                ) {
                    if ctx.storage.ingest_clip(&clip, &policy, true).is_ok() {
                        ctx.captured_count.fetch_add(1, Ordering::Relaxed);
                    }
                } else {
                    ctx.unsupported_count.fetch_add(1, Ordering::Relaxed);
                }
            }
            CaptureOutcome::EmptyOrUnsupported { .. } => {
                ctx.unsupported_count.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

fn handle_ipc_request(ctx: &HostContext, req: IpcRequest) -> (IpcResponse, bool) {
    match req {
        IpcRequest::Ping => (IpcResponse::Pong, false),

        IpcRequest::GetBootstrapState => {
            let privacy = ctx.privacy.lock().unwrap().clone();
            let retention = ctx.retention.lock().unwrap().clone();
            let total_items = ctx.storage.count_items(SidebarFilter::All, "").unwrap_or(0);
            let collections = ctx.storage.list_collections().unwrap_or_default();
            let state = BootstrapState {
                monitoring_enabled: privacy.monitoring_enabled,
                paused: privacy.paused,
                dark_theme: ctx.dark_theme.load(Ordering::Relaxed),
                shortcut_spec: ctx.shortcut_spec.lock().unwrap().clone(),
                shortcut_conflict: ctx.shortcut_conflict.lock().unwrap().clone(),
                total_items,
                collections,
                privacy,
                retention,
                vault_dir: ctx.storage.vault_dir().to_string_lossy().into_owned(),
            };
            (IpcResponse::Bootstrap(Box::new(state)), false)
        }

        IpcRequest::QueryItems {
            filter,
            search,
            offset,
            limit,
        } => match ctx.storage.query_items_page(filter, &search, offset, limit) {
            Ok((total_matching, items)) => (
                IpcResponse::ItemsPage {
                    total_matching,
                    items,
                },
                false,
            ),
            Err(e) => (IpcResponse::Error(e), false),
        },

        IpcRequest::GetItemDetail { item_id } => match ctx.storage.get_item_detail(item_id) {
            Ok(d) => (IpcResponse::ItemDetail(Box::new(d)), false),
            Err(e) => (IpcResponse::Error(e), false),
        },

        IpcRequest::RequestVideoThumbnail { item_id } => {
            let Ok(detail) = ctx.storage.get_item_detail(item_id) else {
                return (IpcResponse::VideoThumbnail { thumb_path: None }, false);
            };
            let Some(first_vid) = detail.files.iter().find(|f| f.is_video && f.exists_now) else {
                return (IpcResponse::VideoThumbnail { thumb_path: None }, false);
            };
            match extract_shell_thumbnail_png(Path::new(&first_vid.original_path), 240, 160)
                .and_then(|png| ctx.storage.attach_item_thumbnail(item_id, &png))
            {
                Ok(path) => (
                    IpcResponse::VideoThumbnail {
                        thumb_path: Some(path.to_string_lossy().into_owned()),
                    },
                    false,
                ),
                Err(_) => (IpcResponse::VideoThumbnail { thumb_path: None }, false),
            }
        }

        IpcRequest::RestoreItem {
            item_id,
            plain_text_only,
            quick_paste,
        } => {
            let owner_hwnd = {
                let raw = ctx.hwnd.load(Ordering::Relaxed);
                if raw != 0 {
                    Some(HWND(raw as *mut _))
                } else {
                    None
                }
            };
            match restore_item_to_clipboard(&ctx.storage, item_id, plain_text_only, owner_hwnd) {
                Ok(report) => {
                    ctx.tracker.lock().unwrap().self_restored_seq = report.new_clipboard_seq;
                    if quick_paste {
                        let target_raw = ctx.last_external_hwnd.load(Ordering::SeqCst);
                        if target_raw != 0 {
                            std::thread::spawn(move || {
                                std::thread::sleep(Duration::from_millis(75));
                                let _ = send_paste_shortcut_to_window(HWND(target_raw as *mut _));
                            });
                        }
                    }
                    (IpcResponse::Restored(report), false)
                }
                Err(e) => (IpcResponse::Error(e), false),
            }
        }

        IpcRequest::TogglePin { item_id, pinned } => {
            if let Err(e) = ctx.storage.set_pinned(item_id, pinned) {
                return (IpcResponse::Error(e), false);
            }
            // Automatically snapshot pinned file items when within snapshot size limit
            if pinned {
                let policy = ctx.privacy.lock().unwrap().clone();
                let _ = ctx.storage.snapshot_item_files(item_id, &policy);
            }
            (IpcResponse::Ok, false)
        }

        IpcRequest::ToggleFavorite { item_id, favorite } => {
            match ctx.storage.set_favorite(item_id, favorite) {
                Ok(()) => (IpcResponse::Ok, false),
                Err(e) => (IpcResponse::Error(e), false),
            }
        }

        IpcRequest::SnapshotFiles { item_id } => {
            let policy = ctx.privacy.lock().unwrap().clone();
            match ctx.storage.snapshot_item_files(item_id, &policy) {
                Ok(n) => (IpcResponse::Count(n), false),
                Err(e) => (IpcResponse::Error(e), false),
            }
        }

        IpcRequest::CreateCollection { name } => match ctx.storage.create_collection(&name) {
            Ok(collection_id) => (IpcResponse::CollectionCreated { collection_id }, false),
            Err(e) => (IpcResponse::Error(e), false),
        },

        IpcRequest::AssignCollection {
            item_id,
            collection_id,
        } => match ctx.storage.assign_collection(item_id, collection_id) {
            Ok(()) => (IpcResponse::Ok, false),
            Err(e) => (IpcResponse::Error(e), false),
        },

        IpcRequest::DeleteItem { item_id } => match ctx.storage.delete_item(item_id) {
            Ok(()) => (IpcResponse::Ok, false),
            Err(e) => (IpcResponse::Error(e), false),
        },

        IpcRequest::ClearUnpinnedHistory => match ctx.storage.clear_unpinned_history() {
            Ok(n) => (IpcResponse::Count(n), false),
            Err(e) => (IpcResponse::Error(e), false),
        },

        IpcRequest::AcceptPrivacyConsent { enable_monitoring } => {
            let mut p = ctx.privacy.lock().unwrap();
            p.monitoring_enabled = enable_monitoring;
            p.paused = false;
            let _ = ctx.storage.save_privacy_config(&p);
            (IpcResponse::Ok, false)
        }

        IpcRequest::SetPaused { paused } => {
            let mut p = ctx.privacy.lock().unwrap();
            p.paused = paused;
            let _ = ctx.storage.save_privacy_config(&p);
            (IpcResponse::Ok, false)
        }

        IpcRequest::UpdatePrivacyConfig { config } => {
            let _ = ctx.storage.save_privacy_config(&config);
            *ctx.privacy.lock().unwrap() = config;
            (IpcResponse::Ok, false)
        }

        IpcRequest::UpdateTheme { dark_theme } => {
            ctx.dark_theme.store(dark_theme, Ordering::Relaxed);
            let _ = ctx
                .storage
                .save_setting("dark_theme", if dark_theme { "true" } else { "false" });
            (IpcResponse::Ok, false)
        }

        IpcRequest::UpdateShortcut { shortcut_spec } => {
            match parse_and_validate_shortcut(&shortcut_spec) {
                Ok(_) => {
                    *ctx.shortcut_spec.lock().unwrap() = shortcut_spec.clone();
                    let _ = ctx.storage.save_setting("shortcut_spec", &shortcut_spec);
                    let raw = ctx.hwnd.load(Ordering::Relaxed);
                    if raw != 0 {
                        unsafe {
                            let _ = PostMessageW(
                                Some(HWND(raw as *mut _)),
                                WM_REBIND_HOTKEY,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    (IpcResponse::Ok, false)
                }
                Err(e) => (IpcResponse::Error(e), false),
            }
        }

        IpcRequest::CreateBackup { dest_dir } => {
            match ctx.storage.backup_to(Path::new(&dest_dir)) {
                Ok(()) => (IpcResponse::Ok, false),
                Err(e) => (IpcResponse::Error(e), false),
            }
        }

        IpcRequest::RestoreBackup { src_dir } => {
            match ctx.storage.restore_backup_from(Path::new(&src_dir)) {
                Ok(()) => (IpcResponse::Ok, false),
                Err(e) => (IpcResponse::Error(e), false),
            }
        }

        IpcRequest::GetHostDiagnostics => {
            let ui_pid = {
                let p = ctx.ui_ready_pid.load(Ordering::SeqCst);
                if p != 0 {
                    Some(p)
                } else {
                    None
                }
            };
            let sequence_gaps = ctx.tracker.lock().unwrap().sequence_gaps;
            let diag = HostDiagnostics {
                daemon_pid: std::process::id(),
                ui_pid,
                captured_count: ctx.captured_count.load(Ordering::Relaxed),
                sequence_gaps,
                unsupported_count: ctx.unsupported_count.load(Ordering::Relaxed),
                last_clipboard_seq: ctx.last_seq.load(Ordering::Relaxed),
                shortcut_conflict: ctx.shortcut_conflict.lock().unwrap().clone(),
            };
            (IpcResponse::Diagnostics(diag), false)
        }

        IpcRequest::OpenUiWindow => {
            let raw = ctx.hwnd.load(Ordering::Relaxed);
            if raw != 0 {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(raw as *mut _)),
                        WM_SPAWN_UI_FROM_TRAY,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            (IpcResponse::Ok, false)
        }

        IpcRequest::CloseUiWindow => {
            close_ui_sync(ctx);
            (IpcResponse::Ok, false)
        }

        IpcRequest::ShouldUiClose => (
            IpcResponse::ShouldClose(ctx.ui_should_close.load(Ordering::SeqCst)),
            false,
        ),

        IpcRequest::NotifyUiReady { ui_pid } => {
            ctx.ui_ready_pid.store(ui_pid, Ordering::SeqCst);
            (IpcResponse::Ok, false)
        }

        IpcRequest::ShutdownDaemon => {
            close_ui_sync(ctx);
            ctx.shutting_down.store(true, Ordering::SeqCst);
            ctx.capture_wake_cv.notify_all();
            let raw = ctx.hwnd.load(Ordering::Relaxed);
            if raw != 0 {
                unsafe {
                    let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            (IpcResponse::Ok, true)
        }
    }
}

fn main() {
    let opts = parse_cli();

    // Single-instance check scoped to pipe name
    let mutex_label = format!(
        "Local\\ClipVaultMutex_{}",
        opts.pipe_name.replace(['\\', '.'], "_")
    );
    let mutex_wide = to_wide(&mutex_label);
    let _instance_mutex = unsafe {
        let h = CreateMutexW(None, false, PCWSTR(mutex_wide.as_ptr())).unwrap_or_default();
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = call_ipc(
                &opts.pipe_name,
                &IpcRequest::OpenUiWindow,
                Duration::from_secs(2),
            );
            if !h.is_invalid() {
                let _ = CloseHandle(h);
            }
            return;
        }
        h
    };

    let storage = match VaultStorage::open(&opts.vault_dir, ConnectionMode::OpenOnDemand) {
        Ok(s) => s,
        Err(_) => return,
    };

    let mut privacy = storage.load_privacy_config().unwrap_or_default();
    if opts.accept_privacy_for_bench && !privacy.monitoring_enabled {
        privacy.monitoring_enabled = true;
        let _ = storage.save_privacy_config(&privacy);
    }

    let dark_theme = storage
        .load_setting("dark_theme")
        .ok()
        .flatten()
        .map(|v| v != "false")
        .unwrap_or(true);
    let shortcut_spec = storage
        .load_setting("shortcut_spec")
        .ok()
        .flatten()
        .unwrap_or_else(|| "Ctrl+Shift+V".to_string());

    let mut ui_extra_args = Vec::new();
    if let Some(pages) = opts.bench_scroll_pages {
        ui_extra_args.push("--bench-scroll-pages".to_string());
        ui_extra_args.push(pages.to_string());
    }

    let initial_seq = unsafe { GetClipboardSequenceNumber() };
    let initial_tracker = CaptureTracker {
        last_captured_seq: initial_seq,
        ..Default::default()
    };

    let ctx = Arc::new(HostContext {
        storage,
        pipe_name: opts.pipe_name.clone(),
        ui_exe: opts.ui_exe,
        ui_extra_args,
        no_tray: opts.no_tray,
        hwnd: AtomicUsize::new(0),
        last_external_hwnd: AtomicUsize::new(0),
        privacy: Mutex::new(privacy),
        retention: Mutex::new(RetentionPolicy::default()),
        dark_theme: AtomicBool::new(dark_theme),
        shortcut_spec: Mutex::new(shortcut_spec),
        shortcut_conflict: Mutex::new(None),
        tracker: Mutex::new(initial_tracker),
        capture_wake_mtx: Mutex::new(0),
        capture_wake_cv: Condvar::new(),
        shutting_down: AtomicBool::new(false),
        ui_child: Mutex::new(None),
        ui_ready_pid: AtomicU32::new(0),
        ui_should_close: AtomicBool::new(false),
        captured_count: AtomicU64::new(0),
        unsupported_count: AtomicU64::new(0),
        last_seq: AtomicU32::new(initial_seq),
    });
    let _ = GLOBAL_HOST.set(Arc::clone(&ctx));

    // Main Win32 thread: create unshown 0x0 host window + register AddClipboardFormatListener BEFORE starting IPC
    // so that as soon as any client receives IpcResponse::Pong, WM_CLIPBOARDUPDATE listening is already active!
    unsafe {
        let class_wide = to_wide("ClipVaultHostWindowClass");
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(host_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR(class_wide.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0),
            PCWSTR(class_wide.as_ptr()),
            PCWSTR(class_wide.as_ptr()),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        ) else {
            return;
        };

        ctx.hwnd.store(hwnd.0 as usize, Ordering::SeqCst);
        let _ = AddClipboardFormatListener(hwnd);
        let seq_now = GetClipboardSequenceNumber();
        ctx.last_seq.store(seq_now, Ordering::Relaxed);
        ctx.tracker.lock().unwrap().last_captured_seq = seq_now;
        bind_global_hotkey(hwnd, &ctx, opts.no_hotkey);

        if !opts.no_tray {
            add_system_tray_icon(hwnd);
        }

        // Spawn 192 KiB-stack capture worker thread (0% idle CPU via Condvar)
        let ctx_capture = Arc::clone(&ctx);
        std::thread::Builder::new()
            .name("clipvault-capture".into())
            .stack_size(192 * 1024)
            .spawn(move || run_capture_worker(ctx_capture))
            .expect("spawn capture worker");

        // Spawn 256 KiB-stack Named Pipe IPC server thread
        let ctx_ipc = Arc::clone(&ctx);
        std::thread::Builder::new()
            .name("clipvault-ipc".into())
            .stack_size(256 * 1024)
            .spawn(move || loop {
                let ctx_req = Arc::clone(&ctx_ipc);
                let quit = serve_one_ipc(&ctx_ipc.pipe_name, move |req| {
                    handle_ipc_request(&ctx_req, req)
                });
                if matches!(quit, Ok(true)) || ctx_ipc.shutting_down.load(Ordering::SeqCst) {
                    break;
                }
            })
            .expect("spawn ipc server");

        if opts.open_on_start {
            launch_or_toggle_ui(&ctx, false);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    ctx.shutting_down.store(true, Ordering::SeqCst);
    ctx.capture_wake_cv.notify_all();
    close_ui_sync(&ctx);
}
