//! Typed local-only Named Pipe IPC protocol and shortcut validation shared by `fluent-clipboard-host` and `fluent-clipboard-ui`.

use fluent_clipboard_core::model::PrivacyConfig;
use fluent_clipboard_core::restore::RestoreReport;
use fluent_clipboard_core::storage::{
    CollectionRecord, HistoryItemDetail, HistoryItemSummary, RetentionPolicy, SidebarFilter,
};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL,
    INVALID_HANDLE_VALUE,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
};

const MAX_IPC_FRAME_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum UiLaunchMode {
    #[default]
    Widget,
    Library,
    Settings,
}

impl UiLaunchMode {
    pub fn as_cli_arg(&self) -> &'static str {
        match self {
            Self::Widget => "widget",
            Self::Library => "library",
            Self::Settings => "settings",
        }
    }

    pub fn from_cli_arg(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "widget" => Self::Widget,
            "settings" => Self::Settings,
            _ => Self::Library,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    System,
    Dark,
    Light,
}

impl ThemeMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "dark" => Self::Dark,
            "light" => Self::Light,
            _ => Self::System,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WidgetPosition {
    #[default]
    Cursor,
    BottomRight,
    BottomLeft,
    Center,
    Last,
}

impl WidgetPosition {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Cursor => "cursor",
            Self::BottomRight => "bottom_right",
            Self::BottomLeft => "bottom_left",
            Self::Center => "center",
            Self::Last => "last",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "bottom_right" => Self::BottomRight,
            "bottom_left" => Self::BottomLeft,
            "center" => Self::Center,
            "last" => Self::Last,
            _ => Self::Cursor,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedHotkey {
    pub modifiers: u32,
    pub vk: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootstrapState {
    pub monitoring_enabled: bool,
    pub paused: bool,
    pub dark_theme: bool,
    pub theme_mode: ThemeMode,
    pub shortcut_spec: String,
    pub shortcut_conflict: Option<String>,
    pub close_after_pasting: bool,
    pub paste_plain_text_default: bool,
    pub hide_timestamps: bool,
    pub show_monitoring_status: bool,
    pub widget_position: WidgetPosition,
    pub widget_last_x: Option<i32>,
    pub widget_last_y: Option<i32>,
    pub start_with_windows: bool,
    pub sidebar_expanded: bool,
    pub inspector_visible: bool,
    pub grid_mode: bool,
    pub language: String,
    pub last_clipboard_seq: u32,
    pub total_items: usize,
    pub collections: Vec<CollectionRecord>,
    pub privacy: PrivacyConfig,
    pub retention: RetentionPolicy,
    pub vault_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostDiagnostics {
    pub daemon_pid: u32,
    pub ui_pid: Option<u32>,
    pub captured_count: u64,
    pub sequence_gaps: u64,
    pub unsupported_count: u64,
    pub last_clipboard_seq: u32,
    pub shortcut_conflict: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcRequest {
    Ping,
    GetBootstrapState,
    QueryItems {
        filter: SidebarFilter,
        search: String,
        offset: usize,
        limit: usize,
    },
    GetItemDetail {
        item_id: i64,
    },
    RequestVideoThumbnail {
        item_id: i64,
    },
    RestoreItem {
        item_id: i64,
        plain_text_only: bool,
        quick_paste: bool,
    },
    TogglePin {
        item_id: i64,
        pinned: bool,
    },
    ToggleFavorite {
        item_id: i64,
        favorite: bool,
    },
    SnapshotFiles {
        item_id: i64,
    },
    CreateCollection {
        name: String,
    },
    RenameCollection {
        collection_id: i64,
        name: String,
    },
    DeleteCollection {
        collection_id: i64,
    },
    AssignCollection {
        item_id: i64,
        collection_id: Option<i64>,
    },
    DeleteItem {
        item_id: i64,
    },
    ClearUnpinnedHistory,
    AcceptPrivacyConsent {
        enable_monitoring: bool,
    },
    SetPaused {
        paused: bool,
    },
    UpdatePrivacyConfig {
        config: PrivacyConfig,
    },
    UpdatePrivacyToggles {
        ignore_password_managers: bool,
        encrypt_blobs_dpapi: bool,
    },
    UpdateThemeMode {
        theme_mode: ThemeMode,
    },
    UpdateLanguage {
        language: String,
    },
    UpdateShortcut {
        shortcut_spec: String,
    },
    UpdateDisplayPrefs {
        hide_timestamps: bool,
        show_monitoring_status: bool,
    },
    UpdateBehaviorPrefs {
        widget_position: WidgetPosition,
        close_after_pasting: bool,
        paste_plain_text_default: bool,
    },
    UpdateRetentionPrefs {
        max_unpinned_items: usize,
        auto_expire_days: Option<u32>,
    },
    SaveWidgetLastPos {
        x: i32,
        y: i32,
    },
    UpdateUiLayoutPrefs {
        sidebar_expanded: bool,
        inspector_visible: bool,
        grid_mode: bool,
    },
    SetStartWithWindows {
        enabled: bool,
    },
    SetUiSessionActive {
        active: bool,
    },
    CreateBackup {
        dest_dir: String,
    },
    RestoreBackup {
        src_dir: String,
    },
    GetHostDiagnostics,
    OpenUiWindow,
    OpenUiMode {
        mode: UiLaunchMode,
    },
    CloseUiWindow,
    ShouldUiClose,
    PollUiState,
    NotifyUiReady {
        ui_pid: u32,
    },
    NotifyUiClosing {
        ui_pid: u32,
    },
    ShutdownDaemon,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcResponse {
    Pong,
    Ok,
    ShouldClose(bool),
    UiPollState {
        should_close: bool,
        switch_mode: Option<UiLaunchMode>,
        last_clipboard_seq: u32,
        paused: bool,
        dark_theme: bool,
        theme_mode: ThemeMode,
        hide_timestamps: bool,
        show_monitoring_status: bool,
        paste_plain_text_default: bool,
        language: String,
    },
    Bootstrap(Box<BootstrapState>),
    ItemsPage {
        total_matching: usize,
        items: Vec<HistoryItemSummary>,
    },
    ItemDetail(Box<HistoryItemDetail>),
    VideoThumbnail {
        thumb_path: Option<String>,
    },
    Restored(RestoreReport),
    CollectionCreated {
        collection_id: i64,
    },
    Count(usize),
    Diagnostics(HostDiagnostics),
    Error(String),
}

pub fn default_pipe_name() -> String {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "local".into());
    let clean: String = user
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    format!(r"\\.\pipe\FluentClipboard_V1_{clean}")
}

/// Parses a human shortcut string (e.g. `Alt + V`, `Ctrl + Alt + V`, `Ctrl + Shift + V`)
/// and blocks bare keys, bare `Shift+<key>`, and protected OS/application shortcuts.
pub fn parse_and_validate_shortcut(spec: &str) -> Result<ParsedHotkey, String> {
    let mut ctrl = false;
    let mut shift = false;
    let mut alt = false;
    let mut win = false;
    let mut key_token: Option<String> = None;

    for raw_part in spec.split('+') {
        let p = raw_part.trim().to_ascii_uppercase();
        if p.is_empty() {
            continue;
        }
        match p.as_str() {
            "CTRL" | "CONTROL" => ctrl = true,
            "SHIFT" => shift = true,
            "ALT" => alt = true,
            "WIN" | "SUPER" | "META" => win = true,
            other => {
                if key_token.is_some() {
                    return Err(format!("Shortcut '{spec}' has multiple trigger keys"));
                }
                key_token = Some(other.to_string());
            }
        }
    }

    let key = key_token.ok_or_else(|| format!("Shortcut '{spec}' needs a key"))?;
    let mod_count = usize::from(ctrl) + usize::from(shift) + usize::from(alt) + usize::from(win);
    if mod_count == 0 {
        return Err("Shortcut must include Alt or Ctrl (e.g. Alt + V)".into());
    }

    // Bare Shift + key intercepts normal uppercase typing everywhere on Windows!
    if shift && !ctrl && !alt && !win {
        return Err(format!(
            "Shift + {key} cannot be used alone; include Alt or Ctrl"
        ));
    }

    // Refuse Win+V and protected single-modifier OS/app shortcuts
    if win && key == "V" {
        return Err("Win + V is reserved by Windows".into());
    }
    if mod_count == 1 {
        if ctrl
            && matches!(
                key.as_str(),
                "C" | "V" | "X" | "Z" | "Y" | "A" | "S" | "F" | "P" | "W" | "T" | "N"
            )
        {
            return Err(format!(
                "Ctrl + {key} is reserved; try Alt + {key} or Ctrl + Alt + {key}"
            ));
        }
        if alt && matches!(key.as_str(), "F4" | "TAB" | "SPACE" | "ESC" | "ESCAPE") {
            return Err(format!("Alt + {key} is reserved by Windows"));
        }
    }

    let vk: u32 = if key.len() == 1 {
        let ch = key.as_bytes()[0];
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
            ch as u32
        } else if ch == b'`' {
            0xC0 // VK_OEM_3
        } else {
            return Err(format!("Unsupported shortcut key '{key}'"));
        }
    } else if let Some(fnum) = key.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        if (1..=12).contains(&fnum) {
            0x70 + (fnum - 1) // VK_F1..VK_F12
        } else {
            return Err(format!("Unsupported function key '{key}'"));
        }
    } else if key == "INSERT" {
        0x2D
    } else if key == "SPACE" {
        0x20
    } else {
        return Err(format!("Unsupported shortcut key '{key}'"));
    };

    let mut modifiers = MOD_NOREPEAT.0;
    if ctrl {
        modifiers |= MOD_CONTROL.0;
    }
    if shift {
        modifiers |= MOD_SHIFT.0;
    }
    if alt {
        modifiers |= MOD_ALT.0;
    }
    if win {
        modifiers |= MOD_WIN.0;
    }

    Ok(ParsedHotkey { modifiers, vk })
}

/// Normalizes a shortcut string into spaced title form (e.g. `"Alt + V"`, `"Ctrl + Shift + V"`).
pub fn normalize_shortcut_display(spec: &str) -> String {
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut win = false;
    let mut key = String::new();
    for raw_part in spec.split('+') {
        let p = raw_part.trim().to_ascii_uppercase();
        if p.is_empty() {
            continue;
        }
        match p.as_str() {
            "CTRL" | "CONTROL" => ctrl = true,
            "ALT" => alt = true,
            "SHIFT" => shift = true,
            "WIN" | "SUPER" | "META" => win = true,
            other => key = other.to_string(),
        }
    }
    let mut parts = Vec::new();
    if ctrl {
        parts.push("Ctrl".to_string());
    }
    if alt {
        parts.push("Alt".to_string());
    }
    if shift {
        parts.push("Shift".to_string());
    }
    if win {
        parts.push("Win".to_string());
    }
    if !key.is_empty() {
        parts.push(key);
    }
    if parts.is_empty() {
        "Alt + V".to_string()
    } else {
        parts.join(" + ")
    }
}

fn write_framed_message(stream: &mut File, payload: &[u8]) -> Result<(), String> {
    if payload.len() > MAX_IPC_FRAME_BYTES {
        return Err("IPC frame exceeds maximum size".into());
    }
    let len_bytes = (payload.len() as u32).to_le_bytes();
    stream.write_all(&len_bytes).map_err(|e| e.to_string())?;
    stream.write_all(payload).map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())
}

fn read_framed_message(stream: &mut File) -> Result<Vec<u8>, String> {
    let mut len_buf = [0u8; 4];
    stream
        .read_exact(&mut len_buf)
        .map_err(|e| format!("IPC header read failed: {e}"))?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_IPC_FRAME_BYTES {
        return Err(format!("Invalid IPC frame length: {len}"));
    }
    let mut buf = vec![0u8; len];
    stream
        .read_exact(&mut buf)
        .map_err(|e| format!("IPC body read failed: {e}"))?;
    Ok(buf)
}

/// Builds a Windows SDDL string restricting Named Pipe access strictly to the current user SID + LocalSystem.
fn build_current_user_pipe_sddl() -> Option<String> {
    // SAFETY: Queries current process token's User SID and formats it with Win32 ConvertSidToStringSidW.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;

        let mut needed: u32 = 0;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
        .is_ok();
        let _ = CloseHandle(token);
        if !ok {
            return None;
        }

        let token_user = &*(buf.as_ptr().cast::<TOKEN_USER>());
        let mut sid_pwstr = PWSTR::null();
        if ConvertSidToStringSidW(token_user.User.Sid, &mut sid_pwstr).is_err()
            || sid_pwstr.is_null()
        {
            return None;
        }
        let mut len = 0usize;
        while *sid_pwstr.0.add(len) != 0 {
            len += 1;
        }
        let sid_str = String::from_utf16_lossy(std::slice::from_raw_parts(sid_pwstr.0, len));
        let _ = LocalFree(Some(HLOCAL(sid_pwstr.0.cast())));

        // Grant Generic All strictly to the current user + SYSTEM; no Everyone / Authenticated Users access.
        Some(format!("D:(A;;GA;;;{sid_str})(A;;GA;;;SY)"))
    }
}

