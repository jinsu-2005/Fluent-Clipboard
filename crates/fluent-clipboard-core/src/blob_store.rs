//! Content-addressed disk store for blobs, thumbnails, streaming file snapshots, and materialized restores.

use crate::parsers::sanitize_virtual_filename;
use crate::privacy::{dpapi_decrypt, dpapi_encrypt};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

const STREAM_CHUNK_SIZE: usize = 64 * 1024;
static TMP_NONCE: AtomicU64 = AtomicU64::new(1);

fn unique_tmp_path(parent: &Path, tag: &str) -> PathBuf {
    let seq = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    parent.join(format!(
        ".{tag}_{}_{}_{}.tmp",
        std::process::id(),
        seq,
        nanos
    ))
}

fn validate_hex_hash(hash: &str) -> Result<&str, String> {
    if hash.len() < 8 || hash.len() > 128 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("Invalid content hash '{hash}'"));
    }
    Ok(hash)
}

#[derive(Debug, Clone)]
pub struct BlobStore {
    root: PathBuf,
}

#[derive(Debug, Clone)]
pub struct StoredBlobMeta {
    pub hash: String,
    pub byte_size: u64,
    pub encrypted: bool,
}

impl BlobStore {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, String> {
        let root = root.into();
        fs::create_dir_all(root.join("blobs")).map_err(|e| e.to_string())?;
        fs::create_dir_all(root.join("thumbs")).map_err(|e| e.to_string())?;
        fs::create_dir_all(root.join("materialized")).map_err(|e| e.to_string())?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn safe_hash_parts(hash: &str) -> (&str, String) {
        if validate_hex_hash(hash).is_ok() {
            (&hash[..2], hash.to_string())
        } else {
            let safe: String = hash
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .take(64)
                .collect();
            let clean = if safe.is_empty() {
                "invalid".to_string()
            } else {
                safe
            };
            let prefix = if clean.len() >= 2 { &hash[..0] } else { "" };
            let _ = prefix;
            ("00", clean)
        }
    }

    pub fn blob_path(&self, hash: &str) -> PathBuf {
        self.blob_path_for(hash, false)
    }

    pub fn blob_path_for(&self, hash: &str, encrypted: bool) -> PathBuf {
        let (prefix, clean) = Self::safe_hash_parts(hash);
        let ext = if encrypted { "dpapi" } else { "bin" };
        self.root
            .join("blobs")
            .join(prefix)
            .join(format!("{clean}.{ext}"))
    }

    pub fn thumbnail_path(&self, hash: &str) -> PathBuf {
        let (prefix, clean) = Self::safe_hash_parts(hash);
        self.root
            .join("thumbs")
            .join(prefix)
            .join(format!("{clean}.png"))
    }

    pub fn put_blob(&self, data: &[u8], encrypt_dpapi: bool) -> Result<StoredBlobMeta, String> {
        let hash = blake3::hash(data).to_hex().to_string();
        let dest = self.blob_path_for(&hash, encrypt_dpapi);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }

        if !dest.exists() {
            let parent = dest.parent().unwrap_or(&self.root);
            let tmp = unique_tmp_path(parent, "blob");
            let write_res = if encrypt_dpapi {
                match dpapi_encrypt(data, hash.as_bytes()) {
                    Ok(disk_bytes) => fs::write(&tmp, &disk_bytes).map_err(|e| e.to_string()),
                    Err(e) => Err(e),
                }
            } else {
                fs::write(&tmp, data).map_err(|e| e.to_string())
            };
            if let Err(e) = write_res {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
            if let Err(rename_err) = fs::rename(&tmp, &dest) {
                if !dest.exists() {
                    let copy_res = fs::copy(&tmp, &dest).map(|_| ());
                    let _ = fs::remove_file(&tmp);
                    copy_res.map_err(|e| format!("{rename_err}; copy fallback failed: {e}"))?;
                } else {
                    let _ = fs::remove_file(&tmp);
                }
            }
        }

        Ok(StoredBlobMeta {
            hash,
            byte_size: data.len() as u64,
            encrypted: encrypt_dpapi,
        })
    }

    pub fn get_blob(&self, hash: &str, encrypted: bool) -> Result<Vec<u8>, String> {
        validate_hex_hash(hash)?;
        let primary = self.blob_path_for(hash, encrypted);
        let path = if encrypted && !primary.exists() {
            // Backward compatibility: older vaults stored encrypted blobs under `.bin`.
            let legacy = self.blob_path_for(hash, false);
            if legacy.exists() {
                legacy
            } else {
                primary
            }
        } else {
            primary
        };
        let raw = fs::read(&path)
            .map_err(|e| format!("Failed reading blob {hash} ({}): {e}", path.display()))?;
        if encrypted {
            dpapi_decrypt(&raw, hash.as_bytes())
        } else {
            Ok(raw)
        }
    }

