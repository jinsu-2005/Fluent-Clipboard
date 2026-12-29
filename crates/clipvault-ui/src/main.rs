#![windows_subsystem = "windows"]
//! On-demand ClipVault Slint UI executable (`clipvault-ui.exe`).
//! Communicates with `clipvault.exe` over local Named Pipe IPC and exits cleanly on Escape/dismiss so 100% of UI memory returns to the OS.

use clipvault_core::model::ContentCategory;
use clipvault_core::storage::{HistoryItemSummary, SidebarFilter};
use clipvault_ipc::{call_ipc, default_pipe_name, IpcRequest, IpcResponse};
use clipvault_ui::{
    category_badge, decode_image_file, format_bytes_human, BoundedThumbnailCache, MainWindow,
    UiCollectionItem, UiFileRow, UiGridPair, UiHistoryItem, MAX_CACHED_THUMBNAILS, PAGE_SIZE,
};
use slint::{ComponentHandle, Image, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

struct UiController {
    pipe: String,
    active_filter: SidebarFilter,
    search: String,
    page_offset: usize,
    total_matching: usize,
    current_items: Vec<HistoryItemSummary>,
    selected_id: i64,
    thumbs: BoundedThumbnailCache,
}

fn parse_args() -> (String, Option<usize>) {
    let mut pipe = default_pipe_name();
    let mut auto_scroll_bench_steps: Option<usize> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--pipe" {
            if let Some(v) = args.next() {
                pipe = v;
            }
        } else if a == "--bench-scroll-pages" {
            if let Some(v) = args.next() {
                auto_scroll_bench_steps = v.parse().ok();
            }
        }
    }
    (pipe, auto_scroll_bench_steps)
}

fn filter_from_key(key: &str, col_id: i32) -> SidebarFilter {
    match key {
        "text" => SidebarFilter::Text,
        "images" => SidebarFilter::Images,
        "screenshots" => SidebarFilter::Screenshots,
        "files" => SidebarFilter::Files,
        "videos" => SidebarFilter::Videos,
        "links" => SidebarFilter::Links,
        "favorites" => SidebarFilter::Favorites,
        "pinned" => SidebarFilter::Pinned,
        "collection" if col_id >= 0 => SidebarFilter::Collection(col_id as i64),
        _ => SidebarFilter::All,
    }
}

fn refresh_bootstrap(win: &MainWindow, pipe: &str) {
    if let Ok(IpcResponse::Bootstrap(b)) =
        call_ipc(pipe, &IpcRequest::GetBootstrapState, Duration::from_secs(2))
    {
        win.set_monitoring_enabled(b.monitoring_enabled);
        win.set_paused(b.paused);
        win.set_dark_theme(b.dark_theme);
        win.set_shortcut_label(SharedString::from(b.shortcut_spec.as_str()));
        win.set_shortcut_conflict_warning(SharedString::from(
            b.shortcut_conflict.as_deref().unwrap_or(""),
        ));
        win.set_vault_path_label(SharedString::from(b.vault_dir.as_str()));
        win.set_show_consent_modal(!b.monitoring_enabled);

        win.set_set_respect_os_signals(b.privacy.respect_os_exclude_signals);
        win.set_set_strict_cloud_signal(b.privacy.strict_cloud_signal_exclusion);
        win.set_set_encrypt_dpapi(b.privacy.encrypt_blobs_dpapi);
        win.set_set_excluded_apps_csv(SharedString::from(b.privacy.excluded_apps.join(", ")));
        win.set_set_shortcut_input(SharedString::from(b.shortcut_spec.as_str()));

        let cols: Vec<UiCollectionItem> = b
            .collections
            .iter()
            .map(|c| UiCollectionItem {
                id: c.id as i32,
                name: SharedString::from(c.name.as_str()),
                count: c.item_count as i32,
            })
            .collect();
        win.set_collections(ModelRc::from(Rc::new(VecModel::from(cols))));
    }
}

