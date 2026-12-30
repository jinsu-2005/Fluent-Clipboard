#![windows_subsystem = "windows"]
//! ClipVault Background Host (`clipvault.exe`):
//! Ultra-lightweight pure-Win32 event-driven clipboard monitor, dark-mode system tray host,
//! global hotkey handler, and local Named Pipe IPC server. Links ZERO GUI framework dependencies.

use clipvault_core::clipboard_win32::{capture_from_system_clipboard, CaptureTracker};
use clipvault_core::i18n;
use clipvault_core::model::{CaptureOutcome, PrivacyConfig};
use clipvault_core::ole::capture_ole_virtual_files_isolated;
use clipvault_core::restore::{restore_item_to_clipboard, send_paste_shortcut_to_window};
use clipvault_core::shell_thumb::extract_shell_thumbnail_png;
use clipvault_core::storage::{ConnectionMode, RetentionPolicy, SidebarFilter, VaultStorage};
use clipvault_ipc::{
    call_ipc, default_pipe_name, normalize_shortcut_display, parse_and_validate_shortcut,
    serve_ipc_loop, BootstrapState, HostDiagnostics, IpcRequest, IpcResponse, UiLaunchMode,
};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;
use windows::core::{w, PCSTR, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, HWND, LPARAM, LRESULT, POINT,
    WPARAM,
};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, GetClipboardSequenceNumber, RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyMenu, DestroyWindow, DispatchMessageW, GetClassNameW, GetCursorPos, GetForegroundWindow,
    GetMessageW, GetSystemMetrics, GetWindowThreadProcessId, KillTimer, LoadIconW, LoadImageW,
    PostMessageW, PostQuitMessage, RegisterClassW, SendMessageW, SetForegroundWindow, SetTimer,
    TrackPopupMenu, TranslateMessage, HICON, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTSIZE,
    LR_LOADFROMFILE, LR_SHARED, MF_SEPARATOR, MF_STRING, MSG, SM_CXSMICON, SM_CYSMICON,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE, WM_APP,
    WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP,
    WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};

const WM_TRAYICON: u32 = WM_APP + 1;
const WM_REBIND_HOTKEY: u32 = WM_APP + 2;
const WM_OPEN_UI_MODE: u32 = WM_APP + 3;
const HOTKEY_ID: i32 = 0x4356; // 'CV'
const TIMER_TRAY_SINGLE_CLICK: usize = 0x5443;

const CMD_QUICK_PASTE: usize = 1001;
const CMD_OPEN_LIBRARY: usize = 1002;
const CMD_TOGGLE_PAUSE: usize = 1003;
const CMD_SETTINGS: usize = 1004;
const CMD_CLEAR_UNPINNED: usize = 1005;
const CMD_QUIT: usize = 1006;

const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE_NAME: PCWSTR = w!("ClipVault");

type SetPreferredAppModeFn = unsafe extern "system" fn(i32) -> i32;
type FlushMenuThemesFn = unsafe extern "system" fn();

static FLUSH_MENU_THEMES: OnceLock<FlushMenuThemesFn> = OnceLock::new();

fn init_win32_dark_menu_theme() {
    // SAFETY: Loads system uxtheme.dll from System32 and invokes undocumented Windows 10/11
    // dark context menu ordinals 135 (SetPreferredAppMode(AllowDark=1)) and 136 (FlushMenuThemes).
    unsafe {
        let Ok(hmod) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else {
            return;
        };
        if let Some(proc_135) = GetProcAddress(hmod, PCSTR(135usize as *const u8)) {
            let set_mode: SetPreferredAppModeFn = std::mem::transmute(proc_135);
            let _ = set_mode(1); // AllowDark
        }
        if let Some(proc_136) = GetProcAddress(hmod, PCSTR(136usize as *const u8)) {
            let flush: FlushMenuThemesFn = std::mem::transmute(proc_136);
            let _ = FLUSH_MENU_THEMES.set(flush);
            flush();
        }
    }
}

fn flush_win32_menu_themes() {
    if let Some(flush) = FLUSH_MENU_THEMES.get() {
        // SAFETY: Function pointer validated at startup from uxtheme.dll ordinal 136.
        unsafe {
            flush();
        }
    }
}

