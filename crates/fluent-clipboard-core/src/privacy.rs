//! Privacy policy enforcement, app exclusion, advisory secret detection, and Windows DPAPI encryption.

use std::path::Path;
use windows::core::PWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

pub fn is_app_excluded(source_app: &str, excluded: &[String]) -> bool {
    let trimmed = source_app.trim();
    if trimmed.is_empty() {
        return false;
    }
    let full_lower = trimmed.to_ascii_lowercase();
    let base_lower = Path::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    let stem_lower = base_lower.strip_suffix(".exe").unwrap_or(&base_lower);

    excluded.iter().any(|entry| {
        let pat = entry.trim().to_ascii_lowercase();
        let pat_stem = pat.strip_suffix(".exe").unwrap_or(&pat);
        if pat.is_empty() {
            return false;
        }
        if pat == base_lower || pat == full_lower || pat_stem == stem_lower {
            return true;
        }
        if pat.contains('\\') || pat.contains('/') {
            let norm_pat = pat.replace('/', "\\");
            let norm_full = full_lower.replace('/', "\\");
            norm_full == norm_pat || norm_full.ends_with(&format!("\\{norm_pat}"))
        } else {
            false
        }
    })
}

/// Advisory sensitive-content heuristic. Cannot identify every secret; complements OS exclusion signals.
pub fn detect_sensitive_text(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() || t.len() > 65_536 {
        return false;
    }

    if t.contains("-----BEGIN ") && t.contains("PRIVATE KEY-----") {
        return true;
    }

    for token in t.split(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '=') {
        if (token.starts_with("sk-") && token.len() >= 28)
            || (token.starts_with("sk_live_") && token.len() >= 24)
            || (token.starts_with("ghp_") && token.len() >= 36)
            || (token.starts_with("github_pat_") && token.len() >= 40)
            || (token.starts_with("xoxb-") && token.len() >= 24)
            || (token.starts_with("xoxp-") && token.len() >= 24)
            || (token.starts_with("AIzaSy") && token.len() >= 35)
            || (token.starts_with("AKIA")
                && token.len() == 20
                && token
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
        {
            return true;
        }
    }

    let lower = t.to_ascii_lowercase();
    (lower.contains("api_key=") || lower.contains("apikey=") || lower.contains("client_secret="))
        && t.len() >= 24
}

/// Encrypts `plaintext` using Windows DPAPI scoped to the current logged-in Windows user + per-item `entropy`.
pub fn dpapi_encrypt(plaintext: &[u8], entropy: &[u8]) -> Result<Vec<u8>, String> {
    let pt_len = u32::try_from(plaintext.len())
        .map_err(|_| "DPAPI plaintext exceeds 4 GiB Win32 limit".to_string())?;
    let ent_len = u32::try_from(entropy.len())
        .map_err(|_| "DPAPI entropy exceeds 4 GiB Win32 limit".to_string())?;
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: pt_len,
        pbData: plaintext.as_ptr() as *mut u8,
    };
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: ent_len,
        pbData: entropy.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();

    // SAFETY: Input blobs outlive the synchronous Win32 call; output pbData is copied and freed with LocalFree.
    unsafe {
        CryptProtectData(
            &in_blob,
            PWSTR::null(),
            if entropy.is_empty() {
                None
            } else {
                Some(&entropy_blob)
            },
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .map_err(|e| format!("CryptProtectData failed: {e}"))?;

        let out = if out_blob.pbData.is_null() || out_blob.cbData == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec()
        };
        if !out_blob.pbData.is_null() {
            let _ = LocalFree(Some(HLOCAL(out_blob.pbData.cast())));
        }
        Ok(out)
    }
}

/// Decrypts a Windows DPAPI blob using the matching `entropy`.
pub fn dpapi_decrypt(ciphertext: &[u8], entropy: &[u8]) -> Result<Vec<u8>, String> {
    if ciphertext.is_empty() {
        return Err("Empty DPAPI ciphertext".to_string());
    }
    let ct_len = u32::try_from(ciphertext.len())
        .map_err(|_| "DPAPI ciphertext exceeds 4 GiB Win32 limit".to_string())?;
    let ent_len = u32::try_from(entropy.len())
        .map_err(|_| "DPAPI entropy exceeds 4 GiB Win32 limit".to_string())?;
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: ct_len,
        pbData: ciphertext.as_ptr() as *mut u8,
    };
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: ent_len,
        pbData: entropy.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();

    // SAFETY: Input blobs outlive CryptUnprotectData; output buffer is copied and freed with LocalFree.
    unsafe {
        CryptUnprotectData(
            &in_blob,
            None,
            if entropy.is_empty() {
                None
            } else {
                Some(&entropy_blob)
            },
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .map_err(|e| format!("CryptUnprotectData failed: {e}"))?;

        let out = if out_blob.pbData.is_null() || out_blob.cbData == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize).to_vec()
        };
        if !out_blob.pbData.is_null() {
            let _ = LocalFree(Some(HLOCAL(out_blob.pbData.cast())));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_excluded_executables_case_insensitively_by_path_or_basename() {
        let list = vec![
            "KeePassXC.exe".to_string(),
            "1password.exe".to_string(),
            "Bitwarden".to_string(),
        ];
        assert!(is_app_excluded(
            r"C:\Program Files\KeePassXC\keepassxc.exe",
            &list
        ));
        assert!(is_app_excluded("1PASSWORD.EXE", &list));
        assert!(is_app_excluded(r"C:\Apps\Bitwarden\Bitwarden.exe", &list));
        assert!(!is_app_excluded(r"C:\Windows\notepad.exe", &list));
        assert!(
            !is_app_excluded(r"C:\Tools\my_bitwarden.exe", &list),
            "Partial executable suffix must NOT false-positive"
        );
        assert!(!is_app_excluded(r"C:\Tools\not_1password.exe", &list));
    }

    #[test]
    fn detects_common_high_risk_secret_patterns_advisory() {
        assert!(detect_sensitive_text(
            "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC..."
        ));
        assert!(detect_sensitive_text(
            "OPENAI_API_KEY=sk-proj-AbCdEfGhIjKlMnOpQrStUvWxYz123456"
        ));
        assert!(detect_sensitive_text(
            "ghp_1234567890abcdefghijklmnopqrstuvwxyzAB"
        ));
        assert!(!detect_sensitive_text(
            "Regular shopping list: milk, bread, coffee"
        ));
    }

    #[test]
    fn dpapi_encrypts_and_decrypts_with_entropy_and_rejects_wrong_entropy() {
        let secret = b"Fluent Clipboard local DPAPI protected payload";
        let entropy = b"item-salt-012345";
        let ct = dpapi_encrypt(secret, entropy).expect("DPAPI encrypt should succeed");
        assert_ne!(ct.as_slice(), secret);
        let pt = dpapi_decrypt(&ct, entropy).expect("DPAPI decrypt should succeed");
        assert_eq!(pt.as_slice(), secret);
        assert!(dpapi_decrypt(&ct, b"wrong-salt-99999").is_err());
    }
}