    pub fn put_thumbnail(&self, png_bytes: &[u8]) -> Result<(String, PathBuf), String> {
        let hash = blake3::hash(png_bytes).to_hex().to_string();
        let dest = self.thumbnail_path(&hash);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        if !dest.exists() {
            let parent = dest.parent().unwrap_or(&self.root);
            let tmp = unique_tmp_path(parent, "thumb");
            if let Err(e) = fs::write(&tmp, png_bytes) {
                let _ = fs::remove_file(&tmp);
                return Err(e.to_string());
            }
            if let Err(rename_err) = fs::rename(&tmp, &dest) {
                if !dest.exists() {
                    let copy_res = fs::copy(&tmp, &dest).map(|_| ());
                    let _ = fs::remove_file(&tmp);
                    copy_res.map_err(|e| format!("{rename_err}; copy fallback failed: {e}"))?;
                } else {
                    let _ = fs::remove_file(&tmp);
                }
            }
        }
        Ok((hash, dest))
    }

    /// Streams `src_path` in 64 KiB chunks into content-addressed storage, enforcing `max_bytes` without unbounded RAM usage.
    pub fn snapshot_file_streaming(
        &self,
        src_path: &Path,
        max_bytes: u64,
        encrypt_dpapi: bool,
    ) -> Result<StoredBlobMeta, String> {
        let meta = fs::metadata(src_path)
            .map_err(|e| format!("Snapshot source unavailable ({}): {e}", src_path.display()))?;
        if meta.is_dir() {
            return Err("Directory snapshotting is skipped; file snapshots only".into());
        }
        if meta.len() > max_bytes {
            return Err(format!(
                "File size {} exceeds max_snapshot_bytes {}",
                meta.len(),
                max_bytes
            ));
        }

        if encrypt_dpapi {
            let f = File::open(src_path).map_err(|e| e.to_string())?;
            let mut buf = Vec::with_capacity(meta.len() as usize);
            f.take(max_bytes + 1)
                .read_to_end(&mut buf)
                .map_err(|e| e.to_string())?;
            if buf.len() as u64 > max_bytes {
                return Err("File grew beyond max_snapshot_bytes during read".into());
            }
            return self.put_blob(&buf, true);
        }

        let staging_dir = self.root.join("blobs").join("_staging");
        fs::create_dir_all(&staging_dir).map_err(|e| e.to_string())?;
        let tmp_path = unique_tmp_path(&staging_dir, "snap");

        let mut src = File::open(src_path).map_err(|e| e.to_string())?;
        let mut dst = File::create(&tmp_path).map_err(|e| e.to_string())?;
        let mut hasher = blake3::Hasher::new();
        let mut chunk = vec![0u8; STREAM_CHUNK_SIZE];
        let mut total: u64 = 0;

        loop {
            let n = src.read(&mut chunk).map_err(|e| {
                let _ = fs::remove_file(&tmp_path);
                e.to_string()
            })?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > max_bytes {
                drop(dst);
                let _ = fs::remove_file(&tmp_path);
                return Err(format!("Stream exceeded max_snapshot_bytes ({max_bytes})"));
            }
            hasher.update(&chunk[..n]);
            dst.write_all(&chunk[..n]).map_err(|e| {
                let _ = fs::remove_file(&tmp_path);
                e.to_string()
            })?;
        }
        dst.flush().map_err(|e| e.to_string())?;
        drop(dst);

        let hash = hasher.finalize().to_hex().to_string();
        let final_path = self.blob_path(&hash);
        if let Some(parent) = final_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        if final_path.exists() {
            let _ = fs::remove_file(&tmp_path);
        } else {
            fs::rename(&tmp_path, &final_path)
                .or_else(|_| {
                    let r = fs::copy(&tmp_path, &final_path).map(|_| ());
                    let _ = fs::remove_file(&tmp_path);
                    r
                })
                .map_err(|e| e.to_string())?;
        }

        Ok(StoredBlobMeta {
            hash,
            byte_size: total,
            encrypted: false,
        })
    }

