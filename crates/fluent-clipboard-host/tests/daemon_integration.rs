//! Live Windows integration tests for `fluent-clipboard.exe` background host daemon:
//! 1. Verifies real `WM_CLIPBOARDUPDATE` event capture, SQLite FTS5 indexing, and Pause toggle
//!    while strictly preserving the user's live clipboard and tagging test payloads OS-excluded so
//!    any running user Fluent Clipboard instance or Windows Win+V ignores them.
//! 2. Verifies every Settings control (`Open shortcut`, `Compact widget on shortcut`,
//!    `Close after pasting`, `Start with Windows`, `Ignore password managers`,
//!    `Encrypt saved history`, `Language`, Collections CRUD, and `Pause`) takes effect live
//!    and persists cleanly across a full daemon restart using an isolated temp vault.

use fluent_clipboard_core::clipboard_win32::{LiveClipboardPreserveGuard, CF_UNICODETEXT_ID};
use fluent_clipboard_core::storage::SidebarFilter;
use fluent_clipboard_ipc::{call_ipc, IpcRequest, IpcResponse, ThemeMode, WidgetPosition};
use std::process::Command;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE,
};

struct RunKeyPreserveGuard {
    had_value: bool,
    original_bytes: Vec<u8>,
}

impl RunKeyPreserveGuard {
    fn snapshot() -> Self {
        let mut had_value = false;
        let mut original_bytes = Vec::new();
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
                Some(0),
                KEY_QUERY_VALUE,
                &mut hkey,
            ) == ERROR_SUCCESS
            {
                let mut typ = REG_VALUE_TYPE(0);
                let mut len = 0u32;
                if RegQueryValueExW(
                    hkey,
                    w!("FluentClipboard"),
                    None,
                    Some(&mut typ),
                    None,
                    Some(&mut len),
                ) == ERROR_SUCCESS
                    && len > 0
                {
                    let mut buf = vec![0u8; len as usize];
                    if RegQueryValueExW(
                        hkey,
                        w!("FluentClipboard"),
                        None,
                        Some(&mut typ),
                        Some(buf.as_mut_ptr()),
                        Some(&mut len),
                    ) == ERROR_SUCCESS
                    {
                        had_value = true;
                        buf.truncate(len as usize);
                        original_bytes = buf;
                    }
                }
                let _ = RegCloseKey(hkey);
            }
        }
        Self {
            had_value,
            original_bytes,
        }
    }
}

impl Drop for RunKeyPreserveGuard {
    fn drop(&mut self) {
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
                Some(0),
                KEY_SET_VALUE,
                &mut hkey,
            ) == ERROR_SUCCESS
            {
                if self.had_value {
                    let _ = RegSetValueExW(
                        hkey,
                        PCWSTR(w!("FluentClipboard").as_ptr()),
                        Some(0),
                        REG_SZ,
                        Some(&self.original_bytes),
                    );
                } else {
                    let _ = RegDeleteValueW(hkey, w!("FluentClipboard"));
                }
                let _ = RegCloseKey(hkey);
            }
        }
    }
}

fn utf16_bytes(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain(std::iter::once(0u16))
        .flat_map(|u| u.to_le_bytes())
        .collect()
}

