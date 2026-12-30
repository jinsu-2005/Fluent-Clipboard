# ClipVault System Architecture

**Last Updated:** 2026-12-30  
**Target OS:** Windows 11 x86_64  
**Core Stack:** Rust (`edition = 2021`), Native Win32/OLE (`windows 0.62`), SQLite + FTS5 (`rusqlite 0.43` bundled), BLAKE3 content-addressed blob vault, and Slint (`1.19`) with `winit-software` rendering.

---

## 1. Split-Process Architecture

ClipVault uses a **split-process topology** empirically selected over a single-process design to guarantee near-zero background RAM and 100% UI memory reclamation on dismiss:

```mermaid
flowchart LR
    Host["clipvault.exe\nPure Win32 Listener + Dark Tray + Hotkey\nSQLite OpenOnDemand (idle) + Active-UI Read Cache\nBLAKE3 Content-Addressed Blob Store"]
    UI["clipvault-ui.exe\nOn-Demand Slint winit-software UI\n--mode widget | library | settings\nExits completely on dismiss"]
    Host <-->|"Local Named Pipe\nPIPE_REJECT_REMOTE_CLIENTS"| UI
```

- **`clipvault.exe`** links **zero GUI framework dependencies**, sleeps on `GetMessageW` (zero polling timers at idle), opens SQLite strictly `OpenOnDemand` when idle, and keeps a bounded `512 KiB` read-only WAL connection only while `clipvault-ui.exe` is active.
- **`clipvault-ui.exe`** launches on demand in one of three modes (`--mode widget`, `--mode library`, `--mode settings`), renders with Slint `winit-software` (`parley` + `harfrust` + `swash` — zero GPU/Direct3D driver bloat, full Tamil/Hindi/Unicode shaping), opens a bounded read-only WAL connection (`PRAGMA cache_size = -512; PRAGMA mmap_size = 0;`), and **exits completely on dismiss** so 100% of UI memory returns to Windows immediately.

---

## 2. Subsystem Decomposition (Cargo Workspace)

1. **`crates/clipvault-core`** *(Zero GUI dependencies)*
   - **Domain Model (`model.rs`):** `CapturedClip`, `CapturedRepresentation`, `CapturedFileEntry`, `ContentCategory` (`Text`, `Links`, `Image`, `Screenshot`, `Files`, `Videos`), `FormatKind`, `PrivacyConfig`.
   - **Win32 Capture Engine (`clipboard_win32.rs`, `parsers.rs`):** RAII `ClipboardGuard` with bounded backoff `[4, 12, 28, 60, 120] ms`, `GetClipboardSequenceNumber` tracking, self-restore suppression, OS privacy exclusion checks (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory=0`, `Clipboard Viewer Ignore`), password-manager app exclusion, zero-intermediate-copy `CF_UNICODETEXT` decode, `HTML Format` / `RTF`, `PNG` / `CF_DIBV5` / `CF_DIB` / `CF_BITMAP`, and `CF_HDROP` file/folder/video capture.
   - **OLE Virtual File & Shell Thumbnail Subsystems (`ole.rs`, `shell_thumb.rs`):** Isolated STA COM worker for `CFSTR_FILEDESCRIPTORW`/`A` + chunked 64 KiB `IStream`/`HGLOBAL` `CFSTR_FILECONTENTS` with path-traversal sanitization; on-demand `IShellItemImageFactory` video thumbnails without reading full video files.
   - **Storage & Content-Addressed Vault (`storage.rs`, `blob_store.rs`):**
     - SQLite WAL database with verified `ENABLE_FTS5`, Migration v2 covering index (`idx_items_fts_cover`), bounded caches (`PRAGMA mmap_size = 0; PRAGMA temp_store = FILE;`), BLAKE3 deduplication, collections, pinning, retention pruning, and online SQLite backup/restore.
     - Disk-backed content-addressed store under `%LOCALAPPDATA%\ClipVault`: `blobs/<aa>/<hash>.bin` (optionally DPAPI-encrypted), `thumbs/<aa>/<hash>.png`, and `materialized/`.
   - **Restoration & Paste (`restore.rs`):** Reconstructs multi-format text (`CF_UNICODETEXT` + HTML/RTF, or plain text), `PNG` + `CF_DIB` images, and `CF_HDROP` selections (falling back to materialized snapshots for deleted files), cleanly separated from foreground paste synthesis (`Ctrl+V`).
   - **Privacy & DPAPI (`privacy.rs`):** Case-insensitive app/stem exclusion, advisory secret detection, and user-scoped Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`).