fn create_named_pipe_instance(pipe_name: &str) -> Result<HANDLE, String> {
    let wide: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: Creates a local-only duplex pipe rejecting remote SMB clients and restricted to the current user SID.
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let mut sa_opt: Option<SECURITY_ATTRIBUTES> = None;
        if let Some(sddl) = build_current_user_pipe_sddl() {
            let sddl_wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl_wide.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .is_ok()
                && !sd.0.is_null()
            {
                sa_opt = Some(SECURITY_ATTRIBUTES {
                    nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                    lpSecurityDescriptor: sd.0,
                    bInheritHandle: BOOL(0),
                });
            }
        }

        let handle = CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            sa_opt.as_ref().map(|sa| sa as *const SECURITY_ATTRIBUTES),
        );
        if !sd.0.is_null() {
            let _ = LocalFree(Some(HLOCAL(sd.0)));
        }
        if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
            return Err(format!(
                "CreateNamedPipeW({pipe_name}) failed: {:?}",
                GetLastError()
            ));
        }
        Ok(handle)
    }
}

/// Serves requests continuously while keeping a pre-created next Named Pipe instance ready
/// so back-to-back client requests never hit `ERROR_FILE_NOT_FOUND` turnaround stalls.
pub fn serve_ipc_loop<F>(
    pipe_name: &str,
    shutting_down: &AtomicBool,
    mut handler: F,
) -> Result<(), String>
where
    F: FnMut(IpcRequest) -> (IpcResponse, bool),
{
    let mut cur_handle = create_named_pipe_instance(pipe_name)?;
    loop {
        if shutting_down.load(Ordering::SeqCst) {
            unsafe {
                let _ = CloseHandle(cur_handle);
            }
            return Ok(());
        }

        // SAFETY: `cur_handle` is a valid Named Pipe handle owned by this loop.
        unsafe {
            if let Err(e) = ConnectNamedPipe(cur_handle, None) {
                if GetLastError() != ERROR_PIPE_CONNECTED {
                    let _ = CloseHandle(cur_handle);
                    if shutting_down.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    cur_handle = create_named_pipe_instance(pipe_name)?;
                    let _ = e;
                    continue;
                }
            }
        }

        // Immediately pre-allocate the next listening pipe instance BEFORE processing or closing `cur_handle`!
        let next_handle = if shutting_down.load(Ordering::SeqCst) {
            None
        } else {
            create_named_pipe_instance(pipe_name).ok()
        };

        // SAFETY: Transfers ownership of `cur_handle` to `File` so it closes cleanly on drop.
        let mut file = unsafe { File::from_raw_handle(cur_handle.0) };
        let should_quit = match read_framed_message(&mut file) {
            Ok(req_bytes) => match serde_json::from_slice::<IpcRequest>(&req_bytes) {
                Ok(req) => {
                    let (resp, quit) = handler(req);
                    if let Ok(resp_bytes) = serde_json::to_vec(&resp) {
                        let _ = write_framed_message(&mut file, &resp_bytes);
                    }
                    quit
                }
                Err(e) => {
                    if let Ok(resp_bytes) =
                        serde_json::to_vec(&IpcResponse::Error(format!("IPC decode error: {e}")))
                    {
                        let _ = write_framed_message(&mut file, &resp_bytes);
                    }
                    false
                }
            },
            Err(_) => false,
        };
        drop(file);

        if should_quit || shutting_down.load(Ordering::SeqCst) {
            if let Some(nh) = next_handle {
                unsafe {
                    let _ = CloseHandle(nh);
                }
            }
            return Ok(());
        }

        cur_handle = match next_handle {
            Some(nh) => nh,
            None => create_named_pipe_instance(pipe_name)?,
        };
    }
}

