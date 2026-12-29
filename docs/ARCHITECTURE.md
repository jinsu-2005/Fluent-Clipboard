# ClipVault System Architecture

**Last Updated:** 2026-12-29  
**Target OS:** Windows 11 x86_64  
**Core Stack:** Rust (`2021`/`1.100`), Native Win32 (`windows 0.62`), SQLite + FTS5 (`rusqlite 0.43` bundled), BLAKE3 content-addressed blob vault, Slint (`1.19`) UI.

---

## 1. Architectural Experiment (Stage 2 Gate)

Before locking the production process topology, ClipVault prototypes and empirically measures **two architectures** on the exact target hardware with **10,000 populated SQLite history entries**:

```mermaid
flowchart LR
    subgraph ArchA["Architecture A: Single Process"]
        A_Win32["Win32 HWND_MESSAGE Listener + Tray + Hotkey"] --> A_DB["SQLite + Blob Store"]
        A_Win32 -- "On Ctrl+Shift+V: Init Slint Window\nOn Close: Drop Window" --> A_UI["In-Process Slint UI"]
    end

    subgraph ArchB["Architecture B: Split Process"]
        B_Host["clipvaultd.exe\nPure Win32 Listener + Tray + Hotkey + SQLite"]
        B_UI["clipvault-ui.exe\nOn-Demand Slint UI Process"]
        B_Host <-->|"Local Named Pipe\n\\\\.\\pipe\\ClipVault_<SID>"| B_UI
    end
```

### Why Both Must Be Measured Across the Full Lifecycle
A naive benchmark measures Architecture A only *before* the UI is ever opened. However, once an in-process UI initializes DirectWrite, Skia/D3D11/OpenGL driver DLLs, thread pools, and heap arenas, Windows and GPU drivers frequently retain tens of megabytes of Private Working Set and Commit Charge **even after the window object is dropped**.

Therefore, our Stage 2 benchmark measures **three phases** for both architectures:
1. **Phase 1 — Cold Background Idle** (10,000 DB entries, monitoring active, UI never opened).
2. **Phase 2 — Active UI Open** (10,000 DB entries, main window open, history list & image thumbnails scrolled and rendered).
3. **Phase 3 — Post-UI-Close Stabilization** (**10 full minutes after closing the UI** following thumbnail scrolling, with zero artificial `EmptyWorkingSet` / `SetProcessWorkingSetSize` trimming).

The architecture with the best measured aggregate RAM (Phase 1, Phase 2, and Phase 3), startup latency, and reliability becomes the production topology.

---

## 2. Subsystem Decomposition (Cargo Workspace)

To enforce clean boundaries, fast incremental builds, and zero UI dependency leakage into the core daemon, the repository is structured as a Cargo workspace:

1. **`crates/clipvault-core`** (Zero GUI dependencies!)
   - **Domain Model (`model.rs`):** Logical `ClipboardItem`, `FormatRepresentation`, `FileEntry`, `ContentCategory` (`Text`, `Image`, `Screenshot`, `Files`, `Videos`, `Links`), `Collection`, `PrivacyFlags`, `RestoreMode`.
   - **Win32 Capture Engine (`clipboard.rs`):** RAII `ClipboardGuard` with bounded exponential backoff `[4, 12, 28, 60, 120] ms`, `GetClipboardSequenceNumber` tracking, self-restore sequence suppression, privacy exclusion check (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory`, `CanUploadToCloudClipboard`, `Clipboard Viewer Ignore`), best-effort source app attribution (`GetClipboardOwner` -> `PROCESS_QUERY_LIMITED_INFORMATION`), delayed-rendering safe format selection, `CF_UNICODETEXT`/`CF_TEXT`/HTML/RTF/DIB/DIBV5/PNG/`CF_HDROP` decoders.
   - **OLE Virtual File Subsystem (`ole.rs`):** Isolated STA worker thread (`OleInitialize`) executing `OleGetClipboard` -> `IDataObject`, `CFSTR_FILEDESCRIPTORW`/`A` parsing, path-traversal filename sanitization, and bounded 64 KiB chunked `IStream` / `HGLOBAL` streaming of `CFSTR_FILECONTENTS` with channel timeout isolation.
   - **Storage & Content-Addressed Vault (`storage.rs`, `blob_store.rs`):**
     - SQLite WAL database with verified `ENABLE_FTS5`, bounded page cache (`PRAGMA cache_size = -512` -> 512 KiB max!), `PRAGMA temp_store = FILE`, `PRAGMA mmap_size = 0` (preventing memory-mapped DB pages from inflating Working Set!), transactional migrations, BLAKE3 content-hash deduplication (bumping `last_copied_at` and `copy_count` on duplicate copy instead of duplicating rows), retention/expiration pruning, and online SQLite backup/restore.
     - Disk-backed content-addressed store: `blobs/<2-hex>/<blake3>.bin` (optionally DPAPI-encrypted via `CryptProtectData`) and `thumbs/<2-hex>/<blake3>_256.png`.
   - **Clipboard Restoration & Paste Engine (`restore.rs`):**
     - Reconstructs multi-representation text (`CF_UNICODETEXT` + `HTML Format` + `Rich Text Format`), images (`PNG` + `CF_DIB`), and multi-file `CF_HDROP` (`DROPFILES` UTF-16LE double-NUL list) from either live original paths (with pre-flight availability report) or materialized managed snapshots (with configurable temp snapshot cleanup policy).
     - Strictly separates **Restore to Clipboard** from **Quick Paste** (restoring focus to the previously active window and injecting `Ctrl+V` via `SendInput` only when explicitly requested).
   - **Privacy & Crypto (`privacy.rs`):** Per-application executable exclusion matcher, pause state, opt-in consent gate, sensitive-pattern heuristics (advisory tag, never sole defense), and Windows DPAPI (`CryptProtectData` / `CryptUnprotectData` with `CRYPTPROTECT_UI_FORBIDDEN`) blob wrapper.

2. **`crates/clipvault-ipc`**
   - Compact length-prefixed binary/JSON framing over hardened local Windows Named Pipes (`\\.\pipe\ClipVault_<UserSID>`, owner-restricted security attributes / local user session, zero network sockets).

3. **`crates/clipvault-host`** (`clipvault.exe` / background host)
   - Native Win32 `HWND_MESSAGE` event loop (`GetMessageW` — sleeps at **0.00% kernel wait** until an OS message arrives; zero polling timers!).
   - Registers `AddClipboardFormatListener`, system tray icon (`Shell_NotifyIconW` with context menu: Open Library, Pause Monitoring, Privacy Settings, Quit), and configurable global shortcut (`RegisterHotKey`, default `Ctrl+Shift+V` with graceful conflict detection and fallback notification).
   - Offloads post-capture hashing, thumbnail generation, `std::fs::metadata` probing, and SQLite persistence onto a single bounded-queue worker thread (with reduced 256 KiB thread stack size to minimize committed stack pages).

4. **`crates/clipvault-ui`** (`clipvault-ui.exe` / Slint Windows 11 Interface)
   - 3-region Windows 11 dark/light responsive layout:
     - **Sidebar:** `All`, `Text`, `Images`, `Screenshots`, `Files`, `Videos`, `Links`, `Favorites`, `Pinned`, and user `Collections`, plus monitoring status pill & Pause toggle.
     - **History Region:** Instant FTS5 search bar, fast filter chips, List / Visual Grid toggle, Date grouping headers (`Today`, `Yesterday`, `Earlier`), virtualized `ListView` windowing over 10,000+ entries without loading all rows into RAM, and lazy disk-backed thumbnail loading.
     - **Preview & Inspector Region:** Full scrollable text/code preview, high-DPI image preview, file-selection table with per-file `Available` / `Missing` badges, video file metadata & on-demand Shell thumbnail trigger, source app + timestamp, and actions (`Restore to Clipboard`, `Quick Paste`, `Paste Plain Text`, `Pin`, `Favorite`, `Snapshot Files`, `Assign Collection`, `Delete`).
   - First-run **Privacy & Monitoring Disclosure** modal requiring explicit user opt-in before enabling background capture (with CLI `--accept-privacy-for-bench` flag strictly gated for automated test/benchmark harnesses).

5. **`crates/clipvault-bench`**
   - Automated Win32 telemetry & benchmark harness querying exact byte-level counters via `K32GetProcessMemoryInfo` (`PROCESS_MEMORY_COUNTERS_EX2`: `PrivateWorkingSetSize`, `WorkingSetSize`, `PrivateUsage` / Commit, `PeakWorkingSetSize`), `GetProcessTimes` (100-ns kernel + user CPU ticks over fixed wall-clock intervals), `GetProcessIoCounters`, capture/search microsecond latencies, and multi-process aggregation across ClipVault, Ditto, and CopyQ.

---

## 3. Database Schema Overview

```sql
CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS collections (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    icon TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    content_hash TEXT NOT NULL UNIQUE,          -- BLAKE3 64-hex digest of canonical payload
    category TEXT NOT NULL,                     -- 'text','image','screenshot','files','videos','links'
    title TEXT NOT NULL,                        -- Compact 1-line summary (<= 240 chars)
    text_preview TEXT NOT NULL DEFAULT '',      -- Up to 4 KiB preview for instant inspector display
    search_body TEXT NOT NULL DEFAULT '',       -- Bounded searchable text / filenames / URLs
    source_app TEXT NOT NULL DEFAULT '',        -- Best-effort executable name (e.g. 'Code.exe')
    source_url TEXT NOT NULL DEFAULT '',        -- Extracted from HTML Format header or URL text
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
    copy_count INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL,                -- Unix epoch milliseconds
    last_copied_at INTEGER NOT NULL             -- Indexed descending for history timeline
);

CREATE INDEX IF NOT EXISTS idx_items_timeline ON items(is_pinned DESC, last_copied_at DESC);
CREATE INDEX IF NOT EXISTS idx_items_category_time ON items(category, last_copied_at DESC);
CREATE INDEX IF NOT EXISTS idx_items_favorite ON items(is_favorite, last_copied_at DESC) WHERE is_favorite = 1;
CREATE INDEX IF NOT EXISTS idx_items_collection ON items(collection_id, last_copied_at DESC) WHERE collection_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS item_representations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    format_kind TEXT NOT NULL,                  -- 'unicode_text','html','rtf','png','dib','hdrop','virtual_files'
    mime_or_win32 TEXT NOT NULL,
    inline_data BLOB,                           -- Only for tiny payloads <= 2 KiB when unencrypted
    blob_hash TEXT,                             -- Content-addressed file in blobs/<aa>/<hash>.bin
    thumb_hash TEXT,                            -- Pre-scaled thumbnail in thumbs/<aa>/<hash>.png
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
    snapshot_blob_hash TEXT                     -- Populated for virtual files or opted-in snapshots
);