2. **`crates/clipvault-ipc`**
   - Typed length-prefixed framing over local-only Windows Named Pipes (`PIPE_REJECT_REMOTE_CLIENTS`) using an overlapped pre-allocated next-pipe server loop (`serve_ipc_loop`) for zero-gap sub-millisecond IPC turnaround.
   - Shortcut parser & validator (`Alt + V` default; blocks bare keys, bare `Shift+<key>`, `Ctrl+C/V/X/Z/A`, `Alt+F4`, and `Win+V`).

3. **`crates/clipvault-host`** (`clipvault.exe`)
   - Pure-Win32 hidden listener (`AddClipboardFormatListener`, `RegisterHotKey`, `AllowSetForegroundWindow` focus handoff to `clipvault-ui.exe`).
   - Dark-mode Win32 system tray menu (`uxtheme.dll` ordinals `135` `AllowDark` & `136` `FlushMenuThemes`) with single-click → Quick-Paste Widget and double-click → Full Library.
   - Per-user `Start with Windows` management via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.

4. **`crates/clipvault-ui`** (`clipvault-ui.exe`)
   - **Quick-Paste Widget (`--mode widget`):** Frameless `380 × 520` always-on-top DWM-rounded popup clamped inside the active monitor's work area near the cursor; auto-dismisses on `WM_ACTIVATE` focus loss or `Esc`.
   - **Full Library (`--mode library`):** Unified draggable top chrome (`WindowMoveArea`), collapsible left navigation rail (`200px` expanded / `56px` condensed with auto-condense below `920px`), visual 3-column grid / clean list views, bounded LRU thumbnail cache (18 entries), and collapsible Right Preview Inspector with magic-byte & DPAPI image decoding.
   - **Settings (`--mode settings`):** Zero-caption single-line Fluent settings cards inside the same Full Window frame (`Shortcut`, `Popup`, `Privacy`).

5. **`crates/clipvault-bench`**
   - Automated Win32 telemetry & benchmark suite sampling exact 64-bit `PROCESS_MEMORY_COUNTERS_EX2`, `GetProcessTimes`, `GetProcessIoCounters`, and microsecond FTS5 search percentiles across Background Daemon, Quick-Paste Widget, Full Library, and competitor baselines.

---

## 3. SQLite Database Schema (Migration v2)

