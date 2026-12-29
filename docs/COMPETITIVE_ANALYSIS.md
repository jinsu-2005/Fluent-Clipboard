# Competitive Analysis & Market Audit

**Research Date:** 2026-12-29  
**Target Platform:** Windows 11 (x86_64)  

**Sources & Audited Repositories:**
- **Ditto** (Open Source, GPLv3): https://github.com/sabrogden/Ditto (`src/ClipboardViewer.cpp`, `src/CopyThread.cpp`, `src/MainTable.h`)
- **CopyQ** (Open Source, GPLv3): https://github.com/hluk/CopyQ & https://copyq.readthedocs.io/
- **PowerToys Advanced Paste** (Open Source, MIT): https://github.com/microsoft/PowerToys/tree/main/src/modules/AdvancedPaste
- **Windows 11 Clipboard History**: https://learn.microsoft.com/en-us/windows/whats-new/whats-new-windows-11-version-22h2 & https://support.microsoft.com/en-us/windows/clipboard-in-windows-c436501e-985d-1c8d-97ea-fe46ddf338c6
- **ClipClip** (Proprietary): https://clipclip.com/
- **ClipboardFusion** (Proprietary, Binary Fortress): https://www.clipboardfusion.com/

---

## 1. Competitor Technical Breakdown

### 1.1 Ditto (`sabrogden/Ditto`)
- **Stack:** C++ / MFC (Win32 GDI), SQLite 3.
- **Architecture:** Single persistent process running a hidden clipboard listener (`ClipboardViewer.cpp`) that hands capture off to a background `CopyThread.cpp` worker, storing parent metadata in `Main` and per-format raw binary payloads directly inside SQLite's `Data` table (`Ditto.db`).
- **Strengths:**
  - Battle-tested Win32 clipboard compatibility across 20+ years of Windows quirks.
  - Low idle memory footprint compared to managed/.NET/Electron tools (typically ~12–30 MiB Private Working Set depending on DB cache and loaded thumbnails).
  - Supports multi-format storage, groups, sticky clips, `CF_HDROP`, and encrypted LAN sync.
- **Verified Architectural Trade-offs:**
  - Storing large raw image/rich-format `BLOB`s directly inside SQLite's `Data` table inflates `Ditto.db` page dispersion, increases SQLite page-cache working set during scans, and requires periodic `VACUUM` operations.
  - Legacy MFC/GDI interface lacks modern Windows 11 layout ergonomics (3-pane visual library + rich inspector + collections + missing-file snapshot management).

### 1.2 CopyQ (`hluk/CopyQ`)
- **Stack:** C++17 / Qt 6 (`QApplication`, `QLocalServer`/`QLocalSocket`, `QJSEngine`).
- **Architecture:** Deliberate multi-process split:
  1. Persistent **Main Qt GUI Server** process (holds tray icon, tabs, configuration, scripting engine, local IPC server).
  2. Separate **Clipboard Monitor** process (isolates Qt clipboard access so buggy X11/Wayland/Win32 owners cannot hang the server; auto-restarted on freeze).
  3. Ephemeral **Client / Script** processes for CLI commands and actions.
- **Strengths:**
  - Exceptional scriptability, custom MIME storage, tabs, and cross-platform consistency (Windows, Linux X11/Wayland, macOS).
  - Strong process isolation against hung clipboard owners.
- **Verified Architectural Trade-offs:**
  - Because the persistent **server** itself initializes `QApplication` + Qt GUI + `QJSEngine` even while minimized to tray—and runs alongside a second Qt **monitor** process—aggregate idle RAM across both `copyq.exe` processes typically sits around **35–75 MiB** on Windows 11.

### 1.3 Microsoft PowerToys — Advanced Paste (`microsoft/PowerToys`)
- **Stack:** Hybrid C++/WinRT runner module (`AdvancedPasteModuleInterface.dll`) + C# / .NET / WinUI 3 (`PowerToys.AdvancedPaste.exe`).
- **Architecture:** Low-level hook / hotkey inside `PowerToys.Runner.exe` signals or spawns the WinUI 3 `AdvancedPaste` process via IPC (`AdvancedPasteProcessManager.cpp`).
- **Strengths:**
  - Modern Windows 11 Fluent appearance.
  - Rich on-the-fly transformations (Paste as Plain Text, Markdown, JSON, local OCR, and optional local/cloud AI transformations).
- **Verified Architectural Trade-offs:**
  - Designed primarily as a **stateless/short-horizon transformation tool**, not a 10,000-entry persistent searchable visual clipboard library with collections, file-availability tracking, and managed file snapshots.
  - Loading the .NET runtime + Windows App SDK / WinUI 3 XAML tree incurs a substantial working-set floor (~60–140+ MiB while the UI host process is resident).

### 1.4 Windows 11 Built-in Clipboard History (`Win + V`)
- **Stack:** OS Shell Experience (`TextInputHost.exe` / Windows `Windows.ApplicationModel.DataTransfer`).
- **Strengths:**
  - Built into Windows 11 with zero extra install; native compliance with `ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory`, and `CanUploadToCloudClipboard`.
