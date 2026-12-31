use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentCategory {
    Text,
    Links,
    Image,
    Screenshot,
    Files,
    Videos,
}

impl ContentCategory {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Links => "links",
            Self::Image => "image",
            Self::Screenshot => "screenshot",
            Self::Files => "files",
            Self::Videos => "videos",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "links" => Self::Links,
            "image" => Self::Image,
            "screenshot" => Self::Screenshot,
            "files" => Self::Files,
            "videos" => Self::Videos,
            _ => Self::Text,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormatKind {
    UnicodeText,
    AnsiText,
    Html,
    Rtf,
    Png,
    Dib,
    Hdrop,
    VirtualFiles,
}

impl FormatKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::UnicodeText => "unicode_text",
            Self::AnsiText => "ansi_text",
            Self::Html => "html",
            Self::Rtf => "rtf",
            Self::Png => "png",
            Self::Dib => "dib",
            Self::Hdrop => "hdrop",
            Self::VirtualFiles => "virtual_files",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "ansi_text" => Self::AnsiText,
            "html" => Self::Html,
            "rtf" => Self::Rtf,
            "png" => Self::Png,
            "dib" => Self::Dib,
            "hdrop" => Self::Hdrop,
            "virtual_files" => Self::VirtualFiles,
            _ => Self::UnicodeText,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedRepresentation {
    pub kind: FormatKind,
    pub format_name: String,
    pub data: Vec<u8>,
    pub thumb_png: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedFileEntry {
    pub original_path: String,
    pub file_name: String,
    pub extension: String,
    pub is_dir: bool,
    pub is_video: bool,
    pub file_size: u64,
    pub modified_at_ms: i64,
    pub exists: bool,
    pub staged_snapshot_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedClip {
    pub content_hash: String,
    pub category: ContentCategory,
    pub title: String,
    pub text_preview: String,
    pub search_body: String,
    pub source_app: String,
    pub source_url: String,
    pub clipboard_seq: u32,
    pub total_byte_size: u64,
    pub image_width: u32,
    pub image_height: u32,
    pub is_sensitive: bool,
    pub cloud_restricted: bool,
    pub captured_at_ms: i64,
    pub representations: Vec<CapturedRepresentation>,
    pub files: Vec<CapturedFileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrivacyConfig {
    pub monitoring_enabled: bool,
    pub paused: bool,
    pub respect_os_exclude_signals: bool,
    pub strict_cloud_signal_exclusion: bool,
    pub excluded_apps: Vec<String>,
    pub detect_sensitive_patterns: bool,
    pub skip_sensitive_items: bool,
    pub encrypt_blobs_dpapi: bool,
    pub max_text_bytes: usize,
    pub max_image_bytes: usize,
    pub max_files_per_drop: usize,
    pub max_snapshot_bytes: u64,
}

impl Default for PrivacyConfig {
    fn default() -> Self {
        Self {
            monitoring_enabled: true, // Enabled by default on first launch; Pause/Clear available in tray & Settings
            paused: false,
            respect_os_exclude_signals: true,
            strict_cloud_signal_exclusion: false,
            excluded_apps: vec![
                "Bitwarden".into(),
                "1Password".into(),
                "KeePass".into(),
                "KeePassXC".into(),
                "ProtonPass".into(),
                "Dashlane".into(),
                "LastPass".into(),
                "NordPass".into(),
                "Enpass".into(),
                "RoboForm".into(),
                "WindowsSecurity".into(),
                "CredentialUIBroker".into(),
                "LockApp".into(),
            ],
            detect_sensitive_patterns: true,
            skip_sensitive_items: false,
            encrypt_blobs_dpapi: false,
            max_text_bytes: 4 * 1024 * 1024,
            max_image_bytes: 64 * 1024 * 1024,
            max_files_per_drop: 4096,
            max_snapshot_bytes: 50 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone)]
pub enum CaptureOutcome {
    Captured(Box<CapturedClip>),
    NeedsOleVirtualFileCapture {
        seq: u32,
        source_app: String,
        cloud_restricted: bool,
    },
    ConsentRequired,
    Paused,
    DuplicateSequence(u32),
    SelfRestoredSequence(u32),
    ExcludedByOsSignal(&'static str),
    ExcludedByApp(String),
    ExcludedSensitive,
    EmptyOrUnsupported {
        seq: u32,
        observed_formats: Vec<String>,
    },
    ContentionFailed {
        attempts: u32,
        last_error: String,
    },
}