CREATE INDEX IF NOT EXISTS idx_files_item ON item_files(item_id, ordinal);

-- External-content FTS5 virtual table kept synchronized via triggers
-- Note: Sensitive items store empty string in FTS5 so secrets never enter plaintext inverted indexes!
CREATE VIRTUAL TABLE IF NOT EXISTS items_fts USING fts5(
    title,
    search_body,
    source_app,
    content='',
    tokenize='unicode61 remove_diacritics 2'
);
```

---

## 4. Stage 2 Empirical Benchmark Results & Architecture Decision Record

**Executed:** 2026-12-29 on Windows 11 Build 26300 (Intel Core i5-12500H, 16 GB RAM, RTX 3050 + Iris Xe)  
**Raw Data Artifact:** [`bench-results/stage2_arch_experiment.json`](../bench-results/stage2_arch_experiment.json)  
**Dataset:** 10,000 populated SQLite + FTS5 entries (`5,050,368 bytes` DB file) + 100 PNG thumbnails (`200x140`).

### 4.1 Baseline Minimal Native Win32 Listener (`proto_minimal.exe`)
- **Executable Size:** `110,592 bytes` (`108.0 KiB`)
- **Private Working Set:** **`0.65 MiB` (`679,936 bytes`)**
- **Private Commit (`PrivateUsage`):** **`1.00 MiB` (`1,048,576 bytes`)**
- **Total Working Set:** `5.80 MiB` (`6,086,656 bytes`)
- **Idle CPU (10s window):** **`0.000 ms`** (`0` kernel + `0` user ticks)

### 4.2 Slint Renderer Evaluation (10,000 Entries + Scrolled Thumbnails + Tamil/Hindi Text)

| Slint Backend | UI Private Working Set | Aggregate (Daemon + UI) Private WS | Aggregate Private Commit | Cold Popup Latency | Verdict |
|---|---|---|---|---|---|
| **`winit-software`** (`parley` + `harfrust` + `fontique` + `swash`) | **7.89 MiB** (`8,278,016 B`) | **8.85 MiB** (`9,281,536 B`) | **10.60 MiB** (`11,116,544 B`) | **25.90 ms** | **Selected** (35% of 25 MiB budget, 0 GPU overhead, full HarfBuzz Indic shaping) |
| **`winit-skia-software`** (Skia CPU rasterizer) | **8.39 MiB** (`8,794,112 B`) | **9.35 MiB** (`9,805,824 B`) | **10.80 MiB** (`11,325,440 B`) | **27.26 ms** | Viable fallback (+524 KiB RAM, +13 MiB binary size) |
| **`winit-skia`** (D3D/GPU Skia) | **108.80 MiB** (`114,081,792 B`) | **109.76 MiB** (`115,093,504 B`) | **269.43 MiB** (`282,517,504 B`) | **28.13 ms** | **Rejected** (D3D/GPU driver buffers exceed 25 MiB budget by 4.4x) |

### 4.3 Architecture A (Single Process) vs Architecture B (Split Process) Lifecycle

| Lifecycle Phase | Metric | Architecture A (Single Process) | Architecture B (Split Process) | Budget / Notes |
|---|---|---|---|---|
| **Phase 1: Cold Pre-UI Background** | Private Working Set | `1.77 MiB` (`1,859,584 B`) | **`0.72 MiB` (`757,760 B`)** | Target: `<= 3.00 MiB` |
| *(10,000 DB entries, listener active)* | Private Commit | `2.57 MiB` (`2,699,264 B`) | **`1.21 MiB` (`1,273,856 B`)** | Arch B is 2.4x lighter |
| **Phase 2: UI Open + 5 Pages Scrolled** | Aggregate Private WS | `8.10 MiB` (`8,495,104 B`) | **`8.76 MiB` (`9,183,232 B`)** | Target: `<= 25.00 MiB` (Both well under!) |
| *(Thumbnails + text rendered)* | Popup Latency (Cold / Warm) | `10.0 ms` / `4.7 ms` | `35.6 ms` / **`31.4 ms`** | Both perceptually instant (`< 40 ms`) |
| **Phase 3a: Post-UI-Close (`t = 0s .. 480s`)** | Private Working Set | **`3.70 – 3.96 MiB`** (`3,878,912 – 4,153,344 B`) | **`0.93 – 0.98 MiB`** (`974,848 – 1,024,000 B`) | **Arch A FAILS 3 MiB budget for 8+ min!** |
| **Phase 3b: Post-UI-Close (`t = 600s` / 10 min)** | Private Working Set | `1.41 MiB` (`1,474,560 B`) | **`0.26 MiB` (`270,336 B`)** | Natural OS standby aging after 9 min |
| **Phase 3b: Post-UI-Close (`t = 600s` / 10 min)** | Private Commit | `4.79 MiB` (`5,025,792 B`) | **`1.36 MiB` (`1,425,408 B`)** | Arch A retains `fontique`/`parley`/`winit` heaps permanently |
| **Phase 3b: Post-UI-Close (`t = 600s` / 10 min)** | Total Working Set | `21.45 MiB` (`22,487,040 B`) | **`6.74 MiB` (`7,069,696 B`)** | Arch B unloads 100% of UI pages on dismiss |
| **Phase 3: 600s Idle CPU Time** | Kernel + User CPU Delta | `0.000 ms` | **`0.000 ms`** | Both 100% event-driven (`WM_CLIPBOARDUPDATE` verified live) |

### 4.4 Architectural Decision
**Winner: Architecture B (Split Process: `clipvault.exe` pure-Win32 background daemon + `clipvault-ui.exe` on-demand Slint UI with `winit-software` renderer over local Named Pipe IPC).**
- Architecture A retains `~3.8–4.0 MiB` Private Working Set for 8+ minutes after closing the UI (and `4.79 MiB` committed heap permanently) because `winit`, `fontique` font caches, and CRT arenas remain mapped in-process.
- Architecture B reclaims 100% of UI memory immediately when the popup closes (`0.93 MiB` Private Working Set immediately after close, settling to `0.26 MiB` at 10 minutes), keeps aggregate open-UI RAM at `8.76 MiB` (nearly 3x below the `25.00 MiB` limit), isolates the background listener from any UI fault, and still opens in `31.4 ms`.

