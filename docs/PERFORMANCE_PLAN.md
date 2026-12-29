# ClipVault Performance Engineering Plan

**Last Updated:** 2026-12-29  
**Host Benchmark Hardware:** 12th Gen Intel Core i5-12500H (12C/16T), 16 GB RAM, RTX 3050 Laptop GPU + Intel Iris Xe, Windows 11 Home Build 26300.

---

## 1. Resource Budgets & Measurement Contract

| Operational State | Aggregate Private Working Set Target | Idle CPU Target |
|---|---|---|
| **Background Monitoring** (UI closed, 10,000 DB items, >= 10 min idle, *and* >= 10 min post-UI-close) | **3.00 MiB (3,145,728 bytes)** | **Effectively 0** (0 polling wakeups; `GetProcessTimes` delta measured over 600 s) |
| **Application Interface Open** (Background + Main UI open, 10,000 DB items, history + thumbnails displayed) | **25.00 MiB (26,214,400 bytes)** | **Effectively 0 when stationary** (no continuous animations or blur loops) |

### Mandatory Metrics Recorded Per Measurement
Every benchmark snapshot queries exact 64-bit byte and 100-ns tick counters across **every active process belonging to the application under test**:
1. **Private Working Set (`PrivateWorkingSetSize`)** via `K32GetProcessMemoryInfo` (`PROCESS_MEMORY_COUNTERS_EX2`) — matches Windows 11 Task Manager's *Memory (active private working set)* column to the exact byte.
2. **Total Working Set (`WorkingSetSize`)** — private + shared DLL pages mapped into the process.
3. **Private Bytes / Commit Size (`PrivateUsage`)** — virtual memory committed exclusively for the process.
4. **Peak Working Set (`PeakWorkingSetSize`)** — high-water mark since process launch.
5. **Aggregate Sum** across all child/helper processes (`clipvault` + `clipvault-ui`, or CopyQ's multiple `copyq.exe` processes).
6. **CPU Time (`KernelTime + UserTime`)** via `GetProcessTimes` sampled at interval boundaries (`t0`, `t1`) and reported in exact milliseconds of CPU time per minute of wall-clock time.
7. **Disk I/O (`ReadTransferCount`, `WriteTransferCount`)** via `GetProcessIoCounters`.

### Strict Anti-Gaming Rules
- **NEVER call `EmptyWorkingSet` or `SetProcessWorkingSetSize(-1, -1)`** in production or benchmark code.
- All measurements run against clean `--release` binaries on a database pre-populated with **10,000 realistic mixed history entries** unless the scenario specifies a different dataset.
- If any measurement exceeds 3 MiB or 25 MiB, we inspect the root cause (heap allocations, DLL mappings, SQLite cache, Slint renderer textures, GPU driver arenas), apply real engineering optimizations, and report the **exact measured bytes honestly**.

---

## 2. Byte-Level Memory Budget Allocation

### 2.1 Background Daemon Budget (Target <= 3,145,728 bytes)
To fit an entire Win32 listener + hotkey + tray + SQLite + OLE coordinator inside 3.0 MiB Private Working Set:
- **OS Loader, PEB/TEB, `ntdll`/`kernel32`/`user32`/`ucrtbase` private data pages:** ~750 KiB – 1,050 KiB.
- **Thread Stacks:** Default Windows thread stack commit/reserve growth wastes pages. We keep background thread count minimal (main Win32 message thread + on-demand or 256 KiB-stack persistence worker, spawning the STA OLE worker on-demand only when a virtual file copy occurs and letting it exit after completion!).
- **SQLite Memory Strategy (Benchmarked in Stage 4):**
  - Compare **Persistent Connection** (`PRAGMA cache_size = -256`, `PRAGMA temp_store = FILE`, `PRAGMA mmap_size = 0`, `sqlite3_db_release_memory` after write bursts) vs **Open-On-Demand Connection** (zero SQLite heap allocated while idle between copies!).
  - Selecting open-on-demand (or shrinking SQLite heap on idle) can reclaim 400–900 KiB of idle Private Working Set while keeping per-copy write latency under 2 ms!
- **Zero GUI / Image / Font Crates Linked in Background Binary (if Architecture B wins):** Linking neither `slint`, `skia`, `winit`, nor DirectWrite/D3D11 into the background monitor eliminates 15+ system graphics DLLs and their private TLS/heap initializations.

### 2.2 Open-Interface Aggregate Budget (Target <= 26,214,400 bytes)
- **Background Host:** ~1.5 – 2.8 MiB.
- **UI Process (`clipvault-ui.exe`):** Target <= 22.0 MiB:
  - **Renderer Benchmark (Stage 5):** Benchmark Slint's **`renderer-software`** vs **`renderer-skia`** (D3D/OpenGL/Software-Skia):
    - Evaluate Private Working Set (D3D11/DXGI driver heaps alone often commit 12–28 MiB of private pages on hybrid Intel Iris Xe + NVIDIA RTX Optimus laptops!), GPU memory, High-DPI crispness, and complex script shaping (Unicode, Tamil `தமிழ்`, Hindi/Devanagari `हिन्दी`).
    - Also test hybrid DirectWrite/Uniscribe text shaping or Slint software renderer font fallback so neither memory nor Indic script legibility is compromised.
  - **Virtualized Windowing:** Fetch paginated slices (e.g., 60 items around viewport) from SQLite rather than materializing 10,000 `ModelRc` structs in UI memory.
  - **Bounded LRU Thumbnail Cache:** Cap decoded RGBA thumbnail buffers in UI RAM to at most **16 thumbnails x (200x140x4 bytes = 112 KiB) = ~1.8 MiB**, evicting off-screen thumbnails immediately.

---

## 3. Compiler & Linker Optimization Profile

```toml
[profile.release]
opt-level = "z"          # Optimize for small code footprint (fewer icache & private code pages)
lto = "fat"              # Whole-program cross-crate dead-code elimination
codegen-units = 1        # Maximum optimization across workspace
panic = "abort"          # Eliminate unwinding tables (.pdata/.xdata shrinkage)
strip = "symbols"        # Strip symbol tables from release executables
```

Additional `lld-link` optimizations:
- `/OPT:REF` and `/OPT:ICF` (fold identical COMDAT functions).
- Minimal `windows` crate feature flags per crate so unused Win32 subsystems are never linked.

---

## 4. The 16 Mandatory Benchmark Scenarios

Executed reproducibly via `clipvault-bench` and PowerShell automation into `docs/PERFORMANCE_REPORT.md`:
1. Fresh startup (cold & warm process launch latency + initial RAM).
2. Idle for 10 minutes (with 10,000 entries populated — live run).
3. Idle for 1 hour (automated soak script `scripts/soak_1h.ps1`).
4. 1,000 text entries ingestion & steady-state memory.
5. 10,000 mixed history entries ingestion, DB size, and steady-state memory.
6. 100 images of varied resolutions (64x64 icons up to 3840x2160 4K UHD).
7. Multiple rapid screenshot captures (`CF_DIBV5` + `PNG`).
8. 100 copied files (`CF_HDROP`).
9. Multi-file selections (50+ files & folders in a single `CF_HDROP`).
10. Large video-file references (multi-hundred-MB / GB `.mp4` path capture verifying zero full-file RAM read).
11. Rapid clipboard changes (100 burst copies stress-testing sequence detection & contention backoff).
12. Large text payloads (1 MiB – 4 MiB multiline logs/code).
13. Repeated popup opening & closing (20 cycles checking for memory leaks + 10-minute post-close retention).
14. FTS5 search latency under 10,000 populated entries (p50, p95, p99 in microseconds).
15. Eight-hour continuous operation (automated soak script `scripts/soak_8h.ps1` with periodic synthetic activity & leak regression check).
16. Database recovery after unexpected termination (`TerminateProcess` mid-transaction verifying SQLite WAL integrity on restart).

Plus **Head-to-Head Competitor Benchmarks** against portable **Ditto** and **CopyQ** on this exact machine using equivalent test datasets.
