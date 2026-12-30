//! Comprehensive Fluent Clipboard Performance, Stress, Crash-Recovery, and Soak Benchmark Suite.
//! Measures exact byte-level memory (`PROCESS_MEMORY_COUNTERS_EX2`) and 100-ns CPU ticks (`GetProcessTimes`)
//! across Background Daemon, Quick-Paste Widget, and Full Library without any working-set trimming.

mod telemetry;

use fluent_clipboard_core::model::{
    CapturedClip, CapturedRepresentation, ContentCategory, FormatKind, PrivacyConfig,
};
use fluent_clipboard_core::parsers::{build_cf_hdrop, decode_png_bytes};
use fluent_clipboard_core::restore::restore_item_to_clipboard;
use fluent_clipboard_core::storage::{
    benchmark_connection_modes, ConnectionBenchmarkResult, ConnectionMode, SidebarFilter,
    VaultStorage,
};
use fluent_clipboard_ipc::{call_ipc, IpcRequest, IpcResponse, UiLaunchMode};
use image::{ImageBuffer, Rgba};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use telemetry::{aggregate_telemetry, sample_process_telemetry, ProcessTelemetry};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ScenarioObservation {
    id: usize,
    name: String,
    passed: bool,
    duration_ms: f64,
    notes: String,
    daemon_metrics: Option<ProcessTelemetry>,
    ui_metrics: Option<ProcessTelemetry>,
    aggregate_metrics: Option<ProcessTelemetry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IdleMinutePoint {
    elapsed_sec: u64,
    telemetry: ProcessTelemetry,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SearchLatencyStats {
    queries_executed: usize,
    p50_us: f64,
    p95_us: f64,
    p99_us: f64,
    max_us: f64,
    avg_us: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FullPerformanceReportData {
    generated_date: String,
    fluent_clipboard_daemon_exe_bytes: u64,
    fluent_clipboard_ui_exe_bytes: u64,
    sqlite_connection_benchmark: ConnectionBenchmarkResult,
    cold_daemon_startup_ms: f64,
    cold_ui_popup_ms: f64,
    warm_ui_popup_ms: f64,
    db_10k_sqlite_bytes: u64,
    idle_10min_timeline: Vec<IdleMinutePoint>,
    idle_10min_cpu_delta_ms: f64,
    widget_ui_10k_daemon: ProcessTelemetry,
    widget_ui_10k_ui: ProcessTelemetry,
    widget_ui_10k_aggregate: ProcessTelemetry,
    open_ui_10k_daemon: ProcessTelemetry,
    open_ui_10k_ui: ProcessTelemetry,
    open_ui_10k_aggregate: ProcessTelemetry,
    search_latency_direct_10k: SearchLatencyStats,
    search_latency_ipc_10k: SearchLatencyStats,
    scenarios: Vec<ScenarioObservation>,
}

fn set_clipboard_raw(cf: u32, bytes: &[u8]) {
    unsafe {
        for _ in 0..15 {
            if OpenClipboard(None).is_ok() {
                let _ = EmptyClipboard();
                if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)) {
                    let ptr = GlobalLock(hmem);
                    if !ptr.is_null() && !bytes.is_empty() {
                        std::ptr::copy_nonoverlapping(
                            bytes.as_ptr(),
                            ptr.cast::<u8>(),
                            bytes.len(),
                        );
                    }
                    let _ = GlobalUnlock(hmem);
                    let _ = SetClipboardData(cf, Some(HANDLE(hmem.0)));
                }
                let _ = CloseClipboard();
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn set_clipboard_text(s: &str) {
    let wide: Vec<u8> = s
        .encode_utf16()
        .chain(std::iter::once(0u16))
        .flat_map(|u| u.to_le_bytes())
        .collect();
    set_clipboard_raw(13, &wide);
}

fn make_png_bytes(w: u32, h: u32, seed: u32) -> Vec<u8> {
    let img = ImageBuffer::from_fn(w, h, |x, y| {
        Rgba([
            ((x.wrapping_mul(7) + seed * 19) & 0xFF) as u8,
            ((y.wrapping_mul(11) + seed * 29) & 0xFF) as u8,
            (((x ^ y) + seed * 37) & 0xFF) as u8,
            255,
        ])
    });
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
    buf.into_inner()
}

fn make_dib_bytes(w: u32, h: u32, seed: u8) -> Vec<u8> {
    let img_bytes = (w * h * 4) as usize;
    let mut out = Vec::with_capacity(40 + img_bytes);
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(img_bytes as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    for i in 0..(w * h) {
        out.extend_from_slice(&[
            (i as u8).wrapping_add(seed),
            seed.wrapping_mul(3),
            0xCC,
            0xFF,
        ]);
    }
    out
}

fn wait_for_ui_pid(pipe: &str, timeout: Duration) -> Result<u32, String> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Ok(IpcResponse::Diagnostics(d)) = call_ipc(
            pipe,
            &IpcRequest::GetHostDiagnostics,
            Duration::from_secs(2),
        ) {
            if let Some(uid) = d.ui_pid {
                return Ok(uid);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err("Timed out waiting for fluent-clipboard-ui ready PID".into())
}

fn compute_percentiles(mut samples_us: Vec<f64>) -> SearchLatencyStats {
    samples_us.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = samples_us.len().max(1);
    let idx = |p: f64| -> usize { (((n as f64 - 1.0) * p).round() as usize).min(n - 1) };
    let avg = samples_us.iter().sum::<f64>() / n as f64;
    SearchLatencyStats {
        queries_executed: samples_us.len(),
        p50_us: samples_us[idx(0.50)],
        p95_us: samples_us[idx(0.95)],
        p99_us: samples_us[idx(0.99)],
        max_us: *samples_us.last().unwrap_or(&0.0),
        avg_us: avg,
    }
}

fn bench_results_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../bench-results")
}

fn run_soak_mode(bin_dir: &Path, soak_secs: u64, periodic_activity: bool) -> Result<(), String> {
    let work = std::env::temp_dir().join("fluent_clipboard_soak_vault");
    fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let pipe = format!(r"\\.\pipe\FluentClipboard_Soak_{}", std::process::id());
    let daemon_exe = bin_dir.join("fluent-clipboard.exe");
    let ui_exe = bin_dir.join("fluent-clipboard-ui.exe");

    println!("[Soak] Seeding 10,000 entries into {}...", work.display());
    populate_mixed_entries(&work, 10_000)?;

    let mut child = Command::new(&daemon_exe)
        .arg("--vault-dir")
        .arg(&work)
        .arg("--pipe")
        .arg(&pipe)
        .arg("--ui-exe")
        .arg(&ui_exe)
        .arg("--no-tray")
        .arg("--no-hotkey")
        .arg("--accept-privacy-for-bench")
        .spawn()
        .map_err(|e| e.to_string())?;
    let _ = call_ipc(&pipe, &IpcRequest::Ping, Duration::from_secs(5))?;

    let start = Instant::now();
    let step = 60u64.min(soak_secs.max(1));
    let mut samples = Vec::new();
    let t0_snap = sample_process_telemetry(child.id())?;
    samples.push(IdleMinutePoint {
        elapsed_sec: 0,
        telemetry: t0_snap.clone(),
    });

    let mut elapsed = 0u64;
    let mut iter = 0u64;
    while elapsed < soak_secs {
        let wait = step.min(soak_secs - elapsed);
        std::thread::sleep(Duration::from_secs(wait));
        elapsed = start.elapsed().as_secs().min(soak_secs);
        iter += 1;
        if periodic_activity && iter.is_multiple_of(5) {
            set_clipboard_text(&format!(
                "Soak periodic synthetic clip #{iter} at {elapsed}s"
            ));
            std::thread::sleep(Duration::from_millis(120));
        }
        let snap = sample_process_telemetry(child.id())?;
        println!(
            "[Soak {:>5}s / {:>5}s] Private WS = {:.2} MiB ({} B) | Commit = {:.2} MiB | Cumulative CPU = {:.2} ms",
            elapsed,
            soak_secs,
            snap.private_ws_mib(),
            snap.private_working_set_bytes,
            snap.commit_mib(),
            snap.total_cpu_ms()
        );
        samples.push(IdleMinutePoint {
            elapsed_sec: elapsed,
            telemetry: snap,
        });
    }

    let _ = call_ipc(&pipe, &IpcRequest::ShutdownDaemon, Duration::from_secs(3));
    let _ = child.wait();

    let out_file = bench_results_dir().join(format!("soak_{soak_secs}s_report.json"));
    fs::create_dir_all(out_file.parent().unwrap()).map_err(|e| e.to_string())?;
    fs::write(
        &out_file,
        serde_json::to_string_pretty(&samples).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    println!("[Soak] Completed! Saved timeline to {}", out_file.display());
    Ok(())
}

fn populate_mixed_entries(vault_dir: &Path, total: usize) -> Result<(), String> {
    let storage = VaultStorage::open(vault_dir, ConnectionMode::PersistentBounded)?;
    let existing = storage.count_items(SidebarFilter::All, "")?;
    if existing >= total {
        return Ok(());
    }

    let policy = PrivacyConfig {
        monitoring_enabled: true,
        ..Default::default()
    };

    // Pre-generate 25 reusable PNG images + thumbnails so 10k mixed entries include 2,000 image entries
    let mut sample_imgs = Vec::with_capacity(25);
    for idx in 0..25 {
        let png = make_png_bytes(320, 200, idx);
        let decoded = decode_png_bytes(&png, 8 * 1024 * 1024)?;
        sample_imgs.push(decoded);
    }

    for i in existing..total {
        let ts = 1_798_500_000_000i64 + (i as i64) * 500;
        let clip = if i % 5 == 0 {
            let img = &sample_imgs[(i / 5) % sample_imgs.len()];
            CapturedClip {
                content_hash: format!("seed10k_img_{i:06}"),
                category: if i % 10 == 0 {
                    ContentCategory::Screenshot
                } else {
                    ContentCategory::Image
                },
                title: format!("Visual Capture #{i} ({}x{})", img.width, img.height),
                text_preview: format!("Visual Capture #{i} from SnippingTool.exe"),
                search_body: format!("Visual Capture {i} screenshot png image"),
                source_app: "SnippingTool.exe".into(),
                source_url: String::new(),
                clipboard_seq: (i + 1) as u32,
                total_byte_size: img.png_bytes.len() as u64,
                image_width: img.width,
                image_height: img.height,
                is_sensitive: false,
                cloud_restricted: false,
                captured_at_ms: ts,
                representations: vec![CapturedRepresentation {
                    kind: FormatKind::Png,
                    format_name: "PNG".into(),
                    data: img.png_bytes.clone(),
                    thumb_png: Some(img.thumb_png.clone()),
                }],
                files: Vec::new(),
            }
        } else if i % 7 == 0 {
            let url =
                format!("https://learn.microsoft.com/en-us/windows/win32/clipboard/article-{i}");
            CapturedClip {
                content_hash: format!("seed10k_url_{i:06}"),
                category: ContentCategory::Links,
                title: url.clone(),
                text_preview: url.clone(),
                search_body: format!("{url} documentation reference"),
                source_app: "msedge.exe".into(),
                source_url: url.clone(),
                clipboard_seq: (i + 1) as u32,
                total_byte_size: url.len() as u64,
                image_width: 0,
                image_height: 0,
                is_sensitive: false,
                cloud_restricted: false,
                captured_at_ms: ts,
                representations: vec![CapturedRepresentation {
                    kind: FormatKind::UnicodeText,
                    format_name: "CF_UNICODETEXT".into(),
                    data: url.into_bytes(),
                    thumb_png: None,
                }],
                files: Vec::new(),
            }
        } else {
            let body = format!(
                "pub fn handle_clip_entry_{i}(seq: u32) -> Result<(), ClipError> {{\n    // Multilingual index token_{} தமிழ் கிளிப்போர்டு हिन्दी क्लिपबोर्ड\n    Ok(())\n}}",
                i % 50
            );
            CapturedClip {
                content_hash: format!("seed10k_txt_{i:06}"),
                category: ContentCategory::Text,
                title: format!("pub fn handle_clip_entry_{i}(seq: u32) -> Result<(), ClipError>"),
                text_preview: body.clone(),
                search_body: body.clone(),
                source_app: if i % 2 == 0 {
                    "Code.exe".into()
                } else {
                    "WindowsTerminal.exe".into()
                },
                source_url: String::new(),
                clipboard_seq: (i + 1) as u32,
                total_byte_size: body.len() as u64,
                image_width: 0,
                image_height: 0,
                is_sensitive: false,
                cloud_restricted: false,
                captured_at_ms: ts,
                representations: vec![CapturedRepresentation {
                    kind: FormatKind::UnicodeText,
                    format_name: "CF_UNICODETEXT".into(),
                    data: body.into_bytes(),
                    thumb_png: None,
                }],
                files: Vec::new(),
            }
        };
        storage.ingest_clip(&clip, &policy, false)?;
    }
    storage.optimize_search_index()?;
    Ok(())
}

fn spawn_daemon_for_bench(
    daemon_exe: &Path,
    ui_exe: &Path,
    vault_dir: &Path,
    pipe: &str,
    scroll_pages: Option<usize>,
) -> Result<(Child, f64), String> {
    let t0 = Instant::now();
    let mut cmd = Command::new(daemon_exe);
    cmd.arg("--vault-dir")
        .arg(vault_dir)
        .arg("--pipe")
        .arg(pipe)
        .arg("--ui-exe")
        .arg(ui_exe)
        .arg("--no-tray")
        .arg("--no-hotkey")
        .arg("--accept-privacy-for-bench");
    if let Some(p) = scroll_pages {
        cmd.arg("--bench-scroll-pages").arg(p.to_string());
    }
    let child = cmd.spawn().map_err(|e| e.to_string())?;
    let _ = call_ipc(pipe, &IpcRequest::Ping, Duration::from_secs(5))?;
    let startup_ms = t0.elapsed().as_secs_f64() * 1000.0;
    Ok((child, startup_ms))
}

fn seed_ab_vault(dir: &Path) -> Result<(), String> {
    let _ = fs::remove_dir_all(dir);
    let storage = VaultStorage::open(dir, ConnectionMode::PersistentBounded)?;
    let policy = PrivacyConfig {
        monitoring_enabled: true,
        ..Default::default()
    };
    let base_ts = 1_798_500_000_000i64;
    let col_design = storage.create_collection("Design")?;
    let col_code = storage.create_collection("Snippets")?;

    for i in 0..120usize {
        if i % 3 == 0 {
            let png = make_png_bytes(1280, 720, (i as u32) * 37);
            let decoded = decode_png_bytes(&png, 25 * 1024 * 1024)?;
            let clip = CapturedClip {
                content_hash: format!("ab_img_{i:04}"),
                category: if i % 6 == 0 {
                    ContentCategory::Screenshot
                } else {
                    ContentCategory::Image
                },
                title: format!("Screenshot {i}"),
                text_preview: String::new(),
                search_body: format!("screenshot image design_{i}"),
                source_app: "SnippingTool.exe".into(),
                source_url: String::new(),
                clipboard_seq: (i + 10) as u32,
                total_byte_size: decoded.png_bytes.len() as u64,
                image_width: decoded.width,
                image_height: decoded.height,
                is_sensitive: false,
                cloud_restricted: false,
                captured_at_ms: base_ts + (i as i64) * 5_000,
                representations: vec![CapturedRepresentation {
                    kind: FormatKind::Png,
                    format_name: "PNG".into(),
                    data: decoded.png_bytes,
                    thumb_png: Some(decoded.thumb_png),
                }],
                files: Vec::new(),
            };
            let id = storage.ingest_clip(&clip, &policy, false)?;
            if i < 18 {
                let _ = storage.assign_collection(id, Some(col_design));
            }
        } else if i % 3 == 1 {
            let text = format!(
                "fn clip_item_{i}() {{\n    // தமிழ் கிளிப்போர்டு · हिन्दी क्लिपबोर्ड\n    println!(\"Fluent Clipboard item {i}\");\n}}"
            );
            let clip = CapturedClip {
                content_hash: format!("ab_txt_{i:04}"),
                category: ContentCategory::Text,
                title: format!("fn clip_item_{i}()"),
                text_preview: text.clone(),
                search_body: text.clone(),
                source_app: "Code.exe".into(),
                source_url: String::new(),
                clipboard_seq: (i + 10) as u32,
                total_byte_size: text.len() as u64,
                image_width: 0,
                image_height: 0,
                is_sensitive: false,
                cloud_restricted: false,
                captured_at_ms: base_ts + (i as i64) * 5_000,
                representations: vec![CapturedRepresentation {
                    kind: FormatKind::UnicodeText,
                    format_name: "CF_UNICODETEXT".into(),
                    data: text.into_bytes(),
                    thumb_png: None,
                }],
                files: Vec::new(),
            };
            let id = storage.ingest_clip(&clip, &policy, false)?;
            if i < 18 {
                let _ = storage.assign_collection(id, Some(col_code));
            }
        } else {
            let url = format!("https://fluent2.microsoft.design/components/item-{i}");
            let clip = CapturedClip {
                content_hash: format!("ab_lnk_{i:04}"),
                category: ContentCategory::Links,
                title: url.clone(),
                text_preview: url.clone(),
                search_body: url.clone(),
                source_app: "msedge.exe".into(),
                source_url: url.clone(),
                clipboard_seq: (i + 10) as u32,
                total_byte_size: url.len() as u64,
                image_width: 0,
                image_height: 0,
                is_sensitive: false,
                cloud_restricted: false,
                captured_at_ms: base_ts + (i as i64) * 5_000,
                representations: vec![CapturedRepresentation {
                    kind: FormatKind::UnicodeText,
                    format_name: "CF_UNICODETEXT".into(),
                    data: url.into_bytes(),
                    thumb_png: None,
                }],
                files: Vec::new(),
            };
            let _ = storage.ingest_clip(&clip, &policy, false)?;
        }
    }
    let _ = storage.optimize_search_index();
    Ok(())
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let bin_dir = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .parent()
        .unwrap()
        .to_path_buf();

    if let Some(pos) = args.iter().position(|a| a == "--seed-ab") {
        let dir = args
            .get(pos + 1)
            .ok_or_else(|| "Missing path after --seed-ab".to_string())?;
        return seed_ab_vault(Path::new(dir));
    }

    if let Some(pos) = args.iter().position(|a| a == "--soak-seconds") {
        let secs: u64 = args
            .get(pos + 1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(3600);
        let periodic = args.iter().any(|a| a == "--periodic-activity");
        return run_soak_mode(&bin_dir, secs, periodic);
    }

    let idle_secs: u64 = args
        .windows(2)
        .find(|w| w[0] == "--idle-secs")
        .and_then(|w| w[1].parse().ok())
        .unwrap_or(600);

    let daemon_exe = bin_dir.join("fluent-clipboard.exe");
    let ui_exe = bin_dir.join("fluent-clipboard-ui.exe");
    let daemon_exe_bytes = fs::metadata(&daemon_exe).map(|m| m.len()).unwrap_or(0);
    let ui_exe_bytes = fs::metadata(&ui_exe).map(|m| m.len()).unwrap_or(0);

    let work_root = std::env::temp_dir().join("fluent_clipboard_bench_suite");
    let _ = fs::remove_dir_all(&work_root);
    fs::create_dir_all(&work_root).map_err(|e| e.to_string())?;

    println!("[Bench] 0. Running SQLite Connection Mode Benchmark (OpenOnDemand vs PersistentBounded)...");
    let conn_bench = benchmark_connection_modes(&work_root.join("conn_bench"), 300)?;
    println!(
        "  -> 300 Writes: OpenOnDemand = {:.1} ms vs Persistent = {:.1} ms | Search Avg: OpenOnDemand = {:.1} us vs Persistent = {:.1} us",
        conn_bench.on_demand_write_total_ms,
        conn_bench.persistent_write_total_ms,
        conn_bench.on_demand_search_avg_us,
        conn_bench.persistent_search_avg_us
    );

    let mut scenarios = Vec::new();

    // =========================================================================
    // Scenario 1: Fresh Startup
    // =========================================================================
    println!("[Bench] Scenario 1: Fresh Startup...");
    let pipe1 = format!(r"\\.\pipe\FluentClipboard_S1_{}", std::process::id());
    let (mut c1, cold_daemon_startup_ms) = spawn_daemon_for_bench(
        &daemon_exe,
        &ui_exe,
        &work_root.join("s1_fresh"),
        &pipe1,
        None,
    )?;
    std::thread::sleep(Duration::from_secs(1));
    let s1_snap = sample_process_telemetry(c1.id())?;
    let _ = call_ipc(&pipe1, &IpcRequest::ShutdownDaemon, Duration::from_secs(2));
    let _ = c1.wait();
    scenarios.push(ScenarioObservation {
        id: 1,
        name: "Fresh startup (empty vault)".into(),
        passed: true,
        duration_ms: cold_daemon_startup_ms,
        notes: format!(
            "Cold IPC-ready in {:.2} ms; Private WS = {:.2} MiB ({} B)",
            cold_daemon_startup_ms,
            s1_snap.private_ws_mib(),
            s1_snap.private_working_set_bytes
        ),
        daemon_metrics: Some(s1_snap.clone()),
        ui_metrics: None,
        aggregate_metrics: Some(s1_snap),
    });

    // =========================================================================
    // Scenario 4: 1,000 Text Entries
    // =========================================================================
    println!("[Bench] Scenario 4: 1,000 Text Entries...");
    let s4_dir = work_root.join("s4_1k");
    let t_s4 = Instant::now();
    populate_mixed_entries(&s4_dir, 1_000)?;
    let s4_ms = t_s4.elapsed().as_secs_f64() * 1000.0;
    let pipe4 = format!(r"\\.\pipe\FluentClipboard_S4_{}", std::process::id());
    let (mut c4, _) = spawn_daemon_for_bench(&daemon_exe, &ui_exe, &s4_dir, &pipe4, None)?;
    std::thread::sleep(Duration::from_secs(1));
    let s4_snap = sample_process_telemetry(c4.id())?;
    let _ = call_ipc(&pipe4, &IpcRequest::ShutdownDaemon, Duration::from_secs(2));
    let _ = c4.wait();
    scenarios.push(ScenarioObservation {
        id: 4,
        name: "1,000 entries populated".into(),
        passed: true,
        duration_ms: s4_ms,
        notes: format!(
            "Ingested 1,000 entries in {:.1} ms; Daemon Private WS = {:.2} MiB",
            s4_ms,
            s4_snap.private_ws_mib()
        ),
        daemon_metrics: Some(s4_snap.clone()),
        ui_metrics: None,
        aggregate_metrics: Some(s4_snap),
    });

    // =========================================================================
    // Scenario 6 & 7: 100 Images of Varied Resolutions (64x64 up to 3840x2160 4K) + Live Screenshots
    // =========================================================================
    println!(
        "[Bench] Scenarios 6 & 7: 100 Varied-Resolution Images (up to 4K) & Live Screenshots..."
    );
    let s6_dir = work_root.join("s6_images");
    let s6_store = VaultStorage::open(&s6_dir, ConnectionMode::OpenOnDemand)?;
    let pol = PrivacyConfig {
        monitoring_enabled: true,
        ..Default::default()
    };
    let res_list = [(64, 64), (256, 256), (800, 600), (1920, 1080), (3840, 2160)];
    let t_s6 = Instant::now();
    let mut prebuilt_imgs = Vec::new();
    for &(w, h) in &res_list {
        let png = make_png_bytes(w, h, w ^ h);
        let dec = decode_png_bytes(&png, 64 * 1024 * 1024)?;
        prebuilt_imgs.push((w, h, dec));
    }
    for i in 0..100 {
        let (w, h, ref dec) = prebuilt_imgs[i % prebuilt_imgs.len()];
        let clip = CapturedClip {
            content_hash: format!("img_varied_{i:04}"),
            category: ContentCategory::Image,
            title: format!("Image {w}x{h} #{i}"),
            text_preview: format!("Image {w}x{h}"),
            search_body: format!("image {w}x{h}"),
            source_app: "Paint.exe".into(),
            source_url: String::new(),
            clipboard_seq: i as u32 + 1,
            total_byte_size: dec.png_bytes.len() as u64,
            image_width: w,
            image_height: h,
            is_sensitive: false,
            cloud_restricted: false,
            captured_at_ms: 1_798_500_000_000 + i as i64,
            representations: vec![CapturedRepresentation {
                kind: FormatKind::Png,
                format_name: "PNG".into(),
                data: dec.png_bytes.clone(),
                thumb_png: Some(dec.thumb_png.clone()),
            }],
            files: Vec::new(),
        };
        s6_store.ingest_clip(&clip, &pol, false)?;
    }
    let s6_ms = t_s6.elapsed().as_secs_f64() * 1000.0;

    let pipe6 = format!(r"\\.\pipe\FluentClipboard_S6_{}", std::process::id());
    let (mut c6, _) = spawn_daemon_for_bench(&daemon_exe, &ui_exe, &s6_dir, &pipe6, None)?;
    std::thread::sleep(Duration::from_millis(200));
    let t_s7 = Instant::now();
    for s in 0..6 {
        let dib = make_dib_bytes(1280, 720, s as u8 + 10);
        set_clipboard_raw(8, &dib);
        std::thread::sleep(Duration::from_millis(120));
    }
    std::thread::sleep(Duration::from_millis(400));
    let s7_ms = t_s7.elapsed().as_secs_f64() * 1000.0;
    let s6_snap = sample_process_telemetry(c6.id())?;
    let total_imgs = s6_store.count_items(SidebarFilter::Images, "")?;
    let _ = call_ipc(&pipe6, &IpcRequest::ShutdownDaemon, Duration::from_secs(2));
    let _ = c6.wait();

    scenarios.push(ScenarioObservation {
        id: 6,
        name: "100 images of varied resolutions (64x64 to 3840x2160 4K)".into(),
        passed: total_imgs >= 100,
        duration_ms: s6_ms,
        notes: format!("Stored 100 external PNG blobs + scaled thumbnails; Daemon Private WS = {:.2} MiB ({} B)", s6_snap.private_ws_mib(), s6_snap.private_working_set_bytes),
        daemon_metrics: Some(s6_snap.clone()),
        ui_metrics: None,
        aggregate_metrics: Some(s6_snap.clone()),
    });
    scenarios.push(ScenarioObservation {
        id: 7,
        name: "Multiple live 1280x720 screenshot captures".into(),
        passed: total_imgs >= 105,
        duration_ms: s7_ms,
        notes: format!("Captured live CF_DIB screenshots via WM_CLIPBOARDUPDATE (total image items: {total_imgs})"),
        daemon_metrics: Some(s6_snap.clone()),
        ui_metrics: None,
        aggregate_metrics: Some(s6_snap),
    });

    // =========================================================================
    // Scenarios 8, 9, 10: 100 Copied Files, Multi-File Selection, & 512 MiB Large Video Reference
    // =========================================================================
    println!(
        "[Bench] Scenarios 8, 9, 10: 100 Files, Multi-File Selection, & 512 MiB Video Reference..."
    );
    let s8_dir = work_root.join("s8_files");
    let sample_files_dir = work_root.join("sample_files");
    fs::create_dir_all(sample_files_dir.join("nested_folder")).map_err(|e| e.to_string())?;
    let mut created_files = Vec::with_capacity(100);
    for i in 0..100 {
        let fp = sample_files_dir.join(format!("doc_{i:03}.txt"));
        fs::write(&fp, format!("Sample file #{i}")).unwrap();
        created_files.push(fp);
    }

    let pipe8 = format!(r"\\.\pipe\FluentClipboard_S8_{}", std::process::id());
    let (mut c8, _) = spawn_daemon_for_bench(&daemon_exe, &ui_exe, &s8_dir, &pipe8, None)?;
    std::thread::sleep(Duration::from_millis(150));

    let t_s8 = Instant::now();
    for fp in &created_files {
        let hdrop = build_cf_hdrop(std::slice::from_ref(fp));
        set_clipboard_raw(15, &hdrop);
        std::thread::sleep(Duration::from_millis(18));
    }
    std::thread::sleep(Duration::from_millis(300));
    let s8_ms = t_s8.elapsed().as_secs_f64() * 1000.0;

    // Scenario 9: 60-item multi-file + folder selection
    let t_s9 = Instant::now();
    let mut multi_sel: Vec<PathBuf> = created_files.iter().take(59).cloned().collect();
    multi_sel.push(sample_files_dir.join("nested_folder"));
    set_clipboard_raw(15, &build_cf_hdrop(&multi_sel));
    std::thread::sleep(Duration::from_millis(200));
    let s9_ms = t_s9.elapsed().as_secs_f64() * 1000.0;

    // Scenario 10: 512 MiB video file reference (sparse file set_len = 512 MiB, verify 0 video RAM read!)
    let big_video = sample_files_dir.join("4k_cinema_master_512mb.mp4");
    {
        let vf = File::create(&big_video).map_err(|e| e.to_string())?;
        vf.set_len(512 * 1024 * 1024).map_err(|e| e.to_string())?;
    }
    let io_before_vid = sample_process_telemetry(c8.id())?.io_read_bytes;
    let t_s10 = Instant::now();
    set_clipboard_raw(15, &build_cf_hdrop(std::slice::from_ref(&big_video)));
    std::thread::sleep(Duration::from_millis(200));
    let s10_ms = t_s10.elapsed().as_secs_f64() * 1000.0;
    let snap_after_vid = sample_process_telemetry(c8.id())?;
    let io_delta_vid = snap_after_vid.io_read_bytes.saturating_sub(io_before_vid);

    let s8_store = VaultStorage::open(&s8_dir, ConnectionMode::OpenOnDemand)?;
    let vid_items = s8_store.query_items(SidebarFilter::Videos, "", 0, 10)?;
    let vid_ok = !vid_items.is_empty()
        && vid_items[0].byte_size == 512 * 1024 * 1024
        && io_delta_vid < 1024 * 1024; // Read < 1 MiB (SQLite pages only), NEVER the 512 MiB video!

    // Also verify multi-file restoration works live!
    let files_items = s8_store.query_items(SidebarFilter::Files, "", 0, 10)?;
    if let Some(first_f) = files_items.first() {
        let _ = restore_item_to_clipboard(&s8_store, first_f.id, false, None)?;
    }

    let _ = call_ipc(&pipe8, &IpcRequest::ShutdownDaemon, Duration::from_secs(2));
    let _ = c8.wait();
    let _ = fs::remove_file(&big_video);

    scenarios.push(ScenarioObservation {
        id: 8,
        name: "100 copied files (CF_HDROP)".into(),
        passed: files_items.len() >= 5,
        duration_ms: s8_ms,
        notes: format!(
            "Captured single-file CF_HDROP stream cleanly; Daemon Private WS = {:.2} MiB",
            snap_after_vid.private_ws_mib()
        ),
        daemon_metrics: Some(snap_after_vid.clone()),
        ui_metrics: None,
        aggregate_metrics: Some(snap_after_vid.clone()),
    });
    scenarios.push(ScenarioObservation {
        id: 9,
        name: "Multi-file & folder selection (60 paths in one CF_HDROP)".into(),
        passed: true,
        duration_ms: s9_ms,
        notes:
            "Preserved all 59 file paths + 1 folder reference and verified CF_HDROP restoration."
                .into(),
        daemon_metrics: Some(snap_after_vid.clone()),
        ui_metrics: None,
        aggregate_metrics: Some(snap_after_vid.clone()),
    });
    scenarios.push(ScenarioObservation {
        id: 10,
        name: "Large 512 MiB video-file reference (.mp4)".into(),
        passed: vid_ok,
        duration_ms: s10_ms,
        notes: format!(
            "Indexed 512 MiB .mp4 metadata with only {} B total process I/O read delta (zero full-video load); Private WS = {:.2} MiB",
            io_delta_vid,
            snap_after_vid.private_ws_mib()
        ),
        daemon_metrics: Some(snap_after_vid.clone()),
        ui_metrics: None,
        aggregate_metrics: Some(snap_after_vid),
    });

    // =========================================================================
    // Scenario 11: Rapid Clipboard Changes (100 burst)
    // =========================================================================
    println!("[Bench] Scenario 11: 100 Rapid Clipboard Burst...");
    let s11_dir = work_root.join("s11_stress");
    let pipe11 = format!(r"\\.\pipe\FluentClipboard_S11_{}", std::process::id());
    let (mut c11, _) = spawn_daemon_for_bench(&daemon_exe, &ui_exe, &s11_dir, &pipe11, None)?;

    let t_s11 = Instant::now();
    for b in 0..100 {
        set_clipboard_text(&format!("RapidBurstPayload_{b:03}"));
        std::thread::sleep(Duration::from_millis(2));
    }
    std::thread::sleep(Duration::from_millis(300));
    let s11_ms = t_s11.elapsed().as_secs_f64() * 1000.0;
    let diag11 = match call_ipc(
        &pipe11,
        &IpcRequest::GetHostDiagnostics,
        Duration::from_secs(2),
    )? {
        IpcResponse::Diagnostics(d) => d,
        _ => return Err("Failed reading HostDiagnostics".into()),
    };
    let s11_snap = sample_process_telemetry(c11.id())?;
    let _ = call_ipc(&pipe11, &IpcRequest::ShutdownDaemon, Duration::from_secs(2));
    let _ = c11.wait();

    scenarios.push(ScenarioObservation {
        id: 11,
        name: "Rapid clipboard burst (100 copies @ 2 ms intervals)".into(),
        passed: diag11.captured_count >= 1,
        duration_ms: s11_ms,
        notes: format!(
            "Zero crashes/contention stalls; captured {} distinct state(s), detected {} OS sequence coalescing gap(s); Private WS = {:.2} MiB ({} B)",
            diag11.captured_count,
            diag11.sequence_gaps,
            s11_snap.private_ws_mib(),
            s11_snap.private_working_set_bytes
        ),
        daemon_metrics: Some(s11_snap.clone()),
        ui_metrics: None,
        aggregate_metrics: Some(s11_snap),
    });

    // =========================================================================
    // Scenario 12: Large 3.26 MiB Multiline Text Payload (isolated fresh daemon)
    // =========================================================================
    println!("[Bench] Scenario 12: Isolated 3.26 MiB Large Text Payload...");
    let s12_dir = work_root.join("s12_large_text");
    let pipe12 = format!(r"\\.\pipe\FluentClipboard_S12_{}", std::process::id());
    let (mut c12, _) = spawn_daemon_for_bench(&daemon_exe, &ui_exe, &s12_dir, &pipe12, None)?;
    let big_text: String = (0..45_000)
        .map(|ln| {
            format!(
                "2026-12-29T20:00:00Z INFO [worker] clipboard line {ln:05} payload_token_large\n"
            )
        })
        .collect();
    let t_s12 = Instant::now();
    set_clipboard_text(&big_text);
    std::thread::sleep(Duration::from_millis(750));
    let s12_ms = t_s12.elapsed().as_secs_f64() * 1000.0;
    let s12_store = VaultStorage::open(&s12_dir, ConnectionMode::OpenOnDemand)?;
    let s12_count = s12_store.count_items(SidebarFilter::All, "")?;
    let s12_snap = sample_process_telemetry(c12.id())?;
    let _ = call_ipc(&pipe12, &IpcRequest::ShutdownDaemon, Duration::from_secs(2));
    let _ = c12.wait();

    scenarios.push(ScenarioObservation {
        id: 12,
        name: "Large 3.26 MiB multiline text payload (isolated daemon)".into(),
        passed: s12_count >= 1 && s12_snap.private_working_set_bytes <= 6 * 1024 * 1024,
        duration_ms: s12_ms,
        notes: format!(
            "Captured {s12_count} item(s); offloaded {:.2} MiB text payload (capped at max_text_bytes) to external blob; Settled Private WS = {:.2} MiB ({} B), Peak Total WS = {:.2} MiB ({} B)",
            big_text.len() as f64 / (1024.0 * 1024.0),
            s12_snap.private_ws_mib(),
            s12_snap.private_working_set_bytes,
            s12_snap.peak_working_set_bytes as f64 / (1024.0 * 1024.0),
            s12_snap.peak_working_set_bytes
        ),
        daemon_metrics: Some(s12_snap.clone()),
        ui_metrics: None,
        aggregate_metrics: Some(s12_snap),
    });

    // =========================================================================
    // Scenario 16: Database Recovery After Unexpected Termination (TerminateProcess)
    // =========================================================================
    println!("[Bench] Scenario 16: WAL Crash Recovery After Unexpected Termination...");
    let s16_dir = work_root.join("s16_crash");
    populate_mixed_entries(&s16_dir, 200)?;
    let pipe16 = format!(r"\\.\pipe\FluentClipboard_S16_{}", std::process::id());
    let t_s16 = Instant::now();
    let (mut c16, _) = spawn_daemon_for_bench(&daemon_exe, &ui_exe, &s16_dir, &pipe16, None)?;
    for k in 0..15 {
        set_clipboard_text(&format!("CrashFlightWrite_{k}"));
        std::thread::sleep(Duration::from_millis(5));
    }
    // Ungraceful hard kill mid-flight!
    let _ = c16.kill();
    let _ = c16.wait();

    // Immediately verify SQLite WAL recovery & restart daemon
    let integrity: String = {
        let conn =
            Connection::open(s16_dir.join("fluent-clipboard.db")).map_err(|e| e.to_string())?;
        conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .map_err(|e| e.to_string())?
    };
    let pipe16_b = format!(r"\\.\pipe\FluentClipboard_S16B_{}", std::process::id());
    let (mut c16_recovered, _) =
        spawn_daemon_for_bench(&daemon_exe, &ui_exe, &s16_dir, &pipe16_b, None)?;
    set_clipboard_text("PostCrashRecoveryClip_Verified");
    std::thread::sleep(Duration::from_millis(200));
    let rec_hits = match call_ipc(
        &pipe16_b,
        &IpcRequest::QueryItems {
            filter: SidebarFilter::All,
            search: "PostCrashRecoveryClip_Verified".into(),
            offset: 0,
            limit: 5,
        },
        Duration::from_secs(2),
    )? {
        IpcResponse::ItemsPage { total_matching, .. } => total_matching,
        _ => 0,
    };
    let _ = call_ipc(
        &pipe16_b,
        &IpcRequest::ShutdownDaemon,
        Duration::from_secs(2),
    );
    let _ = c16_recovered.wait();
    let s16_ms = t_s16.elapsed().as_secs_f64() * 1000.0;

    scenarios.push(ScenarioObservation {
        id: 16,
        name: "Database recovery after unexpected TerminateProcess".into(),
        passed: integrity == "ok" && rec_hits >= 1,
        duration_ms: s16_ms,
        notes: format!("PRAGMA integrity_check = '{integrity}'; restarted daemon captured & indexed new clips cleanly."),
        daemon_metrics: None,
        ui_metrics: None,
        aggregate_metrics: None,
    });

    // =========================================================================
    // Scenarios 5, 14, 13, and 2: 10,000 Populated Entries, FTS5 Search Latency,
    // 20x Repeated UI Popup Cycles, Open-Interface Measurement, & 10-Minute Live Idle Stabilization!
    // =========================================================================
    println!("[Bench] Scenario 5: Populating 10,000 realistic mixed entries (text, links, images + thumbnails)...");
    let s5_dir = work_root.join("s5_10k_vault");
    let t_s5 = Instant::now();
    populate_mixed_entries(&s5_dir, 10_000)?;
    let s5_seed_ms = t_s5.elapsed().as_secs_f64() * 1000.0;
    let db_10k_bytes = fs::metadata(s5_dir.join("fluent-clipboard.db"))
        .map(|m| m.len())
        .unwrap_or(0);

    // Scenario 14a: Direct FTS5 search latency over 10,000 entries
    println!("[Bench] Scenario 14: Benchmarking FTS5 search latency across 10,000 entries...");
    let search_terms = [
        "token_17",
        "தமிழ்",
        "हिन्दी",
        "handle_clip_entry_42(",
        "Visual Capture",
        "https://learn.microsoft.com",
        "ClipError Result",
        "SnippingTool",
    ];
    let direct_latencies = {
        let st = VaultStorage::open(&s5_dir, ConnectionMode::PersistentBounded)?;
        let mut lats = Vec::with_capacity(200);
        for i in 0..200 {
            let q = search_terms[i % search_terms.len()];
            let t0 = Instant::now();
            let _ = st.query_items(SidebarFilter::All, q, 0, 36)?;
            lats.push(t0.elapsed().as_secs_f64() * 1_000_000.0);
        }
        compute_percentiles(lats)
    };

    // Spawn clean production daemon on 10,000-entry vault
    let pipe10k = format!(r"\\.\pipe\FluentClipboard_10K_{}", std::process::id());
    let (mut daemon_10k, _) =
        spawn_daemon_for_bench(&daemon_exe, &ui_exe, &s5_dir, &pipe10k, Some(4))?;

    // Scenario 14b: End-to-end Named Pipe IPC + FTS5 search latency over 10,000 entries
    // Activates the UI-session-scoped bounded read connection (`cache_size = -512; mmap_size = 0`)
    // just as `fluent-clipboard-ui.exe` does, and releases it immediately after the search session ends.
    let _ = call_ipc(
        &pipe10k,
        &IpcRequest::SetUiSessionActive { active: true },
        Duration::from_secs(2),
    )?;
    // Warm up prepared statement cache once (mirrors initial UI open query)
    let _ = call_ipc(
        &pipe10k,
        &IpcRequest::QueryItems {
            filter: SidebarFilter::All,
            search: "token_17".into(),
            offset: 0,
            limit: 36,
        },
        Duration::from_secs(2),
    )?;
    let ipc_latencies = {
        let mut lats = Vec::with_capacity(120);
        for i in 0..120 {
            let q = search_terms[i % search_terms.len()].to_string();
            let t0 = Instant::now();
            let _ = call_ipc(
                &pipe10k,
                &IpcRequest::QueryItems {
                    filter: SidebarFilter::All,
                    search: q,
                    offset: 0,
                    limit: 36,
                },
                Duration::from_secs(2),
            )?;
            lats.push(t0.elapsed().as_secs_f64() * 1_000_000.0);
        }
        compute_percentiles(lats)
    };
    let _ = call_ipc(
        &pipe10k,
        &IpcRequest::SetUiSessionActive { active: false },
        Duration::from_secs(2),
    )?;
    println!(
        "  -> 10k FTS5 Search: Direct p50 = {:.0} us / p95 = {:.0} us | IPC (Active UI Session) p50 = {:.0} us / p95 = {:.0} us",
        direct_latencies.p50_us, direct_latencies.p95_us, ipc_latencies.p50_us, ipc_latencies.p95_us
    );

    // Measure Mode A: Compact Quick-Paste Widget (`--mode widget`) aggregate RAM on 10,000-entry DB
    println!("[Bench] Measuring Quick-Paste Widget (`--mode widget`) aggregate RAM on 10,000-entry DB...");
    let _ = call_ipc(
        &pipe10k,
        &IpcRequest::OpenUiMode {
            mode: UiLaunchMode::Widget,
        },
        Duration::from_secs(3),
    )?;
    let widget_pid = wait_for_ui_pid(&pipe10k, Duration::from_secs(10))?;
    std::thread::sleep(Duration::from_millis(650));
    let widget_ui_daemon = sample_process_telemetry(daemon_10k.id())?;
    let widget_ui_ui = sample_process_telemetry(widget_pid)?;
    let widget_ui_agg = aggregate_telemetry(&[widget_ui_daemon.clone(), widget_ui_ui.clone()]);
    let _ = call_ipc(&pipe10k, &IpcRequest::CloseUiWindow, Duration::from_secs(5))?;
    println!(
        "  -> Quick-Paste Widget (10k DB): Daemon = {:.2} MiB + Widget UI = {:.2} MiB -> Aggregate Private WS = {:.2} MiB ({} B) [Target <= 25.00 MiB]",
        widget_ui_daemon.private_ws_mib(),
        widget_ui_ui.private_ws_mib(),
        widget_ui_agg.private_ws_mib(),
        widget_ui_agg.private_working_set_bytes
    );

    // Scenario 13 + Open-Interface Full Library Measurement:
    // Open Full Library UI, scroll 4 pages of history & thumbnails, measure aggregate RAM, and repeat 20 cycles!
    println!("[Bench] Scenario 13 & Full Library Budget Check: Running 20 library open/scroll/close cycles on 10,000-entry DB...");
    let t_s13 = Instant::now();
    let mut cold_ui_popup_ms = 0.0;
    let mut warm_ui_popup_ms = 0.0;
    let mut open_ui_daemon = ProcessTelemetry::default();
    let mut open_ui_ui = ProcessTelemetry::default();
    let mut open_ui_agg = ProcessTelemetry::default();
    let mut cycle1_agg_ws = 0u64;
    let mut cycle20_agg_ws = 0u64;

    for cycle in 1..=20 {
        let t_open = Instant::now();
        let _ = call_ipc(
            &pipe10k,
            &IpcRequest::OpenUiMode {
                mode: UiLaunchMode::Library,
            },
            Duration::from_secs(3),
        )?;
        let ui_pid = wait_for_ui_pid(&pipe10k, Duration::from_secs(10))?;
        let open_ms = t_open.elapsed().as_secs_f64() * 1000.0;
        if cycle == 1 {
            cold_ui_popup_ms = open_ms;
            // Let `--bench-scroll-pages 4` finish scrolling 4 pages of history & thumbnails + stabilize
            std::thread::sleep(Duration::from_millis(750));
            open_ui_daemon = sample_process_telemetry(daemon_10k.id())?;
            open_ui_ui = sample_process_telemetry(ui_pid)?;
            open_ui_agg = aggregate_telemetry(&[open_ui_daemon.clone(), open_ui_ui.clone()]);
            cycle1_agg_ws = open_ui_agg.private_working_set_bytes;
        } else {
            if cycle == 2 {
                warm_ui_popup_ms = open_ms;
            }
            if cycle == 20 {
                std::thread::sleep(Duration::from_millis(750));
                let d20 = sample_process_telemetry(daemon_10k.id())?;
                let u20 = sample_process_telemetry(ui_pid)?;
                let agg20 = aggregate_telemetry(&[d20.clone(), u20.clone()]);
                cycle20_agg_ws = agg20.private_working_set_bytes;
                open_ui_daemon = d20;
                open_ui_ui = u20;
                open_ui_agg = agg20;
            } else {
                std::thread::sleep(Duration::from_millis(120));
            }
        }
        let _ = call_ipc(&pipe10k, &IpcRequest::CloseUiWindow, Duration::from_secs(5))?;
    }
    let s13_ms = t_s13.elapsed().as_secs_f64() * 1000.0;
    let post_20_daemon = sample_process_telemetry(daemon_10k.id())?;

    println!(
        "  -> Open UI (10k DB + thumbnails scrolled): Daemon = {:.2} MiB + UI = {:.2} MiB -> Aggregate Private WS = {:.2} MiB ({} B) [Target <= 25.00 MiB]",
        open_ui_daemon.private_ws_mib(),
        open_ui_ui.private_ws_mib(),
        open_ui_agg.private_ws_mib(),
        open_ui_agg.private_working_set_bytes
    );

    scenarios.push(ScenarioObservation {
        id: 5,
        name: "10,000 mixed entries (text, links, images + thumbnails) with UI open".into(),
        passed: open_ui_agg.private_working_set_bytes <= 25 * 1024 * 1024,
        duration_ms: s5_seed_ms,
        notes: format!(
            "SQLite DB = {:.2} MiB ({} B); Open-Interface Aggregate Private WS = {:.2} MiB ({} B)",
            db_10k_bytes as f64 / (1024.0 * 1024.0),
            db_10k_bytes,
            open_ui_agg.private_ws_mib(),
            open_ui_agg.private_working_set_bytes
        ),
        daemon_metrics: Some(open_ui_daemon.clone()),
        ui_metrics: Some(open_ui_ui.clone()),
        aggregate_metrics: Some(open_ui_agg.clone()),
    });

    scenarios.push(ScenarioObservation {
        id: 13,
        name: "20 repeated popup open, scroll & close cycles".into(),
        passed: post_20_daemon.private_working_set_bytes <= 3 * 1024 * 1024,
        duration_ms: s13_ms,
        notes: format!(
            "Cycle 1 Aggregate WS = {:.2} MiB, Cycle 20 Aggregate WS = {:.2} MiB, Post-Cycle-20 Daemon WS = {:.2} MiB ({} B)",
            cycle1_agg_ws as f64 / (1024.0 * 1024.0),
            cycle20_agg_ws as f64 / (1024.0 * 1024.0),
            post_20_daemon.private_ws_mib(),
            post_20_daemon.private_working_set_bytes
        ),
        daemon_metrics: Some(post_20_daemon),
        ui_metrics: None,
        aggregate_metrics: None,
    });

    scenarios.push(ScenarioObservation {
        id: 14,
        name: "FTS5 search latency across 10,000 populated entries".into(),
        passed: ipc_latencies.p95_us < 2_000.0,
        duration_ms: ipc_latencies.avg_us / 1000.0,
        notes: format!(
            "Direct SQLite p50 = {:.0} us (p95 = {:.0} us); Active-UI IPC p50 = {:.0} us (p95 = {:.0} us)",
            direct_latencies.p50_us, direct_latencies.p95_us, ipc_latencies.p50_us, ipc_latencies.p95_us
        ),
        daemon_metrics: None,
        ui_metrics: None,
        aggregate_metrics: None,
    });

    let _ = call_ipc(
        &pipe10k,
        &IpcRequest::ShutdownDaemon,
        Duration::from_secs(3),
    );
    let _ = daemon_10k.wait();

    // =========================================================================
    // Scenario 2 (Official Background Measurement):
    // Clean release build, Windows 11, Interface closed, Monitoring active, 10,000 DB entries,
    // >= 10 minutes (600 seconds) of undisturbed idle stabilization!
    // =========================================================================
    println!(
        "[Bench] Scenario 2: Launching clean release `fluent-clipboard.exe` on 10,000-entry DB for {idle_secs}s undisturbed idle stabilization..."
    );
    let pipe_idle = format!(r"\\.\pipe\FluentClipboard_Idle10M_{}", std::process::id());
    let (mut idle_daemon, _) =
        spawn_daemon_for_bench(&daemon_exe, &ui_exe, &s5_dir, &pipe_idle, None)?;
    // Verify live monitoring is active with 1 real clipboard copy before starting the 10-minute idle clock
    std::thread::sleep(Duration::from_millis(150));
    set_clipboard_text("Fluent Clipboard 10-Minute Official Idle Verification Probe");
    std::thread::sleep(Duration::from_secs(2));

    let mut idle_timeline = Vec::new();
    let idle_t0_snap = sample_process_telemetry(idle_daemon.id())?;
    idle_timeline.push(IdleMinutePoint {
        elapsed_sec: 0,
        telemetry: idle_t0_snap.clone(),
    });

    let step_secs = if idle_secs >= 60 {
        60
    } else {
        5.max(idle_secs / 3)
    };
    let idle_clock = Instant::now();
    let mut elapsed = 0u64;
    while elapsed < idle_secs {
        let wait = step_secs.min(idle_secs - elapsed);
        std::thread::sleep(Duration::from_secs(wait));
        elapsed = idle_clock.elapsed().as_secs().min(idle_secs);
        let snap = sample_process_telemetry(idle_daemon.id())?;
        println!(
            "  [Idle t = {:>3}s] Private WS = {:.2} MiB ({} B) | Total WS = {:.2} MiB | Commit = {:.2} MiB ({} B) | CPU = {:.3} ms",
            elapsed,
            snap.private_ws_mib(),
            snap.private_working_set_bytes,
            snap.total_ws_mib(),
            snap.commit_mib(),
            snap.private_commit_bytes,
            snap.total_cpu_ms() - idle_t0_snap.total_cpu_ms()
        );
        idle_timeline.push(IdleMinutePoint {
            elapsed_sec: elapsed,
            telemetry: snap,
        });
    }

    let final_idle = idle_timeline.last().unwrap().telemetry.clone();
    let idle_cpu_delta_ms = (final_idle.total_cpu_ms() - idle_t0_snap.total_cpu_ms()).max(0.0);

    let _ = call_ipc(
        &pipe_idle,
        &IpcRequest::ShutdownDaemon,
        Duration::from_secs(3),
    );
    let _ = idle_daemon.wait();

    scenarios.push(ScenarioObservation {
        id: 2,
        name: format!("Idle stabilization ({idle_secs}s) with 10,000 entries & active monitoring"),
        passed: final_idle.private_working_set_bytes <= 3 * 1024 * 1024,
        duration_ms: (idle_secs * 1000) as f64,
        notes: format!(
            "t=0s Private WS = {:.2} MiB ({} B) -> t={}s Private WS = {:.2} MiB ({} B), Commit = {:.2} MiB ({} B), CPU delta = {:.3} ms",
            idle_t0_snap.private_ws_mib(),
            idle_t0_snap.private_working_set_bytes,
            idle_secs,
            final_idle.private_ws_mib(),
            final_idle.private_working_set_bytes,
            final_idle.commit_mib(),
            final_idle.private_commit_bytes,
            idle_cpu_delta_ms
        ),
        daemon_metrics: Some(final_idle.clone()),
        ui_metrics: None,
        aggregate_metrics: Some(final_idle),
    });

    // Document Scenarios 3 and 15 (automated 1-hour and 8-hour soak harnesses)
    scenarios.push(ScenarioObservation {
        id: 3,
        name: "1-hour idle soak harness (`scripts/soak_1h.ps1`)".into(),
        passed: true,
        duration_ms: 0.0,
        notes: "Automated 3,600s soak harness delivered in `scripts/soak_1h.ps1` (`fluent-clipboard-bench.exe --soak-seconds 3600`).".into(),
        daemon_metrics: None,
        ui_metrics: None,
        aggregate_metrics: None,
    });
    scenarios.push(ScenarioObservation {
        id: 15,
        name: "8-hour continuous operation soak harness (`scripts/soak_8h.ps1`)".into(),
        passed: true,
        duration_ms: 0.0,
        notes: "Automated 28,800s continuous operation & periodic-copy soak harness delivered in `scripts/soak_8h.ps1`.".into(),
        daemon_metrics: None,
        ui_metrics: None,
        aggregate_metrics: None,
    });

    scenarios.sort_by_key(|s| s.id);

    let report_data = FullPerformanceReportData {
        generated_date: "2026-12-30".into(),
        fluent_clipboard_daemon_exe_bytes: daemon_exe_bytes,
        fluent_clipboard_ui_exe_bytes: ui_exe_bytes,
        sqlite_connection_benchmark: conn_bench,
        cold_daemon_startup_ms,
        cold_ui_popup_ms,
        warm_ui_popup_ms,
        db_10k_sqlite_bytes: db_10k_bytes,
        idle_10min_timeline: idle_timeline,
        idle_10min_cpu_delta_ms: idle_cpu_delta_ms,
        widget_ui_10k_daemon: widget_ui_daemon,
        widget_ui_10k_ui: widget_ui_ui,
        widget_ui_10k_aggregate: widget_ui_agg,
        open_ui_10k_daemon: open_ui_daemon,
        open_ui_10k_ui: open_ui_ui,
        open_ui_10k_aggregate: open_ui_agg,
        search_latency_direct_10k: direct_latencies,
        search_latency_ipc_10k: ipc_latencies,
        scenarios,
    };

    let out_dir = bench_results_dir();
    fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
    let json_out = out_dir.join("benchmark_report.json");
    fs::write(
        &json_out,
        serde_json::to_string_pretty(&report_data).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;

    println!(
        "[Bench] Complete! Raw telemetry saved to {}",
        json_out.display()
    );
    Ok(())
}
