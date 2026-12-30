//! Lightweight, extensible localization catalog for Rust-generated UI and Win32 tray strings.
//! Mirrors Slint's `@tr(...)` bundled `.po` translations so adding a new language (e.g. Tamil, Hindi)
//! only requires adding a `.po` catalog and a static `LocaleCatalog` table here.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanguageOption {
    pub code: &'static str,
    pub label: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct LocaleCatalog {
    pub quick_paste: &'static str,
    pub open_library: &'static str,
    pub pause_monitoring: &'static str,
    pub resume_monitoring: &'static str,
    pub settings: &'static str,
    pub clear_unpinned: &'static str,
    pub quit: &'static str,
    pub just_now: &'static str,
    pub yesterday: &'static str,
    pub one_item: &'static str,
}

const EN_CATALOG: LocaleCatalog = LocaleCatalog {
    quick_paste: "Quick Paste",
    open_library: "Open Library",
    pause_monitoring: "Pause Monitoring",
    resume_monitoring: "Resume Monitoring",
    settings: "Settings",
    clear_unpinned: "Clear Unpinned History",
    quit: "Quit",
    just_now: "Just now",
    yesterday: "Yesterday",
    one_item: "1 item",
};

pub const SUPPORTED_LANGUAGES: &[LanguageOption] = &[LanguageOption {
    code: "en",
    label: "English",
}];

pub fn normalize_language(raw: &str) -> &'static str {
    let trimmed = raw.trim().to_ascii_lowercase();
    for opt in SUPPORTED_LANGUAGES {
        if opt.code == trimmed {
            return opt.code;
        }
    }
    "en"
}

pub fn language_display_name(code: &str) -> &'static str {
    let norm = normalize_language(code);
    for opt in SUPPORTED_LANGUAGES {
        if opt.code == norm {
            return opt.label;
        }
    }
    "English"
}

pub fn catalog(lang: &str) -> &'static LocaleCatalog {
    match normalize_language(lang) {
        "en" => &EN_CATALOG,
        _ => &EN_CATALOG,
    }
}

pub fn tray_quick_paste(lang: &str, shortcut: &str) -> String {
    format!("{} ({shortcut})", catalog(lang).quick_paste)
}

pub fn tray_open_library(lang: &str) -> &'static str {
    catalog(lang).open_library
}

pub fn tray_pause_monitoring(lang: &str) -> &'static str {
    catalog(lang).pause_monitoring
}

pub fn tray_resume_monitoring(lang: &str) -> &'static str {
    catalog(lang).resume_monitoring
}

pub fn tray_settings(lang: &str) -> &'static str {
    catalog(lang).settings
}

pub fn tray_clear_unpinned(lang: &str) -> &'static str {
    catalog(lang).clear_unpinned
}

pub fn tray_quit(lang: &str) -> &'static str {
    catalog(lang).quit
}

pub fn format_relative_time(lang: &str, ts_ms: i64, now_ms: i64) -> String {
    let cat = catalog(lang);
    let delta_s = (now_ms - ts_ms).max(0) / 1000;
    if delta_s < 10 {
        cat.just_now.to_string()
    } else if delta_s < 60 {
        format!("{delta_s}s ago")
    } else if delta_s < 3600 {
        format!("{}m ago", delta_s / 60)
    } else if delta_s < 86_400 {
        format!("{}h ago", delta_s / 3600)
    } else if delta_s < 172_800 {
        cat.yesterday.to_string()
    } else {
        format!("{}d ago", delta_s / 86_400)
    }
}

pub fn format_item_count(lang: &str, count: usize) -> String {
    if count == 1 {
        catalog(lang).one_item.to_string()
    } else {
        format!("{count} items")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_unknown_locales_to_english_and_formats_strings() {
        assert_eq!(normalize_language("en"), "en");
        assert_eq!(normalize_language("EN "), "en");
        assert_eq!(normalize_language("unknown"), "en");
        assert_eq!(language_display_name("en"), "English");
        assert_eq!(tray_quick_paste("en", "Alt + V"), "Quick Paste (Alt + V)");
        assert_eq!(format_relative_time("en", 10_000, 12_000), "Just now");
        assert_eq!(format_relative_time("en", 10_000, 130_000), "2m ago");
        assert_eq!(format_item_count("en", 1), "1 item");
        assert_eq!(format_item_count("en", 14), "14 items");
    }
}