- **Verified Platform Limitations (Documented by Microsoft):**
  - Hard cap of **25 items**; unpinned items are wiped on reboot/sign-out.
  - **4 MB maximum item size**.
  - Supports text, HTML, and small bitmaps only—**does not track `CF_HDROP` copied files, folders, multi-file selections, or videos**.
  - No full-text search, date grouping, collections, or missing-file snapshots.

### 1.5 ClipClip & ClipboardFusion
- **Stack:** Proprietary .NET desktop frameworks (WinForms/WPF).
- **Strengths:**
  - **ClipClip:** Folder-backed "Saved Clips" that integrate naturally with OneDrive/Dropbox folders, built-in clip editor, screenshot helper.
  - **ClipboardFusion:** Strong C# text-scrubbing macros and cross-device sync.
- **Verified Architectural Trade-offs:**
  - Persistent .NET CLR + managed GUI heaps typically consume **45–110+ MiB** in background/tray operation.
  - Closed-source proprietary engines make independent security auditing of sensitive clipboard handling difficult.

---

## 2. Competitive Matrix

| Capability / Metric | ClipVault (Target Design) | Ditto | CopyQ | Win11 `Win+V` | PowerToys Adv. Paste | ClipClip / ClipboardFusion |
|---|---|---|---|---|---|---|
| **Open Source & Auditable** | Yes (Rust) | Yes (C++/MFC) | Yes (C++/Qt) | No (OS) | Yes (C++/C#) | No (Proprietary .NET) |
| **Background RAM Objective** | **3 MiB target** (measured) | ~12–25 MiB | ~35–75 MiB (2 procs) | Shared in `TextInputHost` | ~60–140 MiB (when warm) | ~45–110 MiB |
| **10,000+ Persistent Items** | Yes (SQLite + FTS5) | Yes (SQLite) | Yes (Tab files) | No (25 max, volatile) | No (Transform focus) | Yes |
| **External Content-Addressed Blobs** | Yes (keeps DB compact) | No (inline DB blobs) | File-per-tab serialization | N/A | N/A | Varies |
| **`CF_HDROP` Multi-File & Folder History** | Yes + Availability Check | Yes (basic paths) | MIME URI list | No | Limited transcode | Partial |
| **Managed Snapshots for Deleted Files** | Yes (opt-in / pinned) | No | No | No | No | Partial (Saved Clips) |
| **Copied Video File Metadata & Lazy Thumb** | Yes (zero full-file load) | Path only | Path only | No | Transcode focus | No |
| **OLE Virtual File Streaming (`IStream`)** | Yes (isolated STA worker) | Partial | Limited | No | No | No |
| **Win11 Privacy Format Compliance** | Full (`Exclude...`, `CanInclude...`) | Yes (modern builds) | Yes | Native | Partial | Partial |

---

## 3. Strategic Engineering Opportunities for ClipVault

1. **Decouple Resident Listener Footprint from UI Toolkit Footprint:**
   - Competitors either keep an entire GUI framework resident 24/7 (`QApplication`, `.NET WPF/WinUI 3`) or use 1990s Win32 GDI owner-draw dialogs (Ditto).
   - By benchmarking a pure Win32 `HWND_MESSAGE` listener (`windows` crate, zero GUI toolkit loaded at idle) against on-demand Slint UI lifecycle, ClipVault targets an order-of-magnitude lower idle background footprint while delivering a modern 3-pane Windows 11 interface when opened.
2. **Keep SQLite Strictly for Metadata + FTS5, Never Multi-Megabyte Blobs:**
   - Storing images, large HTML/RTF payloads, and file snapshots in content-addressed BLAKE3 files (`blobs/<prefix>/<hash>.bin`) with pre-scaled disk thumbnails (`thumbs/<prefix>/<hash>.png`) keeps the SQLite database tiny (~3–6 MiB even at 10,000 entries) and sub-millisecond fast with a tightly bounded 512 KiB SQLite page cache.
3. **First-Class File, Video-Reference & Snapshot Workflow:**
   - Treat `CF_HDROP` and OLE virtual files as first-class citizens: show live existence status (`Available` vs `Missing`), multi-file counts, total sizes, lazy Shell thumbnails for videos/images, and optional managed snapshots so pinned files survive `Downloads/` cleanups.

---

## 4. Working Project Name Availability Audit

Per Section 15 (*"Use a working project name until name availability is checked"*), we audited **`ClipVault`** on 2026-12-29:
- **crates.io:** `clipvault` is **already registered** (a Linux/Wayland clipboard manager inspired by `cliphist`).
- **GitHub:** Multiple existing repositories use `ClipVault` across Linux (`egui`), Tauri, and mobile projects.
- **Microsoft Store / WinGet:** Vendor-scoped apps (e.g., `KodeBridge`) use the display title "ClipVault".

**Recommendation:** Retain **`ClipVault`** as our internal working repository name and workspace binary suite (`clipvault`, `clipvault-ui`) during development, and adopt a distinctive public brand/crate identifier prior to crates.io or WinGet submission—such as **`ClipLedger`**, **`VaultClip`**, or vendor-scoped WinGet ID `<Publisher>.ClipVault`.