fn refresh_items_and_inspector(win: &MainWindow, ctrl: &mut UiController) {
    let resp = call_ipc(
        &ctrl.pipe,
        &IpcRequest::QueryItems {
            filter: ctrl.active_filter,
            search: ctrl.search.clone(),
            offset: ctrl.page_offset,
            limit: PAGE_SIZE,
        },
        Duration::from_secs(2),
    );

    let (total_matching, items) = match resp {
        Ok(IpcResponse::ItemsPage {
            total_matching,
            items,
        }) => (total_matching, items),
        _ => (0, Vec::new()),
    };

    ctrl.total_matching = total_matching;
    ctrl.current_items = items;

    if !ctrl.current_items.iter().any(|i| i.id == ctrl.selected_id) {
        ctrl.selected_id = ctrl.current_items.first().map(|i| i.id).unwrap_or(-1);
    }
    win.set_selected_item_id(ctrl.selected_id as i32);

    let start_n = if total_matching == 0 {
        0
    } else {
        ctrl.page_offset + 1
    };
    let end_n = (ctrl.page_offset + ctrl.current_items.len()).min(total_matching);
    win.set_page_summary(SharedString::from(format!(
        "Showing {start_n}–{end_n} of {total_matching} items"
    )));
    win.set_can_prev_page(ctrl.page_offset > 0);
    win.set_can_next_page(ctrl.page_offset + ctrl.current_items.len() < total_matching);

    let mut ui_items = Vec::with_capacity(ctrl.current_items.len());
    let mut prev_group = String::new();

    for item in &ctrl.current_items {
        let show_date_header = item.date_group != prev_group;
        if show_date_header {
            prev_group = item.date_group.clone();
        }
        let thumb_img = item
            .thumb_path
            .as_deref()
            .and_then(|p| ctrl.thumbs.get_or_load_disk(p));
        let has_thumb = thumb_img.is_some();

        let source = if item.source_app.is_empty() {
            "Clipboard"
        } else {
            item.source_app.as_str()
        };
        let dims = if item.image_width > 0 && item.image_height > 0 {
            format!(" • {}x{}", item.image_width, item.image_height)
        } else if item.file_count > 0 {
            format!(" • {} item(s)", item.file_count)
        } else {
            String::new()
        };
        let subtitle = format!(
            "{} • {}{} • {}x",
            source,
            format_bytes_human(item.byte_size),
            dims,
            item.copy_count
        );

        ui_items.push(UiHistoryItem {
            id: item.id as i32,
            category: SharedString::from(item.category.as_str()),
            category_badge: SharedString::from(category_badge(item.category)),
            title: SharedString::from(item.title.as_str()),
            subtitle: SharedString::from(subtitle),
            date_group: SharedString::from(item.date_group.as_str()),
            show_date_header,
            is_pinned: item.is_pinned,
            is_favorite: item.is_favorite,
            is_sensitive: item.is_sensitive,
            has_snapshot: item.has_snapshot,
            has_thumb,
            thumb: thumb_img.unwrap_or_default(),
        });
    }

    let mut pairs = Vec::with_capacity(ui_items.len().div_ceil(2));
    for chunk in ui_items.chunks(2) {
        let left = chunk[0].clone();
        let (has_right, right) = if chunk.len() > 1 {
            (true, chunk[1].clone())
        } else {
            (
                false,
                UiHistoryItem {
                    id: -1,
                    category: SharedString::default(),
                    category_badge: SharedString::default(),
                    title: SharedString::default(),
                    subtitle: SharedString::default(),
                    date_group: SharedString::default(),
                    show_date_header: false,
                    is_pinned: false,
                    is_favorite: false,
                    is_sensitive: false,
                    has_snapshot: false,
                    has_thumb: false,
                    thumb: Image::default(),
                },
            )
        };
        pairs.push(UiGridPair {
            left,
            has_right,
            right,
        });
    }

    win.set_history_items(ModelRc::from(Rc::new(VecModel::from(ui_items))));
    win.set_grid_pairs(ModelRc::from(Rc::new(VecModel::from(pairs))));

    update_inspector_for_selected(win, ctrl);
}

