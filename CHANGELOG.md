# Changelog

All notable changes to **ClipVault** (working project name) are documented here.

## [0.1.0] — 2026-12-29

### Added
- **Stage 1 Research & Design Documentation:**
  - `docs/WINDOWS_CLIPBOARD_RESEARCH.md` (Win32 APIs, delayed rendering, OLE `IDataObject`/`IStream`, privacy formats, explicit support matrix).
  - `docs/COMPETITIVE_ANALYSIS.md` (Ditto, CopyQ, PowerToys Advanced Paste, ClipClip, ClipboardFusion, Windows `Win+V`, working-name audit).
  - `docs/ARCHITECTURE.md`, `docs/PERFORMANCE_PLAN.md`, `docs/SECURITY.md`.
- **Stage 2 Empirical Architecture & Renderer Selection:**
  - Minimal Win32 `HWND_MESSAGE` prototype (`0.65 MiB` Private WS, `0.000 ms` CPU).
  - Measured 10-minute post-UI-close comparison selecting **Architecture B (Split Process)** over Architecture A and **Slint `winit-software`** (`8.85 MiB` aggregate) over GPU Skia (`109.76 MiB`).
- **Stage 3 Core Clipboard Capture Engine (`clipvault-core`):**
  - Event-driven `AddClipboardFormatListener` + `WM_CLIPBOARDUPDATE` + `GetClipboardSequenceNumber` tracking with bounded `OpenClipboard` backoff.
  - Logical multi-format `ClipboardItem` capture for `CF_UNICODETEXT`, `CF_TEXT`/`CF_OEMTEXT`, `HTML Format`, `Rich Text Format`, URLs, registered `PNG`, `CF_DIBV5`/`CF_DIB` (including 32-bit GDI zero-alpha normalization), `CF_BITMAP` fallback, and `CF_HDROP` multi-file/folder/video references.
  - Full Windows privacy format enforcement (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory=0`, `Clipboard Viewer Ignore`, `CanUploadToCloudClipboard=0` distinction), excluded-app list, advisory secret heuristics, and Windows DPAPI encryption (`CryptProtectData` / `CryptUnprotectData`).
- **Stage 4 Persistent Storage & Restoration:**
  - SQLite WAL database with verified `ENABLE_FTS5`, covering-index Migration v2 (`idx_items_fts_cover`), punctuation-safe Unicode/Indic FTS5 query sanitizer, BLAKE3 deduplication, collections, favorites, pinning, retention limits, and online backup/restore.
  - Content-addressed disk blob & thumbnail store (`blobs/`, `thumbs/`, `materialized/`) with streaming 64 KiB snapshots and redaction of sensitive items from plaintext FTS5 indexes.
  - Multi-format clipboard restoration (Text/HTML/RTF, Plain-Text-Only, PNG+CF_DIB, multi-file `CF_HDROP`, and automatic materialization of managed snapshots for missing files) strictly separated from explicit `Quick Paste` (`Ctrl+V`).
- **Stage 5/6 OLE Virtual Files & Shell Thumbnails:**
  - Isolated STA COM worker (`OleInitialize` / `OleGetClipboard` / `IDataObject`) parsing `CFSTR_FILEDESCRIPTORW`/`A` with strict path-traversal sanitization and 64 KiB chunked `IStream`/`HGLOBAL` streaming.
  - On-demand video/media thumbnails via `IShellItemImageFactory` without decoding full video files.
- **Stage 5 Windows 11 Interface & Workflow (`clipvault-ui` + `clipvault-host`):**
  - Pure-Win32 tray host (`clipvault.exe`) with configurable global shortcut (`Ctrl+Shift+V` default + conflict detection) and zero GUI dependencies.
  - 3-pane dark/light Slint UI (`clipvault-ui.exe`) with first-run privacy opt-in modal, sidebar categories & collections, virtualized list/grid history with date grouping & bounded LRU thumbnail cache, preview inspector, file availability badges, and privacy/DPAPI/shortcut settings modal.
  - Verified Tamil (`தமிழ்`), Hindi/Devanagari (`हिन्दी`), Unicode, theme switching, and 2.0× High-DPI shaping.
- **Stage 7 Performance Engineering & Benchmarks:**
  - Zero-intermediate-copy `CF_UNICODETEXT` decode, zero-copy unencrypted blob writes, WAL-init-once pragma tuning, covering-index FTS5 search (`p95 = 9.30 ms` direct / `18.20 ms` IPC across 10k entries), and startup listener ordering fix.
  - Official 600s release benchmark (`1.08 MiB` background Private WS, `12.84 MiB` UI-open aggregate Private WS), apples-to-apples comparison against portable Ditto `3.25.113.0` and CopyQ `17.0.0`, `docs/PERFORMANCE_REPORT.md`, and automated 1h/8h soak scripts (`scripts/soak_1h.ps1`, `scripts/soak_8h.ps1`).
- **Stage 8 Quality Gates & Packaging:**
  - Clean `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, 29/29 automated tests, `docs/DEPENDENCY_AUDIT.md`, `LICENSE`, `README.md`, multi-size `assets/clipvault.ico`, and Inno Setup 6 installer (`installer/ClipVault.iss`).