#[test]
fn host_daemon_captures_live_clipboard_events_and_serves_fts5_ipc() {
    let preserve = LiveClipboardPreserveGuard::snapshot();
    let exe = env!("CARGO_BIN_EXE_fluent-clipboard");
    let vault_dir = std::env::temp_dir().join("fluent_clipboard_test_host_daemon_e2e");
    let _ = std::fs::remove_dir_all(&vault_dir);
    let pipe = format!(r"\\.\pipe\FluentClipboard_HostE2E_{}", std::process::id());

    let mut child = Command::new(exe)
        .arg("--vault-dir")
        .arg(&vault_dir)
        .arg("--pipe")
        .arg(&pipe)
        .arg("--no-tray")
        .arg("--no-hotkey")
        .arg("--test-allow-os-excluded")
        .spawn()
        .expect("spawn fluent-clipboard daemon");

    let pong = call_ipc(&pipe, &IpcRequest::Ping, Duration::from_secs(5)).expect("IPC Ping");
    assert!(matches!(pong, IpcResponse::Pong));

    let boot = call_ipc(
        &pipe,
        &IpcRequest::GetBootstrapState,
        Duration::from_secs(2),
    )
    .expect("GetBootstrapState on fresh vault");
    match boot {
        IpcResponse::Bootstrap(b) => {
            if !b.monitoring_enabled || b.paused {
                let _ = call_ipc(&pipe, &IpcRequest::ShutdownDaemon, Duration::from_secs(2));
                let _ = child.wait();
                let _ = std::fs::remove_dir_all(&vault_dir);
                panic!(
                    "Fresh launch must enable monitoring by default without a consent prompt (monitoring_enabled={}, paused={})",
                    b.monitoring_enabled, b.paused
                );
            }
        }
        other => {
            let _ = call_ipc(&pipe, &IpcRequest::ShutdownDaemon, Duration::from_secs(2));
            let _ = child.wait();
            panic!("Expected Bootstrap, got {other:?}");
        }
    }

    std::thread::sleep(Duration::from_millis(120));

    let unique_token = format!("FluentClipboardLiveEvent_{}_தமிழ்", std::process::id());
    let wide = utf16_bytes(&unique_token);
    preserve.write_excluded_test_formats(&[(CF_UNICODETEXT_ID, &wide)]);

    let start = Instant::now();
    let mut found = false;
    while start.elapsed() < Duration::from_secs(5) {
        if let Ok(IpcResponse::ItemsPage {
            total_matching,
            items,
        }) = call_ipc(
            &pipe,
            &IpcRequest::QueryItems {
                filter: SidebarFilter::All,
                search: unique_token.clone(),
                offset: 0,
                limit: 10,
            },
            Duration::from_secs(2),
        ) {
            if total_matching >= 1
                && items
                    .iter()
                    .any(|i| i.title.contains("FluentClipboardLiveEvent_"))
            {
                found = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(
        found,
        "Daemon must capture live WM_CLIPBOARDUPDATE and serve via FTS5 IPC"
    );

    // Verify Pause Monitoring blocks subsequent captures
    let _ = call_ipc(
        &pipe,
        &IpcRequest::SetPaused { paused: true },
        Duration::from_secs(2),
    )
    .unwrap();
    let paused_bytes = utf16_bytes("ShouldNotBeCapturedWhilePaused_999");
    preserve.write_excluded_test_formats(&[(CF_UNICODETEXT_ID, &paused_bytes)]);
    std::thread::sleep(Duration::from_millis(200));
    if let Ok(IpcResponse::ItemsPage { total_matching, .. }) = call_ipc(
        &pipe,
        &IpcRequest::QueryItems {
            filter: SidebarFilter::All,
            search: "ShouldNotBeCapturedWhilePaused_999".into(),
            offset: 0,
            limit: 10,
        },
        Duration::from_secs(2),
    ) {
        assert_eq!(
            total_matching, 0,
            "Paused daemon must not capture clipboard items"
        );
    }

    // Verify resuming Pause allows capture again
    let _ = call_ipc(
        &pipe,
        &IpcRequest::SetPaused { paused: false },
        Duration::from_secs(2),
    )
    .unwrap();
    let resumed_token = format!("FluentClipboardResumed_{}", std::process::id());
    let resumed_bytes = utf16_bytes(&resumed_token);
    preserve.write_excluded_test_formats(&[(CF_UNICODETEXT_ID, &resumed_bytes)]);
    let resume_start = Instant::now();
    let mut found_resumed = false;
    while resume_start.elapsed() < Duration::from_secs(4) {
        if let Ok(IpcResponse::ItemsPage { total_matching, .. }) = call_ipc(
            &pipe,
            &IpcRequest::QueryItems {
                filter: SidebarFilter::All,
                search: resumed_token.clone(),
                offset: 0,
                limit: 10,
            },
            Duration::from_secs(2),
        ) {
            if total_matching >= 1 {
                found_resumed = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(
        found_resumed,
        "Unpaused daemon must resume capturing clipboard items immediately"
    );

    let _ = call_ipc(&pipe, &IpcRequest::ShutdownDaemon, Duration::from_secs(2));
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&vault_dir);
}

#[test]
fn settings_collections_and_pause_persist_across_daemon_restart() {
    let _run_guard = RunKeyPreserveGuard::snapshot();
    let exe = env!("CARGO_BIN_EXE_fluent-clipboard");
    let vault_dir = std::env::temp_dir().join("fluent_clipboard_test_settings_persist");
    let _ = std::fs::remove_dir_all(&vault_dir);
    let pipe = format!(
        r"\\.\pipe\FluentClipboard_SettingsE2E_{}",
        std::process::id()
    );

    let spawn_daemon = || {
        Command::new(exe)
            .arg("--vault-dir")
            .arg(&vault_dir)
            .arg("--pipe")
            .arg(&pipe)
            .arg("--no-tray")
            .arg("--no-hotkey")
            .arg("--accept-privacy-for-bench")
            .spawn()
            .expect("spawn fluent-clipboard daemon")
    };

    // Session 1: mutate every Settings control, Collections CRUD, and Pause
    let mut child1 = spawn_daemon();
    assert!(matches!(
        call_ipc(&pipe, &IpcRequest::Ping, Duration::from_secs(5)),
        Ok(IpcResponse::Pong)
    ));

    // Reject protected shortcut
    assert!(matches!(
        call_ipc(
            &pipe,
            &IpcRequest::UpdateShortcut {
                shortcut_spec: "Ctrl + C".into()
            },
            Duration::from_secs(2)
        ),
        Ok(IpcResponse::Error(_))
    ));
    // Accept valid shortcut
    assert!(matches!(
        call_ipc(
            &pipe,
            &IpcRequest::UpdateShortcut {
                shortcut_spec: "Ctrl + Alt + V".into()
            },
            Duration::from_secs(2)
        ),
        Ok(IpcResponse::Ok)
    ));

    // Display, Behavior, Retention & Widget Last Position prefs
    assert!(matches!(
        call_ipc(
            &pipe,
            &IpcRequest::UpdateDisplayPrefs {
                hide_timestamps: true,
                show_monitoring_status: true,
            },
            Duration::from_secs(2)
        ),
        Ok(IpcResponse::Ok)
    ));
    assert!(matches!(
        call_ipc(
            &pipe,
            &IpcRequest::UpdateBehaviorPrefs {
                widget_position: WidgetPosition::Last,
                close_after_pasting: false,
                paste_plain_text_default: true,
            },
            Duration::from_secs(2)
        ),
        Ok(IpcResponse::Ok)
    ));
    assert!(matches!(
        call_ipc(
            &pipe,
            &IpcRequest::SaveWidgetLastPos { x: 420, y: 180 },
            Duration::from_secs(2)
        ),
        Ok(IpcResponse::Ok)
    ));
    assert!(matches!(
        call_ipc(
            &pipe,
            &IpcRequest::UpdateRetentionPrefs {
                max_unpinned_items: 2000,
                auto_expire_days: Some(30),
            },
            Duration::from_secs(2)
        ),
        Ok(IpcResponse::Count(_))
    ));

    // Start with Windows toggle (restored cleanly by RunKeyPreserveGuard on drop)
    assert!(matches!(
        call_ipc(
            &pipe,
            &IpcRequest::SetStartWithWindows { enabled: true },
            Duration::from_secs(2)
        ),
        Ok(IpcResponse::Ok)
    ));

    // Atomic privacy toggles (ignore password managers + DPAPI encryption)
    assert!(matches!(
        call_ipc(
            &pipe,
            &IpcRequest::UpdatePrivacyToggles {
                ignore_password_managers: false,
                encrypt_blobs_dpapi: true,
            },
            Duration::from_secs(2)
        ),
        Ok(IpcResponse::Ok)
    ));

    // Language + ThemeMode + Layout + Pause
    assert!(matches!(
        call_ipc(
            &pipe,
            &IpcRequest::UpdateLanguage {
                language: "en".into()
            },
            Duration::from_secs(2)
        ),
        Ok(IpcResponse::Ok)
    ));
    assert!(matches!(
        call_ipc(
            &pipe,
            &IpcRequest::UpdateThemeMode {
                theme_mode: ThemeMode::Light
            },
            Duration::from_secs(2)
        ),
        Ok(IpcResponse::Ok)
    ));
    assert!(matches!(
        call_ipc(
            &pipe,
            &IpcRequest::UpdateUiLayoutPrefs {
                sidebar_expanded: false,
                inspector_visible: false,
                grid_mode: false,
            },
            Duration::from_secs(2)
        ),
        Ok(IpcResponse::Ok)
    ));
    assert!(matches!(
        call_ipc(
            &pipe,
            &IpcRequest::SetPaused { paused: true },
            Duration::from_secs(2)
        ),
        Ok(IpcResponse::Ok)
    ));

    // Collections CRUD: create 2, rename 1, delete 1
    let col_a = match call_ipc(
        &pipe,
        &IpcRequest::CreateCollection {
            name: "Design".into(),
        },
        Duration::from_secs(2),
    ) {
        Ok(IpcResponse::CollectionCreated { collection_id }) => collection_id,
        other => panic!("Expected CollectionCreated, got {other:?}"),
    };
    let col_b = match call_ipc(
        &pipe,
        &IpcRequest::CreateCollection {
            name: "Temp".into(),
        },
        Duration::from_secs(2),
    ) {
        Ok(IpcResponse::CollectionCreated { collection_id }) => collection_id,
        other => panic!("Expected CollectionCreated, got {other:?}"),
    };
    // Renaming a collection to an existing collection's name must return a clean error
    assert!(matches!(
        call_ipc(
            &pipe,
            &IpcRequest::RenameCollection {
                collection_id: col_a,
                name: "Temp".into()
            },
            Duration::from_secs(2)
        ),
        Ok(IpcResponse::Error(_))
    ));
    assert!(matches!(
        call_ipc(
            &pipe,
            &IpcRequest::RenameCollection {
                collection_id: col_a,
                name: "Work Notes".into()
            },
            Duration::from_secs(2)
        ),
        Ok(IpcResponse::Ok)
    ));
    assert!(matches!(
        call_ipc(
            &pipe,
            &IpcRequest::DeleteCollection {
                collection_id: col_b
            },
            Duration::from_secs(2)
        ),
        Ok(IpcResponse::Ok)
    ));

    let _ = call_ipc(&pipe, &IpcRequest::ShutdownDaemon, Duration::from_secs(2));
    let _ = child1.wait();

    // Session 2: restart daemon against the same vault and confirm 100% persistence
    let mut child2 = spawn_daemon();
    assert!(matches!(
        call_ipc(&pipe, &IpcRequest::Ping, Duration::from_secs(5)),
        Ok(IpcResponse::Pong)
    ));

    let boot2 = match call_ipc(
        &pipe,
        &IpcRequest::GetBootstrapState,
        Duration::from_secs(2),
    ) {
        Ok(IpcResponse::Bootstrap(b)) => *b,
        other => panic!("Expected Bootstrap after restart, got {other:?}"),
    };
    assert_eq!(boot2.shortcut_spec, "Ctrl + Alt + V");
    assert!(boot2.hide_timestamps);
    assert!(boot2.show_monitoring_status);
    assert!(!boot2.close_after_pasting);
    assert!(boot2.paste_plain_text_default);
    assert_eq!(boot2.widget_position, WidgetPosition::Last);
    assert_eq!(boot2.widget_last_x, Some(420));
    assert_eq!(boot2.widget_last_y, Some(180));
    assert_eq!(boot2.retention.max_unpinned_items, 2000);
    assert_eq!(boot2.retention.auto_expire_days, Some(30));
    assert!(boot2.start_with_windows);
    assert!(!boot2.privacy.respect_os_exclude_signals);
    assert!(boot2.privacy.encrypt_blobs_dpapi);
    assert_eq!(boot2.language, "en");
    assert_eq!(boot2.theme_mode, ThemeMode::Light);
    assert!(!boot2.dark_theme);
    assert!(!boot2.sidebar_expanded);
    assert!(!boot2.inspector_visible);
    assert!(!boot2.grid_mode);
    assert!(boot2.paused);
    assert_eq!(boot2.collections.len(), 1);
    assert_eq!(boot2.collections[0].name, "Work Notes");
    assert!(!boot2.collections[0].color.is_empty());

    let _ = call_ipc(&pipe, &IpcRequest::ShutdownDaemon, Duration::from_secs(2));
    let _ = child2.wait();
    let _ = std::fs::remove_dir_all(&vault_dir);
}
