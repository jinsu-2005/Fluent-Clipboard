//! Automated Slint Software Renderer Verification & Screenshot Capture:
//! Verifies complex Unicode, Tamil (`தமிழ்`), Hindi/Devanagari (`हिन्दी`), font fallback,
//! Dark/Light themes, High-DPI (`1.0x` vs `2.0x`), Quick-Paste Widget, Full Library (responsive 2/3/4-col grid),
//! Collections folder strip, Image Inspector preview, Zero-Caption Settings (standard + 1920x1080 maximized), and About page.

use fluent_clipboard_ui::{
    parse_hex_color, MainWindow, UiCollectionItem, UiHistoryItem, UiMetaRow, WidgetWindow,
};
use image::{ImageBuffer, Rgba};
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType, Rgb565Pixel,
};
use slint::platform::{Platform, WindowAdapter};
use slint::{
    ComponentHandle, Image, LogicalSize, ModelRc, PhysicalSize, SharedPixelBuffer, SharedString,
    VecModel,
};
use std::path::PathBuf;
use std::rc::Rc;

struct HeadlessSoftwarePlatform {
    window: Rc<MinimalSoftwareWindow>,
}

impl Platform for HeadlessSoftwarePlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

fn make_gradient_sample_image(w: u32, h: u32, accent_r: u8, accent_g: u8, accent_b: u8) -> Image {
    let mut raw = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let fx = x as f32 / w as f32;
            let fy = y as f32 / h as f32;
            let wave = ((fx * std::f32::consts::TAU + fy * 2.5).sin() * 0.5 + 0.5) * 0.55;
            let r = (24.0 + (accent_r as f32) * (0.45 + wave)).min(255.0) as u8;
            let g = (42.0 + (accent_g as f32) * (0.45 + wave * 0.85)).min(255.0) as u8;
            let b = (78.0 + (accent_b as f32) * (0.55 + wave * 0.7)).min(255.0) as u8;
            raw[i] = r;
            raw[i + 1] = g;
            raw[i + 2] = b;
            raw[i + 3] = 255;
        }
    }
    let buf = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&raw, w, h);
    Image::from_rgba8(buf)
}

fn save_premultiplied_rgba_png(
    fb: &[PremultipliedRgbaColor],
    w: u32,
    h: u32,
    path: &std::path::Path,
) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut img = ImageBuffer::<Rgba<u8>, Vec<u8>>::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let px = fb[(y * w + x) as usize];
            img.put_pixel(x, y, Rgba([px.red, px.green, px.blue, 255]));
        }
    }
    img.save(path).expect("save rendered screenshot PNG");
}

