//! Live Windows integration test for `clipvault.exe` background host daemon:
//! Verifies real `WM_CLIPBOARDUPDATE` event capture, SQLite FTS5 indexing, pause toggle, and Named Pipe IPC shutdown.

use clipvault_core::storage::SidebarFilter;
use clipvault_ipc::{call_ipc, IpcRequest, IpcResponse};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

fn set_live_clipboard_utf16(text: &str) {
    let wide_bytes: Vec<u8> = text
        .encode_utf16()
        .chain(std::iter::once(0u16))
        .flat_map(|u| u.to_le_bytes())
        .collect();
    unsafe {
        for _ in 0..15 {
            if OpenClipboard(None).is_ok() {
                let _ = EmptyClipboard();
                let hmem = GlobalAlloc(GMEM_MOVEABLE, wide_bytes.len()).unwrap();
                let ptr = GlobalLock(hmem);
                std::ptr::copy_nonoverlapping(
                    wide_bytes.as_ptr(),
                    ptr.cast::<u8>(),
                    wide_bytes.len(),
                );
                let _ = GlobalUnlock(hmem);
                let _ = SetClipboardData(13, Some(HANDLE(hmem.0)));
                let _ = CloseClipboard();
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }
}

#[test]
fn host_daemon_captures_live_clipboard_events_and_serves_fts5_ipc() {
    let exe = env!("CARGO_BIN_EXE_clipvault");
    let vault_dir = PathBuf::from(r"d:\ClipVault\.tools\tmp\test_host_daemon_e2e");
    let _ = std::fs::remove_dir_all(&vault_dir);
    let pipe = format!(r"\\.\pipe\ClipVault_HostE2E_{}", std::process::id());

    let mut child = Command::new(exe)
        .arg("--vault-dir")
        .arg(&vault_dir)
        .arg("--pipe")
        .arg(&pipe)
        .arg("--no-tray")
        .arg("--no-hotkey")
        .arg("--accept-privacy-for-bench")
        .spawn()
        .expect("spawn clipvault daemon");

    let pong = call_ipc(&pipe, &IpcRequest::Ping, Duration::from_secs(5)).expect("IPC Ping");
    assert!(matches!(pong, IpcResponse::Pong));

    // Wait briefly so listener HWND finishes AddClipboardFormatListener registration
    std::thread::sleep(Duration::from_millis(120));

    let unique_token = format!("ClipVaultLiveEvent_{}_தமிழ்", std::process::id());
    set_live_clipboard_utf16(&unique_token);

    // Poll FTS5 QueryItems until asynchronous WM_CLIPBOARDUPDATE worker persists the clip
    let start = Instant::now();
    let mut found = false;
    while start.elapsed() < Duration::from_secs(5) {
        if let Ok(IpcResponse::ItemsPage {
            total_matching,
            items,
        }) = call_ipc(
            &pipe,
            &IpcRequest::QueryItems {
                filter: SidebarFilter::All,
                search: unique_token.clone(),
                offset: 0,
                limit: 10,
            },
            Duration::from_secs(2),
        ) {
            if total_matching >= 1
                && items
                    .iter()
                    .any(|i| i.title.contains("ClipVaultLiveEvent_"))
            {
                found = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(
        found,
        "Daemon must capture live WM_CLIPBOARDUPDATE and serve via FTS5 IPC"
    );

    // Verify Pause Monitoring blocks subsequent captures
    let _ = call_ipc(
        &pipe,
        &IpcRequest::SetPaused { paused: true },
        Duration::from_secs(2),
    )
    .unwrap();
    set_live_clipboard_utf16("ShouldNotBeCapturedWhilePaused_999");
    std::thread::sleep(Duration::from_millis(200));
    if let Ok(IpcResponse::ItemsPage { total_matching, .. }) = call_ipc(
        &pipe,
        &IpcRequest::QueryItems {
            filter: SidebarFilter::All,
            search: "ShouldNotBeCapturedWhilePaused_999".into(),
            offset: 0,
            limit: 10,
        },
        Duration::from_secs(2),
    ) {
        assert_eq!(
            total_matching, 0,
            "Paused daemon must not capture clipboard items"
        );
    }

    let _ = call_ipc(&pipe, &IpcRequest::ShutdownDaemon, Duration::from_secs(2));
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&vault_dir);
}