fn query_start_with_windows() -> bool {
    // SAFETY: Read-only HKCU Run key existence query.
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            Some(0),
            KEY_QUERY_VALUE,
            &mut hkey,
        ) != ERROR_SUCCESS
        {
            return false;
        }
        let res = RegQueryValueExW(hkey, RUN_VALUE_NAME, None, None, None, None);
        let _ = RegCloseKey(hkey);
        res == ERROR_SUCCESS
    }
}

fn set_start_with_windows(enabled: bool) -> Result<(), String> {
    // SAFETY: Updates only the current user's HKCU Run key for ClipVault.
    unsafe {
        let mut hkey = HKEY::default();
        let open_err = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        );
        if open_err != ERROR_SUCCESS {
            return Err(format!("Failed opening startup registry key: {open_err:?}"));
        }
        let res = if enabled {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let quoted = format!("\"{}\"", exe.to_string_lossy());
            let wide: Vec<u16> = quoted.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes: &[u8] =
                std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2);
            RegSetValueExW(hkey, RUN_VALUE_NAME, Some(0), REG_SZ, Some(bytes))
        } else {
            let del = RegDeleteValueW(hkey, RUN_VALUE_NAME);
            if del.0 == 2 {
                ERROR_SUCCESS // ERROR_FILE_NOT_FOUND: already absent
            } else {
                del
            }
        };
        let _ = RegCloseKey(hkey);
        if res == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("Failed updating startup registry value: {res:?}"))
        }
    }
}

fn mode_to_wparam(mode: UiLaunchMode) -> usize {
    match mode {
        UiLaunchMode::Widget => 0,
        UiLaunchMode::Library => 1,
        UiLaunchMode::Settings => 2,
    }
}

fn mode_from_wparam(v: usize) -> UiLaunchMode {
    match v {
        0 => UiLaunchMode::Widget,
        2 => UiLaunchMode::Settings,
        _ => UiLaunchMode::Library,
    }
}

struct HostContext {
    storage: VaultStorage,
    pipe_name: String,
    ui_exe: PathBuf,
    ui_extra_args: Vec<String>,
    no_tray: bool,
    no_hotkey: bool,
    test_allow_os_excluded: bool,
    hwnd: AtomicUsize,
    last_external_hwnd: AtomicUsize,
    privacy: Mutex<PrivacyConfig>,
    retention: Mutex<RetentionPolicy>,
    dark_theme: AtomicBool,
    compact_widget_on_shortcut: AtomicBool,
    close_after_pasting: AtomicBool,
    sidebar_expanded: AtomicBool,
    inspector_visible: AtomicBool,
    grid_mode: AtomicBool,
    language: Mutex<String>,
    shortcut_spec: Mutex<String>,
    shortcut_conflict: Mutex<Option<String>>,
    tracker: Mutex<CaptureTracker>,
    capture_wake_mtx: Mutex<u64>,
    capture_wake_cv: Condvar,
    shutting_down: AtomicBool,
    ui_child: Mutex<Option<Child>>,
    ui_active_mode: Mutex<Option<UiLaunchMode>>,
    pending_mode_switch: Mutex<Option<UiLaunchMode>>,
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
    test_allow_os_excluded: bool,
    open_on_start: bool,
    bench_scroll_pages: Option<usize>,
}

fn parse_cli() -> CliOptions {
    let default_vault = std::env::var("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("ClipVault"))
        .unwrap_or_else(|_| std::env::temp_dir().join("ClipVault"));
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
        test_allow_os_excluded: false,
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
            "--test-allow-os-excluded" => opts.test_allow_os_excluded = true,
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

fn update_tray_tooltip(hwnd: HWND, ctx: &HostContext) {
    if ctx.no_tray {
        return;
    }
    let spec = ctx.shortcut_spec.lock().unwrap().clone();
    // SAFETY: Standard Shell_NotifyIconW NIM_MODIFY tooltip refresh.
    unsafe {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_TIP,
            ..Default::default()
        };
        let tip = format!("ClipVault ({spec})");
        for (i, u) in tip.encode_utf16().take(nid.szTip.len() - 1).enumerate() {
            nid.szTip[i] = u;
        }
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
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
                Err(_) => {
                    *ctx.shortcut_conflict.lock().unwrap() = Some(format!(
                        "{spec} is already in use by another app. Choose another shortcut."
                    ));
                }
            }
        }
        Err(msg) => {
            *ctx.shortcut_conflict.lock().unwrap() = Some(msg);
        }
    }
    update_tray_tooltip(hwnd, ctx);
}