fn build_sample_items(shot_img: &Image, vid_img: &Image, photo_img: &Image) -> Vec<UiHistoryItem> {
    vec![
        UiHistoryItem {
            id: 1,
            kind: SharedString::from("screenshot"),
            title: SharedString::from("Screenshot"),
            line2: SharedString::from("1920×1080 · 420 KB"),
            time_label: SharedString::from("45s ago"),
            card_footer_title: SharedString::from("Screenshot · 45s ago · Snipping Tool"),
            card_footer_sub: SharedString::default(),
            preview_body: SharedString::default(),
            file_badge_1: SharedString::default(),
            file_badge_2: SharedString::default(),
            file_badge_3: SharedString::default(),
            file_badge_4: SharedString::default(),
            file_count_label: SharedString::default(),
            collection_id: 1,
            is_pinned: true,
            is_sensitive: false,
            has_rich_text: false,
            has_thumb: true,
            thumb: shot_img.clone(),
        },
        UiHistoryItem {
            id: 2,
            kind: SharedString::from("video"),
            title: SharedString::from("Screen_Recording_01.mp4"),
            line2: SharedString::from("12.4 MB · Video file"),
            time_label: SharedString::from("1m ago"),
            card_footer_title: SharedString::from("Screen_Recording_01.mp4"),
            card_footer_sub: SharedString::from("12.4 MB · 1m ago"),
            preview_body: SharedString::default(),
            file_badge_1: SharedString::default(),
            file_badge_2: SharedString::default(),
            file_badge_3: SharedString::default(),
            file_badge_4: SharedString::default(),
            file_count_label: SharedString::default(),
            collection_id: -1,
            is_pinned: false,
            is_sensitive: false,
            has_rich_text: false,
            has_thumb: true,
            thumb: vid_img.clone(),
        },
        UiHistoryItem {
            id: 3,
            kind: SharedString::from("files"),
            title: SharedString::from("4 files selected"),
            line2: SharedString::from("archive.zip, report.pdf, spec.docx · 18.4 MB"),
            time_label: SharedString::from("2m ago"),
            card_footer_title: SharedString::from("Assets_Design_v2"),
            card_footer_sub: SharedString::from("18.4 MB · 2m ago"),
            preview_body: SharedString::default(),
            file_badge_1: SharedString::from("ZIP"),
            file_badge_2: SharedString::from("PDF"),
            file_badge_3: SharedString::from("DOCX"),
            file_badge_4: SharedString::from("JPG"),
            file_count_label: SharedString::from("4 files selected"),
            collection_id: 1,
            is_pinned: false,
            is_sensitive: false,
            has_rich_text: false,
            has_thumb: false,
            thumb: Image::default(),
        },
        UiHistoryItem {
            id: 4,
            kind: SharedString::from("text"),
            title: SharedString::from("fn main() { let vault = FluentClipboard::open()?; }"),
            line2: SharedString::from("தமிழ் கிளிப்போர்டு · हिन्दी क्लिपबोर्ड"),
            time_label: SharedString::from("4m ago"),
            card_footer_title: SharedString::from("VS Code · 4m ago"),
            card_footer_sub: SharedString::default(),
            preview_body: SharedString::from(
                "fn main() {\n    let vault = FluentClipboard::open()?;\n    println!(\"Captured: {}\", clip.title);\n}",
            ),
            file_badge_1: SharedString::default(),
            file_badge_2: SharedString::default(),
            file_badge_3: SharedString::default(),
            file_badge_4: SharedString::default(),
            file_count_label: SharedString::default(),
            collection_id: 2,
            is_pinned: false,
            is_sensitive: false,
            has_rich_text: true,
            has_thumb: false,
            thumb: Image::default(),
        },
        UiHistoryItem {
            id: 5,
            kind: SharedString::from("image"),
            title: SharedString::from("Image"),
            line2: SharedString::from("1280×720 · 310 KB"),
            time_label: SharedString::from("9m ago"),
            card_footer_title: SharedString::from("Image · 9m ago"),
            card_footer_sub: SharedString::default(),
            preview_body: SharedString::default(),
            file_badge_1: SharedString::default(),
            file_badge_2: SharedString::default(),
            file_badge_3: SharedString::default(),
            file_badge_4: SharedString::default(),
            file_count_label: SharedString::default(),
            collection_id: -1,
            is_pinned: false,
            is_sensitive: false,
            has_rich_text: false,
            has_thumb: true,
            thumb: photo_img.clone(),
        },
        UiHistoryItem {
            id: 6,
            kind: SharedString::from("link"),
            title: SharedString::from("https://fluent2.microsoft.design"),
            line2: SharedString::from("fluent2.microsoft.design"),
            time_label: SharedString::from("12m ago"),
            card_footer_title: SharedString::from("Microsoft Fluent Design System"),
            card_footer_sub: SharedString::from("fluent2.microsoft.design · 12m ago"),
            preview_body: SharedString::from(
                "https://fluent2.microsoft.design/components/windows",
            ),
            file_badge_1: SharedString::default(),
            file_badge_2: SharedString::default(),
            file_badge_3: SharedString::default(),
            file_badge_4: SharedString::default(),
            file_count_label: SharedString::default(),
            collection_id: -1,
            is_pinned: false,
            is_sensitive: false,
            has_rich_text: true,
            has_thumb: false,
            thumb: Image::default(),
        },
    ]
}

