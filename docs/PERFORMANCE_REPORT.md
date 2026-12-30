# ClipVault Performance Report

**Report Date:** 2026-12-30  
**Build Profile:** Clean `--release` (`opt-level = "z"`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"`)  
**Raw Telemetry Artifact:** [`bench-results/benchmark_report.json`](../bench-results/benchmark_report.json)

---

## 1. Environment & Measurement Methodology

| Property | Measured Setup |
|---|---|
| **OS** | Microsoft Windows 11, Version `10.0.26300` (x86_64) |
| **CPU** | 12th Gen Intel Core i5-12500H (12 cores / 16 threads) |
| **Memory** | 16 GiB RAM |
| **Release Binary Sizes** | `clipvault.exe`: **`2.36 MiB`** (`2,478,592 B`) · `clipvault-ui.exe`: **`10.92 MiB`** (`11,445,760 B`) |
| **10,000-Entry SQLite DB** | **`9.77 MiB`** (`10,248,192 B`, WAL mode, Migration v4 covering + partial indexes) |

### Measurement Contract
- Exact 64-bit byte counters queried via Win32 `K32GetProcessMemoryInfo` (`PROCESS_MEMORY_COUNTERS_EX2`: `PrivateWorkingSetSize`, `WorkingSetSize`, `PrivateUsage` / Commit, `PeakWorkingSetSize`).
- CPU time queried via `GetProcessTimes` (`KernelTime + UserTime` in 100-ns ticks, reported in milliseconds).
- Disk I/O queried via `GetProcessIoCounters`.
- Multi-process UI totals sum `clipvault.exe + clipvault-ui.exe`.
- **Zero artificial working-set trimming:** Neither `EmptyWorkingSet` nor `SetProcessWorkingSetSize(-1, -1)` is called anywhere in ClipVault or its benchmark suite.
- Binary mebibytes (`1 MiB = 1,048,576 bytes`) are used throughout.

---

## 2. Executive Scorecard (Target vs Measured)

| Metric | Target Budget | Measured Result | Exact Bytes / Breakdown | Status |
|---|---:|---:|---|:---:|
| **Background Daemon RAM** *(10k DB, UI closed, 600s idle)* | `<= 3.00 MiB` | **`0.84 MiB`** *(600s range: `0.80–1.31 MiB`)* | `884,736 B` *(Commit `1.72 MiB` / `1,802,240 B`)* | **PASS (28% of budget)** |
| **Quick-Paste Widget RAM** *(Daemon + `--mode widget`, 10k DB)* | `<= 25.00 MiB` | **`10.47 MiB`** | Daemon `2.28 MiB` + Widget `8.19 MiB` (`10,981,376 B`) | **PASS (42% of budget)** |
| **Full Library RAM** *(Daemon + `--mode library`, 10k DB + 4 pages thumbnails)* | `<= 25.00 MiB` | **`15.40 MiB`** | Daemon `2.30 MiB` + Library `13.10 MiB` (`16,150,528 B`) | **PASS (62% of budget)** |
| **10k FTS5 Search (UI Direct Read Cache)** | `< 2.00 ms` | **`0.80 ms` p50 · `1.19 ms` p95** | `796 µs` p50 / `1,192 µs` p95 / `1,436 µs` p99 | **PASS** |
| **10k FTS5 Search (Active-UI Named Pipe IPC)** | Low latency | **`1.98 ms` p50 · `4.42 ms` p95** | `1,984 µs` p50 / `4,416 µs` p95 *(down from `18.20 ms` p95)* | **PASS (4.1× faster)** |
| **Idle CPU (`GetProcessTimes`)** | Near zero | **`0.000 ms`** during quiet windows | `78.125 ms` total over 600s (`0.013%` of one core) | **PASS** |
| **UI Open Latency** *(Cold / Warm)* | Instant feel | **`124.09 ms`** cold / **`104.28 ms`** warm | Cold daemon IPC-ready: `303.08 ms` | **PASS** |

---

## 3. 10-Minute (`600s`) Undisturbed Background Idle Timeline (10,000 Entries)

Clean release `clipvault.exe` running on the 10,000-entry mixed vault (text, links, images, thumbnails), UI closed, active clipboard monitoring:

| Elapsed | Private WS | Total WS | Private Commit | Peak WS | Cumul. CPU | I/O Read | I/O Write |
|---:|---:|---:|---:|---:|---:|---:|---:|
| `0 s` | `1.19 MiB` (`1,249,280 B`) | `9.70 MiB` | `1.64 MiB` (`1,720,320 B`) | `9.93 MiB` | `0.000 ms` | `390,130 B` | `139,714 B` |
| `60 s` | `1.14 MiB` (`1,200,128 B`) | `9.66 MiB` | `1.55 MiB` (`1,630,208 B`) | `9.93 MiB` | `31.250 ms` | `390,130 B` | `139,714 B` |
| `120 s` | `1.14 MiB` (`1,200,128 B`) | `9.66 MiB` | `1.55 MiB` (`1,630,208 B`) | `9.93 MiB` | `31.250 ms` | `390,130 B` | `139,714 B` |
| `180 s` | `1.14 MiB` (`1,200,128 B`) | `9.66 MiB` | `1.55 MiB` (`1,630,208 B`) | `9.93 MiB` | `31.250 ms` | `390,130 B` | `139,714 B` |
| `240 s` | `1.14 MiB` (`1,200,128 B`) | `9.66 MiB` | `1.55 MiB` (`1,630,208 B`) | `9.93 MiB` | `31.250 ms` | `390,130 B` | `139,714 B` |
| `300 s` | `1.20 MiB` (`1,257,472 B`) | `9.84 MiB` | `1.64 MiB` (`1,716,224 B`) | `10.07 MiB` | `62.500 ms` | `832,698 B` | `468,418 B` |
| `360 s` | `1.31 MiB` (`1,376,256 B`) | `9.97 MiB` | `1.86 MiB` (`1,953,792 B`) | `10.20 MiB` | `62.500 ms` | `1,041,694 B` | `618,586 B` |
| `420 s` | `1.28 MiB` (`1,339,392 B`) | `9.95 MiB` | `1.80 MiB` (`1,888,256 B`) | `10.20 MiB` | `62.500 ms` | `1,041,694 B` | `618,586 B` |
| `480 s` | `1.25 MiB` (`1,306,624 B`) | `9.95 MiB` | `1.66 MiB` (`1,736,704 B`) | `10.35 MiB` | `78.125 ms` | `1,549,798 B` | `1,036,398 B` |
| `540 s` | `0.80 MiB` (`843,776 B`) | `9.83 MiB` | `1.66 MiB` (`1,736,704 B`) | `10.35 MiB` | `78.125 ms` | `1,549,798 B` | `1,036,398 B` |
| **`600 s`** | **`0.84 MiB` (`884,736 B`)** | **`9.88 MiB`** | **`1.72 MiB` (`1,802,240 B`)** | `10.35 MiB` | **`78.125 ms`** | `1,549,798 B` | `1,036,398 B` |

---

## 4. Sub-2 ms Search Architecture & SQLite Connection Strategy

| Connection Strategy | 300 Sequential Writes | FTS5 Search Average | Idle Daemon SQLite Heap |
|---|---:|---:|---:|
| **`OpenOnDemand`** *(idle daemon)* | `1,895.6 ms` | `2,494.2 µs` | **`0 B`** |
| **Active-UI Bounded Read-Only WAL** *(`PRAGMA cache_size = -512; PRAGMA mmap_size = 0;`)* | — | **`316.5 µs`** (`796 µs` p50 / `1,192 µs` p95 on 10k rows) | **`0 B`** *(dropped immediately on UI exit)* |

Key search optimizations:
1. **UI-Scoped Bounded Read Cache:** `clipvault-ui.exe` opens SQLite in read-only WAL mode (`cache_size = -512; mmap_size = 0`) for instant keystroke search and releases 100% of its memory on process exit; `clipvault.exe` also scopes a bounded read-only connection strictly to active UI IPC sessions while staying `OpenOnDemand` at idle.
2. **Migration v3 Reverse-Rowid Top-K Streaming (`idx_items_special`):** Unfiltered searches stream only the top `LIMIT` matching FTS5 rowids in reverse `rowid` order plus any pinned/re-copied items from the partial index `idx_items_special`, avoiding thousands of unnecessary `items` B-tree lookups.
3. **Zero-Gap Named Pipe Server (`serve_ipc_loop`):** Pre-allocates the next listening Named Pipe instance before completing each request, eliminating inter-request pipe turnaround stalls.

---

## 5. Complete 16-Scenario Verification Matrix

| # | Scenario | Result | Measured Details |
|---:|---|:---:|---|
| 1 | Fresh startup (empty vault) | PASS | Cold IPC-ready in `303.08 ms`; Private WS = `1.18 MiB` (`1,236,992 B`) |
| 2 | Idle stabilization (`600s`, 10k DB, active) | PASS | `t=0s: 1.19 MiB` → **`t=600s: 0.84 MiB` (`884,736 B`)**; Commit `1.72 MiB` |
| 3 | 1-hour idle soak harness | SCRIPTED | Automated via [`scripts/soak_1h.ps1`](../scripts/soak_1h.ps1) |
| 4 | 1,000 entries populated | PASS | Ingested in `858.8 ms`; Daemon Private WS = `1.12 MiB` (`1,171,456 B`) |
| 5 | 10,000 mixed entries with UI open | PASS | Quick-Paste Widget: **`10.47 MiB`** · Full Library: **`15.40 MiB`** (`<= 25 MiB`) |
| 6 | 100 varied images (`64×64` to `4K`) | PASS | External PNG blobs + thumbnails; Daemon Private WS = `4.87 MiB` |
| 7 | Multiple live `1280×720` screenshots | PASS | Captured live `CF_DIB` via `WM_CLIPBOARDUPDATE` (106 total image items) |
| 8 | 100 copied files (`CF_HDROP`) | PASS | Captured cleanly; Daemon Private WS = `1.42 MiB` (`1,490,944 B`) |
| 9 | Multi-file & folder selection (60 paths) | PASS | 59 files + 1 folder preserved; `CF_HDROP` restoration verified |
| 10 | Large `512 MiB` video reference (`.mp4`) | PASS | Only `176,228 B` process I/O read delta (zero full-video RAM load); WS `1.42 MiB` |
| 11 | Rapid clipboard burst (100 copies @ 2 ms) | PASS | 0 crashes; captured 54 states, tracked 446 OS coalescing gaps; WS `1.36 MiB` |
| 12 | Large `3.26 MiB` multiline text payload | NOTE | Offloaded to external blob cleanly; NT heap retained `7.74 MiB` at `t+750 ms` (no artificial `EmptyWorkingSet` trimming used) |
| 13 | 20 repeated UI open / scroll / close cycles | PASS | Cycle 1: `15.36 MiB` · Cycle 20: `15.40 MiB` · Post-20 Daemon: **`1.90 MiB`** |
| 14 | 10,000-entry FTS5 search latency | PASS (Direct) | UI Direct: **`0.80 ms` p50 / `1.19 ms` p95** · Active-UI IPC: **`1.98 ms` p50 / `4.42 ms` p95** |
| 15 | 8-hour continuous operation soak harness | SCRIPTED | Automated via [`scripts/soak_8h.ps1`](../scripts/soak_8h.ps1) |
| 16 | Crash recovery (`TerminateProcess`) | PASS | `PRAGMA integrity_check = 'ok'`; restarted daemon captured & indexed new clips |

---

## 6. Renderer A/B Comparison (`winit-software` vs `winit-skia-software`)

Measured on clean `--release` builds against an identical 120-item populated vault (40 × `1280×720` PNG screenshots + 80 text/link clips, 4 pages loaded, 80-step uncapped synchronous drag-resize sweep `900×600` ↔ `1900×1040` at 125% DPI) after moving thumbnail prescaling (`<= 280×180`), inspector image decoding (`<= 960×640`), Named Pipe polling, and settings writes off the UI thread:

| Metric | `winit-software` *(Selected)* | `winit-skia-software` |
|---|---:|---:|
| **Sync Resize Latency (Avg / p50 / p95)** | **`12.09 ms` / `11.68 ms` / `16.75 ms`** | `15.27 ms` / `15.59 ms` / `20.16 ms` |
| **80-Frame Resize Sweep CPU Time** | **`797 ms`** | `1,047 ms` |
| **Widget Aggregate Private WS** | **`9.02 MiB`** (`1.30` + `7.72`) | `10.53 MiB` (`1.32` + `9.21`) |
| **Library (4 pages) Aggregate Private WS** | **`18.57–19.76 MiB`** | `21.23–21.71 MiB` |
| **`clipvault-ui.exe` Binary Size** | **`10.92 MiB`** (`11,445,760 B`) | `15.78 MiB` (`16,549,376 B`) |

`winit-software` is selected: faster median/p95 drag-resize frame times, 24% lower CPU time, ~3 MiB lower Private WS, and 4.86 MiB smaller binary size.

---

## 7. Reproducing Benchmarks

```powershell
# Build clean release binaries and run the benchmark suite (default 600s idle)
.\scripts\run_benchmarks.ps1 -IdleSeconds 600

# 1-hour idle soak test
.\scripts\soak_1h.ps1

# 8-hour continuous operation soak test
.\scripts\soak_8h.ps1
```