fn is_shell_tray_window(hwnd: HWND) -> bool {
    let mut cls = [0u16; 64];
    // SAFETY: Queries window class name into stack buffer.
    let len = unsafe { GetClassNameW(hwnd, &mut cls) };
    if len <= 0 {
        return false;
    }
    let name = String::from_utf16_lossy(&cls[..len as usize]);
    matches!(
        name.as_str(),
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
    )
}

fn capture_external_foreground(ctx: &HostContext) {
    // SAFETY: Queries current foreground HWND and PID before UI steals focus.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid()
            || fg.0.is_null()
            || (fg.0 as usize) == ctx.hwnd.load(Ordering::Relaxed)
            || is_shell_tray_window(fg)
        {
            return;
        }
        let ui_pid = ctx.ui_ready_pid.load(Ordering::SeqCst);
        if ui_pid != 0 {
            let mut fg_pid = 0u32;
            GetWindowThreadProcessId(fg, Some(&mut fg_pid));
            if fg_pid == ui_pid {
                return;
            }
        }
        ctx.last_external_hwnd
            .store(fg.0 as usize, Ordering::SeqCst);
    }
}

fn launch_or_switch_ui(ctx: &HostContext, mode: UiLaunchMode, toggle_if_same_mode: bool) {
    capture_external_foreground(ctx);

    let mut need_close_first = false;
    {
        let mut guard = ctx.ui_child.lock().unwrap();
        if let Some(ref mut child) = *guard {
            if let Ok(None) = child.try_wait() {
                let current_mode = *ctx.ui_active_mode.lock().unwrap();
                if current_mode == Some(mode) && toggle_if_same_mode {
                    ctx.ui_should_close.store(true, Ordering::SeqCst);
                    return;
                }
                // Switch seamlessly in-place between Library <-> Settings within the same MainWindow
                if matches!(
                    (current_mode, mode),
                    (
                        Some(UiLaunchMode::Library | UiLaunchMode::Settings),
                        UiLaunchMode::Library | UiLaunchMode::Settings
                    )
                ) {
                    *ctx.pending_mode_switch.lock().unwrap() = Some(mode);
                    *ctx.ui_active_mode.lock().unwrap() = Some(mode);
                    let pid = ctx.ui_ready_pid.load(Ordering::SeqCst);
                    if pid != 0 {
                        unsafe {
                            let _ = AllowSetForegroundWindow(pid);
                        }
                    }
                    return;
                }
                // Switching between WidgetWindow and MainWindow requires closing old process first
                need_close_first = true;
            } else {
                *guard = None;
                *ctx.ui_active_mode.lock().unwrap() = None;
                ctx.ui_ready_pid.store(0, Ordering::SeqCst);
                ctx.storage.set_ui_session_active(false);
            }
        }
    }

    if need_close_first {
        close_ui_sync(ctx);
    }

    ctx.ui_should_close.store(false, Ordering::SeqCst);
    ctx.ui_ready_pid.store(0, Ordering::SeqCst);
    *ctx.pending_mode_switch.lock().unwrap() = None;
    ctx.storage.set_ui_session_active(true);

    let mut cmd = Command::new(&ctx.ui_exe);
    cmd.arg("--pipe")
        .arg(&ctx.pipe_name)
        .arg("--mode")
        .arg(mode.as_cli_arg());
    if mode != UiLaunchMode::Widget {
        for extra in &ctx.ui_extra_args {
            cmd.arg(extra);
        }
    }

    match cmd.spawn() {
        Ok(child) => {
            let pid = child.id();
            // SAFETY: Permits the newly launched UI process to take foreground keyboard focus immediately.
            unsafe {
                let _ = AllowSetForegroundWindow(pid);
            }
            *ctx.ui_active_mode.lock().unwrap() = Some(mode);
            *ctx.ui_child.lock().unwrap() = Some(child);
        }
        Err(_) => {
            ctx.storage.set_ui_session_active(false);
        }
    }
}