    /// Materializes a stored snapshot blob into a managed restore folder with sanitized filename.
    pub fn materialize_snapshot(
        &self,
        item_id: i64,
        file_name: &str,
        blob_hash: &str,
        encrypted: bool,
    ) -> Result<PathBuf, String> {
        validate_hex_hash(blob_hash)?;
        let safe_name = sanitize_virtual_filename(file_name, 0);
        let item_dir = self
            .root
            .join("materialized")
            .join(format!("item_{item_id}"));
        fs::create_dir_all(&item_dir).map_err(|e| e.to_string())?;
        let dest = item_dir.join(safe_name);

        if encrypted {
            let plain = self.get_blob(blob_hash, true)?;
            fs::write(&dest, &plain).map_err(|e| e.to_string())?;
        } else {
            let src = self.blob_path_for(blob_hash, false);
            if !src.exists() {
                return Err(format!("Snapshot blob missing on disk: {blob_hash}"));
            }
            fs::copy(&src, &dest).map_err(|e| e.to_string())?;
        }
        Ok(dest)
    }

    /// Cleans temporary materialized snapshot directories older than `max_age`.
    pub fn prune_materialized_older_than(&self, max_age: Duration) -> Result<usize, String> {
        let mat_root = self.root.join("materialized");
        if !mat_root.exists() {
            return Ok(0);
        }
        let now = SystemTime::now();
        let mut removed = 0usize;
        for entry in fs::read_dir(&mat_root).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            let expired = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|mtime| now.duration_since(mtime).ok())
                .map(|age| age >= max_age)
                .unwrap_or(max_age.is_zero());
            if expired {
                if path.is_dir() {
                    if fs::remove_dir_all(&path).is_ok() {
                        removed += 1;
                    }
                } else if fs::remove_file(&path).is_ok() {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    pub fn delete_blob_if_exists(&self, hash: &str) {
        let _ = fs::remove_file(self.blob_path_for(hash, false));
        let _ = fs::remove_file(self.blob_path_for(hash, true));
    }

    pub fn delete_blob_variant_if_exists(&self, hash: &str, encrypted: bool) {
        let _ = fs::remove_file(self.blob_path_for(hash, encrypted));
    }

    pub fn delete_thumb_if_exists(&self, hash: &str) {
        let p = self.thumbnail_path(hash);
        let _ = fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_content_addressed_and_dpapi_encrypted_blobs_and_streams_snapshots() {
        let dir = std::env::temp_dir().join("fluent_clipboard_test_blob_store");
        let _ = std::fs::remove_dir_all(&dir);
        let store = BlobStore::new(&dir).expect("init blob store");

        let plain = b"Sensitive or large clipboard payload 0123456789";
        let meta_enc = store.put_blob(plain, true).expect("put encrypted blob");
        assert!(meta_enc.encrypted);

        let prefix = &meta_enc.hash[..2];
        let raw_on_disk = std::fs::read(
            dir.join("blobs")
                .join(prefix)
                .join(format!("{}.dpapi", meta_enc.hash)),
        )
        .expect("encrypted blob file on disk");
        assert!(
            !raw_on_disk.windows(12).any(|w| w == b"Sensitive or"),
            "Plaintext must not appear in DPAPI encrypted blob on disk!"
        );

        let roundtrip = store
            .get_blob(&meta_enc.hash, true)
            .expect("decrypt DPAPI blob");
        assert_eq!(roundtrip, plain);

        // Storing identical content plaintext must NOT collide with or corrupt the DPAPI blob!
        let meta_plain = store.put_blob(plain, false).expect("put plaintext blob");
        assert_eq!(meta_plain.hash, meta_enc.hash);
        assert!(!meta_plain.encrypted);
        assert_eq!(store.get_blob(&meta_plain.hash, false).unwrap(), plain);
        assert_eq!(store.get_blob(&meta_enc.hash, true).unwrap(), plain);

        // Path-traversal hashes must be rejected on read
        assert!(store.get_blob("../../etc/passwd", false).is_err());

        let src_file = dir.join("sample_doc.txt");
        std::fs::write(&src_file, b"Important file snapshot body").unwrap();
        assert!(store.snapshot_file_streaming(&src_file, 5, false).is_err());
        let snap = store
            .snapshot_file_streaming(&src_file, 1024, false)
            .expect("snapshot within limit");
        let mat = store
            .materialize_snapshot(42, "sample_doc.txt", &snap.hash, false)
            .expect("materialize snapshot");
        assert_eq!(
            std::fs::read(&mat).unwrap(),
            b"Important file snapshot body"
        );

        let pruned = store
            .prune_materialized_older_than(Duration::ZERO)
            .expect("prune materialized");
        assert!(pruned >= 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
