#![allow(deprecated)]
//! Shared Slint UI used identically by Architecture A (single-process) and Architecture B (split-process UI).

use crate::ProtoHistoryRow;
use slint::{Image, ModelRc, SharedPixelBuffer, SharedString, VecModel};
use std::path::Path;
use std::rc::Rc;

slint::slint! {
    export struct UiRow {
        id: int,
        category: string,
        title: string,
        source_app: string,
        meta: string,
        has_thumb: bool,
        thumb: image,
    }

    export component ProtoAppWindow inherits Window {
        title: "ClipVault Prototype Benchmark";
        preferred-width: 880px;
        preferred-height: 560px;
        background: #181a1f;

        in property <[UiRow]> rows;
        in property <string> status_text: "10,000 items indexed";
        in property <string> preview_title: "";
        in property <string> preview_body: "";
        in property <image> preview_image;
        in property <bool> preview_has_image: false;

        HorizontalLayout {
            padding: 10px;
            spacing: 10px;

            // Region 1: Sidebar
            Rectangle {
                width: 170px;
                background: #20232a;
                border-radius: 8px;
                VerticalLayout {
                    padding: 10px;
                    spacing: 6px;
                    Text { text: "ClipVault"; color: #f3f4f6; font-size: 16px; font-weight: 700; }
                    Text { text: root.status_text; color: #9ca3af; font-size: 11px; }
                    Rectangle { height: 1px; background: #2f3440; }
                    for cat in ["All (10,000)", "Text", "Images", "Screenshots", "Files", "Videos", "Links", "Favorites", "Pinned"] : Rectangle {
                        height: 28px;
                        border-radius: 6px;
                        background: cat == "All (10,000)" ? #2d3748 : transparent;
                        HorizontalLayout {
                            padding-left: 8px;
                            Text { text: cat; color: #e5e7eb; font-size: 12px; vertical-alignment: center; }
                        }
                    }
                    Rectangle { vertical-stretch: 1; }
                    Text { text: "தமிழ் • हिन्दी • UTF-8"; color: #60a5fa; font-size: 11px; }
                }
            }

            // Region 2: Virtualized History List
            Rectangle {
                horizontal-stretch: 1.3;
                background: #20232a;
                border-radius: 8px;
                VerticalLayout {
                    padding: 10px;
                    spacing: 8px;
                    Rectangle {
                        height: 32px;
                        background: #14161a;
                        border-radius: 6px;
                        HorizontalLayout {
                            padding-left: 10px;
                            Text { text: "Search 10,000 clipboard entries (FTS5)..."; color: #9ca3af; font-size: 12px; vertical-alignment: center; }
                        }
                    }
                    VerticalLayout {
                        spacing: 6px;
                        vertical-stretch: 1;
                        for row in root.rows : Rectangle {
                            height: row.has_thumb ? 78px : 52px;
                            background: #282c34;
                            border-radius: 6px;
                            HorizontalLayout {
                                padding: 8px;
                                spacing: 10px;
                                if row.has_thumb : Image {
                                    width: 88px;
                                    height: 62px;
                                    source: row.thumb;
                                    image-fit: cover;
                                }
                                VerticalLayout {
                                    spacing: 3px;
                                    horizontal-stretch: 1;
                                    Text {
                                        text: row.title;
                                        color: #f3f4f6;
                                        font-size: 12px;
                                        overflow: elide;
                                    }
                                    Text {
                                        text: row.meta;
                                        color: #9ca3af;
                                        font-size: 11px;
                                        overflow: elide;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Region 3: Preview Pane
            Rectangle {
                width: 280px;
                background: #20232a;
                border-radius: 8px;
                VerticalLayout {
                    padding: 12px;
                    spacing: 10px;
                    Text { text: "Inspector & Preview"; color: #9ca3af; font-size: 11px; }
                    Text { text: root.preview_title; color: #f9fafb; font-size: 13px; font-weight: 600; wrap: word-wrap; }
                    if root.preview_has_image : Image {
                        width: 240px;
                        height: 168px;
                        source: root.preview_image;
                        image-fit: contain;
                    }
                    Text {
                        text: root.preview_body;
                        color: #d1d5db;
                        font-size: 12px;
                        wrap: word-wrap;
                        vertical-stretch: 1;
                    }
                }
            }
        }
    }
}

pub fn load_thumbnail_image(path_str: &str) -> Option<Image> {
    let p = Path::new(path_str);
    let decoded = image::open(p).ok()?.to_rgba8();
    let (w, h) = decoded.dimensions();
    let buf = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(decoded.as_raw(), w, h);
    Some(Image::from_rgba8(buf))
}

pub fn populate_window(win: &ProtoAppWindow, rows: &[ProtoHistoryRow], page_offset: usize) {
    let mut ui_rows = Vec::with_capacity(rows.len());
    let mut first_img: Option<Image> = None;

    for r in rows.iter().take(10) {
        let loaded = r.thumb_path.as_deref().and_then(load_thumbnail_image);
        let has_thumb = loaded.is_some();
        if first_img.is_none() {
            first_img = loaded.clone();
        }
        ui_rows.push(UiRow {
            id: r.id as i32,
            category: SharedString::from(r.category.as_str()),
            title: SharedString::from(r.title.as_str()),
            source_app: SharedString::from(r.source_app.as_str()),
            meta: SharedString::from(format!(
                "{} • {} • {} B",
                r.category, r.source_app, r.byte_size
            )),
            has_thumb,
            thumb: loaded.unwrap_or_default(),
        });
    }

    if let Some(first) = rows.first() {
        win.set_preview_title(SharedString::from(first.title.as_str()));
        win.set_preview_body(SharedString::from(first.preview.as_str()));
    }
    win.set_preview_has_image(first_img.is_some());
    win.set_preview_image(first_img.unwrap_or_default());
    win.set_status_text(SharedString::from(format!(
        "10,000 items • offset {page_offset}"
    )));
    let model = Rc::new(VecModel::from(ui_rows));
    win.set_rows(ModelRc::from(model));
}

pub fn clear_window(win: &ProtoAppWindow) {
    let empty: Vec<UiRow> = Vec::new();
    win.set_rows(ModelRc::from(Rc::new(VecModel::from(empty))));
    win.set_preview_image(Image::default());
    win.set_preview_has_image(false);
    win.set_preview_title(SharedString::default());
    win.set_preview_body(SharedString::default());
}