fn close_ui_sync(ctx: &HostContext) {
    ctx.ui_should_close.store(true, Ordering::SeqCst);
    let child_opt = ctx.ui_child.lock().unwrap().take();
    if let Some(mut child) = child_opt {
        for _ in 0..80 {
            if let Ok(Some(_)) = child.try_wait() {
                ctx.ui_ready_pid.store(0, Ordering::SeqCst);
                *ctx.ui_active_mode.lock().unwrap() = None;
                ctx.storage.set_ui_session_active(false);
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    ctx.ui_ready_pid.store(0, Ordering::SeqCst);
    *ctx.ui_active_mode.lock().unwrap() = None;
    ctx.storage.set_ui_session_active(false);
}

unsafe fn show_tray_context_menu(hwnd: HWND, ctx: &HostContext) {
    flush_win32_menu_themes();
    let Ok(menu) = CreatePopupMenu() else {
        return;
    };
    let spec = ctx.shortcut_spec.lock().unwrap().clone();
    let paused = ctx.privacy.lock().unwrap().paused;
    let lang = ctx.language.lock().unwrap().clone();

    let quick_paste_label = to_wide(&i18n::tray_quick_paste(&lang, &spec));
    let library_label = to_wide(i18n::tray_open_library(&lang));
    let pause_label = to_wide(if paused {
        i18n::tray_resume_monitoring(&lang)
    } else {
        i18n::tray_pause_monitoring(&lang)
    });
    let settings_label = to_wide(i18n::tray_settings(&lang));
    let clear_label = to_wide(i18n::tray_clear_unpinned(&lang));
    let quit_label = to_wide(i18n::tray_quit(&lang));

    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_QUICK_PASTE,
        PCWSTR(quick_paste_label.as_ptr()),
    );
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_OPEN_LIBRARY,
        PCWSTR(library_label.as_ptr()),
    );
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_TOGGLE_PAUSE,
        PCWSTR(pause_label.as_ptr()),
    );
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_SETTINGS,
        PCWSTR(settings_label.as_ptr()),
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_CLEAR_UNPINNED,
        PCWSTR(clear_label.as_ptr()),
    );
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
        CMD_QUICK_PASTE => launch_or_switch_ui(ctx, UiLaunchMode::Widget, false),
        CMD_OPEN_LIBRARY => launch_or_switch_ui(ctx, UiLaunchMode::Library, false),
        CMD_TOGGLE_PAUSE => {
            let mut p = ctx.privacy.lock().unwrap();
            p.paused = !p.paused;
            let _ = ctx.storage.save_privacy_config(&p);
        }
        CMD_SETTINGS => launch_or_switch_ui(ctx, UiLaunchMode::Settings, false),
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
                    let mode = if ctx.compact_widget_on_shortcut.load(Ordering::Relaxed) {
                        UiLaunchMode::Widget
                    } else {
                        UiLaunchMode::Library
                    };
                    launch_or_switch_ui(ctx, mode, true);
                }
            }
            LRESULT(0)
        }
        WM_OPEN_UI_MODE => {
            if let Some(ctx) = GLOBAL_HOST.get() {
                let mode = mode_from_wparam(wparam.0);
                launch_or_switch_ui(ctx, mode, false);
            }
            LRESULT(0)
        }
        WM_REBIND_HOTKEY => {
            if let Some(ctx) = GLOBAL_HOST.get() {
                bind_global_hotkey(hwnd, ctx, ctx.no_hotkey);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_TRAY_SINGLE_CLICK {
                let _ = unsafe { KillTimer(Some(hwnd), TIMER_TRAY_SINGLE_CLICK) };
                if let Some(ctx) = GLOBAL_HOST.get() {
                    launch_or_switch_ui(ctx, UiLaunchMode::Widget, true);
                }
            }
            LRESULT(0)
        }
        WM_TRAYICON => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if let Some(ctx) = GLOBAL_HOST.get() {
                if ev == WM_LBUTTONDBLCLK {
                    let _ = unsafe { KillTimer(Some(hwnd), TIMER_TRAY_SINGLE_CLICK) };
                    launch_or_switch_ui(ctx, UiLaunchMode::Library, false);
                } else if ev == WM_LBUTTONUP {
                    // Brief one-shot discriminator so double-click opens Full Library without double-launching Widget
                    let _ = unsafe { SetTimer(Some(hwnd), TIMER_TRAY_SINGLE_CLICK, 220, None) };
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
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_TRAY_SINGLE_CLICK) };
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

fn load_tray_icon() -> HICON {
    // SAFETY: Loads ClipVault embedded Win32 icon resource ID 1 at small tray DPI size,
    // falling back to adjacent `clipvault.ico` and finally `IDI_APPLICATION`.
    unsafe {
        let cx = GetSystemMetrics(SM_CXSMICON).max(16);
        let cy = GetSystemMetrics(SM_CYSMICON).max(16);
        if let Ok(hmod) = GetModuleHandleW(None) {
            if let Ok(handle) = LoadImageW(
                Some(hmod.into()),
                PCWSTR(std::ptr::without_provenance(1)),
                IMAGE_ICON,
                cx,
                cy,
                LR_SHARED,
            ) {
                if !handle.is_invalid() && !handle.0.is_null() {
                    return HICON(handle.0);
                }
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            let ico_path = exe.with_file_name("clipvault.ico");
            if ico_path.exists() {
                let wide = to_wide(&ico_path.to_string_lossy());
                if let Ok(handle) = LoadImageW(
                    None,
                    PCWSTR(wide.as_ptr()),
                    IMAGE_ICON,
                    cx,
                    cy,
                    LR_LOADFROMFILE | LR_DEFAULTSIZE,
                ) {
                    if !handle.is_invalid() && !handle.0.is_null() {
                        return HICON(handle.0);
                    }
                }
            }
        }
        LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
    }
}

fn add_system_tray_icon(hwnd: HWND, shortcut_spec: &str) {
    // SAFETY: Standard Win32 Shell_NotifyIconW NIM_ADD registration with ClipVault clipboard icon.
    unsafe {
        let icon = load_tray_icon();
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAYICON,
            hIcon: icon,
            ..Default::default()
        };
        let tip = format!("ClipVault ({shortcut_spec})");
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

        let mut policy = ctx.privacy.lock().unwrap().clone();
        if ctx.test_allow_os_excluded {
            policy.respect_os_exclude_signals = false;
        }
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
                compact_widget_on_shortcut: ctx.compact_widget_on_shortcut.load(Ordering::Relaxed),
                close_after_pasting: ctx.close_after_pasting.load(Ordering::Relaxed),
                start_with_windows: query_start_with_windows(),
                sidebar_expanded: ctx.sidebar_expanded.load(Ordering::Relaxed),
                inspector_visible: ctx.inspector_visible.load(Ordering::Relaxed),
                grid_mode: ctx.grid_mode.load(Ordering::Relaxed),
                language: ctx.language.lock().unwrap().clone(),
                last_clipboard_seq: ctx.last_seq.load(Ordering::Relaxed),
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
            match extract_shell_thumbnail_png(Path::new(&first_vid.original_path), 360, 220)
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
                                std::thread::sleep(Duration::from_millis(65));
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

        IpcRequest::RenameCollection {
            collection_id,
            name,
        } => match ctx.storage.rename_collection(collection_id, &name) {
            Ok(()) => (IpcResponse::Ok, false),
            Err(e) => (IpcResponse::Error(e), false),
        },

        IpcRequest::DeleteCollection { collection_id } => {
            match ctx.storage.delete_collection(collection_id) {
                Ok(()) => (IpcResponse::Ok, false),
                Err(e) => (IpcResponse::Error(e), false),
            }
        }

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

        IpcRequest::UpdateLanguage { language } => {
            let norm = i18n::normalize_language(&language).to_string();
            *ctx.language.lock().unwrap() = norm.clone();
            let _ = ctx.storage.save_setting("language", &norm);
            (IpcResponse::Ok, false)
        }

        IpcRequest::UpdateShortcut { shortcut_spec } => {
            match parse_and_validate_shortcut(&shortcut_spec) {
                Ok(_) => {
                    let normalized = normalize_shortcut_display(&shortcut_spec);
                    *ctx.shortcut_spec.lock().unwrap() = normalized.clone();
                    let _ = ctx.storage.save_setting("shortcut_spec", &normalized);
                    let raw = ctx.hwnd.load(Ordering::Relaxed);
                    if raw != 0 {
                        // Synchronous SendMessageW so RegisterHotKey runs before returning status to Settings!
                        unsafe {
                            let _ = SendMessageW(
                                HWND(raw as *mut _),
                                WM_REBIND_HOTKEY,
                                Some(WPARAM(0)),
                                Some(LPARAM(0)),
                            );
                        }
                    }
                    if let Some(conflict) = ctx.shortcut_conflict.lock().unwrap().clone() {
                        (IpcResponse::Error(conflict), false)
                    } else {
                        (IpcResponse::Ok, false)
                    }
                }
                Err(e) => (IpcResponse::Error(e), false),
            }
        }

        IpcRequest::UpdatePopupPrefs {
            compact_widget_on_shortcut,
            close_after_pasting,
        } => {
            ctx.compact_widget_on_shortcut
                .store(compact_widget_on_shortcut, Ordering::Relaxed);
            ctx.close_after_pasting
                .store(close_after_pasting, Ordering::Relaxed);
            let _ = ctx.storage.save_setting(
                "compact_widget_on_shortcut",
                if compact_widget_on_shortcut {
                    "true"
                } else {
                    "false"
                },
            );
            let _ = ctx.storage.save_setting(
                "close_after_pasting",
                if close_after_pasting { "true" } else { "false" },
            );
            (IpcResponse::Ok, false)
        }

        IpcRequest::UpdateUiLayoutPrefs {
            sidebar_expanded,
            inspector_visible,
            grid_mode,
        } => {
            ctx.sidebar_expanded
                .store(sidebar_expanded, Ordering::Relaxed);
            ctx.inspector_visible
                .store(inspector_visible, Ordering::Relaxed);
            ctx.grid_mode.store(grid_mode, Ordering::Relaxed);
            let _ = ctx.storage.save_setting(
                "sidebar_expanded",
                if sidebar_expanded { "true" } else { "false" },
            );
            let _ = ctx.storage.save_setting(
                "inspector_visible",
                if inspector_visible { "true" } else { "false" },
            );
            let _ = ctx
                .storage
                .save_setting("grid_mode", if grid_mode { "true" } else { "false" });
            (IpcResponse::Ok, false)
        }

        IpcRequest::SetStartWithWindows { enabled } => match set_start_with_windows(enabled) {
            Ok(()) => (IpcResponse::Ok, false),
            Err(e) => (IpcResponse::Error(e), false),
        },

        IpcRequest::SetUiSessionActive { active } => {
            ctx.storage.set_ui_session_active(active);
            (IpcResponse::Ok, false)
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
                        WM_OPEN_UI_MODE,
                        WPARAM(mode_to_wparam(UiLaunchMode::Library)),
                        LPARAM(0),
                    );
                }
            }
            (IpcResponse::Ok, false)
        }

        IpcRequest::OpenUiMode { mode } => {
            let raw = ctx.hwnd.load(Ordering::Relaxed);
            if raw != 0 {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(raw as *mut _)),
                        WM_OPEN_UI_MODE,
                        WPARAM(mode_to_wparam(mode)),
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

        IpcRequest::PollUiState => {
            let switch_mode = ctx.pending_mode_switch.lock().unwrap().take();
            let paused = ctx.privacy.lock().unwrap().paused;
            let language = ctx.language.lock().unwrap().clone();
            (
                IpcResponse::UiPollState {
                    should_close: ctx.ui_should_close.load(Ordering::SeqCst),
                    switch_mode,
                    last_clipboard_seq: ctx.last_seq.load(Ordering::Relaxed),
                    paused,
                    dark_theme: ctx.dark_theme.load(Ordering::Relaxed),
                    language,
                },
                false,
            )
        }

        IpcRequest::NotifyUiReady { ui_pid } => {
            ctx.ui_ready_pid.store(ui_pid, Ordering::SeqCst);
            ctx.storage.set_ui_session_active(true);
            (IpcResponse::Ok, false)
        }

        IpcRequest::NotifyUiClosing { ui_pid } => {
            if ctx.ui_ready_pid.load(Ordering::SeqCst) == ui_pid {
                ctx.ui_ready_pid.store(0, Ordering::SeqCst);
                *ctx.ui_active_mode.lock().unwrap() = None;
                ctx.storage.set_ui_session_active(false);
            }
            if let Ok(mut guard) = ctx.ui_child.lock() {
                if let Some(ref mut ch) = *guard {
                    if ch.id() == ui_pid {
                        let _ = ch.try_wait();
                        *guard = None;
                    }
                }
            }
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

fn load_bool_setting(storage: &VaultStorage, key: &str, default: bool) -> bool {
    storage
        .load_setting(key)
        .ok()
        .flatten()
        .map(|v| v != "false")
        .unwrap_or(default)
}

fn main() {
    init_win32_dark_menu_theme();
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
                &IpcRequest::OpenUiMode {
                    mode: UiLaunchMode::Library,
                },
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

    let dark_theme = load_bool_setting(&storage, "dark_theme", true);
    let compact_widget_on_shortcut =
        load_bool_setting(&storage, "compact_widget_on_shortcut", true);
    let close_after_pasting = load_bool_setting(&storage, "close_after_pasting", true);
    let sidebar_expanded = load_bool_setting(&storage, "sidebar_expanded", true);
    let inspector_visible = load_bool_setting(&storage, "inspector_visible", true);
    let grid_mode = load_bool_setting(&storage, "grid_mode", true);
    let language = storage
        .load_setting("language")
        .ok()
        .flatten()
        .map(|l| i18n::normalize_language(&l).to_string())
        .unwrap_or_else(|| "en".to_string());
    let shortcut_spec = storage
        .load_setting("shortcut_spec")
        .ok()
        .flatten()
        .map(|s| normalize_shortcut_display(&s))
        .unwrap_or_else(|| "Alt + V".to_string());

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
        no_hotkey: opts.no_hotkey,
        test_allow_os_excluded: opts.test_allow_os_excluded,
        hwnd: AtomicUsize::new(0),
        last_external_hwnd: AtomicUsize::new(0),
        privacy: Mutex::new(privacy),
        retention: Mutex::new(RetentionPolicy::default()),
        dark_theme: AtomicBool::new(dark_theme),
        compact_widget_on_shortcut: AtomicBool::new(compact_widget_on_shortcut),
        close_after_pasting: AtomicBool::new(close_after_pasting),
        sidebar_expanded: AtomicBool::new(sidebar_expanded),
        inspector_visible: AtomicBool::new(inspector_visible),
        grid_mode: AtomicBool::new(grid_mode),
        language: Mutex::new(language),
        shortcut_spec: Mutex::new(shortcut_spec.clone()),
        shortcut_conflict: Mutex::new(None),
        tracker: Mutex::new(initial_tracker),
        capture_wake_mtx: Mutex::new(0),
        capture_wake_cv: Condvar::new(),
        shutting_down: AtomicBool::new(false),
        ui_child: Mutex::new(None),
        ui_active_mode: Mutex::new(None),
        pending_mode_switch: Mutex::new(None),
        ui_ready_pid: AtomicU32::new(0),
        ui_should_close: AtomicBool::new(false),
        captured_count: AtomicU64::new(0),
        unsupported_count: AtomicU64::new(0),
        last_seq: AtomicU32::new(initial_seq),
    });
    let _ = GLOBAL_HOST.set(Arc::clone(&ctx));

    // Main Win32 thread: create unshown 0x0 host window + register AddClipboardFormatListener BEFORE starting IPC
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
            add_system_tray_icon(hwnd, &shortcut_spec);
        }

        // Spawn 192 KiB-stack capture worker thread (0% idle CPU via Condvar)
        let ctx_capture = Arc::clone(&ctx);
        std::thread::Builder::new()
            .name("clipvault-capture".into())
            .stack_size(192 * 1024)
            .spawn(move || run_capture_worker(ctx_capture))
            .expect("spawn capture worker");

        // Spawn 256 KiB-stack Named Pipe IPC server thread with overlapped pre-allocated next pipe
        let ctx_ipc = Arc::clone(&ctx);
        std::thread::Builder::new()
            .name("clipvault-ipc".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let _ = serve_ipc_loop(&ctx_ipc.pipe_name, &ctx_ipc.shutting_down, |req| {
                    handle_ipc_request(&ctx_ipc, req)
                });
            })
            .expect("spawn ipc server");

        if opts.open_on_start {
            launch_or_switch_ui(&ctx, UiLaunchMode::Library, false);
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
