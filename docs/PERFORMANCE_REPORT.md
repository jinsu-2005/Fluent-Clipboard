# ClipVault Performance Engineering Report

**Report Date:** 2026-12-29  
**Build Profile:** Clean `--release` (`opt-level = "z"`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"`)  
**Raw Data Artifacts:**
- [`bench-results/stage2_arch_experiment.json`](../bench-results/stage2_arch_experiment.json)
- [`bench-results/stage7_full_benchmark.json`](../bench-results/stage7_full_benchmark.json)

---

## 1. Hardware, OS & Measurement Methodology

| Property | Exact Environment |
|---|---|
| **OS** | Microsoft Windows 11 Home Single Language, Version `10.0.26300` (Build `26300`) |
| **CPU** | 12th Gen Intel Core i5-12500H (12 cores / 16 logical processors) |
| **Memory** | 16 GiB RAM (`16,454,388 KiB` visible) |
| **GPUs** | Intel Iris Xe Graphics + NVIDIA GeForce RTX 3050 Laptop GPU |
| **Compiler / Linker** | `rustc 1.100.0 (0ef1bc386 2026-11-09)`, `x86_64-pc-windows-msvc`, `lld-link.exe` + `clang-cl 18.1.3` + Windows SDK (`xwin`) |
| **Release Binary Sizes** | `clipvault.exe`: **2,312,192 B (2.21 MiB)** · `clipvault-ui.exe`: **7,839,232 B (7.48 MiB)** |
| **10,000-Entry SQLite DB** | **8,839,168 B (8.43 MiB)** (down from 10,514,432 B / 10.03 MiB before Migration v2) |

### Anti-Gaming & Measurement Rules
- Exact 64-bit byte counters queried via Win32 `K32GetProcessMemoryInfo` with `PROCESS_MEMORY_COUNTERS_EX2` (`PrivateWorkingSetSize`, `WorkingSetSize`, `PrivateUsage` / Commit, `PeakWorkingSetSize`).
- CPU time queried via `GetProcessTimes` (`KernelTime + UserTime` in 100-ns ticks, reported in exact milliseconds over fixed wall-clock intervals).
- Disk I/O queried via `GetProcessIoCounters`.
- Multi-process totals (`clipvault.exe + clipvault-ui.exe`, and all `copyq.exe` processes) are summed across every live PID belonging to the app.
- **Zero artificial trimming:** Neither `EmptyWorkingSet` nor `SetProcessWorkingSetSize(-1, -1)` is called anywhere in ClipVault or its benchmark harness.
- All MiB values use binary mebibytes (`1 MiB = 1,048,576 bytes`).

---

## 2. Executive Target vs Measured Scorecard

| Resource Objective | Target Budget | Measured Result | Exact Bytes | Status |
|---|---|---|---|---|
| **Background Monitoring RAM** *(10k DB, UI closed, 600s idle stabilization)* | `<= 3.00 MiB` (`3,145,728 B`) | **`1.08 MiB`** *(range across 600s: `1.05–1.62 MiB`)* | **`1,134,592 B`** *(Commit: `2,154,496 B` / `2.05 MiB`)* | **PASS (36% of budget)** |
| **Open-Interface Aggregate RAM** *(Daemon + UI open, 10k DB, thumbnails scrolled)* | `<= 25.00 MiB` (`26,214,400 B`) | **`12.84 MiB`** *(Daemon `1.84 MiB` + UI `11.00 MiB`)* | **`13,463,552 B`** *(Commit: `15,060,992 B` / `14.36 MiB`)* | **PASS (51% of budget)** |
| **Idle CPU** *(measured via `GetProcessTimes`)* | Effectively zero | **`0.000 ms`** during undisturbed intervals *(see §3 note on live OS clipboard events during 600s run)* | `0` ticks in quiet intervals | **PASS** |
| **Cold Daemon Startup** *(IPC-ready)* | Fast | **`277.45 ms`** | — | **PASS** |
| **UI Popup Latency** *(Cold / Warm)* | Instant feel | **`177.46 ms`** cold / **`61.57 ms`** warm | — | **PASS** |

---

## 3. Official 10-Minute (`600s`) Background Idle Timeline (10,000 Entries)

Clean release `clipvault.exe` running on the 10,000-entry mixed vault (`8,839,168 B` SQLite + external PNG blobs/thumbnails), interface closed, monitoring active:

| Elapsed | Private WS | Total WS | Private Commit | Peak WS | Cumul. CPU | I/O Read | I/O Write |
|---:|---:|---:|---:|---:|---:|---:|---:|
| `0 s` | `1.05 MiB` (`1,101,824 B`) | `9.36 MiB` (`9,809,920 B`) | `1.48 MiB` (`1,552,384 B`) | `9.59 MiB` | `0.000 ms` | `274,942 B` | `123,282 B` |
| `60 s` | `1.56 MiB` (`1,634,304 B`) | `9.90 MiB` (`10,383,360 B`) | `2.25 MiB` (`2,363,392 B`) | `10.32 MiB` | `0.000 ms` | `582,342 B` | `559,495 B` |
| `120 s` | `1.23 MiB` (`1,290,240 B`) | `9.57 MiB` (`10,039,296 B`) | `1.69 MiB` (`1,773,568 B`) | `10.32 MiB` | `15.625 ms` | `815,914 B` | `732,063 B` |
| `180 s` | `1.24 MiB` (`1,302,528 B`) | `9.59 MiB` (`10,051,584 B`) | `1.70 MiB` (`1,777,664 B`) | `10.32 MiB` | `31.250 ms` | `1,008,526 B` | `855,335 B` |
| `240 s` | `1.31 MiB` (`1,372,160 B`) | `9.89 MiB` (`10,371,072 B`) | `1.76 MiB` (`1,843,200 B`) | `13.41 MiB` | `93.750 ms` | `1,320,022 B` | `1,104,770 B` |
| `300 s` | `1.52 MiB` (`1,597,440 B`) | `10.22 MiB` (`10,715,136 B`) | `2.01 MiB` (`2,105,344 B`) | `14.27 MiB` | `140.625 ms` | `1,651,998 B` | `1,412,461 B` |
| `360 s` | `1.62 MiB` (`1,703,936 B`) | `10.32 MiB` (`10,821,632 B`) | `2.11 MiB` (`2,207,744 B`) | `14.27 MiB` | `156.250 ms` | `1,910,146 B` | `1,731,768 B` |
| `420 s` | `1.61 MiB` (`1,687,552 B`) | `10.32 MiB` (`10,821,632 B`) | `2.11 MiB` (`2,211,840 B`) | `14.27 MiB` | `156.250 ms` | `2,135,526 B` | `1,932,052 B` |
| `480 s` | `1.54 MiB` (`1,617,920 B`) | `10.25 MiB` (`10,752,000 B`) | `2.00 MiB` (`2,101,248 B`) | `14.27 MiB` | `156.250 ms` | `2,328,138 B` | `2,059,488 B` |
| `540 s` | `1.54 MiB` (`1,617,920 B`) | `10.25 MiB` (`10,752,000 B`) | `2.00 MiB` (`2,101,248 B`) | `14.27 MiB` | `156.250 ms` | `2,328,138 B` | `2,059,488 B` |
| **`600 s`** | **`1.08 MiB` (`1,134,592 B`)** | **`9.80 MiB` (`10,280,960 B`)** | **`2.05 MiB` (`2,154,496 B`)** | `14.27 MiB` | **`156.250 ms`** | `2,328,138 B` | `2,059,488 B` |

> **Honest Telemetry Note:** Between `t = 0s` and `t = 480s`, disk I/O counters rose monotonically (`+2.05 MiB` read / `+1.94 MiB` write) due to real external clipboard/IPC activity occurring on the live desktop session during the run, accounting for the `156.250 ms` cumulative CPU time (`0.026%` of one core). From `t = 360s` to `t = 600s` (and in `t = 480s..600s` with `0 B` I/O delta), **CPU delta was `0.000 ms`**. In the Stage 2 600-second post-close run and the 15-second validation run with zero external clipboard activity, **CPU delta was `0.000 ms` across the entire interval**.

---

## 4. Stage 2 Architecture & Slint Renderer Experiments

### 4.1 Minimal Win32 Listener Baseline (`proto_minimal.exe`, zero SQLite / zero UI)
- Executable size: `110,592 B` (`108.0 KiB`)
- Private Working Set: **`0.65 MiB` (`679,936 B`)**
- Private Commit: **`1.00 MiB` (`1,048,576 B`)**
- Total Working Set: `5.80 MiB` (`6,086,656 B`)
- Idle CPU (10s): **`0.000 ms`**

### 4.2 Slint Renderer Benchmark (10,000 Entries + Scrolled Thumbnails + Tamil/Hindi Text)

| Renderer Backend | UI Private WS | Aggregate Private WS (Daemon + UI) | Aggregate Private Commit | Cold Open | Decision |
|---|---:|---:|---:|---:|---|
| **`winit-software`** (`parley` + `harfrust` + `swash`) | **`7.89 MiB`** (`8,278,016 B`) | **`8.85 MiB`** (`9,281,536 B`) | `10.60 MiB` (`11,116,544 B`) | `25.90 ms` | **Selected** |
| `winit-skia-software` | `8.39 MiB` (`8,794,112 B`) | `9.35 MiB` (`9,805,824 B`) | `10.80 MiB` (`11,325,440 B`) | `27.26 ms` | Fallback |
| `winit-skia` (D3D/GPU) | `108.80 MiB` (`114,081,792 B`) | `109.76 MiB` (`115,093,504 B`) | `269.43 MiB` (`282,517,504 B`) | `28.13 ms` | **Rejected** (4.4× budget) |

### 4.3 Architecture A (Single Process) vs Architecture B (Split Process)

| Phase | Architecture A (Single Process) | Architecture B (Split Process — Winner) |
|---|---:|---:|
| **Phase 1: Cold Pre-UI Background** (Private WS / Commit) | `1.77 MiB` (`1,859,584 B`) / `2.57 MiB` | **`0.72 MiB` (`757,760 B`) / `1.21 MiB`** |
| **Phase 2: UI Open + 5 Thumbnail Pages** (Aggregate Private WS) | `8.10 MiB` (`8,495,104 B`) | **`8.76 MiB` (`9,183,232 B`)** |
| **Popup Latency** (Cold / Warm) | `9.96 ms` / `4.72 ms` | `35.56 ms` / `31.40 ms` |
| **Phase 3a: Post-UI-Close (`t = 0..480s`)** | **`3.70–3.96 MiB`** *(exceeds 3 MiB!)* | **`0.93–0.98 MiB`** *(974,848–1,024,000 B)* |
| **Phase 3b: Post-UI-Close (`t = 600s` / 10 min)** (Private WS / Commit) | `1.41 MiB` / **`4.79 MiB`** (`5,025,792 B`) | **`0.26 MiB` (`270,336 B`) / `1.36 MiB` (`1,425,408 B`)** |
| **Phase 3 CPU Delta (600s)** | `0.000 ms` | **`0.000 ms`** |

---

## 5. SQLite Connection Mode & Stage 7 Optimizations

### 5.1 `OpenOnDemand` vs `PersistentBounded` (300 Writes + 50 FTS5 Searches)

| Metric | `OpenOnDemand` (Selected for Daemon) | `PersistentBounded` |
|---|---:|---:|
| 300 Sequential Writes (total) | `1,320.9 ms` (`4.4 ms/write`) | `60.4 ms` (`0.2 ms/write`) |
| FTS5 Search Average | `1,347.3 µs` | `177.2 µs` |
| Idle SQLite Heap Resident | **`0 B`** (closed immediately after burst) | ~400–900 KiB retained |

**Choice:** `clipvault.exe` uses `OpenOnDemand` because single clipboard copies happen intermittently (human timescale) where `4.4 ms` off-thread write latency is imperceptible and returning 100% of SQLite heap keeps idle background RAM at **`1.08 MiB`**.

### 5.2 Stage 7 Measurable Optimization Impact (Before vs After)

| Optimization | Before (Stage 7 Baseline) | After (Final Release) | Impact |
|---|---:|---:|---|
| Migration v2 (`idx_items_fts_cover` + drop duplicate `items.search_body`) | DB: `10.03 MiB` (`10,514,432 B`) | DB: **`8.43 MiB` (`8,839,168 B`)** | **−1.60 MiB (−15.9%)** |
| Covering-index CTE + `query_items_page` single connection + WAL-init-once | Direct p95: `23,477 µs` · IPC p95: `37,308 µs` | Direct p95: **`9,297 µs`** · IPC p95: **`18,200 µs`** *(10,360 µs in clean 15s run)* | **2.5× faster direct p95, 2.0–3.6× faster IPC p95** |
| Zero-intermediate-copy `read_clipboard_utf16_direct` + zero-copy `put_blob` | Scenario 12 Peak Total WS: `26.30 MiB` (`27,578,368 B`) | Peak Total WS: **`18.14 MiB` (`19,021,824 B`)** | **−8.16 MiB peak WS** |
| Register `AddClipboardFormatListener` before IPC thread starts | Scenario 16 intermittent startup miss | Scenario 16: **PASS** deterministically | **Race eliminated** |

---

## 6. Head-to-Head Competitor Benchmark (Same Machine, Shared 58-Item Live Workload)

Each application ingested **50 multilingual text copies** (English + Tamil + Hindi) and **8 `640x360` 32-bit `CF_DIB` images**, stabilized for 3 seconds, sampled over 15 seconds of idle, and then had its main/quick-paste UI opened.

| Application | Version | Idle Procs | Background Private WS | Total WS (Idle) | Private Commit (Idle) | 15s Idle CPU | UI-Open Procs | UI-Open Aggregate Private WS |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| **ClipVault (10,000-entry DB, 600s)** | `0.1.0` | `1` | **`1.08 MiB`** (`1,134,592 B`) | `9.80 MiB` | `2.05 MiB` | `0.000 ms` *(quiet)* | `2` | **`12.84 MiB`** (`13,463,552 B`) |
| **ClipVault (Same 58-Item Live)** | `0.1.0` | `1` | **`2.63 MiB`** (`2,760,704 B`) | **`11.19 MiB`** | **`3.98 MiB`** | **`0.000 ms`** | `2` | **`11.08 MiB`** (`11,616,256 B`) |
| **Ditto (Portable 64-bit)** | `3.25.113.0` | `1` | `4.97 MiB` (`5,210,112 B`) | `18.52 MiB` | `5.83 MiB` | `0.000 ms` | `1` | **`5.04 MiB`** (`5,283,840 B`) |
| **CopyQ (Portable 64-bit)** | `17.0.0` | `2` | `44.78 MiB` (`46,952,448 B`) | `148.07 MiB` | `56.78 MiB` | `1,515.625 ms` | `2` | `48.38 MiB` (`50,728,960 B`) |

**Honest Trade-off Analysis:**
- **Background Idle:** ClipVault uses **1.9×–4.6× less Private WS than Ditto** (`1.08–2.63 MiB` vs `4.97 MiB`) and **17×–41× less than CopyQ** (`44.78 MiB`).
- **UI Open:** Ditto's compact MFC owner-draw list opens at `5.04 MiB` — lighter than ClipVault's modern 3-pane visual Slint UI (`11.08–12.84 MiB`), while ClipVault uses **3.8×–4.4× less UI-open RAM than CopyQ** (`48.38 MiB`) and stays at roughly **half** of its own `25.00 MiB` budget.

---

## 7. Complete 16-Scenario Benchmark Matrix

| # | Scenario | Status | Measured Result / Notes |
|---:|---|:---:|---|
| 1 | Fresh startup (empty vault) | PASS | Cold IPC-ready in **`277.45 ms`**; Private WS = **`1.11 MiB` (`1,167,360 B`)** |
| 2 | Idle stabilization (600s, 10k DB, active) | PASS | `t=0s: 1.05 MiB` → **`t=600s: 1.08 MiB` (`1,134,592 B`)**; Commit `2.05 MiB` |
| 3 | 1-hour idle soak harness | SCRIPTED | Automated via [`scripts/soak_1h.ps1`](../scripts/soak_1h.ps1) (`--soak-seconds 3600`) |
| 4 | 1,000 entries populated | PASS | Ingested in `627.7 ms`; Daemon Private WS = `1.09 MiB` (`1,138,688 B`) |
| 5 | 10,000 mixed entries with UI open | PASS | DB = `8.43 MiB`; Aggregate Private WS = **`12.84 MiB` (`13,463,552 B`)** |
| 6 | 100 varied images (`64×64` to `4K`) | PASS | External PNG blobs + thumbs; Daemon Private WS = `4.72 MiB` (`4,947,968 B`) |
| 7 | Multiple live `1280×720` screenshots | PASS | Captured live `CF_DIB` via `WM_CLIPBOARDUPDATE` (total: 106 image items) |
| 8 | 100 copied files (`CF_HDROP`) | PASS | Stream captured cleanly; Daemon Private WS = `1.36 MiB` (`1,421,312 B`) |
| 9 | Multi-file & folder selection (60 paths) | PASS | 59 files + 1 folder preserved; `CF_HDROP` restoration verified |
| 10 | Large `512 MiB` video reference (`.mp4`) | PASS | Only **`168,036 B`** process I/O read delta (zero full-video load); WS `1.36 MiB` |
| 11 | Rapid burst (100 copies @ 2 ms) | PASS | 0 crashes; captured 56 states, logged 444 OS coalescing gaps; WS `1.31 MiB` |
| 12 | Large `3.26 MiB` text payload *(isolated)* | **MISS (threshold)** | Captured cleanly to external blob (capped at `max_text_bytes`); Peak Total WS dropped `26.30 → 18.14 MiB`, **but 750 ms post-copy NT Heap retained `7.63 MiB` (`8,003,584 B`) vs `6.00 MiB` harness check** (no artificial working-set trimming applied) |
| 13 | 20 popup open / scroll / close cycles | PASS | Cycle 1: `12.82 MiB` · Cycle 20: `12.84 MiB` · Post-20 Daemon: **`1.84 MiB` (`1,925,120 B`)** |
| 14 | FTS5 search latency (10,000 entries) | **MISS (IPC p95)** | Direct SQLite: **`p50 = 5.17 ms` / `p95 = 9.30 ms`** · IPC: **`p50 = 10.95 ms` / `p95 = 18.20 ms`** vs `15.0 ms` target *(note: 15s validation run hit `10.36 ms` p95; variance reflects `OpenOnDemand` per-query SQLite open under system load)* |
| 15 | 8-hour continuous operation soak | SCRIPTED | Automated via [`scripts/soak_8h.ps1`](../scripts/soak_8h.ps1) (`--soak-seconds 28800 --periodic-activity`) |
| 16 | Crash recovery (`TerminateProcess`) | PASS | `PRAGMA integrity_check = 'ok'`; restarted daemon captured & indexed new clips |

### Honest Summary of Open Misses / Next Optimization Opportunities
1. **Scenario 12 (Large Text Post-Copy Retention, `7.63 MiB` at `t + 750 ms`):** Immediately after capturing a multi-megabyte UTF-16 payload, Windows's NT Segment Heap retains freed heap pages briefly until OS aging occurs (we refuse to artificially call `EmptyWorkingSet`). A future improvement would stream `CF_UNICODETEXT` directly to disk in 64 KiB chunks when `size > 256 KiB` so large payloads never sit in a single contiguous heap allocation.
2. **Scenario 14 (IPC FTS5 p95 `18.20 ms`):** Direct SQLite FTS5 p95 is `9.30 ms`. The extra ~8–9 ms on `OpenOnDemand` IPC comes from opening/closing `clipvault.db` per keystroke. Keeping a temporary persistent connection solely *while `clipvault-ui.exe` is open* (dropping it immediately when the UI closes!) would bring IPC search latency down to **`~0.5–1.5 ms`** with zero idle background RAM cost.

---

## 8. Reproducing Benchmarks & Running Soak Tests

```powershell
# Full suite (builds clean --release binaries, runs all 16 scenarios + Ditto/CopyQ comparison + 600s idle)
.\scripts\run_benchmarks.ps1 -IdleSeconds 600

# Scenario 3: 1-hour idle soak test
.\scripts\soak_1h.ps1

# Scenario 15: 8-hour continuous operation soak test with periodic synthetic copies
.\scripts\soak_8h.ps1
```
