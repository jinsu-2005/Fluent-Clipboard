#![windows_subsystem = "windows"]
//! Stage 2 Minimal Windows Prototype: single-thread native Win32 HWND_MESSAGE clipboard listener.

use clipvault_proto::listener;

fn main() {
    let _ = listener::run_message_only_listener("ClipVaultProtoMinimalClass", |_hwnd| {});
}
