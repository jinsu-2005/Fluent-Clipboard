//! Typed local-only Named Pipe IPC protocol and shortcut validation shared by `clipvault-host` and `clipvault-ui`.

use clipvault_core::model::PrivacyConfig;
use clipvault_core::restore::RestoreReport;
use clipvault_core::storage::{
    CollectionRecord, HistoryItemDetail, HistoryItemSummary, RetentionPolicy, SidebarFilter,
};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::FromRawHandle;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
};

const MAX_IPC_FRAME_BYTES: usize = 16 * 1024 * 1024;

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
    pub shortcut_spec: String,
    pub shortcut_conflict: Option<String>,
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
    UpdateTheme {
        dark_theme: bool,
    },
    UpdateShortcut {
        shortcut_spec: String,
    },
    CreateBackup {
        dest_dir: String,
    },
    RestoreBackup {
        src_dir: String,
    },
    GetHostDiagnostics,
    OpenUiWindow,
    CloseUiWindow,
    ShouldUiClose,
    NotifyUiReady {
        ui_pid: u32,
    },
    ShutdownDaemon,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum IpcResponse {
    Pong,
    Ok,
    ShouldClose(bool),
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
    format!(r"\\.\pipe\ClipVault_V1_{clean}")
}

/// Parses a human shortcut string (e.g. `Ctrl+Shift+V`) and blocks dangerous single-modifier overrides of standard app shortcuts.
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
                    return Err(format!(
                        "Shortcut '{spec}' specifies multiple non-modifier keys"
                    ));
                }
                key_token = Some(other.to_string());
            }
        }
    }

    let key = key_token.ok_or_else(|| format!("Shortcut '{spec}' has no trigger key"))?;
    let mod_count = usize::from(ctrl) + usize::from(shift) + usize::from(alt) + usize::from(win);
    if mod_count == 0 {
        return Err(
            "Global shortcut must include at least two modifiers (e.g. Ctrl+Shift+V)".into(),
        );
    }

    // Refuse common single-modifier application/OS shortcuts (Ctrl+C/V/X/Z/A/S/F, Alt+F4, Alt+Tab, Win+V)
    if mod_count == 1 {
        if ctrl
            && matches!(
                key.as_str(),
                "C" | "V" | "X" | "Z" | "Y" | "A" | "S" | "F" | "P" | "W" | "T" | "N"
            )
        {
            return Err(format!(
                "Refusing to intercept standard application shortcut Ctrl+{key}; add Shift or Alt (e.g. Ctrl+Shift+{key})"
            ));
        }
        if alt && matches!(key.as_str(), "F4" | "TAB" | "SPACE") {
            return Err(format!("Refusing to intercept system shortcut Alt+{key}"));
        }
        if win && key == "V" {
            return Err(
                "Win+V belongs to Windows Clipboard History; use Ctrl+Shift+V or Ctrl+Alt+V".into(),
            );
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

/// Accepts one local Named Pipe client request, invokes `handler`, writes response, and returns `should_quit`.
pub fn serve_one_ipc<F>(pipe_name: &str, mut handler: F) -> Result<bool, String>
where
    F: FnMut(IpcRequest) -> (IpcResponse, bool),
{
    let wide: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: Creates a local-only duplex pipe rejecting remote SMB clients; handle owned by `File`.
    unsafe {
        let handle = CreateNamedPipeW(
            PCWSTR(wide.as_ptr()),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            None,
        );
        if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
            return Err(format!(
                "CreateNamedPipeW({pipe_name}) failed: {:?}",
                GetLastError()
            ));
        }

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
                std::thread::sleep(Duration::from_millis(12));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_parser_validates_ctrl_shift_v_and_rejects_common_app_shortcuts() {
        let hk = parse_and_validate_shortcut("Ctrl + Shift + V").expect("Ctrl+Shift+V valid");
        assert_eq!(hk.vk, b'V' as u32);
        assert!(hk.modifiers != 0);

        assert!(parse_and_validate_shortcut("Ctrl+C").is_err());
        assert!(parse_and_validate_shortcut("Ctrl+V").is_err());
        assert!(parse_and_validate_shortcut("Ctrl+X").is_err());
        assert!(parse_and_validate_shortcut("Ctrl+Z").is_err());
        assert!(parse_and_validate_shortcut("Ctrl+A").is_err());
        assert!(parse_and_validate_shortcut("Alt+F4").is_err());
        assert!(parse_and_validate_shortcut("V").is_err());
    }

    #[test]
    fn ipc_typed_request_response_roundtrip_over_local_named_pipe() {
        let pipe = format!(r"\\.\pipe\ClipVault_IpcTest_{}", std::process::id());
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
