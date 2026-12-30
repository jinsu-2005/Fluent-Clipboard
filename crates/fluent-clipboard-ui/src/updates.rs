//! Install channel detection (`GetCurrentPackageFullName`) and manual, user-initiated
//! update check using Windows-native WinHTTP inside `fluent-clipboard-ui.exe` only.
//! Zero background network calls, zero `reqwest`, zero `tokio`.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO_URL: &str = "https://github.com/jinsu-2005/Fluent-Clipboard";
pub const CREATOR_URL: &str = "https://github.com/jinsu-2005";
pub const ISSUES_URL: &str = "https://github.com/jinsu-2005/Fluent-Clipboard/issues";
pub const LICENSE_URL: &str = "https://github.com/jinsu-2005/Fluent-Clipboard/blob/main/LICENSE";
pub const RELEASES_URL: &str = "https://github.com/jinsu-2005/Fluent-Clipboard/releases";
/// Microsoft Store updates URI without deprecated `mode=mini`.
pub const STORE_UPDATES_URI: &str = "ms-windows-store://downloadsandupdates";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallChannel {
    Installer,
    MicrosoftStore,
}

impl InstallChannel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Installer => "Installer",
            Self::MicrosoftStore => "Microsoft Store",
        }
    }
}

/// Detects whether Fluent Clipboard is running inside an MSIX / Microsoft Store package via Win32 `GetCurrentPackageFullName`.
pub fn detect_install_channel() -> InstallChannel {
    let mut len: u32 = 0;
    // SAFETY: Standard Win32 query with null buffer to check whether the process has package identity.
    let err = unsafe { GetCurrentPackageFullName(&mut len, None) };
    if err == ERROR_SUCCESS || err == ERROR_INSUFFICIENT_BUFFER {
        InstallChannel::MicrosoftStore
    } else {
        InstallChannel::Installer
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckOutcome {
    UpToDate,
    UpdateAvailable { version: String, url: String },
    Error(String),
}

pub fn is_safe_external_url(url: &str) -> bool {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    (lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("ms-windows-store://"))
        && !trimmed.chars().any(|c| c.is_control())
}

fn sanitize_release_download_url(raw: Option<&str>) -> String {
    if let Some(u) = raw {
        let trimmed = u.trim();
        if trimmed.starts_with("https://github.com/jinsu-2005/Fluent-Clipboard/")
            && !trimmed.chars().any(|c| c.is_control())
        {
            return trimmed.to_string();
        }
    }
    RELEASES_URL.to_string()
}

pub fn parse_semver_tuple(raw: &str) -> Option<(u32, u32, u32)> {
    let clean = raw
        .trim()
        .trim_start_matches('v')
        .trim_start_matches('V')
        .split('-')
        .next()?;
    let mut parts = clean.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer_version(latest: &str, current: &str) -> bool {
    match (parse_semver_tuple(latest), parse_semver_tuple(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

struct WinHttpHandle(*mut core::ffi::c_void);
impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Valid WinHTTP handle owned by this wrapper.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// Performs a single manual HTTPS GET to GitHub Releases API via native Windows WinHTTP.
/// Only ever invoked on explicit user click inside the About page.
pub fn check_github_release_manual() -> UpdateCheckOutcome {
    let body = match winhttp_https_get(
        w!("api.github.com"),
        w!("/repos/jinsu-2005/Fluent-Clipboard/releases/latest"),
    ) {
        Ok((200, bytes)) => bytes,
        Ok((404, _)) => return UpdateCheckOutcome::UpToDate,
        Ok((status, _)) => {
            return UpdateCheckOutcome::Error(format!("Update server returned HTTP {status}"));
        }
        Err(msg) => return UpdateCheckOutcome::Error(msg),
    };

    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return UpdateCheckOutcome::Error("Could not parse release metadata".into());
    };
    let Some(tag) = val.get("tag_name").and_then(|v| v.as_str()) else {
        return UpdateCheckOutcome::UpToDate;
    };
    let url = sanitize_release_download_url(val.get("html_url").and_then(|v| v.as_str()));

    if is_newer_version(tag, APP_VERSION) {
        let display = tag.trim().trim_start_matches(['v', 'V']).to_string();
        UpdateCheckOutcome::UpdateAvailable {
            version: format!("v{display}"),
            url,
        }
    } else {
        UpdateCheckOutcome::UpToDate
    }
}

fn winhttp_https_get(host: PCWSTR, path: PCWSTR) -> Result<(u32, Vec<u8>), String> {
    // SAFETY: Standard synchronous WinHTTP HTTPS GET with bounded timeouts and 256 KiB cap.
    unsafe {
        let ua_wide: Vec<u16> = format!("FluentClipboard/{APP_VERSION}")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let session_raw = WinHttpOpen(
            PCWSTR(ua_wide.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session_raw.is_null() {
            return Err("Could not initialize Windows HTTP client".into());
        }
        let session = WinHttpHandle(session_raw);
        let _ = WinHttpSetTimeouts(session.0, 4000, 4000, 5000, 5000);

        let connect_raw = WinHttpConnect(session.0, host, 443, 0);
        if connect_raw.is_null() {
            return Err("Could not connect to update host".into());
        }
        let connect = WinHttpHandle(connect_raw);

        let req_raw = WinHttpOpenRequest(
            connect.0,
            w!("GET"),
            path,
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if req_raw.is_null() {
            return Err("Could not create HTTPS request".into());
        }
        let req = WinHttpHandle(req_raw);

        let headers: Vec<u16> = "Accept: application/vnd.github+json\r\n"
            .encode_utf16()
            .collect();
        WinHttpSendRequest(req.0, Some(&headers), None, 0, 0, 0)
            .map_err(|_| "Could not reach GitHub (check internet connection)".to_string())?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut())
            .map_err(|_| "No response from GitHub".to_string())?;

        let mut status_code: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast()),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|_| "Could not read HTTP status from update server".to_string())?;

        let mut body = Vec::new();
        const MAX_BODY: usize = 256 * 1024;
        loop {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(req.0, &mut avail).is_err() || avail == 0 {
                break;
            }
            let chunk_len = (avail as usize).min(MAX_BODY.saturating_sub(body.len()));
            if chunk_len == 0 {
                break;
            }
            let mut chunk = vec![0u8; chunk_len];
            let mut read: u32 = 0;
            if WinHttpReadData(
                req.0,
                chunk.as_mut_ptr().cast(),
                chunk_len as u32,
                &mut read,
            )
            .is_err()
                || read == 0
            {
                break;
            }
            body.extend_from_slice(&chunk[..read as usize]);
        }

        Ok((status_code, body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_cleanly_and_detects_channel() {
        assert_eq!(parse_semver_tuple("v1.0.0"), Some((1, 0, 0)));
        assert_eq!(parse_semver_tuple("1.2.3-beta.1"), Some((1, 2, 3)));
        assert!(is_newer_version("v1.1.0", "1.0.0"));
        assert!(is_newer_version("1.0.1", "1.0.0"));
        assert!(!is_newer_version("v1.0.0", "1.0.0"));
        assert!(!is_newer_version("v0.9.9", "1.0.0"));
        // Running via cargo test is unpackaged -> Installer channel
        assert_eq!(detect_install_channel(), InstallChannel::Installer);

        // External URL validation must reject non-http(s)/store schemes and malicious release redirects
        assert!(is_safe_external_url(
            "https://github.com/jinsu-2005/Fluent-Clipboard"
        ));
        assert!(is_safe_external_url(STORE_UPDATES_URI));
        assert!(!is_safe_external_url("file:///C:/Windows/System32/cmd.exe"));
        assert!(!is_safe_external_url("javascript:alert(1)"));
        assert_eq!(
            sanitize_release_download_url(Some("https://evil.example/payload.exe")),
            RELEASES_URL
        );
        assert_eq!(
            sanitize_release_download_url(Some(
                "https://github.com/jinsu-2005/Fluent-Clipboard/releases/tag/v1.1.0"
            )),
            "https://github.com/jinsu-2005/Fluent-Clipboard/releases/tag/v1.1.0"
        );
    }
}
