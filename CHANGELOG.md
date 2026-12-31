# Changelog

All notable releases and changes to **Fluent Clipboard** are documented here.

## [1.0.1] - 2026-12-31

### Improvements & Fixes
- **Instant First-Launch Capture (No Blocking Popup):** Clipboard history now starts recording immediately on first launch without an initial confirmation modal. Pause and Clear remain available anytime in the system tray and Settings, and existing installs that previously clicked "Not now" migrate automatically.
- **Copied Image Files Categorized Under Images:** Copying image files from File Explorer or OLE virtual files (`.png`, `.jpg`, `.jpeg`, `.webp`, `.gif`, `.bmp`, `.ico`, `.tif`, `.tiff`, `.avif`, `.heic`, `.svg`, plus magic-byte sniffing) now routes directly into **Images** with real thumbnails, dimensions, full-resolution Inspector previews, `CF_HDROP` restoration, and automatic SQLite v5 migration for prior entries.
- **Fresh Windows Account Startup Fix:** `Start with Windows` now creates `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` via `RegCreateKeyExW` if absent on brand-new Windows accounts.
- **Microsoft Store Release:** Published on Microsoft Store (`9P154ZW7DLCV`) with updated Partner Center MSIX publisher identity (`1.0.1.0`).

## [1.0.0] - 2026-12-30

First public release of **Fluent Clipboard** for Windows 11.

### Highlights
- **Persistent Clipboard History Across Restarts:** Saves text, rich text, links, screenshots, images, copied files, folders, audio files, and video references locally on your PC so nothing vanishes after a reboot or heavy copying session.
- **Quick-Paste Widget (`Alt + V`):** Always-on-top compact Fluent popup with draggable header, 5 placement modes (`Near cursor`, `Bottom right`, `Bottom left`, `Center`, `Last position`), filter chips (`All`, `Images`, `Files`, `Videos`, `Pinned`), real media thumbnails, Fluent right-click menus, and instant dismiss on `Esc` or click-outside.
- **Full Visual Library, Collections & Preview Inspector:** Native Windows 11 window chrome (Snap Layouts, Aero Snap, Drag-to-Restore), Obsidian Dark & Crisp Light themes with Windows System theme sync, collapsible sidebar, 2/3/4-column visual Grid and List views, Collections, and a quiet-default Preview Inspector.
- **Ultra-Lightweight Split-Process Engine:** Pure-Win32 event-driven background service (`fluent-clipboard.exe`) uses ~`1.2 MiB` RAM and `0%` idle CPU with 10,000 stored clips; the on-demand Slint `winit-software` UI (`fluent-clipboard-ui.exe`) returns 100% of UI memory to Windows the moment you close it.
- **Instant Sub-2 ms Multilingual Search:** SQLite FTS5 full-text search across 10,000+ entries in under 2 ms, with verified Unicode, Tamil (`தமிழ்`), Hindi (`हिन्दी`), and High-DPI rendering.
- **100% Local-First Privacy:** Zero background network calls or telemetry, explicit first-run opt-in, automatic password-manager & Windows privacy clipboard exclusion, optional Windows DPAPI blob encryption, and user-only Named Pipe IPC isolation.
- **Clean Settings & About Page:** Grouped single-line Fluent cards (`General`, `Shortcut` with keycap recorder, `Behavior`, `Privacy`), plus an About page with manual WinHTTP update check and install-channel detection.
- **Packaging:** Non-admin per-user Windows installer (`FluentClipboard-Setup-1.0.0.exe`) and Microsoft Store-ready x64 MSIX package (`FluentClipboard-1.0.0-x64.msix`), licensed under GNU GPL v3.0.
