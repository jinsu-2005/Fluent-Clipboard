//! SQLite + verified FTS5 persistent metadata store with deduplication, collections, retention, and online backup.

use crate::blob_store::BlobStore;
use crate::model::{CapturedClip, ContentCategory, FormatKind, PrivacyConfig};
use rusqlite::backup::Backup;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const INLINE_BLOB_THRESHOLD: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SidebarFilter {
    All,
    Text,
    Images,
    Screenshots,
    Files,
    Videos,
    Links,
    Favorites,
    Pinned,
    Collection(i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionMode {
    OpenOnDemand,
    PersistentBounded,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionRecord {
    pub id: i64,
    pub name: String,
    pub color: String,
    pub item_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryItemSummary {
    pub id: i64,
    pub category: ContentCategory,
    pub title: String,
    pub text_preview: String,
    pub source_app: String,
    pub source_url: String,
    pub byte_size: u64,
    pub image_width: u32,
    pub image_height: u32,
    pub file_count: u32,
    pub is_pinned: bool,
    pub is_favorite: bool,
    pub is_sensitive: bool,
    pub cloud_restricted: bool,
    pub has_snapshot: bool,
    pub collection_id: Option<i64>,
    pub copy_count: u32,
    pub created_at_ms: i64,
    pub last_copied_at_ms: i64,
    pub date_group: String,
    pub thumb_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredFileDetail {
    pub id: i64,
    pub ordinal: usize,
    pub original_path: String,
    pub file_name: String,
    pub extension: String,
    pub is_dir: bool,
    pub is_video: bool,
    pub file_size: u64,
    pub exists_now: bool,
    pub snapshot_blob_hash: Option<String>,
    pub snapshot_encrypted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredRepresentationMeta {
    pub kind: FormatKind,
    pub format_name: String,
    pub inline_data: Option<Vec<u8>>,
    pub blob_hash: Option<String>,
    pub thumb_hash: Option<String>,
    pub byte_size: u64,
    pub is_encrypted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryItemDetail {
    pub summary: HistoryItemSummary,
    pub representations: Vec<StoredRepresentationMeta>,
    pub files: Vec<StoredFileDetail>,
    pub primary_image_path: Option<String>,
    pub primary_image_blob_hash: Option<String>,
    pub primary_image_encrypted: bool,
    pub has_rich_text: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionPolicy {
    pub max_unpinned_items: usize,
    pub auto_expire_days: Option<u32>,
    pub sensitive_expire_minutes: Option<u32>,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            max_unpinned_items: 10_000,
            auto_expire_days: Some(90),
            sensitive_expire_minutes: Some(30),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionBenchmarkResult {
    pub on_demand_write_total_ms: f64,
    pub persistent_write_total_ms: f64,
    pub on_demand_search_avg_us: f64,
    pub persistent_search_avg_us: f64,
}

pub struct VaultStorage {
    vault_dir: PathBuf,
    db_path: PathBuf,
    blobs: BlobStore,
    persistent_conn: Option<Mutex<Connection>>,
    ui_session_conn: Mutex<Option<Connection>>,
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn date_group_label(is_pinned: bool, ts_ms: i64, now_ms: i64) -> String {
    if is_pinned {
        return "Pinned".to_string();
    }
    let delta_ms = (now_ms - ts_ms).max(0);
    let day_ms: i64 = 86_400_000;
    if delta_ms < day_ms {
        "Today".to_string()
    } else if delta_ms < 2 * day_ms {
        "Yesterday".to_string()
    } else if delta_ms < 7 * day_ms {
        "Last 7 Days".to_string()
    } else {
        "Earlier".to_string()
    }
}

/// Converts arbitrary user search text into a punctuation-safe FTS5 prefix query.
pub fn sanitize_fts5_query(raw: &str) -> Option<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for ch in raw.chars() {
        // Keep Unicode letters, combining marks (Latin diacritics, Tamil/Hindi/Indic/Thai vowel signs), and digits
        if ch.is_alphanumeric()
            || ch == '_'
            || ('\u{0300}'..='\u{036F}').contains(&ch)
            || ('\u{0900}'..='\u{0EFF}').contains(&ch)
        {
            cur.push(ch);
        } else if !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    if tokens.is_empty() {
        return None;
    }
    let limited: Vec<String> = tokens.into_iter().take(12).collect();
    let last_idx = limited.len() - 1;
    let joined = limited
        .into_iter()
        .enumerate()
        .map(|(i, t)| {
            let escaped = t.replace('"', "");
            if i == last_idx {
                format!("\"{escaped}\"*")
            } else {
                format!("\"{escaped}\"")
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ");
    Some(joined)
}

fn open_configured_sqlite(db_path: &Path) -> Result<Connection, String> {
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let conn = Connection::open(db_path).map_err(|e| format!("SQLite open failed: {e}"))?;
    conn.busy_timeout(Duration::from_millis(2500))
        .map_err(|e| e.to_string())?;
    conn.execute_batch(
        "PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA cache_size = -384;
         PRAGMA temp_store = FILE;
         PRAGMA mmap_size = 0;",
    )
    .map_err(|e| format!("SQLite PRAGMA setup failed: {e}"))?;
    Ok(conn)
}

fn open_readonly_bounded_sqlite(db_path: &Path) -> Result<Connection, String> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags)
        .map_err(|e| format!("SQLite RO open failed: {e}"))?;
    conn.busy_timeout(Duration::from_millis(2500))
        .map_err(|e| e.to_string())?;
    conn.execute_batch(
        "PRAGMA cache_size = -512;
         PRAGMA temp_store = FILE;
         PRAGMA mmap_size = 0;
         PRAGMA query_only = ON;",
    )
    .map_err(|e| format!("SQLite RO PRAGMA setup failed: {e}"))?;
    Ok(conn)
}

fn verify_and_migrate(conn: &Connection) -> Result<(), String> {
    let fts5_enabled: i32 = conn
        .query_row("SELECT sqlite_compileoption_used('ENABLE_FTS5')", [], |r| {
            r.get(0)
        })
        .map_err(|e| format!("Failed checking ENABLE_FTS5: {e}"))?;
    if fts5_enabled != 1 {
        return Err("Compiled SQLite build does not have ENABLE_FTS5 enabled".into());
    }

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at INTEGER NOT NULL
        );",
    )
    .map_err(|e| e.to_string())?;

    let current_ver: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;

    if current_ver < 1 {
        conn.execute_batch(
            "BEGIN;
            CREATE TABLE IF NOT EXISTS app_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS collections (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS items (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                content_hash TEXT NOT NULL UNIQUE,
                category TEXT NOT NULL,
                title TEXT NOT NULL,
                text_preview TEXT NOT NULL DEFAULT '',
                search_body TEXT NOT NULL DEFAULT '',
                source_app TEXT NOT NULL DEFAULT '',
                source_url TEXT NOT NULL DEFAULT '',
                clipboard_seq INTEGER NOT NULL DEFAULT 0,
                byte_size INTEGER NOT NULL DEFAULT 0,
                image_width INTEGER NOT NULL DEFAULT 0,
                image_height INTEGER NOT NULL DEFAULT 0,
                file_count INTEGER NOT NULL DEFAULT 0,
                is_pinned INTEGER NOT NULL DEFAULT 0,
                is_favorite INTEGER NOT NULL DEFAULT 0,
                is_sensitive INTEGER NOT NULL DEFAULT 0,
                cloud_restricted INTEGER NOT NULL DEFAULT 0,
                has_snapshot INTEGER NOT NULL DEFAULT 0,
                collection_id INTEGER REFERENCES collections(id) ON DELETE SET NULL,
                thumb_hash TEXT,
                copy_count INTEGER NOT NULL DEFAULT 1,
                created_at INTEGER NOT NULL,
                last_copied_at INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_items_timeline ON items(is_pinned DESC, last_copied_at DESC);
            CREATE INDEX IF NOT EXISTS idx_items_cat_time ON items(category, is_pinned DESC, last_copied_at DESC);
            CREATE INDEX IF NOT EXISTS idx_items_fav ON items(is_favorite, last_copied_at DESC) WHERE is_favorite = 1;
            CREATE INDEX IF NOT EXISTS idx_items_col ON items(collection_id, last_copied_at DESC) WHERE collection_id IS NOT NULL;

            CREATE TABLE IF NOT EXISTS item_representations (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
                format_kind TEXT NOT NULL,
                format_name TEXT NOT NULL,
                inline_data BLOB,
                blob_hash TEXT,
                thumb_hash TEXT,
                byte_size INTEGER NOT NULL,
                is_encrypted INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_repr_item ON item_representations(item_id);

            CREATE TABLE IF NOT EXISTS item_files (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
                ordinal INTEGER NOT NULL,
                original_path TEXT NOT NULL,
                file_name TEXT NOT NULL,
                extension TEXT NOT NULL,
                is_dir INTEGER NOT NULL DEFAULT 0,
                is_video INTEGER NOT NULL DEFAULT 0,
                file_size INTEGER NOT NULL DEFAULT 0,
                modified_at INTEGER NOT NULL DEFAULT 0,
                snapshot_blob_hash TEXT,
                snapshot_encrypted INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_files_item ON item_files(item_id, ordinal);

            CREATE VIRTUAL TABLE IF NOT EXISTS items_fts USING fts5(
                title,
                search_body,
                source_app,
                content='',
                contentless_delete=1,
                tokenize='unicode61 remove_diacritics 0'
            );

            INSERT INTO schema_migrations(version, applied_at) VALUES (1, strftime('%s','now') * 1000);
            COMMIT;",
        )
        .map_err(|e| format!("Migration v1 failed: {e}"))?;
    }

    if current_ver < 2 {
        conn.execute_batch(
            "BEGIN;
            CREATE INDEX IF NOT EXISTS idx_items_fts_cover
                ON items(id, category, is_pinned, is_favorite, collection_id, last_copied_at DESC);
            UPDATE items SET search_body = '' WHERE search_body != '';
            INSERT INTO schema_migrations(version, applied_at) VALUES (2, strftime('%s','now') * 1000);
            COMMIT;",
        )
        .map_err(|e| format!("Migration v2 failed: {e}"))?;
    }

    if current_ver < 3 {
        conn.execute_batch(
            "BEGIN;
            CREATE INDEX IF NOT EXISTS idx_items_special
                ON items(id) WHERE is_pinned = 1 OR copy_count > 1;
            INSERT INTO items_fts(items_fts, rank) VALUES('automerge', 2);
            INSERT INTO items_fts(items_fts) VALUES('optimize');
            INSERT INTO schema_migrations(version, applied_at) VALUES (3, strftime('%s','now') * 1000);
            COMMIT;",
        )
        .map_err(|e| format!("Migration v3 failed: {e}"))?;
    }

    if current_ver < 4 {
        let has_color: bool = conn
            .prepare("PRAGMA table_info(collections)")
            .and_then(|mut s| {
                let rows = s.query_map([], |r| r.get::<_, String>(1))?;
                let cols: Vec<String> = rows.flatten().collect();
                Ok(cols.iter().any(|c| c == "color"))
            })
            .unwrap_or(false);
        if !has_color {
            conn.execute_batch(
                "ALTER TABLE collections ADD COLUMN color TEXT NOT NULL DEFAULT '#38bdf8';",
            )
            .map_err(|e| format!("Migration v4 alter failed: {e}"))?;
        }
        conn.execute(
            "INSERT INTO schema_migrations(version, applied_at) VALUES (4, strftime('%s','now') * 1000)",
            [],
        )
        .map_err(|e| format!("Migration v4 record failed: {e}"))?;
    }

    if current_ver < 5 {
        let ext_list: String = crate::parsers::IMAGE_FILE_EXTENSIONS
            .iter()
            .map(|e| format!("'{e}'"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "BEGIN;
            UPDATE items
            SET category = 'image'
            WHERE category = 'files'
              AND EXISTS (SELECT 1 FROM item_files f WHERE f.item_id = items.id)
              AND NOT EXISTS (
                  SELECT 1 FROM item_files f
                  WHERE f.item_id = items.id
                    AND (f.is_dir != 0 OR LOWER(f.extension) NOT IN ({ext_list}))
              );
            INSERT INTO schema_migrations(version, applied_at) VALUES (5, strftime('%s','now') * 1000);
            COMMIT;"
        );
        conn.execute_batch(&sql)
            .map_err(|e| format!("Migration v5 reclassify image files failed: {e}"))?;
    }

    Ok(())
}

const DB_FILENAME: &str = "fluent-clipboard.db";
const LEGACY_DB_FILENAME: &str = "clipvault.db";

/// Migrates a legacy `clipvault.db` (and its WAL/SHM sidecars) to `fluent-clipboard.db`
/// automatically on first open so existing users keep 100% of their saved clipboard history.
fn migrate_legacy_db_if_needed(vault_dir: &Path) {
    let target = vault_dir.join(DB_FILENAME);
    let legacy = vault_dir.join(LEGACY_DB_FILENAME);
    if target.exists() || !legacy.exists() {
        return;
    }
    if fs::rename(&legacy, &target).is_ok() {
        for suffix in ["-wal", "-shm"] {
            let leg_side = vault_dir.join(format!("{LEGACY_DB_FILENAME}{suffix}"));
            let tgt_side = vault_dir.join(format!("{DB_FILENAME}{suffix}"));
            if leg_side.exists() && !tgt_side.exists() {
                let _ = fs::rename(&leg_side, &tgt_side);
            }
        }
    }
}

impl VaultStorage {
    pub fn open(vault_dir: &Path, mode: ConnectionMode) -> Result<Self, String> {
        fs::create_dir_all(vault_dir).map_err(|e| e.to_string())?;
        migrate_legacy_db_if_needed(vault_dir);
        let db_path = vault_dir.join(DB_FILENAME);
        let blobs = BlobStore::new(vault_dir)?;

        let init_conn = open_configured_sqlite(&db_path)?;
        init_conn
            .execute_batch("PRAGMA journal_mode = WAL;")
            .map_err(|e| format!("SQLite WAL init failed: {e}"))?;
        verify_and_migrate(&init_conn)?;

        let persistent_conn = match mode {
            ConnectionMode::PersistentBounded => Some(Mutex::new(init_conn)),
            ConnectionMode::OpenOnDemand => {
                drop(init_conn);
                None
            }
        };

        Ok(Self {
            vault_dir: vault_dir.to_path_buf(),
            db_path,
            blobs,
            persistent_conn,
            ui_session_conn: Mutex::new(None),
        })
    }

    /// Opens a read-only WAL SQLite handle with a bounded 512 KiB page cache (`mmap_size = 0`)
    /// intended for `fluent-clipboard-ui.exe` during its lifetime, returning all RAM on process exit.
    pub fn open_read_only_bounded(vault_dir: &Path) -> Result<Self, String> {
        let primary = vault_dir.join(DB_FILENAME);
        let db_path = if primary.exists() {
            primary
        } else {
            let legacy = vault_dir.join(LEGACY_DB_FILENAME);
            if legacy.exists() {
                legacy
            } else {
                primary
            }
        };
        let blobs = BlobStore::new(vault_dir)?;
        let ro_conn = open_readonly_bounded_sqlite(&db_path)?;
        Ok(Self {
            vault_dir: vault_dir.to_path_buf(),
            db_path,
            blobs,
            persistent_conn: Some(Mutex::new(ro_conn)),
            ui_session_conn: Mutex::new(None),
        })
    }

    /// Toggles a UI-session-scoped bounded read connection (`cache_size = -512; mmap_size = 0`)
    /// while `fluent-clipboard-ui.exe` is active; releases it immediately when the UI closes so idle daemon stays `OpenOnDemand`.
    pub fn set_ui_session_active(&self, active: bool) {
        if self.persistent_conn.is_some() {
            return;
        }
        let Ok(mut guard) = self.ui_session_conn.lock() else {
            return;
        };
        if active {
            if guard.is_none() {
                if let Ok(conn) = open_readonly_bounded_sqlite(&self.db_path) {
                    *guard = Some(conn);
                }
            }
        } else {
            *guard = None;
        }
    }

    pub fn is_ui_session_active(&self) -> bool {
        self.ui_session_conn
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    pub fn vault_dir(&self) -> &Path {
        &self.vault_dir
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Compacts FTS5 inverted-index segments and runs a passive WAL checkpoint for sub-2ms queries.
    pub fn optimize_search_index(&self) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute_batch(
                "INSERT INTO items_fts(items_fts) VALUES('optimize');
                 PRAGMA wal_checkpoint(PASSIVE);",
            )
            .map_err(|e| format!("FTS5 optimize failed: {e}"))
        })
    }

    pub fn blobs(&self) -> &BlobStore {
        &self.blobs
    }

    fn with_conn<T, F>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce(&mut Connection) -> Result<T, String>,
    {
        if let Some(ref mtx) = self.persistent_conn {
            let mut guard = mtx
                .lock()
                .map_err(|_| "SQLite mutex poisoned".to_string())?;
            f(&mut guard)
        } else {
            let mut conn = open_configured_sqlite(&self.db_path)?;
            f(&mut conn)
        }
    }

    fn with_read_conn<T, F>(&self, f: F) -> Result<T, String>
    where
        F: FnOnce(&Connection) -> Result<T, String>,
    {
        if let Some(ref mtx) = self.persistent_conn {
            let guard = mtx
                .lock()
                .map_err(|_| "SQLite mutex poisoned".to_string())?;
            return f(&guard);
        }
        if let Ok(guard) = self.ui_session_conn.lock() {
            if let Some(ref ro_conn) = *guard {
                return f(ro_conn);
            }
        }
        let conn = open_configured_sqlite(&self.db_path)?;
        f(&conn)
    }

    pub fn load_privacy_config(&self) -> Result<PrivacyConfig, String> {
        self.with_read_conn(|conn| {
            let json_opt: Option<String> = conn
                .query_row(
                    "SELECT value FROM app_settings WHERE key = 'privacy_config'",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            match json_opt {
                Some(j) => serde_json::from_str(&j).map_err(|e| e.to_string()),
                None => Ok(PrivacyConfig::default()),
            }
        })
    }

    pub fn save_privacy_config(&self, cfg: &PrivacyConfig) -> Result<(), String> {
        let json = serde_json::to_string(cfg).map_err(|e| e.to_string())?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO app_settings(key, value) VALUES ('privacy_config', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![json],
            )
            .map_err(|e| e.to_string())?;
            Ok(())
        })
    }

    pub fn load_setting(&self, key: &str) -> Result<Option<String>, String> {
        self.with_read_conn(|conn| {
            conn.query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())
        })
    }

    pub fn save_setting(&self, key: &str, value: &str) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO app_settings(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(|e| e.to_string())?;
            Ok(())
        })
    }

    pub fn ingest_clip(
        &self,
        clip: &CapturedClip,
        policy: &PrivacyConfig,
        snapshot_files: bool,
    ) -> Result<i64, String> {
        let encrypt = policy.encrypt_blobs_dpapi || clip.is_sensitive;

        self.with_conn(|conn| {
            // Fast deduplication check by canonical content_hash
            let existing_id: Option<i64> = conn
                .query_row(
                    "SELECT id FROM items WHERE content_hash = ?1",
                    params![clip.content_hash],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;

            if let Some(id) = existing_id {
                conn.execute(
                    "UPDATE items
                     SET copy_count = copy_count + 1,
                         last_copied_at = ?1,
                         clipboard_seq = ?2,
                         source_app = CASE WHEN ?3 != '' THEN ?3 ELSE source_app END
                     WHERE id = ?4",
                    params![
                        clip.captured_at_ms,
                        clip.clipboard_seq as i64,
                        clip.source_app,
                        id
                    ],
                )
                .map_err(|e| e.to_string())?;
                return Ok(id);
            }

            // Prepare blobs and thumbnails on disk BEFORE opening the SQLite write transaction
            struct PreparedRepr {
                kind: FormatKind,
                format_name: String,
                inline_data: Option<Vec<u8>>,
                blob_hash: Option<String>,
                thumb_hash: Option<String>,
                byte_size: u64,
                is_encrypted: bool,
            }

            let mut primary_thumb_hash: Option<String> = None;
            let mut prepared_reprs = Vec::with_capacity(clip.representations.len());

            for rep in &clip.representations {
                let thumb_hash = if let Some(ref tpng) = rep.thumb_png {
                    let (th, _) = self.blobs.put_thumbnail(tpng)?;
                    if primary_thumb_hash.is_none() {
                        primary_thumb_hash = Some(th.clone());
                    }
                    Some(th)
                } else {
                    None
                };

                let force_external = encrypt
                    || rep.data.len() > INLINE_BLOB_THRESHOLD
                    || matches!(rep.kind, FormatKind::Png | FormatKind::Dib);

                if force_external {
                    let stored = self.blobs.put_blob(&rep.data, encrypt)?;
                    prepared_reprs.push(PreparedRepr {
                        kind: rep.kind,
                        format_name: rep.format_name.clone(),
                        inline_data: None,
                        blob_hash: Some(stored.hash),
                        thumb_hash,
                        byte_size: stored.byte_size,
                        is_encrypted: stored.encrypted,
                    });
                } else {
                    prepared_reprs.push(PreparedRepr {
                        kind: rep.kind,
                        format_name: rep.format_name.clone(),
                        inline_data: Some(rep.data.clone()),
                        blob_hash: None,
                        thumb_hash,
                        byte_size: rep.data.len() as u64,
                        is_encrypted: false,
                    });
                }
            }

            let mut prepared_snaps: Vec<Option<(String, bool)>> =
                Vec::with_capacity(clip.files.len());
            let mut any_snapshot = false;
            for f in &clip.files {
                if let Some(ref staged) = f.staged_snapshot_path {
                    // Virtual file already streamed to staging file by OLE subsystem
                    if let Ok(meta) =
                        self.blobs
                            .snapshot_file_streaming(staged, policy.max_snapshot_bytes, encrypt)
                    {
                        any_snapshot = true;
                        prepared_snaps.push(Some((meta.hash, meta.encrypted)));
                        let _ = fs::remove_file(staged);
                        continue;
                    }
                }
                if snapshot_files && f.exists && !f.is_dir {
                    if let Ok(meta) = self.blobs.snapshot_file_streaming(
                        Path::new(&f.original_path),
                        policy.max_snapshot_bytes,
                        encrypt,
                    ) {
                        any_snapshot = true;
                        prepared_snaps.push(Some((meta.hash, meta.encrypted)));
                        continue;
                    }
                }
                prepared_snaps.push(None);
            }

            // Redact plaintext preview & FTS5 tokens whenever item is marked sensitive!
            let stored_preview = if clip.is_sensitive {
                "[Protected Sensitive Item — Restorable via DPAPI]".to_string()
            } else {
                clip.text_preview.clone()
            };
            let fts_title = if clip.is_sensitive {
                ""
            } else {
                clip.title.as_str()
            };
            let fts_body = if clip.is_sensitive {
                ""
            } else {
                clip.search_body.as_str()
            };

            let tx = conn.transaction().map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT INTO items (
                    content_hash, category, title, text_preview, search_body, source_app,
                    source_url, clipboard_seq, byte_size, image_width, image_height,
                    file_count, is_sensitive, cloud_restricted, has_snapshot, thumb_hash,
                    created_at, last_copied_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
                params![
                    clip.content_hash,
                    clip.category.as_str(),
                    clip.title,
                    stored_preview,
                    "",
                    clip.source_app,
                    clip.source_url,
                    clip.clipboard_seq as i64,
                    clip.total_byte_size as i64,
                    clip.image_width as i64,
                    clip.image_height as i64,
                    clip.files.len() as i64,
                    i32::from(clip.is_sensitive),
                    i32::from(clip.cloud_restricted),
                    i32::from(any_snapshot),
                    primary_thumb_hash,
                    clip.captured_at_ms,
                    clip.captured_at_ms,
                ],
            )
            .map_err(|e| e.to_string())?;
            let item_id = tx.last_insert_rowid();

            if !clip.is_sensitive {
                tx.execute(
                    "INSERT INTO items_fts(rowid, title, search_body, source_app)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![item_id, fts_title, fts_body, clip.source_app],
                )
                .map_err(|e| e.to_string())?;
            }

            for pr in prepared_reprs {
                tx.execute(
                    "INSERT INTO item_representations (
                        item_id, format_kind, format_name, inline_data, blob_hash, thumb_hash, byte_size, is_encrypted
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        item_id,
                        pr.kind.as_str(),
                        pr.format_name,
                        pr.inline_data,
                        pr.blob_hash,
                        pr.thumb_hash,
                        pr.byte_size as i64,
                        i32::from(pr.is_encrypted),
                    ],
                )
                .map_err(|e| e.to_string())?;
            }

            for (idx, f) in clip.files.iter().enumerate() {
                let (snap_hash, snap_enc) = match &prepared_snaps[idx] {
                    Some((h, enc)) => (Some(h.as_str()), i32::from(*enc)),
                    None => (None, 0),
                };
                tx.execute(
                    "INSERT INTO item_files (
                        item_id, ordinal, original_path, file_name, extension,
                        is_dir, is_video, file_size, modified_at, snapshot_blob_hash, snapshot_encrypted
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        item_id,
                        idx as i64,
                        f.original_path,
                        f.file_name,
                        f.extension,
                        i32::from(f.is_dir),
                        i32::from(f.is_video),
                        f.file_size as i64,
                        f.modified_at_ms,
                        snap_hash,
                        snap_enc,
                    ],
                )
                .map_err(|e| e.to_string())?;
            }

            tx.commit().map_err(|e| e.to_string())?;
            Ok(item_id)
        })
    }

    fn filter_sql_clause(filter: SidebarFilter) -> (&'static str, Option<i64>) {
        match filter {
            SidebarFilter::All => ("1=1", None),
            SidebarFilter::Text => ("i.category = 'text'", None),
            SidebarFilter::Images => ("i.category IN ('image', 'screenshot')", None),
            SidebarFilter::Screenshots => ("i.category = 'screenshot'", None),
            SidebarFilter::Files => ("i.category IN ('files', 'videos')", None),
            SidebarFilter::Videos => ("i.category = 'videos'", None),
            SidebarFilter::Links => ("i.category = 'links'", None),
            SidebarFilter::Favorites => ("i.is_favorite = 1", None),
            SidebarFilter::Pinned => ("i.is_pinned = 1", None),
            SidebarFilter::Collection(cid) => ("i.collection_id = ?3", Some(cid)),
        }
    }

    fn map_summary_row(
        &self,
        r: &rusqlite::Row<'_>,
        now_ms: i64,
    ) -> rusqlite::Result<HistoryItemSummary> {
        let is_pinned = r.get::<_, i32>(11)? != 0;
        let last_copied_at_ms: i64 = r.get(18)?;
        let thumb_hash: Option<String> = r.get(19)?;
        let thumb_path = thumb_hash
            .as_deref()
            .map(|h| self.blobs.thumbnail_path(h).to_string_lossy().into_owned());
        Ok(HistoryItemSummary {
            id: r.get(0)?,
            category: ContentCategory::from_db(&r.get::<_, String>(1)?),
            title: r.get(2)?,
            text_preview: r.get(3)?,
            source_app: r.get(4)?,
            source_url: r.get(5)?,
            byte_size: r.get::<_, i64>(6)?.max(0) as u64,
            image_width: r.get::<_, i64>(7)?.max(0) as u32,
            image_height: r.get::<_, i64>(8)?.max(0) as u32,
            file_count: r.get::<_, i64>(9)?.max(0) as u32,
            collection_id: r.get(10)?,
            is_pinned,
            is_favorite: r.get::<_, i32>(12)? != 0,
            is_sensitive: r.get::<_, i32>(13)? != 0,
            cloud_restricted: r.get::<_, i32>(14)? != 0,
            has_snapshot: r.get::<_, i32>(15)? != 0,
            copy_count: r.get::<_, i64>(16)?.max(1) as u32,
            created_at_ms: r.get(17)?,
            last_copied_at_ms,
            date_group: date_group_label(is_pinned, last_copied_at_ms, now_ms),
            thumb_path,
        })
    }

    fn fts_filter_clause(filter: SidebarFilter) -> (&'static str, Option<i64>) {
        match filter {
            SidebarFilter::All => ("1=1", None),
            SidebarFilter::Text => ("i.category = 'text'", None),
            SidebarFilter::Images => ("i.category IN ('image', 'screenshot')", None),
            SidebarFilter::Screenshots => ("i.category = 'screenshot'", None),
            SidebarFilter::Files => ("i.category IN ('files', 'videos')", None),
            SidebarFilter::Videos => ("i.category = 'videos'", None),
            SidebarFilter::Links => ("i.category = 'links'", None),
            SidebarFilter::Favorites => ("i.is_favorite = 1", None),
            SidebarFilter::Pinned => ("i.is_pinned = 1", None),
            SidebarFilter::Collection(cid) => ("i.collection_id = ?2", Some(cid)),
        }
    }

    fn count_items_with_conn(
        conn: &Connection,
        filter: SidebarFilter,
        fts_opt: Option<&str>,
    ) -> Result<usize, String> {
        let cnt: i64 = match fts_opt {
            None => {
                let (where_clause, col_param) = Self::filter_sql_clause(filter);
                match col_param {
                    None => {
                        let sql = format!("SELECT COUNT(*) FROM items i WHERE {where_clause}");
                        conn.query_row(&sql, [], |r| r.get(0))
                            .map_err(|e| e.to_string())?
                    }
                    Some(cid) => conn
                        .query_row(
                            "SELECT COUNT(*) FROM items i WHERE i.collection_id = ?1",
                            params![cid],
                            |r| r.get(0),
                        )
                        .map_err(|e| e.to_string())?,
                }
            }
            Some(fts_q) => {
                if matches!(filter, SidebarFilter::All) {
                    let mut stmt = conn
                        .prepare_cached("SELECT COUNT(*) FROM items_fts WHERE items_fts MATCH ?1")
                        .map_err(|e| e.to_string())?;
                    stmt.query_row(params![fts_q], |r| r.get(0))
                        .map_err(|e| e.to_string())?
                } else {
                    let (where_clause, col_param) = Self::fts_filter_clause(filter);
                    match col_param {
                        None => {
                            let sql = format!(
                                "SELECT COUNT(*) FROM items_fts f JOIN items i ON i.id = f.rowid
                                 WHERE items_fts MATCH ?1 AND ({where_clause})"
                            );
                            let mut stmt = conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
                            stmt.query_row(params![fts_q], |r| r.get(0))
                                .map_err(|e| e.to_string())?
                        }
                        Some(cid) => {
                            let sql =
                                "SELECT COUNT(*) FROM items_fts f JOIN items i ON i.id = f.rowid
                                       WHERE items_fts MATCH ?1 AND i.collection_id = ?2";
                            let mut stmt = conn.prepare_cached(sql).map_err(|e| e.to_string())?;
                            stmt.query_row(params![fts_q, cid], |r| r.get(0))
                                .map_err(|e| e.to_string())?
                        }
                    }
                }
            }
        };
        Ok(cnt.max(0) as usize)
    }

    fn query_items_with_conn(
        &self,
        conn: &Connection,
        filter: SidebarFilter,
        fts_opt: Option<&str>,
        offset: usize,
        limit: usize,
        now_ms: i64,
    ) -> Result<Vec<HistoryItemSummary>, String> {
        let select_cols = "i.id, i.category, i.title, i.text_preview, i.source_app, i.source_url,
                           i.byte_size, i.image_width, i.image_height, i.file_count, i.collection_id,
                           i.is_pinned, i.is_favorite, i.is_sensitive, i.cloud_restricted,
                           i.has_snapshot, i.copy_count, i.created_at, i.last_copied_at, i.thumb_hash";

        let mut out = Vec::new();
        match fts_opt {
            None => {
                let (where_clause, col_param) = Self::filter_sql_clause(filter);
                let sql = format!(
                    "SELECT {select_cols} FROM items i
                     WHERE {where_clause}
                     ORDER BY i.is_pinned DESC, i.last_copied_at DESC
                     LIMIT ?1 OFFSET ?2"
                );
                let mut stmt = conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
                match col_param {
                    None => {
                        let rows = stmt
                            .query_map(params![limit as i64, offset as i64], |r| {
                                self.map_summary_row(r, now_ms)
                            })
                            .map_err(|e| e.to_string())?;
                        for row in rows {
                            out.push(row.map_err(|e| e.to_string())?);
                        }
                    }
                    Some(cid) => {
                        let rows = stmt
                            .query_map(params![limit as i64, offset as i64, cid], |r| {
                                self.map_summary_row(r, now_ms)
                            })
                            .map_err(|e| e.to_string())?;
                        for row in rows {
                            out.push(row.map_err(|e| e.to_string())?);
                        }
                    }
                }
            }
            Some(fts_q) => {
                // Fast O(K) reverse-rowid streaming path for unfiltered All search:
                // Avoids scanning thousands of `items` B-tree pages when a common term matches many rows.
                if matches!(filter, SidebarFilter::All) {
                    let special_ids: Vec<i64> = {
                        let mut stmt = conn
                            .prepare_cached(
                                "SELECT id FROM items WHERE is_pinned = 1 OR copy_count > 1",
                            )
                            .map_err(|e| e.to_string())?;
                        let rows = stmt
                            .query_map([], |r| r.get(0))
                            .map_err(|e| e.to_string())?;
                        rows.collect::<Result<Vec<i64>, _>>()
                            .map_err(|e| e.to_string())?
                    };

                    if special_ids.len() <= 128 {
                        let mut candidate_ids: Vec<i64> = Vec::with_capacity(limit + 16);

                        if !special_ids.is_empty() {
                            let ph = vec!["?"; special_ids.len()].join(",");
                            let spec_sql = format!(
                                "SELECT rowid FROM items_fts WHERE items_fts MATCH ?1 AND rowid IN ({ph})"
                            );
                            let mut stmt =
                                conn.prepare_cached(&spec_sql).map_err(|e| e.to_string())?;
                            let mut args: Vec<rusqlite::types::Value> =
                                Vec::with_capacity(1 + special_ids.len());
                            args.push(rusqlite::types::Value::Text(fts_q.to_string()));
                            for &sid in &special_ids {
                                args.push(rusqlite::types::Value::Integer(sid));
                            }
                            let rows = stmt
                                .query_map(rusqlite::params_from_iter(args.iter()), |r| r.get(0))
                                .map_err(|e| e.to_string())?;
                            for r in rows {
                                candidate_ids.push(r.map_err(|e| e.to_string())?);
                            }
                        }

                        let stream_limit = (offset + limit + candidate_ids.len()).max(limit) as i64;
                        {
                            let mut stmt = conn
                                .prepare_cached(
                                    "SELECT rowid FROM items_fts
                                     WHERE items_fts MATCH ?1
                                     ORDER BY rowid DESC
                                     LIMIT ?2",
                                )
                                .map_err(|e| e.to_string())?;
                            let rows = stmt
                                .query_map(params![fts_q, stream_limit], |r| r.get::<_, i64>(0))
                                .map_err(|e| e.to_string())?;
                            for r in rows {
                                let rid = r.map_err(|e| e.to_string())?;
                                if !candidate_ids.contains(&rid) {
                                    candidate_ids.push(rid);
                                }
                            }
                        }

                        if candidate_ids.is_empty() {
                            return Ok(out);
                        }
                        let placeholders = vec!["?"; candidate_ids.len()].join(",");
                        let fetch_sql = format!(
                            "SELECT {select_cols} FROM items i
                             WHERE i.id IN ({placeholders})
                             ORDER BY i.is_pinned DESC, i.last_copied_at DESC
                             LIMIT ? OFFSET ?"
                        );
                        let mut stmt =
                            conn.prepare_cached(&fetch_sql).map_err(|e| e.to_string())?;
                        let mut args: Vec<rusqlite::types::Value> =
                            Vec::with_capacity(candidate_ids.len() + 2);
                        for &cid in &candidate_ids {
                            args.push(rusqlite::types::Value::Integer(cid));
                        }
                        args.push(rusqlite::types::Value::Integer(limit as i64));
                        args.push(rusqlite::types::Value::Integer(offset as i64));
                        let rows = stmt
                            .query_map(rusqlite::params_from_iter(args.iter()), |r| {
                                self.map_summary_row(r, now_ms)
                            })
                            .map_err(|e| e.to_string())?;
                        for row in rows {
                            out.push(row.map_err(|e| e.to_string())?);
                        }
                        return Ok(out);
                    }
                }

                let (where_clause, col_param) = Self::fts_filter_clause(filter);
                let ids: Vec<i64> = match col_param {
                    None => {
                        let sql = format!(
                            "WITH matched AS (
                                 SELECT i.id, i.is_pinned, i.last_copied_at
                                 FROM items_fts f
                                 JOIN items i ON i.id = f.rowid
                                 WHERE items_fts MATCH ?1 AND ({where_clause})
                             )
                             SELECT id FROM matched
                             ORDER BY is_pinned DESC, last_copied_at DESC
                             LIMIT ?2 OFFSET ?3"
                        );
                        let mut stmt = conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
                        let rows = stmt
                            .query_map(params![fts_q, limit as i64, offset as i64], |r| r.get(0))
                            .map_err(|e| e.to_string())?;
                        rows.collect::<Result<Vec<i64>, _>>()
                            .map_err(|e| e.to_string())?
                    }
                    Some(cid) => {
                        let sql = format!(
                            "WITH matched AS (
                                 SELECT i.id, i.is_pinned, i.last_copied_at
                                 FROM items_fts f
                                 JOIN items i ON i.id = f.rowid
                                 WHERE items_fts MATCH ?1 AND ({where_clause})
                             )
                             SELECT id FROM matched
                             ORDER BY is_pinned DESC, last_copied_at DESC
                             LIMIT ?3 OFFSET ?4"
                        );
                        let mut stmt = conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
                        let rows = stmt
                            .query_map(params![fts_q, cid, limit as i64, offset as i64], |r| {
                                r.get(0)
                            })
                            .map_err(|e| e.to_string())?;
                        rows.collect::<Result<Vec<i64>, _>>()
                            .map_err(|e| e.to_string())?
                    }
                };
                if ids.is_empty() {
                    return Ok(out);
                }
                let placeholders = vec!["?"; ids.len()].join(",");
                let fetch_sql = format!(
                    "SELECT {select_cols} FROM items i
                     WHERE i.id IN ({placeholders})
                     ORDER BY i.is_pinned DESC, i.last_copied_at DESC"
                );
                let mut stmt = conn.prepare_cached(&fetch_sql).map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(ids.iter()), |r| {
                        self.map_summary_row(r, now_ms)
                    })
                    .map_err(|e| e.to_string())?;
                for row in rows {
                    out.push(row.map_err(|e| e.to_string())?);
                }
            }
        }
        Ok(out)
    }

    pub fn query_items_page(
        &self,
        filter: SidebarFilter,
        search_query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<(usize, Vec<HistoryItemSummary>), String> {
        let now_ms = now_epoch_ms();
        let fts_opt = sanitize_fts5_query(search_query);
        self.with_read_conn(|conn| {
            let Some(fts_q) = fts_opt.as_deref() else {
                let total = Self::count_items_with_conn(conn, filter, None)?;
                let items =
                    self.query_items_with_conn(conn, filter, None, offset, limit, now_ms)?;
                return Ok((total, items));
            };

            if matches!(filter, SidebarFilter::All) {
                let total = Self::count_items_with_conn(conn, filter, Some(fts_q))?;
                if total == 0 {
                    return Ok((0, Vec::new()));
                }
                let items =
                    self.query_items_with_conn(conn, filter, Some(fts_q), offset, limit, now_ms)?;
                return Ok((total, items));
            }

            // Single-pass FTS5 query with window count for filtered views
            let select_cols = "i.id, i.category, i.title, i.text_preview, i.source_app, i.source_url,
                               i.byte_size, i.image_width, i.image_height, i.file_count, i.collection_id,
                               i.is_pinned, i.is_favorite, i.is_sensitive, i.cloud_restricted,
                               i.has_snapshot, i.copy_count, i.created_at, i.last_copied_at, i.thumb_hash";
            let (where_clause, col_param) = Self::fts_filter_clause(filter);
            let pairs: Vec<(i64, i64)> = match col_param {
                None => {
                    let sql = format!(
                        "WITH matched AS (
                             SELECT i.id, i.is_pinned, i.last_copied_at, COUNT(*) OVER () AS total_cnt
                             FROM items_fts f
                             JOIN items i ON i.id = f.rowid
                             WHERE items_fts MATCH ?1 AND ({where_clause})
                         )
                         SELECT id, total_cnt FROM matched
                         ORDER BY is_pinned DESC, last_copied_at DESC
                         LIMIT ?2 OFFSET ?3"
                    );
                    let mut stmt = conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
                    let rows = stmt
                        .query_map(params![fts_q, limit as i64, offset as i64], |r| {
                            Ok((r.get(0)?, r.get(1)?))
                        })
                        .map_err(|e| e.to_string())?;
                    rows.collect::<Result<Vec<_>, _>>()
                        .map_err(|e| e.to_string())?
                }
                Some(cid) => {
                    let sql = format!(
                        "WITH matched AS (
                             SELECT i.id, i.is_pinned, i.last_copied_at, COUNT(*) OVER () AS total_cnt
                             FROM items_fts f
                             JOIN items i ON i.id = f.rowid
                             WHERE items_fts MATCH ?1 AND ({where_clause})
                         )
                         SELECT id, total_cnt FROM matched
                         ORDER BY is_pinned DESC, last_copied_at DESC
                         LIMIT ?3 OFFSET ?4"
                    );
                    let mut stmt = conn.prepare_cached(&sql).map_err(|e| e.to_string())?;
                    let rows = stmt
                        .query_map(params![fts_q, cid, limit as i64, offset as i64], |r| {
                            Ok((r.get(0)?, r.get(1)?))
                        })
                        .map_err(|e| e.to_string())?;
                    rows.collect::<Result<Vec<_>, _>>()
                        .map_err(|e| e.to_string())?
                }
            };

            if pairs.is_empty() {
                let total = if offset == 0 {
                    0
                } else {
                    Self::count_items_with_conn(conn, filter, Some(fts_q))?
                };
                return Ok((total, Vec::new()));
            }
            let total = pairs[0].1.max(0) as usize;
            let ids: Vec<i64> = pairs.into_iter().map(|(id, _)| id).collect();
            let placeholders = vec!["?"; ids.len()].join(",");
            let fetch_sql = format!(
                "SELECT {select_cols} FROM items i
                 WHERE i.id IN ({placeholders})
                 ORDER BY i.is_pinned DESC, i.last_copied_at DESC"
            );
            let mut stmt = conn.prepare_cached(&fetch_sql).map_err(|e| e.to_string())?;
            let mut out = Vec::with_capacity(ids.len());
            let rows = stmt
                .query_map(rusqlite::params_from_iter(ids.iter()), |r| {
                    self.map_summary_row(r, now_ms)
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                out.push(row.map_err(|e| e.to_string())?);
            }
            Ok((total, out))
        })
    }

    pub fn query_items(
        &self,
        filter: SidebarFilter,
        search_query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<HistoryItemSummary>, String> {
        let now_ms = now_epoch_ms();
        let fts_opt = sanitize_fts5_query(search_query);
        self.with_read_conn(|conn| {
            self.query_items_with_conn(conn, filter, fts_opt.as_deref(), offset, limit, now_ms)
        })
    }

    pub fn count_items(&self, filter: SidebarFilter, search_query: &str) -> Result<usize, String> {
        let fts_opt = sanitize_fts5_query(search_query);
        self.with_read_conn(|conn| Self::count_items_with_conn(conn, filter, fts_opt.as_deref()))
    }

    pub fn get_item_detail(&self, item_id: i64) -> Result<HistoryItemDetail, String> {
        let now_ms = now_epoch_ms();
        self.with_read_conn(|conn| {
            let summary = conn
                .query_row(
                    "SELECT i.id, i.category, i.title, i.text_preview, i.source_app, i.source_url,
                            i.byte_size, i.image_width, i.image_height, i.file_count, i.collection_id,
                            i.is_pinned, i.is_favorite, i.is_sensitive, i.cloud_restricted,
                            i.has_snapshot, i.copy_count, i.created_at, i.last_copied_at, i.thumb_hash
                     FROM items i WHERE i.id = ?1",
                    params![item_id],
                    |r| self.map_summary_row(r, now_ms),
                )
                .map_err(|e| format!("Item {item_id} not found: {e}"))?;

            let mut rep_stmt = conn
                .prepare(
                    "SELECT format_kind, format_name, inline_data, blob_hash, thumb_hash, byte_size, is_encrypted
                     FROM item_representations WHERE item_id = ?1 ORDER BY id ASC",
                )
                .map_err(|e| e.to_string())?;
            let representations = rep_stmt
                .query_map(params![item_id], |r| {
                    Ok(StoredRepresentationMeta {
                        kind: FormatKind::from_db(&r.get::<_, String>(0)?),
                        format_name: r.get(1)?,
                        inline_data: r.get(2)?,
                        blob_hash: r.get(3)?,
                        thumb_hash: r.get(4)?,
                        byte_size: r.get::<_, i64>(5)?.max(0) as u64,
                        is_encrypted: r.get::<_, i32>(6)? != 0,
                    })
                })
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;

            let mut file_stmt = conn
                .prepare(
                    "SELECT id, ordinal, original_path, file_name, extension, is_dir, is_video,
                            file_size, snapshot_blob_hash, snapshot_encrypted
                     FROM item_files WHERE item_id = ?1 ORDER BY ordinal ASC",
                )
                .map_err(|e| e.to_string())?;
            let files = file_stmt
                .query_map(params![item_id], |r| {
                    let orig: String = r.get(2)?;
                    let exists_now = !orig.starts_with("virtual://") && Path::new(&orig).exists();
                    Ok(StoredFileDetail {
                        id: r.get(0)?,
                        ordinal: r.get::<_, i64>(1)?.max(0) as usize,
                        original_path: orig,
                        file_name: r.get(3)?,
                        extension: r.get(4)?,
                        is_dir: r.get::<_, i32>(5)? != 0,
                        is_video: r.get::<_, i32>(6)? != 0,
                        file_size: r.get::<_, i64>(7)?.max(0) as u64,
                        exists_now,
                        snapshot_blob_hash: r.get(8)?,
                        snapshot_encrypted: r.get::<_, i32>(9)? != 0,
                    })
                })
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;

            let png_rep = representations.iter().find(|r| r.kind == FormatKind::Png);
            let file_img = if png_rep.is_none() && summary.category == ContentCategory::Image {
                files.iter().find(|f| !f.is_dir)
            } else {
                None
            };
            let primary_image_blob_hash = png_rep
                .and_then(|r| r.blob_hash.clone())
                .or_else(|| file_img.and_then(|f| f.snapshot_blob_hash.clone()));
            let primary_image_encrypted = png_rep
                .map(|r| r.is_encrypted)
                .or_else(|| file_img.map(|f| f.snapshot_encrypted))
                .unwrap_or(false);
            let primary_image_path = png_rep
                .filter(|r| !r.is_encrypted)
                .and_then(|r| r.blob_hash.as_deref())
                .map(|h| self.blobs.blob_path(h).to_string_lossy().into_owned())
                .or_else(|| {
                    file_img
                        .filter(|f| f.exists_now && !f.original_path.starts_with("virtual://"))
                        .map(|f| f.original_path.clone())
                })
                .or_else(|| summary.thumb_path.clone());
            let has_rich_text = representations
                .iter()
                .any(|r| matches!(r.kind, FormatKind::Html | FormatKind::Rtf));

            Ok(HistoryItemDetail {
                summary,
                representations,
                files,
                primary_image_path,
                primary_image_blob_hash,
                primary_image_encrypted,
                has_rich_text,
            })
        })
    }

    pub fn read_representation_bytes(
        &self,
        rep: &StoredRepresentationMeta,
    ) -> Result<Vec<u8>, String> {
        if let Some(ref inline) = rep.inline_data {
            return Ok(inline.clone());
        }
        if let Some(ref hash) = rep.blob_hash {
            return self.blobs.get_blob(hash, rep.is_encrypted);
        }
        Err("Representation has neither inline_data nor blob_hash".into())
    }

    pub fn set_pinned(&self, item_id: i64, pinned: bool) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE items SET is_pinned = ?1 WHERE id = ?2",
                params![i32::from(pinned), item_id],
            )
            .map_err(|e| e.to_string())?;
            Ok(())
        })
    }

    pub fn set_favorite(&self, item_id: i64, fav: bool) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE items SET is_favorite = ?1 WHERE id = ?2",
                params![i32::from(fav), item_id],
            )
            .map_err(|e| e.to_string())?;
            Ok(())
        })
    }

    pub fn create_collection(&self, name: &str) -> Result<i64, String> {
        const COLLECTION_PALETTE: &[&str] = &[
            "#38bdf8", "#34d399", "#a78bfa", "#fbbf24", "#fb7185", "#2dd4bf", "#60a5fa", "#f97316",
        ];
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("Collection name cannot be empty".into());
        }
        self.with_conn(|conn| {
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM collections", [], |r| r.get(0))
                .unwrap_or(0);
            let color = COLLECTION_PALETTE[(count.max(0) as usize) % COLLECTION_PALETTE.len()];
            conn.execute(
                "INSERT INTO collections(name, color, created_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(name) DO NOTHING",
                params![trimmed, color, now_epoch_ms()],
            )
            .map_err(|e| e.to_string())?;
            conn.query_row(
                "SELECT id FROM collections WHERE name = ?1",
                params![trimmed],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())
        })
    }

    pub fn rename_collection(&self, collection_id: i64, new_name: &str) -> Result<(), String> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err("Collection name cannot be empty".into());
        }
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE collections SET name = ?1 WHERE id = ?2",
                params![trimmed, collection_id],
            )
            .map_err(|e| {
                if e.to_string().contains("UNIQUE") {
                    format!("A collection named '{trimmed}' already exists")
                } else {
                    e.to_string()
                }
            })?;
            Ok(())
        })
    }

    pub fn delete_collection(&self, collection_id: i64) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE items SET collection_id = NULL WHERE collection_id = ?1",
                params![collection_id],
            )
            .map_err(|e| e.to_string())?;
            conn.execute(
                "DELETE FROM collections WHERE id = ?1",
                params![collection_id],
            )
            .map_err(|e| e.to_string())?;
            Ok(())
        })
    }

    pub fn list_collections(&self) -> Result<Vec<CollectionRecord>, String> {
        self.with_read_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT c.id, c.name, c.color, COUNT(i.id)
                     FROM collections c
                     LEFT JOIN items i ON i.collection_id = c.id
                     GROUP BY c.id, c.name, c.color
                     ORDER BY c.name ASC",
                )
                .map_err(|e| e.to_string())?;
            let list = stmt
                .query_map([], |r| {
                    Ok(CollectionRecord {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        color: r.get(2)?,
                        item_count: r.get(3)?,
                    })
                })
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            Ok(list)
        })
    }

    pub fn assign_collection(
        &self,
        item_id: i64,
        collection_id: Option<i64>,
    ) -> Result<(), String> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE items SET collection_id = ?1 WHERE id = ?2",
                params![collection_id, item_id],
            )
            .map_err(|e| e.to_string())?;
            Ok(())
        })
    }

    /// Creates permanent managed snapshots for an existing file-reference item (e.g. when pinned).
    pub fn snapshot_item_files(
        &self,
        item_id: i64,
        policy: &PrivacyConfig,
    ) -> Result<usize, String> {
        let detail = self.get_item_detail(item_id)?;
        let encrypt = policy.encrypt_blobs_dpapi || detail.summary.is_sensitive;
        let mut count = 0usize;

        self.with_conn(|conn| {
            for f in &detail.files {
                if f.snapshot_blob_hash.is_none() && f.exists_now && !f.is_dir {
                    if let Ok(meta) = self.blobs.snapshot_file_streaming(
                        Path::new(&f.original_path),
                        policy.max_snapshot_bytes,
                        encrypt,
                    ) {
                        conn.execute(
                            "UPDATE item_files SET snapshot_blob_hash = ?1, snapshot_encrypted = ?2 WHERE id = ?3",
                            params![meta.hash, i32::from(meta.encrypted), f.id],
                        )
                        .map_err(|e| e.to_string())?;
                        count += 1;
                    }
                }
            }
            if count > 0 {
                conn.execute("UPDATE items SET has_snapshot = 1 WHERE id = ?1", params![item_id])
                    .map_err(|e| e.to_string())?;
            }
            Ok(count)
        })
    }

    pub fn attach_item_thumbnail(&self, item_id: i64, png_bytes: &[u8]) -> Result<PathBuf, String> {
        let (hash, path) = self.blobs.put_thumbnail(png_bytes)?;
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE items SET thumb_hash = ?1 WHERE id = ?2",
                params![hash, item_id],
            )
            .map_err(|e| e.to_string())?;
            Ok(path)
        })
    }

    fn delete_ids_in_tx(
        conn: &rusqlite::Transaction<'_>,
        blobs: &BlobStore,
        ids: &[i64],
    ) -> Result<usize, String> {
        if ids.is_empty() {
            return Ok(0);
        }
        let mut candidate_blobs: HashSet<(String, bool)> = HashSet::new();
        let mut candidate_thumbs: HashSet<String> = HashSet::new();

        for &id in ids {
            if let Ok(Some(th)) = conn
                .query_row(
                    "SELECT thumb_hash FROM items WHERE id = ?1",
                    params![id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()
                .map(|o| o.flatten())
            {
                candidate_thumbs.insert(th);
            }
            let mut s1 = conn
                .prepare(
                    "SELECT blob_hash, thumb_hash, is_encrypted FROM item_representations WHERE item_id = ?1",
                )
                .map_err(|e| e.to_string())?;
            let rows1 = s1
                .query_map(params![id], |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, i32>(2)? != 0,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for triple in rows1.flatten() {
                if let Some(bh) = triple.0 {
                    candidate_blobs.insert((bh, triple.2));
                }
                if let Some(th) = triple.1 {
                    candidate_thumbs.insert(th);
                }
            }

            let mut s2 = conn
                .prepare("SELECT snapshot_blob_hash, snapshot_encrypted FROM item_files WHERE item_id = ?1")
                .map_err(|e| e.to_string())?;
            let rows2 = s2
                .query_map(params![id], |r| {
                    Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i32>(1)? != 0))
                })
                .map_err(|e| e.to_string())?;
            for pair in rows2.flatten() {
                if let Some(bh) = pair.0 {
                    candidate_blobs.insert((bh, pair.1));
                }
            }

            let _ = conn.execute("DELETE FROM items_fts WHERE rowid = ?1", params![id]);
            conn.execute("DELETE FROM items WHERE id = ?1", params![id])
                .map_err(|e| e.to_string())?;
        }

        // Garbage-collect disk blobs no longer referenced by any surviving item (separated by encrypted vs plaintext variant)
        for (bh, is_enc) in candidate_blobs {
            let enc_flag = i32::from(is_enc);
            let refs_variant: i64 = conn
                .query_row(
                    "SELECT (SELECT COUNT(*) FROM item_representations WHERE blob_hash = ?1 AND is_encrypted = ?2)
                          + (SELECT COUNT(*) FROM item_files WHERE snapshot_blob_hash = ?1 AND snapshot_encrypted = ?2)",
                    params![bh, enc_flag],
                    |r| r.get(0),
                )
                .unwrap_or(1);
            if refs_variant == 0 {
                blobs.delete_blob_variant_if_exists(&bh, is_enc);
                if is_enc {
                    // Also clean up legacy `.bin` file if zero references of any variant remain
                    let refs_any: i64 = conn
                        .query_row(
                            "SELECT (SELECT COUNT(*) FROM item_representations WHERE blob_hash = ?1)
                                  + (SELECT COUNT(*) FROM item_files WHERE snapshot_blob_hash = ?1)",
                            params![bh],
                            |r| r.get(0),
                        )
                        .unwrap_or(1);
                    if refs_any == 0 {
                        blobs.delete_blob_if_exists(&bh);
                    }
                }
            }
        }
        for th in candidate_thumbs {
            let refs: i64 = conn
                .query_row(
                    "SELECT (SELECT COUNT(*) FROM items WHERE thumb_hash = ?1)
                          + (SELECT COUNT(*) FROM item_representations WHERE thumb_hash = ?1)",
                    params![th],
                    |r| r.get(0),
                )
                .unwrap_or(1);
            if refs == 0 {
                blobs.delete_thumb_if_exists(&th);
            }
        }

        Ok(ids.len())
    }

    pub fn delete_item(&self, item_id: i64) -> Result<(), String> {
        self.with_conn(|conn| {
            let tx = conn.transaction().map_err(|e| e.to_string())?;
            Self::delete_ids_in_tx(&tx, &self.blobs, &[item_id])?;
            tx.commit().map_err(|e| e.to_string())
        })
    }

    pub fn clear_unpinned_history(&self) -> Result<usize, String> {
        self.with_conn(|conn| {
            let ids: Vec<i64> = {
                let mut stmt = conn
                    .prepare("SELECT id FROM items WHERE is_pinned = 0 AND is_favorite = 0")
                    .map_err(|e| e.to_string())?;
                let mapped = stmt
                    .query_map([], |r| r.get(0))
                    .map_err(|e| e.to_string())?
                    .collect::<Result<Vec<i64>, _>>()
                    .map_err(|e| e.to_string())?;
                mapped
            };
            let tx = conn.transaction().map_err(|e| e.to_string())?;
            let n = Self::delete_ids_in_tx(&tx, &self.blobs, &ids)?;
            tx.commit().map_err(|e| e.to_string())?;
            Ok(n)
        })
    }

    pub fn apply_retention(&self, retention: &RetentionPolicy) -> Result<usize, String> {
        let now = now_epoch_ms();
        self.with_conn(|conn| {
            let mut doomed_set: HashSet<i64> = HashSet::new();

            if let Some(mins) = retention.sensitive_expire_minutes {
                let cutoff = now - (mins as i64) * 60_000;
                let mut stmt = conn
                    .prepare(
                        "SELECT id FROM items
                         WHERE is_sensitive = 1 AND is_pinned = 0 AND last_copied_at < ?1",
                    )
                    .map_err(|e| e.to_string())?;
                let ids = stmt
                    .query_map(params![cutoff], |r| r.get::<_, i64>(0))
                    .map_err(|e| e.to_string())?;
                for id in ids.flatten() {
                    doomed_set.insert(id);
                }
            }

            if let Some(days) = retention.auto_expire_days {
                let cutoff = now - (days as i64) * 86_400_000;
                let mut stmt = conn
                    .prepare(
                        "SELECT id FROM items
                         WHERE is_pinned = 0 AND is_favorite = 0 AND last_copied_at < ?1",
                    )
                    .map_err(|e| e.to_string())?;
                let ids = stmt
                    .query_map(params![cutoff], |r| r.get::<_, i64>(0))
                    .map_err(|e| e.to_string())?;
                for id in ids.flatten() {
                    doomed_set.insert(id);
                }
            }

            if retention.max_unpinned_items > 0 {
                let mut stmt = conn
                    .prepare(
                        "SELECT id FROM items
                         WHERE is_pinned = 0 AND is_favorite = 0
                         ORDER BY last_copied_at DESC
                         LIMIT -1 OFFSET ?1",
                    )
                    .map_err(|e| e.to_string())?;
                let ids = stmt
                    .query_map(params![retention.max_unpinned_items as i64], |r| {
                        r.get::<_, i64>(0)
                    })
                    .map_err(|e| e.to_string())?;
                for id in ids.flatten() {
                    doomed_set.insert(id);
                }
            }

            if doomed_set.is_empty() {
                return Ok(0);
            }
            let doomed: Vec<i64> = doomed_set.into_iter().collect();
            let tx = conn.transaction().map_err(|e| e.to_string())?;
            let removed = Self::delete_ids_in_tx(&tx, &self.blobs, &doomed)?;
            tx.commit().map_err(|e| e.to_string())?;
            if removed > 0 {
                let _ = conn.execute_batch("INSERT INTO items_fts(items_fts) VALUES('optimize');");
            }
            Ok(removed)
        })
    }

    /// Migrates all existing unencrypted representations (both inline SQLite bytes and `.bin` blobs)
    /// and unencrypted file snapshots to Windows DPAPI `.dpapi` blobs on disk, removing unreferenced
    /// plaintext `.bin` files afterwards. Encrypts payload bytes outside the SQLite write lock.
    pub fn encrypt_existing_unencrypted_blobs(&self) -> Result<usize, String> {
        type RepRow = (i64, Option<Vec<u8>>, Option<String>);
        type SnapRow = (i64, String);

        let (reps, snaps): (Vec<RepRow>, Vec<SnapRow>) = self.with_read_conn(|conn| {
            let mut r_stmt = conn
                .prepare(
                    "SELECT id, inline_data, blob_hash FROM item_representations WHERE is_encrypted = 0",
                )
                .map_err(|e| e.to_string())?;
            let rep_rows = r_stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;

            let mut f_stmt = conn
                .prepare(
                    "SELECT id, snapshot_blob_hash FROM item_files
                     WHERE snapshot_blob_hash IS NOT NULL AND snapshot_encrypted = 0",
                )
                .map_err(|e| e.to_string())?;
            let snap_rows = f_stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| e.to_string())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;

            Ok((rep_rows, snap_rows))
        })?;

        if reps.is_empty() && snaps.is_empty() {
            return Ok(0);
        }

        let mut migrated_reps: Vec<(i64, String, Option<String>)> = Vec::with_capacity(reps.len());
        for (rep_id, inline_opt, blob_opt) in reps {
            let plain_opt = if let Some(inline) = inline_opt {
                Some((inline, None))
            } else if let Some(old_hash) = blob_opt {
                match self.blobs.get_blob(&old_hash, false) {
                    Ok(bytes) => Some((bytes, Some(old_hash))),
                    Err(_) => None,
                }
            } else {
                None
            };
            if let Some((plain, old_hash)) = plain_opt {
                let stored = self.blobs.put_blob(&plain, true)?;
                migrated_reps.push((rep_id, stored.hash, old_hash));
            }
        }

        let mut migrated_snaps: Vec<(i64, String, String)> = Vec::with_capacity(snaps.len());
        for (file_id, old_hash) in snaps {
            if let Ok(plain) = self.blobs.get_blob(&old_hash, false) {
                let stored = self.blobs.put_blob(&plain, true)?;
                migrated_snaps.push((file_id, stored.hash, old_hash));
            }
        }

        if migrated_reps.is_empty() && migrated_snaps.is_empty() {
            return Ok(0);
        }

        self.with_conn(|conn| {
            let mut old_plain_hashes: HashSet<String> = HashSet::new();
            let mut migrated_count = 0usize;

            let tx = conn.transaction().map_err(|e| e.to_string())?;
            for (rep_id, new_hash, old_hash_opt) in &migrated_reps {
                let changed = tx
                    .execute(
                        "UPDATE item_representations
                         SET inline_data = NULL, blob_hash = ?1, is_encrypted = 1
                         WHERE id = ?2 AND is_encrypted = 0",
                        params![new_hash, rep_id],
                    )
                    .map_err(|e| e.to_string())?;
                if changed > 0 {
                    migrated_count += 1;
                    if let Some(old_h) = old_hash_opt {
                        old_plain_hashes.insert(old_h.clone());
                    }
                }
            }
            for (file_id, new_hash, old_hash) in &migrated_snaps {
                let changed = tx
                    .execute(
                        "UPDATE item_files
                         SET snapshot_blob_hash = ?1, snapshot_encrypted = 1
                         WHERE id = ?2 AND snapshot_encrypted = 0",
                        params![new_hash, file_id],
                    )
                    .map_err(|e| e.to_string())?;
                if changed > 0 {
                    migrated_count += 1;
                    old_plain_hashes.insert(old_hash.clone());
                }
            }
            tx.commit().map_err(|e| e.to_string())?;

            for old_h in old_plain_hashes {
                let plain_refs: i64 = conn
                    .query_row(
                        "SELECT (SELECT COUNT(*) FROM item_representations WHERE blob_hash = ?1 AND is_encrypted = 0)
                              + (SELECT COUNT(*) FROM item_files WHERE snapshot_blob_hash = ?1 AND snapshot_encrypted = 0)",
                        params![old_h],
                        |r| r.get(0),
                    )
                    .unwrap_or(1);
                if plain_refs == 0 {
                    self.blobs.delete_blob_variant_if_exists(&old_h, false);
                }
            }

            Ok(migrated_count)
        })
    }

    pub fn backup_to(&self, dest_dir: &Path) -> Result<(), String> {
        fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
        let dest_db = dest_dir.join(DB_FILENAME);
        let _ = fs::remove_file(&dest_db);

        self.with_conn(|src_conn| {
            let mut dst_conn = Connection::open(&dest_db).map_err(|e| e.to_string())?;
            let backup = Backup::new(src_conn, &mut dst_conn).map_err(|e| e.to_string())?;
            backup
                .run_to_completion(100, Duration::from_millis(5), None)
                .map_err(|e| format!("SQLite online backup failed: {e}"))?;
            Ok(())
        })?;

        copy_dir_recursive(&self.vault_dir.join("blobs"), &dest_dir.join("blobs"))?;
        copy_dir_recursive(&self.vault_dir.join("thumbs"), &dest_dir.join("thumbs"))?;
        Ok(())
    }

    pub fn restore_backup_from(&self, src_dir: &Path) -> Result<(), String> {
        let primary = src_dir.join(DB_FILENAME);
        let src_db = if primary.exists() {
            primary
        } else {
            src_dir.join(LEGACY_DB_FILENAME)
        };
        if !src_db.exists() {
            return Err(format!("Backup database missing at {}", src_db.display()));
        }
        let had_ui_session = self.is_ui_session_active();
        if had_ui_session {
            self.set_ui_session_active(false);
        }
        let res = self.with_conn(|dst_conn| {
            let src_conn = Connection::open(&src_db).map_err(|e| e.to_string())?;
            let backup = Backup::new(&src_conn, dst_conn).map_err(|e| e.to_string())?;
            backup
                .run_to_completion(100, Duration::from_millis(5), None)
                .map_err(|e| format!("SQLite restore failed: {e}"))?;
            Ok(())
        });
        if had_ui_session {
            self.set_ui_session_active(true);
        }
        res?;

        copy_dir_recursive(&src_dir.join("blobs"), &self.vault_dir.join("blobs"))?;
        copy_dir_recursive(&src_dir.join("thumbs"), &self.vault_dir.join("thumbs"))?;
        Ok(())
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    if !src.exists() {
        return Ok(());
    }
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        if sp.is_dir() {
            if entry.file_name().to_string_lossy() != "_staging" {
                copy_dir_recursive(&sp, &dp)?;
            }
        } else {
            fs::copy(&sp, &dp).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Benchmarks `OpenOnDemand` vs `PersistentBounded` SQLite connections for Section 8 engineering selection.
pub fn benchmark_connection_modes(
    work_dir: &Path,
    items: usize,
) -> Result<ConnectionBenchmarkResult, String> {
    use crate::model::CapturedRepresentation;
    let d1 = work_dir.join("conn_ondemand");
    let d2 = work_dir.join("conn_persistent");
    let _ = fs::remove_dir_all(&d1);
    let _ = fs::remove_dir_all(&d2);

    let policy = PrivacyConfig {
        monitoring_enabled: true,
        ..Default::default()
    };

    let make_clip = |i: usize| CapturedClip {
        content_hash: format!("bench_hash_{i:06}"),
        category: ContentCategory::Text,
        title: format!("Bench clip #{i}"),
        text_preview: format!("Bench clip #{i} rust sqlite fts5 token_{}", i % 25),
        search_body: format!("Bench clip #{i} rust sqlite fts5 token_{}", i % 25),
        source_app: "bench.exe".into(),
        source_url: String::new(),
        clipboard_seq: i as u32 + 1,
        total_byte_size: 48,
        image_width: 0,
        image_height: 0,
        is_sensitive: false,
        cloud_restricted: false,
        captured_at_ms: 1_798_500_000_000 + i as i64,
        representations: vec![CapturedRepresentation {
            kind: FormatKind::UnicodeText,
            format_name: "CF_UNICODETEXT".into(),
            data: format!("Bench clip #{i}").into_bytes(),
            thumb_png: None,
        }],
        files: Vec::new(),
    };

    let s_ondemand = VaultStorage::open(&d1, ConnectionMode::OpenOnDemand)?;
    let t0 = Instant::now();
    for i in 0..items {
        s_ondemand.ingest_clip(&make_clip(i), &policy, false)?;
    }
    let on_demand_write_total_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let ts0 = Instant::now();
    for q in 0..50 {
        let _ = s_ondemand.query_items(SidebarFilter::All, &format!("token_{}", q % 25), 0, 30)?;
    }
    let on_demand_search_avg_us = ts0.elapsed().as_secs_f64() * 1_000_000.0 / 50.0;

    let s_persist = VaultStorage::open(&d2, ConnectionMode::PersistentBounded)?;
    let t1 = Instant::now();
    for i in 0..items {
        s_persist.ingest_clip(&make_clip(i), &policy, false)?;
    }
    let persistent_write_total_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let ts1 = Instant::now();
    for q in 0..50 {
        let _ = s_persist.query_items(SidebarFilter::All, &format!("token_{}", q % 25), 0, 30)?;
    }
    let persistent_search_avg_us = ts1.elapsed().as_secs_f64() * 1_000_000.0 / 50.0;

    let _ = fs::remove_dir_all(&d1);
    let _ = fs::remove_dir_all(&d2);

    Ok(ConnectionBenchmarkResult {
        on_demand_write_total_ms,
        persistent_write_total_ms,
        on_demand_search_avg_us,
        persistent_search_avg_us,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::CapturedRepresentation;

    fn make_text_clip(hash: &str, text: &str, seq: u32, sensitive: bool) -> CapturedClip {
        CapturedClip {
            content_hash: hash.into(),
            category: ContentCategory::Text,
            title: if sensitive {
                "[Sensitive Text]".into()
            } else {
                text.lines().next().unwrap_or("").into()
            },
            text_preview: text.into(),
            search_body: if sensitive {
                String::new()
            } else {
                text.into()
            },
            source_app: "Code.exe".into(),
            source_url: String::new(),
            clipboard_seq: seq,
            total_byte_size: text.len() as u64,
            image_width: 0,
            image_height: 0,
            is_sensitive: sensitive,
            cloud_restricted: false,
            captured_at_ms: 1_798_500_000_000 + (seq as i64 * 1000),
            representations: vec![CapturedRepresentation {
                kind: FormatKind::UnicodeText,
                format_name: "CF_UNICODETEXT".into(),
                data: text.as_bytes().to_vec(),
                thumb_png: None,
            }],
            files: Vec::new(),
        }
    }

    #[test]
    fn deduplicates_searches_fts5_with_punctuation_protects_sensitive_index_and_backs_up() {
        let dir = std::env::temp_dir().join("fluent_clipboard_test_vault_storage");
        let backup_dir = std::env::temp_dir().join("fluent_clipboard_test_vault_backup");
        let restored_dir = std::env::temp_dir().join("fluent_clipboard_test_vault_restored");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&backup_dir);
        let _ = std::fs::remove_dir_all(&restored_dir);

        let storage = VaultStorage::open(&dir, ConnectionMode::OpenOnDemand).expect("open storage");
        let policy = PrivacyConfig {
            monitoring_enabled: true,
            encrypt_blobs_dpapi: true,
            ..Default::default()
        };

        let clip1 = make_text_clip(
            "hash_alpha_01",
            "fn render_tamil() { println!(\"தமிழ்\"); }",
            10,
            false,
        );
        let id1 = storage
            .ingest_clip(&clip1, &policy, false)
            .expect("ingest 1");
        let mut clip1_dup = clip1.clone();
        clip1_dup.clipboard_seq = 11;
        clip1_dup.captured_at_ms += 5_000;
        let id1_dup = storage
            .ingest_clip(&clip1_dup, &policy, false)
            .expect("ingest dup");
        assert_eq!(id1, id1_dup);
        let detail1 = storage.get_item_detail(id1).expect("detail1");
        assert_eq!(detail1.summary.copy_count, 2);

        let hits = storage
            .query_items(SidebarFilter::All, "render_tamil( தமிழ்", 0, 20)
            .expect("fts5 search");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, id1);

        let secret_clip = make_text_clip(
            "hash_secret_99",
            "sk-live-UltraSecretTokenValue998877",
            12,
            true,
        );
        let secret_id = storage
            .ingest_clip(&secret_clip, &policy, false)
            .expect("ingest secret");
        let leaked_hits = storage
            .query_items(SidebarFilter::All, "UltraSecretTokenValue998877", 0, 20)
            .expect("search secret");
        assert_eq!(
            leaked_hits.len(),
            0,
            "Sensitive token must NEVER appear in plaintext FTS5 index!"
        );
        let secret_detail = storage.get_item_detail(secret_id).expect("secret detail");
        let decrypted = storage
            .read_representation_bytes(&secret_detail.representations[0])
            .expect("decrypt representation");
        assert_eq!(decrypted, b"sk-live-UltraSecretTokenValue998877");

        storage.set_pinned(id1, true).unwrap();
        storage.set_favorite(id1, true).unwrap();
        let col_id = storage.create_collection("Rust Snippets").unwrap();
        storage.assign_collection(id1, Some(col_id)).unwrap();
        assert_eq!(
            storage
                .query_items(SidebarFilter::Pinned, "", 0, 10)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            storage
                .query_items(SidebarFilter::Favorites, "", 0, 10)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            storage
                .query_items(SidebarFilter::Collection(col_id), "", 0, 10)
                .unwrap()
                .len(),
            1
        );

        for k in 0..5 {
            let c = make_text_clip(
                &format!("ephemeral_{k}"),
                &format!("temp item {k}"),
                20 + k,
                false,
            );
            storage.ingest_clip(&c, &policy, false).unwrap();
        }
        let retention = RetentionPolicy {
            max_unpinned_items: 2,
            auto_expire_days: None,
            sensitive_expire_minutes: None,
        };
        let pruned = storage
            .apply_retention(&retention)
            .expect("apply retention");
        assert!(pruned >= 4);
        assert!(storage.get_item_detail(id1).is_ok());

        storage.backup_to(&backup_dir).expect("backup");
        let restored = VaultStorage::open(&restored_dir, ConnectionMode::OpenOnDemand).unwrap();
        restored
            .restore_backup_from(&backup_dir)
            .expect("restore backup");
        assert!(restored.get_item_detail(id1).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&backup_dir);
        let _ = std::fs::remove_dir_all(&restored_dir);
    }

    #[test]
    fn benchmarks_on_demand_vs_persistent_connections() {
        let dir = std::env::temp_dir().join("fluent_clipboard_test_conn_bench");
        let res = benchmark_connection_modes(&dir, 80).expect("conn benchmark");
        assert!(res.on_demand_write_total_ms > 0.0);
        assert!(res.persistent_write_total_ms > 0.0);
        assert!(res.on_demand_search_avg_us > 0.0);
        assert!(res.persistent_search_avg_us > 0.0);
    }

    #[test]
    fn query_items_page_returns_accurate_count_and_fast_fts5_results() {
        let dir = std::env::temp_dir().join("fluent_clipboard_test_query_items_page");
        let _ = std::fs::remove_dir_all(&dir);
        let storage = VaultStorage::open(&dir, ConnectionMode::OpenOnDemand).expect("open storage");
        let policy = PrivacyConfig {
            monitoring_enabled: true,
            ..Default::default()
        };

        for i in 0..15 {
            let text = format!(
                "alpha_token item_{i:02} {}",
                if i % 3 == 0 {
                    "தமிழ்"
                } else {
                    "latin"
                }
            );
            let mut clip = make_text_clip(&format!("qpage_{i:03}"), &text, i + 1, false);
            if i == 1 {
                clip.category = ContentCategory::Links;
            }
            storage.ingest_clip(&clip, &policy, false).unwrap();
        }
        storage.set_pinned(3, true).unwrap();

        let (total_all, page0) = storage
            .query_items_page(SidebarFilter::All, "", 0, 5)
            .expect("page 0");
        assert_eq!(total_all, 15);
        assert_eq!(page0.len(), 5);
        assert!(page0[0].is_pinned, "pinned item must come first");

        let (total_ta, ta_items) = storage
            .query_items_page(SidebarFilter::All, "alpha_token தமிழ்", 0, 10)
            .expect("fts page");
        assert_eq!(total_ta, 5);
        assert_eq!(ta_items.len(), 5);
        assert!(ta_items[0].is_pinned || ta_items.iter().all(|x| !x.is_pinned));

        let (total_empty, empty_items) = storage
            .query_items_page(SidebarFilter::All, "no_such_token_xyz", 0, 10)
            .expect("empty fts page");
        assert_eq!(total_empty, 0);
        assert!(empty_items.is_empty());

        let (total_links, link_items) = storage
            .query_items_page(SidebarFilter::Links, "alpha_token", 0, 10)
            .expect("links fts page");
        assert_eq!(total_links, 1);
        assert_eq!(link_items.len(), 1);

        // Verify items.search_body is kept empty (deduplicated into items_fts only)
        let conn = Connection::open(storage.db_path()).unwrap();
        let non_empty_search_bodies: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM items WHERE search_body != ''",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            non_empty_search_bodies, 0,
            "items.search_body must remain empty"
        );

        let ver: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(ver, 5);

        // Verify UI-session-scoped bounded read connection toggles cleanly without leaking at idle
        assert!(!storage.is_ui_session_active());
        storage.set_ui_session_active(true);
        assert!(storage.is_ui_session_active());
        let (sess_total, sess_items) = storage
            .query_items_page(SidebarFilter::All, "alpha_token தமிழ்", 0, 10)
            .expect("session fts page");
        assert_eq!(sess_total, 5);
        assert_eq!(sess_items.len(), 5);
        storage.set_ui_session_active(false);
        assert!(!storage.is_ui_session_active());

        let ro = VaultStorage::open_read_only_bounded(&dir).expect("open read-only bounded");
        let (ro_total, _) = ro
            .query_items_page(SidebarFilter::All, "alpha_token", 0, 10)
            .expect("ro fts page");
        assert_eq!(ro_total, 15);
        drop(ro);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn separates_plain_and_encrypted_blob_variants_and_preserves_diacritics_in_fts() {
        let dir = std::env::temp_dir().join("fluent_clipboard_test_blob_variant_gc");
        let _ = std::fs::remove_dir_all(&dir);
        let storage = VaultStorage::open(&dir, ConnectionMode::OpenOnDemand).unwrap();

        // Two items with identical large payload (> 2 KiB external blob), one plaintext, one DPAPI-encrypted
        let shared_body = "Café résumé தமிழ் ".repeat(220);
        let clip_plain = make_text_clip("var_plain_01", &shared_body, 1, false);
        let clip_enc = make_text_clip("var_enc_02", &shared_body, 2, false);

        let policy_plain = PrivacyConfig {
            monitoring_enabled: true,
            encrypt_blobs_dpapi: false,
            ..Default::default()
        };
        let policy_enc = PrivacyConfig {
            monitoring_enabled: true,
            encrypt_blobs_dpapi: true,
            ..Default::default()
        };

        let id_plain = storage
            .ingest_clip(&clip_plain, &policy_plain, false)
            .unwrap();
        let id_enc = storage.ingest_clip(&clip_enc, &policy_enc, false).unwrap();

        let d_plain = storage.get_item_detail(id_plain).unwrap();
        let d_enc = storage.get_item_detail(id_enc).unwrap();
        assert!(!d_plain.representations[0].is_encrypted);
        assert!(d_enc.representations[0].is_encrypted);
        assert_eq!(
            storage
                .read_representation_bytes(&d_plain.representations[0])
                .unwrap(),
            shared_body.as_bytes()
        );
        assert_eq!(
            storage
                .read_representation_bytes(&d_enc.representations[0])
                .unwrap(),
            shared_body.as_bytes()
        );

        // Deleting plaintext item MUST NOT delete the encrypted `.dpapi` blob of the same content hash!
        storage.delete_item(id_plain).unwrap();
        assert_eq!(
            storage
                .read_representation_bytes(&d_enc.representations[0])
                .unwrap(),
            shared_body.as_bytes()
        );

        // Diacritic query (NFD combining acute accent e + \u{0301}) must survive sanitization
        let fts = sanitize_fts5_query("Cafe\u{0301} தமிழ்").expect("fts query");
        assert!(fts.contains("Cafe\u{0301}"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encrypts_existing_unencrypted_inline_and_disk_blobs_on_demand() {
        let dir = std::env::temp_dir().join("fluent_clipboard_test_dpapi_migrate_existing");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let vault_dir = dir.join("vault");
        let storage = VaultStorage::open(&vault_dir, ConnectionMode::OpenOnDemand).unwrap();
        let plain_policy = PrivacyConfig {
            monitoring_enabled: true,
            encrypt_blobs_dpapi: false,
            ..Default::default()
        };

        // 1. Small inline text representation (< 2048 B)
        let small_text = "InlineMigrationSecretToken_42";
        let id_small = storage
            .ingest_clip(
                &make_text_clip("mig_small", small_text, 1, false),
                &plain_policy,
                false,
            )
            .unwrap();

        // 2. Large external text representation (> 2048 B -> stored as `.bin` on disk)
        let large_text = "ExternalPlaintextBlobMarker_99 ".repeat(120);
        let id_large = storage
            .ingest_clip(
                &make_text_clip("mig_large", &large_text, 2, false),
                &plain_policy,
                false,
            )
            .unwrap();

        // 3. Unencrypted file snapshot
        let sample_file = dir.join("notes.txt");
        std::fs::write(&sample_file, b"SnapshotFilePayload_77").unwrap();
        let (cat, files) = crate::parsers::inspect_file_entries(std::slice::from_ref(&sample_file));
        let file_clip = CapturedClip {
            content_hash: "mig_file_03".into(),
            category: cat,
            title: "notes.txt".into(),
            text_preview: String::new(),
            search_body: "notes.txt".into(),
            source_app: "explorer.exe".into(),
            source_url: String::new(),
            clipboard_seq: 3,
            total_byte_size: 22,
            image_width: 0,
            image_height: 0,
            is_sensitive: false,
            cloud_restricted: false,
            captured_at_ms: 1_798_500_003_000,
            representations: vec![CapturedRepresentation {
                kind: FormatKind::Hdrop,
                format_name: "CF_HDROP".into(),
                data: crate::parsers::build_cf_hdrop(std::slice::from_ref(&sample_file)),
                thumb_png: None,
            }],
            files,
        };
        let id_file = storage
            .ingest_clip(&file_clip, &plain_policy, true)
            .unwrap();

        let large_before = storage.get_item_detail(id_large).unwrap();
        let large_hash = large_before.representations[0].blob_hash.clone().unwrap();
        let plain_bin_path = storage.blobs().blob_path_for(&large_hash, false);
        assert!(plain_bin_path.exists());

        // Migrate existing unencrypted items to DPAPI
        let migrated = storage
            .encrypt_existing_unencrypted_blobs()
            .expect("migrate existing blobs");
        assert_eq!(migrated, 4); // small inline, large external, file CF_HDROP inline, file snapshot

        // Plaintext `.bin` copy must be deleted and `.dpapi` ciphertext written instead
        assert!(!plain_bin_path.exists());
        let dpapi_path = storage.blobs().blob_path_for(&large_hash, true);
        assert!(dpapi_path.exists());
        let raw_dpapi = std::fs::read(&dpapi_path).unwrap();
        assert!(
            !raw_dpapi.windows(16).any(|w| w == b"ExternalPlaintex"),
            "DPAPI file on disk must not contain plaintext!"
        );

        // Verify all 3 items decrypt cleanly and have inline_data cleared
        let d_small = storage.get_item_detail(id_small).unwrap();
        assert!(d_small.representations[0].is_encrypted);
        assert!(d_small.representations[0].inline_data.is_none());
        assert_eq!(
            storage
                .read_representation_bytes(&d_small.representations[0])
                .unwrap(),
            small_text.as_bytes()
        );

        let d_large = storage.get_item_detail(id_large).unwrap();
        assert!(d_large.representations[0].is_encrypted);
        assert_eq!(
            storage
                .read_representation_bytes(&d_large.representations[0])
                .unwrap(),
            large_text.as_bytes()
        );

        let d_file = storage.get_item_detail(id_file).unwrap();
        assert!(d_file.files[0].snapshot_encrypted);
        let snap_h = d_file.files[0].snapshot_blob_hash.as_deref().unwrap();
        assert_eq!(
            storage.blobs().get_blob(snap_h, true).unwrap(),
            b"SnapshotFilePayload_77"
        );

        // Re-running migration should be idempotent (0 remaining)
        assert_eq!(storage.encrypt_existing_unencrypted_blobs().unwrap(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn retention_never_with_zero_limit_keeps_all_unpinned_items() {
        let dir = std::env::temp_dir().join("fluent_clipboard_test_ret_never_zero_limit");
        let _ = std::fs::remove_dir_all(&dir);
        let storage = VaultStorage::open(&dir, ConnectionMode::OpenOnDemand).unwrap();
        let policy = PrivacyConfig::default();

        for i in 0..5 {
            let clip = make_text_clip(
                &format!("ret_never_{i}"),
                &format!("Keep forever item #{i}"),
                i + 1,
                false,
            );
            storage.ingest_clip(&clip, &policy, false).unwrap();
        }
        assert_eq!(storage.count_items(SidebarFilter::All, "").unwrap(), 5);

        // Auto-delete = Never + max_unpinned_items = 0 must keep all regular unpinned items untouched
        let ret_never = RetentionPolicy {
            max_unpinned_items: 0,
            auto_expire_days: None,
            sensitive_expire_minutes: Some(30),
        };
        assert_eq!(storage.apply_retention(&ret_never).unwrap(), 0);
        assert_eq!(storage.count_items(SidebarFilter::All, "").unwrap(), 5);

        // Finite limit prunes as expected
        let ret_finite = RetentionPolicy {
            max_unpinned_items: 2,
            auto_expire_days: Some(30),
            sensitive_expire_minutes: Some(30),
        };
        assert_eq!(storage.apply_retention(&ret_finite).unwrap(), 3);
        assert_eq!(storage.count_items(SidebarFilter::All, "").unwrap(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reclassifies_legacy_copied_image_files_into_images_filter_on_migration() {
        let dir = std::env::temp_dir().join("fluent_clipboard_test_migrate_img_files");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let storage = VaultStorage::open(&dir, ConnectionMode::OpenOnDemand).unwrap();
        let policy = PrivacyConfig::default();

        let img_file = dir.join("Shin Chan.png");
        let rgba = image::RgbaImage::from_pixel(10, 10, image::Rgba([255, 200, 0, 255]));
        rgba.save(&img_file).unwrap();

        // Simulate legacy DB row where copied image file was stored with category='files'
        let legacy_clip = CapturedClip {
            content_hash: "legacy_img_file_01".into(),
            category: ContentCategory::Files,
            title: "Shin Chan.png".into(),
            text_preview: img_file.to_string_lossy().into_owned(),
            search_body: "Shin Chan.png".into(),
            source_app: "explorer.exe".into(),
            source_url: String::new(),
            clipboard_seq: 99,
            total_byte_size: 100,
            image_width: 0,
            image_height: 0,
            is_sensitive: false,
            cloud_restricted: false,
            captured_at_ms: 1_798_500_400_000,
            representations: vec![CapturedRepresentation {
                kind: FormatKind::Hdrop,
                format_name: "CF_HDROP".into(),
                data: crate::parsers::build_cf_hdrop(std::slice::from_ref(&img_file)),
                thumb_png: None,
            }],
            files: vec![crate::model::CapturedFileEntry {
                original_path: img_file.to_string_lossy().into_owned(),
                file_name: "Shin Chan.png".into(),
                extension: "png".into(),
                is_dir: false,
                is_video: false,
                file_size: 100,
                modified_at_ms: 0,
                exists: true,
                staged_snapshot_path: None,
            }],
        };
        let legacy_id = storage.ingest_clip(&legacy_clip, &policy, false).unwrap();

        // Roll migration version back to 4 to exercise v5 migration on reopen
        storage
            .with_conn(|conn| {
                conn.execute("DELETE FROM schema_migrations WHERE version >= 5", [])
                    .map_err(|e| e.to_string())?;
                Ok(())
            })
            .unwrap();
        drop(storage);

        let reopened = VaultStorage::open(&dir, ConnectionMode::OpenOnDemand).unwrap();
        let imgs = reopened
            .query_items(SidebarFilter::Images, "", 0, 10)
            .unwrap();
        assert_eq!(imgs.len(), 1);
        assert_eq!(imgs[0].id, legacy_id);
        assert_eq!(imgs[0].category, ContentCategory::Image);
        assert_eq!(reopened.count_items(SidebarFilter::Files, "").unwrap(), 0);

        let detail = reopened.get_item_detail(legacy_id).unwrap();
        assert_eq!(
            detail.primary_image_path.as_deref(),
            Some(img_file.to_string_lossy().as_ref())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
