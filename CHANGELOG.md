# Changelog

All notable changes to **ClipVault** are documented in this file.

## [0.1.0] - 2026-12-30

### Added
- **Split-Process Windows 11 Architecture:** Pure-Win32 event-driven background daemon (`clipvault.exe`) paired with an on-demand Slint `winit-software` UI (`clipvault-ui.exe`) communicating over hardened local Named Pipes (`PIPE_REJECT_REMOTE_CLIENTS`).
- **Compact Quick-Paste Widget (`--mode widget`):** Frameless `380 × 520` DWM-rounded always-on-top popup clamped inside the active monitor's work area near the cursor, with instant focus handoff (`AllowSetForegroundWindow`), click-outside (`WM_ACTIVATE`) and `Esc` auto-dismiss, filter chips (`All`, `Images`, `Files`, `Videos`, `Pinned`), card thumbnails, video play overlays, and Pin / action menus.
- **Full Library Window (`--mode library`):** Unified draggable Fluent Windows 11 top bar with slide-bar sidebar toggle, centered search pill (`Ctrl + /`), Live/Pause status pill, instant Dark/Light theme toggle, collapsible left navigation rail (`200px` expanded / `56px` condensed with auto-condense below `920px`), responsive 3-column visual grid and list views, collections, and collapsible Right Preview Inspector with sharp image/screenshot previews, video Shell thumbnails (`Open file`), file availability indicators (`Snapshot`, `Open folder`), and aligned metadata.
- **Zero-Caption Settings Page (`--mode settings`):** Single-line grouped Fluent cards inside the main window (`Shortcut` presets with `Alt + V` default and custom key recorder, `Popup` behavior including `Start with Windows` per-user Run key, and `Privacy` controls with removable excluded-app chips and inline-confirmed history clearing).
- **Dark-Mode Win32 System Tray:** Native `uxtheme.dll` dark-mode tray menu (`Quick Paste`, `Open Library`, `Pause/Resume Monitoring`, `Settings`, `Clear Unpinned History`, `Quit`), with single-click launching Quick-Paste Widget and double-click launching Full Library.
- **Comprehensive Clipboard Format Support:** Logical multi-format capture and restoration for `CF_UNICODETEXT`, `CF_TEXT`/`CF_OEMTEXT`, `HTML Format`, `Rich Text Format`, URLs, `PNG`, `CF_DIBV5`/`CF_DIB` (including 32-bit zero-alpha GDI normalization), `CF_BITMAP`, `CF_HDROP` multi-file/folder/video references with managed snapshots, and isolated STA COM OLE virtual files (`CFSTR_FILEDESCRIPTORW`/`A` + `CFSTR_FILECONTENTS`).
- **Complex Script & High-DPI Rendering:** Verified Tamil (`தமிழ்`), Hindi (`हिन्दी`), emoji/Unicode shaping, Dark/Light themes, and `2.0x` High-DPI rasterization.
- **Per-User Windows Installer:** Non-admin Inno Setup 6 installer (`installer/ClipVault.iss`) licensed under GNU GPL v3.0.

### Performance
- **Ultra-Low Idle Footprint:** `clipvault.exe` links zero GUI frameworks, sleeps on `GetMessageW` with zero idle timers, and uses `OpenOnDemand` SQLite at idle to stay well below the `3.00 MiB` Private Working Set target.
- **Full UI Memory Reclamation:** `clipvault-ui.exe` renders via `winit-software` (zero GPU/Direct3D driver overhead, bounded 18-entry LRU thumbnail cache, bounded `960×640` inspector preview decoding) and exits completely on dismiss, returning 100% of UI memory to Windows.
- **Sub-2 ms Full-Text Search:** Active-UI-session bounded read-only WAL connection (`PRAGMA cache_size = -512; PRAGMA mmap_size = 0;`), Migration v2 covering index (`idx_items_fts_cover`) with deduplicated `items.search_body`, single-pass FTS5 queries, and zero-gap overlapped Named Pipe server loop (`serve_ipc_loop`).
- **Zero-Copy Capture Paths:** Direct `CF_UNICODETEXT` lock-decode, streaming 64 KiB file snapshots, and zero-full-file-read video indexing with on-demand `IShellItemImageFactory` thumbnails.

### Security
- **Explicit First-Run Opt-In & 100% Local-Only Operation:** Monitoring remains off until explicitly enabled; zero networking, TLS, cloud-sync, or telemetry dependencies across the entire workspace.
- **OS Privacy Signal & Password-Manager Compliance:** Honors `ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory=0`, `Clipboard Viewer Ignore`, and excluded applications (Bitwarden, 1Password, KeePass, KeePassXC, Proton Pass, Windows Security) before reading clipboard payloads.
- **Optional Windows DPAPI Payload Encryption:** User-scoped `CryptProtectData` / `CryptUnprotectData` encryption for stored blobs, with automatic redaction and FTS5 exclusion for sensitive-flagged items and honest threat-model documentation in `SECURITY.md`.
- **Hardened Local IPC & Input Parsing:** Kernel-enforced `PIPE_REJECT_REMOTE_CLIENTS` Named Pipes, strict size/dimension bounds on untrusted clipboard buffers, and path-traversal sanitization for OLE virtual filenames.