fn update_inspector_for_selected(win: &MainWindow, ctrl: &mut UiController) {
    if ctrl.selected_id < 0 {
        win.set_has_selection(false);
        return;
    }

    let Ok(IpcResponse::ItemDetail(detail)) = call_ipc(
        &ctrl.pipe,
        &IpcRequest::GetItemDetail {
            item_id: ctrl.selected_id,
        },
        Duration::from_secs(2),
    ) else {
        win.set_has_selection(false);
        return;
    };

    let s = &detail.summary;
    win.set_has_selection(true);
    win.set_detail_category(SharedString::from(format!(
        "{}  •  {}",
        category_badge(s.category),
        s.date_group
    )));
    win.set_detail_title(SharedString::from(s.title.as_str()));

    let src = if s.source_app.is_empty() {
        "System Clipboard"
    } else {
        s.source_app.as_str()
    };
    let extra_dim = if s.image_width > 0 {
        format!(" • {}x{} px", s.image_width, s.image_height)
    } else {
        String::new()
    };
    win.set_detail_meta(SharedString::from(format!(
        "Source: {} • Size: {}{} • Copied {}x",
        src,
        format_bytes_human(s.byte_size),
        extra_dim,
        s.copy_count
    )));
    win.set_detail_source_url(SharedString::from(s.source_url.as_str()));
    win.set_detail_text_body(SharedString::from(s.text_preview.as_str()));
    win.set_detail_is_pinned(s.is_pinned);
    win.set_detail_is_favorite(s.is_favorite);
    win.set_detail_is_sensitive(s.is_sensitive);
    win.set_detail_cloud_restricted(s.cloud_restricted);
    win.set_detail_has_snapshot(s.has_snapshot);

    let is_text = matches!(s.category, ContentCategory::Text | ContentCategory::Links);
    let is_files = matches!(s.category, ContentCategory::Files | ContentCategory::Videos);
    let is_video = s.category == ContentCategory::Videos;
    win.set_detail_is_text_or_link(is_text);
    win.set_detail_is_files_or_video(is_files);
    win.set_detail_is_video(is_video);

    let preview_img = detail
        .primary_image_path
        .as_deref()
        .and_then(|p| decode_image_file(Path::new(p)));
    win.set_detail_has_image(preview_img.is_some());
    win.set_detail_image(preview_img.unwrap_or_default());

    let file_rows: Vec<UiFileRow> = detail
        .files
        .iter()
        .map(|f| {
            let (status_label, status_kind) = if f.exists_now {
                ("Available", 0)
            } else if f.snapshot_blob_hash.is_some() {
                ("Snapshot Ready", 1)
            } else {
                ("Missing", 2)
            };
            UiFileRow {
                file_name: SharedString::from(if f.is_dir {
                    format!("📁 {}", f.file_name)
                } else if f.is_video {
                    format!("🎬 {}", f.file_name)
                } else {
                    f.file_name.clone()
                }),
                original_path: SharedString::from(f.original_path.as_str()),
                size_label: SharedString::from(if f.is_dir {
                    "Folder".into()
                } else {
                    format_bytes_human(f.file_size)
                }),
                status_label: SharedString::from(status_label),
                status_kind,
            }
        })
        .collect();
    win.set_detail_files(ModelRc::from(Rc::new(VecModel::from(file_rows))));
}