```sql
CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS app_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS collections (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    content_hash TEXT NOT NULL UNIQUE,          -- BLAKE3 64-hex digest of canonical payload
    category TEXT NOT NULL,                     -- 'text','links','image','screenshot','files','videos'
    title TEXT NOT NULL,
    text_preview TEXT NOT NULL DEFAULT '',      -- Bounded preview (redacted for sensitive items)
    source_app TEXT NOT NULL DEFAULT '',
    source_url TEXT NOT NULL DEFAULT '',
    clipboard_seq INTEGER NOT NULL DEFAULT 0,
    byte_size INTEGER NOT NULL DEFAULT 0,
    image_width INTEGER NOT NULL DEFAULT 0,
    image_height INTEGER NOT NULL DEFAULT 0,
    file_count INTEGER NOT NULL DEFAULT 0,
    is_pinned INTEGER NOT NULL DEFAULT 0,
    is_favorite INTEGER NOT NULL DEFAULT 0,
    is_sensitive INTEGER NOT NULL DEFAULT 0,
    cloud_restricted INTEGER NOT NULL DEFAULT 0,
    has_snapshot INTEGER NOT NULL DEFAULT 0,
    collection_id INTEGER REFERENCES collections(id) ON DELETE SET NULL,
    thumb_hash TEXT,                            -- Pre-scaled PNG thumbnail hash
    copy_count INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL,
    last_copied_at INTEGER NOT NULL
);
-- Note: Migration v2 cleared duplicated items.search_body storage (full-text tokens live solely in items_fts)
-- and added the covering index idx_items_fts_cover for single-pass FTS5 sorting.

CREATE INDEX IF NOT EXISTS idx_items_timeline ON items(is_pinned DESC, last_copied_at DESC);
CREATE INDEX IF NOT EXISTS idx_items_cat_time ON items(category, is_pinned DESC, last_copied_at DESC);
CREATE INDEX IF NOT EXISTS idx_items_fav ON items(is_favorite, last_copied_at DESC) WHERE is_favorite = 1;
CREATE INDEX IF NOT EXISTS idx_items_col ON items(collection_id, last_copied_at DESC) WHERE collection_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_items_fts_cover
    ON items(id, category, is_pinned, is_favorite, collection_id, last_copied_at DESC);
CREATE INDEX IF NOT EXISTS idx_items_special
    ON items(id) WHERE is_pinned = 1 OR copy_count > 1;

CREATE TABLE IF NOT EXISTS item_representations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    format_kind TEXT NOT NULL,                  -- 'unicode_text','ansi_text','html','rtf','png','dib','hdrop','virtual_files'
    format_name TEXT NOT NULL,
    inline_data BLOB,                           -- Small unencrypted payloads <= 2 KiB
    blob_hash TEXT,                             -- External file in blobs/<aa>/<hash>.bin
    thumb_hash TEXT,                            -- Thumbnail in thumbs/<aa>/<hash>.png
    byte_size INTEGER NOT NULL,
    is_encrypted INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_repr_item ON item_representations(item_id);

CREATE TABLE IF NOT EXISTS item_files (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL,
    original_path TEXT NOT NULL,
    file_name TEXT NOT NULL,
    extension TEXT NOT NULL,
    is_dir INTEGER NOT NULL DEFAULT 0,
    is_video INTEGER NOT NULL DEFAULT 0,
    file_size INTEGER NOT NULL DEFAULT 0,
    modified_at INTEGER NOT NULL DEFAULT 0,
    snapshot_blob_hash TEXT,
    snapshot_encrypted INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_files_item ON item_files(item_id, ordinal);

-- Contentless FTS5 virtual table (sensitive items are omitted from items_fts)
CREATE VIRTUAL TABLE IF NOT EXISTS items_fts USING fts5(
    title,
    search_body,
    source_app,
    content='',
    contentless_delete=1,
    tokenize='unicode61 remove_diacritics 0'
);
```

---

## 4. Empirical Architecture & Renderer Decision Record

Executed on Windows 11 Build 26300 with 10,000 populated SQLite + FTS5 entries and 100 PNG thumbnails:

| Comparison | Option A | Option B (Shipped) | Outcome |
|---|---|---|---|
| **Slint Renderer** | `winit-skia` (D3D GPU): `109.76 MiB` aggregate WS | **`winit-software`** (`parley` + `harfrust` + `swash`): **`8.85 MiB`** aggregate WS | **`winit-software`** selected (0 GPU bloat, verified Tamil/Hindi shaping) |
| **Process Model (Post-UI Close)** | Single process: `3.70–3.96 MiB` retained for 8+ min (`4.79 MiB` commit) | **Split process:** **`0.93 MiB`** immediate / **`0.26 MiB`** at 10 min (`0.000 ms` CPU) | **Split process** selected (reclaims 100% of UI memory immediately on exit) |