#[test]
fn software_renderer_shapes_unicode_tamil_hindi_themes_and_high_dpi() {
    let soft_win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(HeadlessSoftwarePlatform {
        window: soft_win.clone(),
    }))
    .expect("set headless software platform");

    let shot_img = make_gradient_sample_image(280, 180, 38, 152, 240);
    let vid_img = make_gradient_sample_image(280, 180, 62, 118, 180);
    let photo_img = make_gradient_sample_image(280, 180, 224, 116, 72);
    let sample_items = build_sample_items(&shot_img, &vid_img, &photo_img);
    let sample_cols = vec![
        UiCollectionItem {
            id: 1,
            name: SharedString::from("Design"),
            color: parse_hex_color("#38bdf8"),
            count: 2,
        },
        UiCollectionItem {
            id: 2,
            name: SharedString::from("Snippets"),
            color: parse_hex_color("#34d399"),
            count: 1,
        },
    ];

    let write_shots = std::env::var("FLUENT_CLIPBOARD_WRITE_SCREENSHOTS").as_deref() == Ok("1");
    let shots_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/screenshots");

    // 1. Compact Quick-Paste Widget (`WidgetWindow`, 380x520)
    {
        let widget = WidgetWindow::new().expect("create WidgetWindow");
        let _ = slint::select_bundled_translation("en");
        widget.set_shortcut_label(SharedString::from("Alt + V"));
        widget.set_selected_item_id(1);
        widget.set_collections(ModelRc::from(Rc::new(VecModel::from(sample_cols.clone()))));
        widget.set_items(ModelRc::from(Rc::new(VecModel::from(sample_items.clone()))));
        widget.show().unwrap();

        soft_win
            .dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
        soft_win.set_size(LogicalSize::new(380.0, 520.0));
        widget.window().request_redraw();
        let mut fb_widget = vec![PremultipliedRgbaColor::default(); 380 * 520];
        let drew_w = soft_win.draw_if_needed(|renderer| {
            renderer.render(&mut fb_widget, 380);
        });
        assert!(drew_w, "WidgetWindow must render cleanly");

        if write_shots {
            save_premultiplied_rgba_png(&fb_widget, 380, 520, &shots_dir.join("widget.png"));
        }
        widget.hide().unwrap();
    }

    // 2. Full Library, Zero-Caption Settings & About (`MainWindow`, 1180x740 + 1920x1080 maximized)
    let ui = MainWindow::new().expect("create MainWindow");
    assert!(
        !ui.get_inspector_visible(),
        "Preview Inspector must default closed (quiet)"
    );
    assert!(
        !ui.get_show_monitoring_status(),
        "Monitoring status must default hidden"
    );
    let _ = slint::select_bundled_translation("en");
    ui.set_section_heading(SharedString::from("Today"));
    ui.set_item_count_label(SharedString::from("6 items"));
    ui.set_selected_item_id(1);
    ui.set_collections(ModelRc::from(Rc::new(VecModel::from(sample_cols))));
    ui.set_history_items(ModelRc::from(Rc::new(VecModel::from(sample_items))));
    ui.set_has_selection(true);
    ui.set_detail_kind(SharedString::from("screenshot"));
    ui.set_detail_title(SharedString::from("Screenshot"));
    ui.set_detail_subtitle(SharedString::from("Snipping Tool · 45s ago"));
    ui.set_detail_has_image(true);
    ui.set_detail_image(shot_img);
    ui.set_detail_meta_rows(ModelRc::from(Rc::new(VecModel::from(vec![
        UiMetaRow {
            label: SharedString::from("Size"),
            value: SharedString::from("420 KB"),
        },
        UiMetaRow {
            label: SharedString::from("Dimensions"),
            value: SharedString::from("1920 × 1080 px"),
        },
        UiMetaRow {
            label: SharedString::from("Source"),
            value: SharedString::from("Snipping Tool"),
        },
        UiMetaRow {
            label: SharedString::from("Copied"),
            value: SharedString::from("45s ago"),
        },
    ]))));

    ui.show().unwrap();
    soft_win.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
    soft_win.set_size(LogicalSize::new(1180.0, 740.0));
    ui.window().request_redraw();

    let mut fb_lib = vec![PremultipliedRgbaColor::default(); 1180 * 740];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_lib, 1180);
    }));
    if write_shots {
        save_premultiplied_rgba_png(&fb_lib, 1180, 740, &shots_dir.join("library.png"));
    }

    // Verify maximized 1920x1080 responsive 4-column Library + Settings + About layouts
    soft_win.set_size(LogicalSize::new(1920.0, 1080.0));
    ui.set_active_view(SharedString::from("settings"));
    ui.window().request_redraw();
    let mut fb_settings_max = vec![PremultipliedRgbaColor::default(); 1920 * 1080];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_settings_max, 1920);
    }));
    if write_shots {
        save_premultiplied_rgba_png(
            &fb_settings_max,
            1920,
            1080,
            &std::env::temp_dir().join("audit_settings_1920x1080.png"),
        );
    }

    // Maximized 1920x1080 4-column Library + Collections check
    ui.set_active_view(SharedString::from("library"));
    ui.set_active_filter_key(SharedString::from("collections"));
    ui.set_active_collection_id(1);
    ui.window().request_redraw();
    let mut fb_lib_max = vec![PremultipliedRgbaColor::default(); 1920 * 1080];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_lib_max, 1920);
    }));
    if write_shots {
        save_premultiplied_rgba_png(
            &fb_lib_max,
            1920,
            1080,
            &std::env::temp_dir().join("audit_collections_1920x1080.png"),
        );
    }
    ui.set_active_filter_key(SharedString::from("all"));
    ui.set_active_collection_id(-1);
    ui.set_active_view(SharedString::from("settings"));

    // Standard 1180x740 Settings screenshot
    soft_win.set_size(LogicalSize::new(1180.0, 740.0));
    ui.window().request_redraw();
    let mut fb_settings = vec![PremultipliedRgbaColor::default(); 1180 * 740];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_settings, 1180);
    }));
    assert!(
        fb_lib
            .iter()
            .zip(fb_settings.iter())
            .any(|(a, b)| a.red != b.red || a.green != b.green || a.blue != b.blue),
        "Settings view pixels must differ from Library view"
    );
    if write_shots {
        save_premultiplied_rgba_png(&fb_settings, 1180, 740, &shots_dir.join("settings.png"));
    }

    // About page verification
    ui.set_active_view(SharedString::from("about"));
    ui.window().request_redraw();
    let mut fb_about = vec![PremultipliedRgbaColor::default(); 1180 * 740];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_about, 1180);
    }));
    if write_shots {
        save_premultiplied_rgba_png(
            &fb_about,
            1180,
            740,
            &std::env::temp_dir().join("audit_about_1180x740.png"),
        );
    }
    assert!(
        fb_settings
            .iter()
            .zip(fb_about.iter())
            .any(|(a, b)| a.red != b.red || a.green != b.green || a.blue != b.blue),
        "About view pixels must differ from Settings view"
    );

    // Back to Library text inspector to verify Tamil (`தமிழ்`) and Hindi (`हिन्दी`) complex shaping
    ui.set_active_view(SharedString::from("library"));
    ui.set_inspector_visible(true);
    ui.set_detail_kind(SharedString::from("text"));
    ui.set_detail_has_image(false);
    ui.set_detail_title(SharedString::from(""));
    ui.set_detail_text_body(SharedString::from(""));
    ui.window().request_redraw();
    let mut fb_empty_body = vec![Rgb565Pixel(0); 1180 * 740];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_empty_body, 1180);
    }));

    ui.set_detail_text_body(SharedString::from("வணக்கம் தமிழ் கிளிப்போர்டு"));
    ui.window().request_redraw();
    let mut fb_tamil = vec![Rgb565Pixel(0); 1180 * 740];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_tamil, 1180);
    }));
    assert_ne!(
        fb_empty_body, fb_tamil,
        "Tamil script (`தமிழ்`) must shape and rasterize visible glyphs via font fallback"
    );

    ui.set_detail_text_body(SharedString::from("नमस्ते हिन्दी क्लिपबोर्ड"));
    ui.window().request_redraw();
    let mut fb_hindi = vec![Rgb565Pixel(0); 1180 * 740];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_hindi, 1180);
    }));
    assert_ne!(
        fb_empty_body, fb_hindi,
        "Hindi Devanagari script (`हिन्दी`) must shape and rasterize visible glyphs via font fallback"
    );
    assert_ne!(fb_tamil, fb_hindi);

    // Light theme toggle verification
    ui.set_dark_theme(false);
    ui.window().request_redraw();
    let mut fb_light = vec![Rgb565Pixel(0); 1180 * 740];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_light, 1180);
    }));
    assert_ne!(
        fb_hindi, fb_light,
        "Light theme render must differ from Dark theme"
    );

    // 2.0x High-DPI verification (2360x1480 physical pixels)
    soft_win.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
    soft_win.set_size(PhysicalSize::new(2360, 1480));
    ui.window().request_redraw();
    let mut fb_hidpi_2x = vec![Rgb565Pixel(0); 2360 * 1480];
    assert!(soft_win.draw_if_needed(|r| {
        r.render(&mut fb_hidpi_2x, 2360);
    }));
    let distinct_hidpi: std::collections::HashSet<u16> = fb_hidpi_2x.iter().map(|p| p.0).collect();
    assert!(
        distinct_hidpi.len() > 24,
        "Expected crisp anti-aliased shaped glyphs at 2.0x High-DPI, got {} unique colors",
        distinct_hidpi.len()
    );
}