fn main() {
    std::env::set_var("SLINT_BACKEND", "winit-software");
    let (pipe, bench_scroll_pages) = parse_args();

    let win = MainWindow::new().expect("Failed initializing ClipVault MainWindow");
    let ctrl = Rc::new(RefCell::new(UiController {
        pipe: pipe.clone(),
        active_filter: SidebarFilter::All,
        search: String::new(),
        page_offset: 0,
        total_matching: 0,
        current_items: Vec::new(),
        selected_id: -1,
        thumbs: BoundedThumbnailCache::new(MAX_CACHED_THUMBNAILS),
    }));

    refresh_bootstrap(&win, &pipe);
    refresh_items_and_inspector(&win, &mut ctrl.borrow_mut());

    // Wire UI Callbacks
    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_select_filter(move |key, col_id| {
            if let Some(w) = weak.upgrade() {
                w.set_active_filter_key(key.clone());
                w.set_active_collection_id(col_id);
                let mut c = ctrl.borrow_mut();
                c.active_filter = filter_from_key(key.as_str(), col_id);
                c.page_offset = 0;
                refresh_items_and_inspector(&w, &mut c);
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_search_changed(move |q| {
            if let Some(w) = weak.upgrade() {
                let mut c = ctrl.borrow_mut();
                c.search = q.to_string();
                c.page_offset = 0;
                refresh_items_and_inspector(&w, &mut c);
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_select_item(move |id| {
            if let Some(w) = weak.upgrade() {
                w.set_selected_item_id(id);
                let mut c = ctrl.borrow_mut();
                c.selected_id = id as i64;
                update_inspector_for_selected(&w, &mut c);
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_navigate_delta(move |delta| {
            if let Some(w) = weak.upgrade() {
                let mut c = ctrl.borrow_mut();
                if c.current_items.is_empty() {
                    return;
                }
                let cur_idx = c
                    .current_items
                    .iter()
                    .position(|i| i.id == c.selected_id)
                    .unwrap_or(0) as isize;
                let next_idx = cur_idx + delta as isize;
                if next_idx >= 0 && (next_idx as usize) < c.current_items.len() {
                    let new_id = c.current_items[next_idx as usize].id;
                    c.selected_id = new_id;
                    w.set_selected_item_id(new_id as i32);
                    update_inspector_for_selected(&w, &mut c);
                } else if next_idx >= c.current_items.len() as isize
                    && c.page_offset + c.current_items.len() < c.total_matching
                {
                    c.page_offset += PAGE_SIZE;
                    refresh_items_and_inspector(&w, &mut c);
                } else if next_idx < 0 && c.page_offset >= PAGE_SIZE {
                    c.page_offset -= PAGE_SIZE;
                    refresh_items_and_inspector(&w, &mut c);
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_prev_page(move || {
            if let Some(w) = weak.upgrade() {
                let mut c = ctrl.borrow_mut();
                c.page_offset = c.page_offset.saturating_sub(PAGE_SIZE);
                refresh_items_and_inspector(&w, &mut c);
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_next_page(move || {
            if let Some(w) = weak.upgrade() {
                let mut c = ctrl.borrow_mut();
                if c.page_offset + PAGE_SIZE < c.total_matching {
                    c.page_offset += PAGE_SIZE;
                    refresh_items_and_inspector(&w, &mut c);
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_quick_paste_selected(move || {
            let id = ctrl.borrow().selected_id;
            let pipe = ctrl.borrow().pipe.clone();
            if id < 0 {
                return;
            }
            match call_ipc(
                &pipe,
                &IpcRequest::RestoreItem {
                    item_id: id,
                    plain_text_only: false,
                    quick_paste: true,
                },
                Duration::from_secs(3),
            ) {
                Ok(IpcResponse::Restored(_)) => {
                    let _ = slint::quit_event_loop();
                }
                Ok(IpcResponse::Error(e)) => {
                    if let Some(w) = weak.upgrade() {
                        w.set_status_banner(SharedString::from(e));
                    }
                }
                _ => {}
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_copy_selected_to_clipboard(move |plain_only| {
            let id = ctrl.borrow().selected_id;
            let pipe = ctrl.borrow().pipe.clone();
            if id < 0 {
                return;
            }
            if let Some(w) = weak.upgrade() {
                match call_ipc(
                    &pipe,
                    &IpcRequest::RestoreItem {
                        item_id: id,
                        plain_text_only: plain_only,
                        quick_paste: false,
                    },
                    Duration::from_secs(3),
                ) {
                    Ok(IpcResponse::Restored(rep)) => {
                        let msg = if rep.used_managed_snapshot {
                            "Restored managed file snapshot to clipboard".to_string()
                        } else if !rep.missing_files.is_empty() {
                            format!(
                                "Restored available files ({} missing)",
                                rep.missing_files.len()
                            )
                        } else {
                            format!("Copied ({})", rep.restored_formats.join(", "))
                        };
                        w.set_status_banner(SharedString::from(msg));
                    }
                    Ok(IpcResponse::Error(e)) => w.set_status_banner(SharedString::from(e)),
                    _ => {}
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_toggle_pin_selected(move || {
            if let Some(w) = weak.upgrade() {
                let (id, pipe, next_pin) = {
                    let c = ctrl.borrow();
                    (c.selected_id, c.pipe.clone(), !w.get_detail_is_pinned())
                };
                if id >= 0 {
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::TogglePin {
                            item_id: id,
                            pinned: next_pin,
                        },
                        Duration::from_secs(2),
                    );
                    refresh_items_and_inspector(&w, &mut ctrl.borrow_mut());
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_toggle_favorite_selected(move || {
            if let Some(w) = weak.upgrade() {
                let (id, pipe, next_fav) = {
                    let c = ctrl.borrow();
                    (c.selected_id, c.pipe.clone(), !w.get_detail_is_favorite())
                };
                if id >= 0 {
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::ToggleFavorite {
                            item_id: id,
                            favorite: next_fav,
                        },
                        Duration::from_secs(2),
                    );
                    refresh_items_and_inspector(&w, &mut ctrl.borrow_mut());
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_snapshot_selected_files(move || {
            if let Some(w) = weak.upgrade() {
                let (id, pipe) = {
                    let c = ctrl.borrow();
                    (c.selected_id, c.pipe.clone())
                };
                if id >= 0 {
                    if let Ok(IpcResponse::Count(n)) = call_ipc(
                        &pipe,
                        &IpcRequest::SnapshotFiles { item_id: id },
                        Duration::from_secs(5),
                    ) {
                        w.set_status_banner(SharedString::from(format!(
                            "Saved {n} file snapshot(s)"
                        )));
                        refresh_items_and_inspector(&w, &mut ctrl.borrow_mut());
                    }
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_load_selected_video_thumbnail(move || {
            if let Some(w) = weak.upgrade() {
                let (id, pipe) = {
                    let c = ctrl.borrow();
                    (c.selected_id, c.pipe.clone())
                };
                if id >= 0 {
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::RequestVideoThumbnail { item_id: id },
                        Duration::from_secs(5),
                    );
                    refresh_items_and_inspector(&w, &mut ctrl.borrow_mut());
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_delete_selected(move || {
            if let Some(w) = weak.upgrade() {
                let (id, pipe) = {
                    let c = ctrl.borrow();
                    (c.selected_id, c.pipe.clone())
                };
                if id >= 0 {
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::DeleteItem { item_id: id },
                        Duration::from_secs(2),
                    );
                    refresh_items_and_inspector(&w, &mut ctrl.borrow_mut());
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_create_collection_requested(move |name| {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::CreateCollection {
                        name: name.to_string(),
                    },
                    Duration::from_secs(2),
                );
                refresh_bootstrap(&w, &pipe);
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_assign_selected_to_active_collection(move || {
            if let Some(w) = weak.upgrade() {
                let col_id = w.get_active_collection_id();
                let (id, pipe) = {
                    let c = ctrl.borrow();
                    (c.selected_id, c.pipe.clone())
                };
                if id >= 0 && col_id >= 0 {
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::AssignCollection {
                            item_id: id,
                            collection_id: Some(col_id as i64),
                        },
                        Duration::from_secs(2),
                    );
                    w.set_status_banner(SharedString::from("Added to collection"));
                    refresh_bootstrap(&w, &pipe);
                }
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_toggle_pause_requested(move || {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                let next = !w.get_paused();
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::SetPaused { paused: next },
                    Duration::from_secs(2),
                );
                refresh_bootstrap(&w, &pipe);
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_toggle_theme_requested(move || {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                let next = !w.get_dark_theme();
                w.set_dark_theme(next);
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::UpdateTheme { dark_theme: next },
                    Duration::from_secs(2),
                );
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_accept_privacy_consent(move |enable| {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::AcceptPrivacyConsent {
                        enable_monitoring: enable,
                    },
                    Duration::from_secs(2),
                );
                refresh_bootstrap(&w, &pipe);
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_save_settings_requested(move || {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                if let Ok(IpcResponse::Bootstrap(b)) = call_ipc(
                    &pipe,
                    &IpcRequest::GetBootstrapState,
                    Duration::from_secs(2),
                ) {
                    let mut cfg = b.privacy;
                    cfg.respect_os_exclude_signals = w.get_set_respect_os_signals();
                    cfg.strict_cloud_signal_exclusion = w.get_set_strict_cloud_signal();
                    cfg.encrypt_blobs_dpapi = w.get_set_encrypt_dpapi();
                    cfg.excluded_apps = w
                        .get_set_excluded_apps_csv()
                        .split(',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    let _ = call_ipc(
                        &pipe,
                        &IpcRequest::UpdatePrivacyConfig { config: cfg },
                        Duration::from_secs(2),
                    );
                }
                let shortcut = w.get_set_shortcut_input().to_string();
                if let Ok(IpcResponse::Error(e)) = call_ipc(
                    &pipe,
                    &IpcRequest::UpdateShortcut {
                        shortcut_spec: shortcut,
                    },
                    Duration::from_secs(2),
                ) {
                    w.set_status_banner(SharedString::from(e));
                }
                refresh_bootstrap(&w, &pipe);
            }
        });
    }

    {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        win.on_clear_unpinned_requested(move || {
            if let Some(w) = weak.upgrade() {
                let pipe = ctrl.borrow().pipe.clone();
                let _ = call_ipc(
                    &pipe,
                    &IpcRequest::ClearUnpinnedHistory,
                    Duration::from_secs(3),
                );
                refresh_items_and_inspector(&w, &mut ctrl.borrow_mut());
            }
        });
    }

    win.on_dismiss_requested(|| {
        let _ = slint::quit_event_loop();
    });

    win.show().expect("Failed showing MainWindow");
    let _ = call_ipc(
        &pipe,
        &IpcRequest::NotifyUiReady {
            ui_pid: std::process::id(),
        },
        Duration::from_secs(2),
    );

    // Optional automated benchmark paging mode (`--bench-scroll-pages N`)
    let bench_timer = Timer::default();
    if let Some(pages) = bench_scroll_pages {
        let weak = win.as_weak();
        let ctrl = Rc::clone(&ctrl);
        let step = Rc::new(RefCell::new(1usize));
        bench_timer.start(TimerMode::Repeated, Duration::from_millis(45), move || {
            let cur = *step.borrow();
            if cur <= pages {
                if let Some(w) = weak.upgrade() {
                    let mut c = ctrl.borrow_mut();
                    c.page_offset = cur * PAGE_SIZE;
                    refresh_items_and_inspector(&w, &mut c);
                }
                *step.borrow_mut() = cur + 1;
            }
        });
    }

    // Listen for remote close signal from daemon (e.g., hotkey toggle-close or benchmark close)
    let close_timer = Timer::default();
    let pipe_poll = pipe.clone();
    close_timer.start(TimerMode::Repeated, Duration::from_millis(120), move || {
        if let Ok(IpcResponse::ShouldClose(true)) = call_ipc(
            &pipe_poll,
            &IpcRequest::ShouldUiClose,
            Duration::from_millis(400),
        ) {
            let _ = slint::quit_event_loop();
        }
    });

    let _ = win.run();
}
