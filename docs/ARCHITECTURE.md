# Fluent Clipboard Architecture

**Target OS:** Windows 11 (`x86_64`)  
**Tech Stack:** Rust (`edition = 2021`), Native Win32 / OLE (`windows 0.62`), SQLite + FTS5 (`rusqlite 0.43` bundled), BLAKE3 content-addressed blob storage, and Slint (`1.19`) with `winit-software` rendering.

---

## 1. Split-Process Design

Fluent Clipboard separates clipboard monitoring from the user interface into two tiny native executables so the background service stays around **1 MB RAM** with **0% idle CPU**, and closing the UI returns **100% of UI memory** to Windows immediately.

```mermaid
flowchart LR
    Host["fluent-clipboard.exe\nPure Win32 Listener + Dark Tray + Hotkey\nSQLite OpenOnDemand (idle)\nBLAKE3 Blob Vault"]
    UI["fluent-clipboard-ui.exe\nOn-Demand Slint winit-software UI\nQuick-Paste Widget / Full Library / Settings\nExits completely on dismiss"]
    Host <-->|"Local Named Pipe\nPIPE_REJECT_REMOTE_CLIENTS"| UI
```

- **`fluent-clipboard.exe`** (`Fluent Clipboard Background` in Task Manager): Links zero GUI frameworks, sleeps on `GetMessageW` (zero idle polling), and opens SQLite strictly on demand while idle.
- **`fluent-clipboard-ui.exe`** (`Fluent Clipboard` in Task Manager): Enforces a strict single-instance Win32 mutex, renders on CPU via Slint `winit-software` (zero Direct3D/GPU driver overhead, full Unicode/Tamil/Hindi text shaping), opens a bounded 512 KiB read-only WAL handle while active, and exits completely on dismiss.

---

## 2. Cargo Workspace Layout

| Crate | Role |
|---|---|
| `crates/fluent-clipboard-core` | Pure-Rust core engine (zero GUI dependencies): Win32 clipboard capture, bounded format parsers, isolated STA COM OLE virtual-file streaming, Windows Shell video thumbnails, SQLite + FTS5 schema & migrations, BLAKE3 content-addressed blob store, privacy exclusions, Windows DPAPI encryption, and clipboard restoration. |
| `crates/fluent-clipboard-ipc` | Typed length-prefixed local Named Pipe protocol (`PIPE_REJECT_REMOTE_CLIENTS` + per-user SDDL DACL) with pre-allocated zero-gap server loop and global shortcut validation. |
| `crates/fluent-clipboard-host` | Pure-Win32 hidden clipboard listener (`AddClipboardFormatListener`), global hotkey (`RegisterHotKey`), native dark-mode system tray menu (`uxtheme.dll`), per-user Windows startup key, and UI lifecycle coordinator. |
| `crates/fluent-clipboard-ui` | On-demand Slint `winit-software` UI implementing Quick-Paste Widget (`--mode widget`), Full Library (`--mode library`), Settings & About (`--mode settings`), native Windows 11 window chrome (Snap Layouts, Aero Snap, System Menu), off-UI-thread LRU thumbnail decoding, and manual WinHTTP update checks. |
| `crates/fluent-clipboard-bench` | Automated Win32 memory (`PROCESS_MEMORY_COUNTERS_EX2`), CPU (`GetProcessTimes`), I/O, and FTS5 latency benchmark suite. |

---

## 3. Local Storage Layout (`%LOCALAPPDATA%\FluentClipboard`)

- `fluent-clipboard.db` — SQLite WAL database with Migration v4 covering indexes (`idx_items_fts_cover`, `idx_items_special`) and contentless FTS5 virtual table (`items_fts`). Automatically migrates legacy `clipvault.db` files on first launch.
- `blobs/<aa>/<hash>.bin` / `.dpapi` — Content-addressed BLAKE3 payload blobs (plaintext or user-scoped Windows DPAPI encrypted).
- `thumbs/<aa>/<hash>.png` — Pre-scaled PNG thumbnails for images, screenshots, and Shell-extracted video previews (never loads full video files into RAM).
- `materialized/` — Auto-pruned temporary snapshots for restoring OLE virtual files or deleted file snapshots.

---

## 4. Key Engineering Decisions

| Decision | Choice | Why |
|---|---|---|
| **Process Model** | Split process (Daemon + On-demand UI) | Single-process kept ~4 MiB committed post-close; split-process drops back to `~0.8–1.2 MiB` immediately with `0%` CPU. |
| **UI Renderer** | Slint `winit-software` | Avoids `~100+ MiB` Direct3D/Skia GPU allocation (`8.8–15 MiB` total active RAM), smooth 60 FPS resize (`p95 = 16.65 ms`), smaller binary, and verified Unicode/Tamil/Hindi shaping. |
| **Video & Large File Handling** | Metadata reference + on-demand Shell thumbnail | Copying a 512 MiB `.mp4` reads only `~176 KiB` of metadata/thumbnail instead of copying half a gigabyte into RAM. |