/// Accepts one local Named Pipe client request, invokes `handler`, writes response, and returns `should_quit`.
pub fn serve_one_ipc<F>(pipe_name: &str, mut handler: F) -> Result<bool, String>
where
    F: FnMut(IpcRequest) -> (IpcResponse, bool),
{
    let handle = create_named_pipe_instance(pipe_name)?;
    // SAFETY: `handle` is owned here and passed into `File::from_raw_handle` after ConnectNamedPipe.
    unsafe {
        if let Err(e) = ConnectNamedPipe(handle, None) {
            if GetLastError() != ERROR_PIPE_CONNECTED {
                let _ = CloseHandle(handle);
                return Err(format!("ConnectNamedPipe failed: {e}"));
            }
        }

        let mut file = File::from_raw_handle(handle.0);
        let req_bytes = read_framed_message(&mut file)?;
        let req: IpcRequest =
            serde_json::from_slice(&req_bytes).map_err(|e| format!("IPC decode error: {e}"))?;
        let (resp, should_quit) = handler(req);
        let resp_bytes = serde_json::to_vec(&resp).map_err(|e| e.to_string())?;
        write_framed_message(&mut file, &resp_bytes)?;
        Ok(should_quit)
    }
}

pub fn call_ipc(
    pipe_name: &str,
    req: &IpcRequest,
    timeout: Duration,
) -> Result<IpcResponse, String> {
    let req_bytes = serde_json::to_vec(req).map_err(|e| e.to_string())?;
    let start = Instant::now();
    let mut attempt = 0u32;
    loop {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(0)
            .open(pipe_name)
        {
            Ok(mut file) => {
                write_framed_message(&mut file, &req_bytes)?;
                let resp_bytes = read_framed_message(&mut file)?;
                return serde_json::from_slice(&resp_bytes)
                    .map_err(|e| format!("IPC response decode failed: {e}"));
            }
            Err(e) => {
                if start.elapsed() >= timeout {
                    return Err(format!("IPC connection to {pipe_name} timed out: {e}"));
                }
                attempt += 1;
                if attempt <= 4 {
                    std::thread::yield_now();
                } else if attempt <= 16 {
                    std::thread::sleep(Duration::from_micros(250));
                } else {
                    std::thread::sleep(Duration::from_millis(4));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_parser_accepts_alt_v_and_rejects_shift_v_and_protected_os_shortcuts() {
        let alt_v = parse_and_validate_shortcut("Alt + V").expect("Alt+V valid");
        assert_eq!(alt_v.vk, b'V' as u32);
        assert!(alt_v.modifiers != 0);

        let ctrl_alt_v = parse_and_validate_shortcut("Ctrl + Alt + V").expect("Ctrl+Alt+V valid");
        assert_eq!(ctrl_alt_v.vk, b'V' as u32);

        let ctrl_shift_v =
            parse_and_validate_shortcut("Ctrl + Shift + V").expect("Ctrl+Shift+V valid");
        assert_eq!(ctrl_shift_v.vk, b'V' as u32);

        assert_eq!(normalize_shortcut_display("alt+v"), "Alt + V");
        assert_eq!(
            normalize_shortcut_display("ctrl+shift+v"),
            "Ctrl + Shift + V"
        );

        assert!(parse_and_validate_shortcut("Shift + V").is_err());
        assert!(parse_and_validate_shortcut("Shift+A").is_err());
        assert!(parse_and_validate_shortcut("Ctrl+C").is_err());
        assert!(parse_and_validate_shortcut("Ctrl+V").is_err());
        assert!(parse_and_validate_shortcut("Ctrl+X").is_err());
        assert!(parse_and_validate_shortcut("Ctrl+Z").is_err());
        assert!(parse_and_validate_shortcut("Ctrl+A").is_err());
        assert!(parse_and_validate_shortcut("Alt+F4").is_err());
        assert!(parse_and_validate_shortcut("Win+V").is_err());
        assert!(parse_and_validate_shortcut("V").is_err());
    }

    #[test]
    fn ipc_typed_request_response_roundtrip_over_local_named_pipe() {
        let pipe = format!(r"\\.\pipe\FluentClipboard_IpcTest_{}", std::process::id());
        let pipe_srv = pipe.clone();
        let handle = std::thread::spawn(move || {
            serve_one_ipc(&pipe_srv, |req| match req {
                IpcRequest::QueryItems { search, .. } => (
                    IpcResponse::ItemsPage {
                        total_matching: 1,
                        items: Vec::new(),
                    },
                    search.contains("தமிழ்"),
                ),
                _ => (IpcResponse::Error("unexpected".into()), true),
            })
            .expect("serve_one_ipc")
        });

        let resp = call_ipc(
            &pipe,
            &IpcRequest::QueryItems {
                filter: SidebarFilter::All,
                search: "தமிழ் हिन्दी".into(),
                offset: 0,
                limit: 30,
            },
            Duration::from_secs(2),
        )
        .expect("call_ipc");
        assert!(matches!(
            resp,
            IpcResponse::ItemsPage {
                total_matching: 1,
                ..
            }
        ));
        assert!(handle.join().unwrap());
    }
}
