use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::Manager;

pub struct DbState(pub Mutex<Connection>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThumbnailStatus {
    Pending,
    Ready,
    Error,
}

impl ThumbnailStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ThumbnailStatus::Pending => "pending",
            ThumbnailStatus::Ready => "ready",
            ThumbnailStatus::Error => "error",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "ready" => ThumbnailStatus::Ready,
            "error" => ThumbnailStatus::Error,
            _ => ThumbnailStatus::Pending,
        }
    }

    pub fn is_ready(&self) -> bool {
        matches!(self, ThumbnailStatus::Ready)
    }
}

impl fmt::Display for ThumbnailStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl rusqlite::ToSql for ThumbnailStatus {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        Ok(self.as_str().into())
    }
}

impl rusqlite::types::FromSql for ThumbnailStatus {
    fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
        let s = value.as_str()?;
        Ok(ThumbnailStatus::from_str(s))
    }
}

/// High-level metadata about a collection (summary, not detail).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Collection {
    pub id: i64,
    pub name: String,
    pub icon: String,
    pub icon_path: Option<String>,
    pub include_subfolders: bool,
    pub is_pinned: bool,
    pub item_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// Full detail of a collection including its configured paths.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionDetail {
    pub id: i64,
    pub name: String,
    pub icon: String,
    pub icon_path: Option<String>,
    pub include_subfolders: bool,
    pub is_pinned: bool,
    pub paths: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalSearchResultItem {
    pub id: i64,
    pub collection_id: i64,
    pub collection_name: String,
    pub path: String,
    pub filename: String,
    pub size: i64,
    pub modified_at: String,
    pub page_count: Option<i64>,
    pub file_type: String,
    pub thumbnail_key: Option<String>,
    pub thumbnail_status: String,
    pub is_favorite: bool,
}


/// A single file belonging to a collection.
///
/// Formerly named `Pdf`, this struct is collection-agnostic. The `file_type`
/// field identifies the content kind (pdf, embroidery, image, …) so the
/// frontend and thumbnail dispatch can branch appropriately.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionItem {
    pub id: i64,
    pub collection_id: i64,
    pub path: String,
    pub filename: String,
    pub size: i64,
    pub modified_at: String,
    pub page_count: Option<i64>,
    pub file_type: String,
    pub thumbnail_key: Option<String>,
    pub thumbnail_status: String,
    pub is_favorite: bool,
    /// Embroidery metadata (only for file_type = "embroidery").
    pub stitch_count: Option<i64>,
    pub color_count: Option<i64>,
    pub color_changes: Option<i64>,
    pub design_width_mm: Option<f64>,
    pub design_height_mm: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanProgress {
    pub stage: String,
    pub current: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateResult {
    pub found: usize,
    pub added: usize,
    pub removed: usize,
    pub updated: usize,
    /// Items whose size and modified time are unchanged.
    pub unchanged: usize,
    /// True when the scan was cancelled; the other counters are then partial.
    pub cancelled: bool,
    pub thumbnails_generated: usize,
    pub unavailable_paths: Vec<String>,
    pub errored_paths: Vec<String>,
    /// Items whose thumbnail could not be rendered (invalid/corrupt files).
    pub thumbnail_failed_paths: Vec<String>,
}

fn database_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Não foi possível localizar app_data_dir: {e}"))?;

    fs::create_dir_all(&dir)
        .map_err(|e| format!("Não foi possível criar diretório de dados: {e}"))?;

    Ok(dir.join("pdf_collection_viewer.sqlite"))
}

pub fn cache_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Não foi possível localizar app_data_dir: {e}"))?;

    let cache = dir.join("cache");
    fs::create_dir_all(&cache)
        .map_err(|e| format!("Não foi possível criar diretório de cache: {e}"))?;

    Ok(cache)
}

pub fn open_and_migrate(app: &tauri::AppHandle) -> Result<Connection, String> {
    let path = database_path(app)?;
    let conn = Connection::open(path)
        .map_err(|e| format!("Não foi possível abrir o SQLite: {e}"))?;

    init_schema(&conn)?;

    Ok(conn)
}

/// Creates the schema and applies the in-place migrations for legacy databases.
///
/// Split out of `open_and_migrate` so the full schema can be built on a plain
/// connection (tests, tooling) without an `AppHandle`.
pub fn init_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "
        PRAGMA foreign_keys = ON;
        PRAGMA journal_mode = WAL;
        PRAGMA synchronous = NORMAL;

        CREATE TABLE IF NOT EXISTS collections (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            icon TEXT NOT NULL DEFAULT '📚',
            icon_path TEXT,
            include_subfolders INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS collection_paths (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            collection_id INTEGER NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
            path TEXT NOT NULL,
            UNIQUE(collection_id, path)
        );

        CREATE TABLE IF NOT EXISTS files (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            collection_id INTEGER NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
            path TEXT NOT NULL,
            filename TEXT NOT NULL,
            size INTEGER NOT NULL,
            modified_at TEXT NOT NULL,
            page_count INTEGER,
            file_type TEXT NOT NULL DEFAULT 'pdf',
            thumbnail_key TEXT,
            thumbnail_status TEXT NOT NULL DEFAULT 'pending',
            is_favorite INTEGER NOT NULL DEFAULT 0,
            UNIQUE(collection_id, path)
        );

        CREATE INDEX IF NOT EXISTS idx_files_collection ON files(collection_id);
        CREATE INDEX IF NOT EXISTS idx_files_path ON files(path);

        CREATE TABLE IF NOT EXISTS tags (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE COLLATE NOCASE
        );

        CREATE TABLE IF NOT EXISTS file_tags (
            file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
            tag_id INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
            source TEXT NOT NULL DEFAULT 'ai',
            PRIMARY KEY (file_id, tag_id)
        );

        CREATE INDEX IF NOT EXISTS idx_file_tags_tag ON file_tags(tag_id);

        CREATE TABLE IF NOT EXISTS settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        -- ── Content search (FTS) ──
        -- One row per indexed PDF page. `text` is empty for pages with no
        -- extractable content (image-only pages before the visual pipeline).
        CREATE TABLE IF NOT EXISTS page_content (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
            page_number INTEGER NOT NULL,
            extraction_method TEXT NOT NULL DEFAULT 'native',
            text TEXT NOT NULL DEFAULT '',
            extractor_version INTEGER NOT NULL DEFAULT 1,
            indexed_at TEXT NOT NULL,
            UNIQUE(file_id, page_number)
        );

        CREATE INDEX IF NOT EXISTS idx_page_content_file ON page_content(file_id);

        -- Per-file index state for content search. Pending is also implicit
        -- whenever this row is missing or does not match the current file
        -- size/modified_at/extractor_version.
        CREATE TABLE IF NOT EXISTS file_index (
            file_id INTEGER PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE,
            status TEXT NOT NULL,
            error_message TEXT,
            file_size INTEGER NOT NULL,
            file_modified_at TEXT NOT NULL,
            extractor_version INTEGER NOT NULL,
            indexed_at TEXT
        );

        CREATE VIRTUAL TABLE IF NOT EXISTS page_content_fts USING fts5(
            text,
            content='page_content',
            content_rowid='id',
            tokenize='unicode61 remove_diacritics 2'
        );

        CREATE TRIGGER IF NOT EXISTS page_content_ai AFTER INSERT ON page_content BEGIN
            INSERT INTO page_content_fts(rowid, text) VALUES (new.id, new.text);
        END;
        CREATE TRIGGER IF NOT EXISTS page_content_ad AFTER DELETE ON page_content BEGIN
            INSERT INTO page_content_fts(page_content_fts, rowid, text)
            VALUES ('delete', old.id, old.text);
        END;
        CREATE TRIGGER IF NOT EXISTS page_content_au AFTER UPDATE ON page_content BEGIN
            INSERT INTO page_content_fts(page_content_fts, rowid, text)
            VALUES ('delete', old.id, old.text);
            INSERT INTO page_content_fts(rowid, text) VALUES (new.id, new.text);
        END;
        ",
    )
    .map_err(|e| format!("Não foi possível inicializar o banco: {e}"))?;

    // ── Migrations for legacy databases ──

    // Migration 1: rename legacy `pdfs` table → `files` and legacy indexes
    let has_pdfs_table: bool = conn
        .query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='pdfs'",
            [],
            |row| row.get(0),
        )
        .map_err(|e| format!("Falha ao verificar tabela pdfs: {e}"))?;

    if has_pdfs_table {
        let has_files_table: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='files'",
                [],
                |row| row.get(0),
            )
            .map_err(|e| format!("Falha ao verificar tabela files: {e}"))?;

        let should_rename_pdfs = if has_files_table {
            // Legacy upgrade: CREATE TABLE files may have created an empty sibling
            // table while data still lives in pdfs.
            let files_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM files", [], |row| row.get(0))
                .map_err(|e| format!("Falha ao contar registros em files: {e}"))?;
            let pdfs_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM pdfs", [], |row| row.get(0))
                .map_err(|e| format!("Falha ao contar registros em pdfs: {e}"))?;

            if files_count == 0 && pdfs_count > 0 {
                conn.execute("DROP INDEX IF EXISTS idx_files_collection", [])
                    .map_err(|e| format!("Falha ao dropar idx_files_collection: {e}"))?;
                conn.execute("DROP INDEX IF EXISTS idx_files_path", [])
                    .map_err(|e| format!("Falha ao dropar idx_files_path: {e}"))?;
                conn.execute("DROP TABLE files", [])
                    .map_err(|e| format!("Falha ao dropar tabela files vazia: {e}"))?;
                true
            } else {
                false
            }
        } else {
            true
        };

        if should_rename_pdfs {
            conn.execute("DROP INDEX IF EXISTS idx_pdfs_collection", [])
                .map_err(|e| format!("Falha ao dropar idx_pdfs_collection: {e}"))?;
            conn.execute("DROP INDEX IF EXISTS idx_pdfs_path", [])
                .map_err(|e| format!("Falha ao dropar idx_pdfs_path: {e}"))?;

            conn.execute("ALTER TABLE pdfs RENAME TO files", [])
                .map_err(|e| format!("Falha ao renomear pdfs → files: {e}"))?;

            conn.execute(
                "CREATE INDEX IF NOT EXISTS idx_files_collection ON files(collection_id)",
                [],
            )
            .map_err(|e| format!("Falha ao recriar idx_files_collection: {e}"))?;
            conn.execute("CREATE INDEX IF NOT EXISTS idx_files_path ON files(path)", [])
                .map_err(|e| format!("Falha ao recriar idx_files_path: {e}"))?;
        }
    }

    // Migration 2: add file_type column if missing
    let has_file_type: bool = conn
        .prepare("SELECT COUNT(*) FROM pragma_table_info('files') WHERE name = 'file_type'")
        .map_err(|e| format!("Falha ao verificar coluna file_type: {e}"))?
        .query_row([], |row| {
            let count: i64 = row.get(0)?;
            Ok(count > 0)
        })
        .map_err(|e| format!("Falha ao verificar coluna file_type: {e}"))?;

    if !has_file_type {
        conn.execute(
            "ALTER TABLE files ADD COLUMN file_type TEXT NOT NULL DEFAULT 'pdf'",
            [],
        )
        .map_err(|e| format!("Falha ao adicionar coluna file_type: {e}"))?;
    }

    // Migration 3: add is_favorite column if missing (older databases)
    let has_favorite: bool = conn
        .prepare("SELECT COUNT(*) FROM pragma_table_info('files') WHERE name = 'is_favorite'")
        .map_err(|e| format!("Falha ao verificar coluna is_favorite: {e}"))?
        .query_row([], |row| {
            let count: i64 = row.get(0)?;
            Ok(count > 0)
        })
        .map_err(|e| format!("Falha ao verificar coluna is_favorite: {e}"))?;

    if !has_favorite {
        conn.execute(
            "ALTER TABLE files ADD COLUMN is_favorite INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|e| format!("Falha ao adicionar coluna is_favorite: {e}"))?;
    }

    // Migration 4: add icon_path column to collections if missing
    let has_icon_path: bool = conn
        .prepare("SELECT COUNT(*) FROM pragma_table_info('collections') WHERE name = 'icon_path'")
        .map_err(|e| format!("Falha ao verificar coluna icon_path: {e}"))?
        .query_row([], |row| {
            let count: i64 = row.get(0)?;
            Ok(count > 0)
        })
        .map_err(|e| format!("Falha ao verificar coluna icon_path: {e}"))?;

    if !has_icon_path {
        conn.execute(
            "ALTER TABLE collections ADD COLUMN icon_path TEXT",
            [],
        )
        .map_err(|e| format!("Falha ao adicionar coluna icon_path: {e}"))?;
    }

    // Migration 5: embroidery metadata columns (only populated for
    // file_type = "embroidery" items once their thumbnail is generated).
    const EMBROIDERY_COLUMNS: [(&str, &str); 5] = [
        ("stitch_count", "INTEGER"),
        ("color_count", "INTEGER"),
        ("color_changes", "INTEGER"),
        ("design_width_mm", "REAL"),
        ("design_height_mm", "REAL"),
    ];

    for (column, decl) in EMBROIDERY_COLUMNS {
        let has_column: bool = conn
            .prepare(&format!(
                "SELECT COUNT(*) FROM pragma_table_info('files') WHERE name = '{column}'"
            ))
            .map_err(|e| format!("Falha ao verificar coluna {column}: {e}"))?
            .query_row([], |row| {
                let count: i64 = row.get(0)?;
                Ok(count > 0)
            })
            .map_err(|e| format!("Falha ao verificar coluna {column}: {e}"))?;

        if !has_column {
            conn.execute(
                &format!("ALTER TABLE files ADD COLUMN {column} {decl}"),
                [],
            )
            .map_err(|e| format!("Falha ao adicionar coluna {column}: {e}"))?;
        }
    }

    // Migration 6: add is_pinned column to collections if missing
    let has_is_pinned: bool = conn
        .prepare("SELECT COUNT(*) FROM pragma_table_info('collections') WHERE name = 'is_pinned'")
        .map_err(|e| format!("Falha ao verificar coluna is_pinned: {e}"))?
        .query_row([], |row| {
            let count: i64 = row.get(0)?;
            Ok(count > 0)
        })
        .map_err(|e| format!("Falha ao verificar coluna is_pinned: {e}"))?;

    if !has_is_pinned {
        conn.execute(
            "ALTER TABLE collections ADD COLUMN is_pinned INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(|e| format!("Falha ao adicionar coluna is_pinned: {e}"))?;
    }

    Ok(())
}


// ── Collections ──

/// Copies an image into the app cache under a content-hash based name and
/// returns the cached path, so the webview can load it regardless of where
/// the original file lives (asset protocol scope always covers the cache).
pub fn stage_image_in_cache(app: &tauri::AppHandle, src_path: &str) -> Result<String, String> {
    let cache = cache_dir(app)?;

    let ext = std::path::Path::new(src_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp") {
        return Err("Formato de imagem não suportado".to_string());
    }

    // Hash of the file contents so re-picking the same image reuses the copy
    // while a different image saved at the same path gets a fresh copy.
    let bytes = fs::read(src_path)
        .map_err(|e| format!("Não foi possível ler a imagem: {e}"))?;
    let key = format!("cover_src_{}.{ext}", sha256_hex_bytes(&bytes));
    let dest = cache.join(key);

    fs::write(&dest, &bytes)
        .map_err(|e| format!("Não foi possível copiar a imagem: {e}"))?;

    Ok(dest.display().to_string().replace('\\', "/"))
}

/// Generates a collection cover from a source image: crops the given rect
/// (in original-image pixels), resizes to 800x450 and saves as WebP in the
/// app cache directory. Returns the cached file path.
pub fn save_cover_to_cache(
    app: &tauri::AppHandle,
    src_path: &str,
    crop_x: f64,
    crop_y: f64,
    crop_w: f64,
    crop_h: f64,
) -> Result<String, String> {
    const COVER_W: u32 = 800;
    const COVER_H: u32 = 450;

    let cache = cache_dir(app)?;
    let img = image::open(src_path)
        .map_err(|e| format!("Não foi possível abrir a imagem: {e}"))?;

    let (nat_w, nat_h) = (img.width() as i64, img.height() as i64);
    // Clamp the crop rect to the image bounds, minimum 1px.
    let x = crop_x.round().clamp(0.0, (nat_w - 1) as f64) as u32;
    let y = crop_y.round().clamp(0.0, (nat_h - 1) as f64) as u32;
    let w = (crop_w.round().max(1.0) as u32).min(nat_w as u32 - x);
    let h = (crop_h.round().max(1.0) as u32).min(nat_h as u32 - y);

    let cropped = image::imageops::crop_imm(&img, x, y, w, h).to_image();
    let resized = image::imageops::resize(
        &cropped,
        COVER_W,
        COVER_H,
        image::imageops::FilterType::Lanczos3,
    );

    // The crop rect is part of the file name: re-cropping the same image writes
    // a new file (and therefore a new URL for the webview) instead of silently
    // reusing a cover that is already cached by the asset protocol.
    let key = format!(
        "collection_cover_{}.webp",
        sha256_hex(&format!("{src_path}:{crop_x}:{crop_y}:{crop_w}:{crop_h}"))
    );
    let dest = cache.join(&key);
    resized
        .save_with_format(&dest, image::ImageFormat::WebP)
        .map_err(|e| format!("Não foi possível salvar a capa: {e}"))?;

    Ok(dest.display().to_string().replace('\\', "/"))
}

/// Copies an image file into the app cache directory under a sha256-based key
/// and returns the cache path. Returns None if the extension is not a supported image type.
pub fn copy_icon_to_cache(app: &tauri::AppHandle, src_path: &str) -> Result<Option<String>, String> {
    let cache = cache_dir(app)?;

    let ext = std::path::Path::new(src_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let is_supported_image = matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"
    );

    if !is_supported_image {
        return Ok(None);
    }

    let key = format!("collection_icon_{}.{}", sha256_hex(src_path), ext);
    let dest = cache.join(&key);

    fs::copy(src_path, &dest)
        .map_err(|e| format!("Não foi possível copiar a imagem do ícone: {e}"))?;

    let normalized = dest.display().to_string().replace('\\', "/");
    Ok(Some(normalized))
}

fn sha256_hex(input: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn sha256_hex_bytes(input: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(input);
    format!("{:x}", hasher.finalize())
}

pub fn list_collections(conn: &Connection) -> Result<Vec<Collection>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT c.id, c.name, c.icon, c.icon_path, c.include_subfolders, c.created_at, c.updated_at, c.is_pinned,
                    (SELECT COUNT(*) FROM files f WHERE f.collection_id = c.id) as item_count
             FROM collections c
             ORDER BY c.is_pinned DESC, c.name COLLATE NOCASE",
        )
        .map_err(|e| format!("Falha ao preparar listagem: {e}"))?;

    let collections = stmt
        .query_map([], |row| {
            let include: i64 = row.get(4)?;
            let pinned: i64 = row.get(7)?;
            Ok(Collection {
                id: row.get(0)?,
                name: row.get(1)?,
                icon: row.get(2)?,
                icon_path: row.get(3)?,
                include_subfolders: include != 0,
                is_pinned: pinned != 0,
                item_count: row.get(8)?,
                created_at: row.get(5)?,
                updated_at: row.get(6)?,
            })
        })
        .map_err(|e| format!("Falha ao listar coleções: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Falha ao ler coleções: {e}"))?;

    Ok(collections)
}

pub fn get_collection(conn: &Connection, id: i64) -> Result<Option<CollectionDetail>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, name, icon, icon_path, include_subfolders, created_at, updated_at, is_pinned
             FROM collections WHERE id = ?1",
        )
        .map_err(|e| format!("Falha ao preparar consulta: {e}"))?;

    let result = stmt
        .query_row(params![id], |row| {
            let include: i64 = row.get(4)?;
            let pinned: i64 = row.get(7)?;
            Ok(CollectionDetail {
                id: row.get(0)?,
                name: row.get(1)?,
                icon: row.get(2)?,
                icon_path: row.get(3)?,
                include_subfolders: include != 0,
                is_pinned: pinned != 0,
                paths: Vec::new(),
                created_at: row.get(5)?,
                updated_at: row.get(6)?,
            })
        })
        .optional()
        .map_err(|e| format!("Falha ao consultar coleção: {e}"))?;

    let Some(mut collection) = result else {
        return Ok(None);
    };

    let mut path_stmt = conn
        .prepare("SELECT path FROM collection_paths WHERE collection_id = ?1 ORDER BY id")
        .map_err(|e| format!("Falha ao preparar paths: {e}"))?;

    let paths = path_stmt
        .query_map(params![id], |row| row.get::<_, String>(0))
        .map_err(|e| format!("Falha ao listar paths: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Falha ao ler paths: {e}"))?;

    collection.paths = paths;
    Ok(Some(collection))
}

fn ensure_unique_paths(paths: &[String]) -> Result<(), String> {
    let mut seen = std::collections::HashSet::with_capacity(paths.len());
    for path in paths {
        if !seen.insert(path.as_str()) {
            return Err(format!("Caminho duplicado na coleção: {path}"));
        }
    }
    Ok(())
}

pub fn create_collection(
    conn: &Connection,
    name: &str,
    icon: &str,
    icon_path: Option<&str>,
    paths: &[String],
    include_subfolders: bool,
) -> Result<Collection, String> {
    ensure_unique_paths(paths)?;

    let now = Utc::now().to_rfc3339();
    let include = if include_subfolders { 1 } else { 0 };

    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("Falha ao iniciar transação: {e}"))?;

    tx.execute(
        "INSERT INTO collections (name, icon, icon_path, include_subfolders, is_pinned, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6)",
        params![name, icon, icon_path, include, now, now],
    )
    .map_err(|e| format!("Falha ao criar coleção: {e}"))?;

    let id = tx.last_insert_rowid();

    for path in paths {
        tx.execute(
            "INSERT INTO collection_paths (collection_id, path) VALUES (?1, ?2)",
            params![id, path],
        )
        .map_err(|e| format!("Falha ao salvar path: {e}"))?;
    }

    tx.commit()
        .map_err(|e| format!("Falha ao confirmar transação: {e}"))?;

    Ok(Collection {
        id,
        name: name.to_string(),
        icon: icon.to_string(),
        icon_path: icon_path.map(|s| s.to_string()),
        include_subfolders,
        is_pinned: false,
        item_count: 0,
        created_at: now.clone(),
        updated_at: now,
    })
}

pub fn toggle_collection_pin(conn: &Connection, id: i64) -> Result<bool, String> {
    let current: i64 = conn
        .query_row(
            "SELECT is_pinned FROM collections WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .map_err(|e| format!("Falha ao consultar estado de fixação da coleção: {e}"))?;

    let new_value = if current != 0 { 0 } else { 1 };
    conn.execute(
        "UPDATE collections SET is_pinned = ?1 WHERE id = ?2",
        params![new_value, id],
    )
    .map_err(|e| format!("Falha ao atualizar fixação da coleção: {e}"))?;

    Ok(new_value != 0)
}

pub fn search_all_items(
    conn: &Connection,
    query: &str,
    limit: usize,
    collection_ids: Option<&[i64]>,
) -> Result<Vec<GlobalSearchResultItem>, String> {
    // Escape the LIKE wildcards so a query containing % or _ is matched
    // literally instead of turning into a match-everything pattern.
    let escaped = query
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let pattern = format!("%{escaped}%");
    let mut sql = String::from(
        "SELECT f.id, f.collection_id, c.name, f.path, f.filename, f.size, f.modified_at, f.page_count, f.file_type, f.thumbnail_key, f.thumbnail_status, f.is_favorite
         FROM files f
         JOIN collections c ON c.id = f.collection_id
         WHERE 1=1",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![pattern.into()];

    if let Some(ids) = collection_ids {
        if !ids.is_empty() {
            let placeholders: Vec<String> = ids
                .iter()
                .enumerate()
                .map(|(index, id)| {
                    bind_values.push(rusqlite::types::Value::from(*id));
                    format!("?{}", index + 2)
                })
                .collect();
            sql.push_str(&format!(
                " AND f.collection_id IN ({})",
                placeholders.join(", ")
            ));
        }
    }

    sql.push_str(
        " AND (f.filename LIKE ?1 ESCAPE '\\' OR f.path LIKE ?1 ESCAPE '\\' OR EXISTS (\n            SELECT 1 FROM file_tags ft\n            JOIN tags t ON t.id = ft.tag_id\n            WHERE ft.file_id = f.id AND t.name LIKE ?1 ESCAPE '\\'))",
    );

    let limit_index = bind_values.len() + 1;
    bind_values.push(rusqlite::types::Value::from(limit as i64));
    sql.push_str(&format!(
        " ORDER BY f.filename COLLATE NOCASE LIMIT ?{limit_index}"
    ));

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("Falha ao preparar busca global: {e}"))?;

    let rows = stmt
        .query_map(rusqlite::params_from_iter(bind_values.iter()), |row| {
            let status: ThumbnailStatus = row.get(10)?;
            let favorite: i64 = row.get(11)?;
            Ok(GlobalSearchResultItem {
                id: row.get(0)?,
                collection_id: row.get(1)?,
                collection_name: row.get(2)?,
                path: row.get(3)?,
                filename: row.get(4)?,
                size: row.get(5)?,
                modified_at: row.get(6)?,
                page_count: row.get(7)?,
                file_type: row.get(8)?,
                thumbnail_key: row.get(9)?,
                thumbnail_status: status.to_string(),
                is_favorite: favorite != 0,
            })
        })
        .map_err(|e| format!("Falha ao executar busca global: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Falha ao ler resultados da busca: {e}"))?;

    Ok(rows)
}

pub fn update_collection(
    conn: &Connection,
    id: i64,
    name: &str,
    icon: &str,
    icon_path: Option<&str>,
    paths: &[String],
    include_subfolders: bool,
) -> Result<(), String> {
    ensure_unique_paths(paths)?;

    let now = Utc::now().to_rfc3339();
    let include = if include_subfolders { 1 } else { 0 };

    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("Falha ao iniciar transação: {e}"))?;

    tx.execute(
        "UPDATE collections SET name = ?1, icon = ?2, icon_path = ?3, include_subfolders = ?4, updated_at = ?5 WHERE id = ?6",
        params![name, icon, icon_path, include, now, id],
    )
    .map_err(|e| format!("Falha ao atualizar coleção: {e}"))?;

    // Replace paths
    tx.execute(
        "DELETE FROM collection_paths WHERE collection_id = ?1",
        params![id],
    )
    .map_err(|e| format!("Falha ao limpar paths: {e}"))?;

    for path in paths {
        tx.execute(
            "INSERT INTO collection_paths (collection_id, path) VALUES (?1, ?2)",
            params![id, path],
        )
        .map_err(|e| format!("Falha ao salvar path: {e}"))?;
    }

    tx.commit()
        .map_err(|e| format!("Falha ao confirmar transação: {e}"))?;

    Ok(())
}

pub fn delete_collection(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute("DELETE FROM collections WHERE id = ?1", params![id])
        .map_err(|e| format!("Falha ao excluir coleção: {e}"))?;
    Ok(())
}

// ── Files (items) ──

pub fn list_items(conn: &Connection, collection_id: i64) -> Result<Vec<CollectionItem>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, collection_id, path, filename, size, modified_at, page_count, file_type, thumbnail_key, thumbnail_status, is_favorite, stitch_count, color_count, color_changes, design_width_mm, design_height_mm
             FROM files WHERE collection_id = ?1
             ORDER BY filename COLLATE NOCASE",
        )
        .map_err(|e| format!("Falha ao preparar listagem de itens: {e}"))?;

    let items = stmt
        .query_map(params![collection_id], |row| {
            let status: ThumbnailStatus = row.get(9)?;
            let favorite: i64 = row.get(10)?;
            Ok(CollectionItem {
                id: row.get(0)?,
                collection_id: row.get(1)?,
                path: row.get(2)?,
                filename: row.get(3)?,
                size: row.get(4)?,
                modified_at: row.get(5)?,
                page_count: row.get(6)?,
                file_type: row.get(7)?,
                thumbnail_key: row.get(8)?,
                thumbnail_status: status.to_string(),
                is_favorite: favorite != 0,
                stitch_count: row.get(11)?,
                color_count: row.get(12)?,
                color_changes: row.get(13)?,
                design_width_mm: row.get(14)?,
                design_height_mm: row.get(15)?,
            })
        })
        .map_err(|e| format!("Falha ao listar itens: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Falha ao ler itens: {e}"))?;

    Ok(items)
}

pub fn insert_item(
    conn: &Connection,
    collection_id: i64,
    path: &str,
    filename: &str,
    size: i64,
    modified_at: &str,
    file_type: &str,
) -> Result<i64, String> {
    conn.execute(
        "INSERT INTO files (collection_id, path, filename, size, modified_at, file_type, thumbnail_status)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![collection_id, path, filename, size, modified_at, file_type, ThumbnailStatus::Pending],
    )
    .map_err(|e| format!("Falha ao inserir item: {e}"))?;

    Ok(conn.last_insert_rowid())
}

pub fn update_item_metadata(
    conn: &Connection,
    id: i64,
    size: i64,
    modified_at: &str,
) -> Result<(), String> {
    conn.execute(
        "UPDATE files SET size = ?1, modified_at = ?2, thumbnail_status = ?3 WHERE id = ?4",
        params![size, modified_at, ThumbnailStatus::Pending, id],
    )
    .map_err(|e| format!("Falha ao atualizar item: {e}"))?;

    // The file changed: its previously indexed page content is stale. Dropping
    // the rows marks the file as implicitly pending for the content indexer.
    conn.execute("DELETE FROM page_content WHERE file_id = ?1", params![id])
        .map_err(|e| format!("Falha ao limpar conteúdo indexado do item: {e}"))?;
    conn.execute("DELETE FROM file_index WHERE file_id = ?1", params![id])
        .map_err(|e| format!("Falha ao limpar estado de indexação do item: {e}"))?;
    Ok(())
}

pub fn set_item_thumbnail(
    conn: &Connection,
    id: i64,
    page_count: Option<i64>,
    thumbnail_key: Option<&str>,
    status: ThumbnailStatus,
) -> Result<(), String> {
    conn.execute(
        "UPDATE files SET page_count = ?1, thumbnail_key = ?2, thumbnail_status = ?3 WHERE id = ?4",
        params![page_count, thumbnail_key, status, id],
    )
    .map_err(|e| format!("Falha ao atualizar thumbnail do item: {e}"))?;
    Ok(())
}

/// Persists embroidery metadata (stitch/color counts and design size) for an
/// item. Called right after its thumbnail is generated.
pub fn set_item_embroidery_stats(
    conn: &Connection,
    id: i64,
    stitch_count: i64,
    color_count: i64,
    color_changes: i64,
    width_mm: f64,
    height_mm: f64,
) -> Result<(), String> {
    conn.execute(
        "UPDATE files SET stitch_count = ?1, color_count = ?2, color_changes = ?3, design_width_mm = ?4, design_height_mm = ?5 WHERE id = ?6",
        params![stitch_count, color_count, color_changes, width_mm, height_mm, id],
    )
    .map_err(|e| format!("Falha ao salvar metadados do bordado: {e}"))?;
    Ok(())
}

pub fn delete_item(conn: &Connection, id: i64) -> Result<(), String> {
    conn.execute("DELETE FROM files WHERE id = ?1", params![id])
        .map_err(|e| format!("Falha ao excluir item: {e}"))?;
    Ok(())
}

/// Lightweight snapshot of an indexed item.
///
/// Lets a scan reconcile itself against the index with a single query instead of
/// one lookup per discovered file.
#[derive(Debug, Clone)]
pub struct IndexedItem {
    pub id: i64,
    pub path: String,
    pub size: i64,
    pub modified_at: String,
    pub thumbnail_key: Option<String>,
    pub thumbnail_status: String,
}

/// Loads every item of a collection as a lightweight index snapshot.
pub fn list_collection_index(
    conn: &Connection,
    collection_id: i64,
) -> Result<Vec<IndexedItem>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, path, size, modified_at, thumbnail_key, thumbnail_status
             FROM files WHERE collection_id = ?1",
        )
        .map_err(|e| format!("Falha ao preparar o índice da coleção: {e}"))?;

    let items = stmt
        .query_map(params![collection_id], |row| {
            Ok(IndexedItem {
                id: row.get(0)?,
                path: row.get(1)?,
                size: row.get(2)?,
                modified_at: row.get(3)?,
                thumbnail_key: row.get(4)?,
                thumbnail_status: row.get(5)?,
            })
        })
        .map_err(|e| format!("Falha ao carregar o índice da coleção: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Falha ao ler o índice da coleção: {e}"))?;

    Ok(items)
}

/// Deletes the given item ids in chunks and returns the number of rows removed.
///
/// Chunking keeps the statement inside SQLite's variable limit while replacing
/// thousands of individual autocommit DELETEs with a handful of statements.
pub fn delete_items_by_ids(conn: &Connection, ids: &[i64]) -> Result<usize, String> {
    const CHUNK: usize = 500;

    let mut removed = 0;
    for chunk in ids.chunks(CHUNK) {
        let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!("DELETE FROM files WHERE id IN ({placeholders})");
        let bind: Vec<&dyn rusqlite::ToSql> = chunk
            .iter()
            .map(|id| id as &dyn rusqlite::ToSql)
            .collect();
        removed += conn
            .execute(&sql, bind.as_slice())
            .map_err(|e| format!("Falha ao excluir itens obsoletos: {e}"))?;
    }

    Ok(removed)
}

pub fn update_collection_timestamp(conn: &Connection, collection_id: i64) -> Result<(), String> {
    let now = Utc::now().to_rfc3339();
    conn.execute(
        "UPDATE collections SET updated_at = ?1 WHERE id = ?2",
        params![now, collection_id],
    )
    .map_err(|e| format!("Falha ao atualizar timestamp da coleção: {e}"))?;
    Ok(())
}

pub fn list_all_thumbnail_keys(conn: &Connection) -> Result<Vec<String>, String> {
    let mut stmt = conn
        .prepare("SELECT thumbnail_key FROM files WHERE thumbnail_key IS NOT NULL")
        .map_err(|e| format!("Falha ao preparar consulta de thumbnail keys: {e}"))?;

    let keys = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| format!("Falha ao listar thumbnail keys: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Falha ao ler thumbnail keys: {e}"))?;

    Ok(keys)
}


/// Lists items across the given collections. When `collection_ids` is `None`
/// (or empty) every collection is considered; `favorites_only` restricts the
/// result to favorite items.
pub fn list_items_filtered(
    conn: &Connection,
    collection_ids: Option<&[i64]>,
    favorites_only: bool,
) -> Result<Vec<CollectionItem>, String> {
    let mut sql = String::from(
        "SELECT id, collection_id, path, filename, size, modified_at, page_count, file_type, thumbnail_key, thumbnail_status, is_favorite, stitch_count, color_count, color_changes, design_width_mm, design_height_mm
         FROM files WHERE 1=1",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = Vec::new();

    if let Some(ids) = collection_ids {
        if !ids.is_empty() {
            let placeholders: Vec<String> = ids
                .iter()
                .enumerate()
                .map(|(index, id)| {
                    bind_values.push(rusqlite::types::Value::from(*id));
                    format!("?{}", index + 1)
                })
                .collect();
            sql.push_str(&format!(
                " AND collection_id IN ({})",
                placeholders.join(", ")
            ));
        }
    }

    if favorites_only {
        sql.push_str(" AND is_favorite = 1");
    }

    sql.push_str(" ORDER BY filename COLLATE NOCASE");

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("Falha ao preparar listagem de itens: {e}"))?;

    let items = stmt
        .query_map(rusqlite::params_from_iter(bind_values.iter()), |row| {
            let status: ThumbnailStatus = row.get(9)?;
            let favorite: i64 = row.get(10)?;
            Ok(CollectionItem {
                id: row.get(0)?,
                collection_id: row.get(1)?,
                path: row.get(2)?,
                filename: row.get(3)?,
                size: row.get(4)?,
                modified_at: row.get(5)?,
                page_count: row.get(6)?,
                file_type: row.get(7)?,
                thumbnail_key: row.get(8)?,
                thumbnail_status: status.to_string(),
                is_favorite: favorite != 0,
                stitch_count: row.get(11)?,
                color_count: row.get(12)?,
                color_changes: row.get(13)?,
                design_width_mm: row.get(14)?,
                design_height_mm: row.get(15)?,
            })
        })
        .map_err(|e| format!("Falha ao listar itens: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Falha ao ler itens: {e}"))?;

    Ok(items)
}

pub fn get_item_by_id(conn: &Connection, id: i64) -> Result<Option<CollectionItem>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, collection_id, path, filename, size, modified_at, page_count, file_type, thumbnail_key, thumbnail_status, is_favorite, stitch_count, color_count, color_changes, design_width_mm, design_height_mm
             FROM files WHERE id = ?1",
        )
        .map_err(|e| format!("Falha ao preparar consulta de item por id: {e}"))?;

    let result = stmt
        .query_row(params![id], |row| {
            let status: ThumbnailStatus = row.get(9)?;
            let favorite: i64 = row.get(10)?;
            Ok(CollectionItem {
                id: row.get(0)?,
                collection_id: row.get(1)?,
                path: row.get(2)?,
                filename: row.get(3)?,
                size: row.get(4)?,
                modified_at: row.get(5)?,
                page_count: row.get(6)?,
                file_type: row.get(7)?,
                thumbnail_key: row.get(8)?,
                thumbnail_status: status.to_string(),
                is_favorite: favorite != 0,
                stitch_count: row.get(11)?,
                color_count: row.get(12)?,
                color_changes: row.get(13)?,
                design_width_mm: row.get(14)?,
                design_height_mm: row.get(15)?,
            })
        })
        .optional()
        .map_err(|e| format!("Falha ao consultar item por id: {e}"))?;

    Ok(result)
}

/// Removes all item records pointing to the given path across every collection.
/// Returns the number of records removed.
pub fn delete_item_by_path_all_collections(conn: &Connection, path: &str) -> Result<usize, String> {
    let removed = conn
        .execute("DELETE FROM files WHERE path = ?1", params![path])
        .map_err(|e| format!("Falha ao excluir itens por caminho: {e}"))?;
    Ok(removed)
}

/// Toggles the favorite flag of an item. Returns the new favorite state.
pub fn toggle_item_favorite(conn: &Connection, id: i64) -> Result<bool, String> {
    let current: i64 = conn
        .query_row(
            "SELECT is_favorite FROM files WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .map_err(|e| format!("Falha ao consultar favorito do item: {e}"))?;

    let new_value = if current != 0 { 0 } else { 1 };
    conn.execute(
        "UPDATE files SET is_favorite = ?1 WHERE id = ?2",
        params![new_value, id],
    )
    .map_err(|e| format!("Falha ao atualizar favorito do item: {e}"))?;

    Ok(new_value != 0)
}

// ── Content index (FTS) ──

/// A single content-search hit: the document, the page and the matching context.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentSearchResult {
    pub file_id: i64,
    pub collection_id: i64,
    pub collection_name: String,
    pub path: String,
    pub filename: String,
    pub page_number: i64,
    pub extraction_method: String,
    /// Snippet with `<mark>` around the matching terms.
    pub snippet: String,
}

/// A pending PDF waiting for content indexing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingIndexItem {
    pub id: i64,
    pub path: String,
    pub filename: String,
    pub size: i64,
    pub modified_at: String,
}

/// Index state of one file (for status surfacing in the UI).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileIndexStatusItem {
    pub file_id: i64,
    pub filename: String,
    pub status: String,
    pub error_message: Option<String>,
}

/// Lists PDFs that need (re)indexing: no `file_index` row yet, metadata no
/// longer matching the row, or a previous run that failed / was interrupted.
pub fn list_pending_pdf_index(
    conn: &Connection,
    extractor_version: i64,
    collection_ids: Option<&[i64]>,
) -> Result<Vec<PendingIndexItem>, String> {
    let mut sql = String::from(
        "SELECT f.id, f.path, f.filename, f.size, f.modified_at
         FROM files f
         LEFT JOIN file_index fi ON fi.file_id = f.id
         WHERE f.file_type = 'pdf'
         AND (fi.file_id IS NULL
              OR fi.file_size != f.size
              OR fi.file_modified_at != f.modified_at
              OR fi.extractor_version != ?1
              OR fi.status IN ('failed', 'pending', 'processing'))",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![extractor_version.into()];

    if let Some(ids) = collection_ids {
        if !ids.is_empty() {
            let placeholders: Vec<String> = ids
                .iter()
                .enumerate()
                .map(|(index, id)| {
                    bind_values.push(rusqlite::types::Value::from(*id));
                    format!("?{}", index + 2)
                })
                .collect();
            sql.push_str(&format!(
                " AND f.collection_id IN ({})",
                placeholders.join(", ")
            ));
        }
    }

    sql.push_str(" ORDER BY f.filename COLLATE NOCASE");

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("Falha ao preparar listagem de PDFs pendentes: {e}"))?;

    let items = stmt
        .query_map(rusqlite::params_from_iter(bind_values.iter()), |row| {
            Ok(PendingIndexItem {
                id: row.get(0)?,
                path: row.get(1)?,
                filename: row.get(2)?,
                size: row.get(3)?,
                modified_at: row.get(4)?,
            })
        })
        .map_err(|e| format!("Falha ao listar PDFs pendentes: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Falha ao ler PDFs pendentes: {e}"))?;

    Ok(items)
}

/// Persists the extracted pages of a file and marks its index state as
/// `done` (some page yielded text) or `no_text` (nothing extractable).
pub fn save_page_content(
    conn: &Connection,
    file_id: i64,
    file_size: i64,
    file_modified_at: &str,
    pages: &[(i64, &str, &str)], // (page_number, method, text)
    extractor_version: i64,
) -> Result<(), String> {
    let now = Utc::now().to_rfc3339();
    let has_text = pages.iter().any(|(_, _, text)| !text.trim().is_empty());
    let status = if has_text { "done" } else { "no_text" };

    conn.execute("DELETE FROM page_content WHERE file_id = ?1", params![file_id])
        .map_err(|e| format!("Falha ao remover conteúdo anterior: {e}"))?;

    {
        let mut stmt = conn
            .prepare(
                "INSERT INTO page_content (file_id, page_number, extraction_method, text, extractor_version, indexed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .map_err(|e| format!("Falha ao preparar inserção de página: {e}"))?;
        for (page_number, method, text) in pages {
            stmt.execute(params![file_id, page_number, method, text, extractor_version, now])
                .map_err(|e| format!("Falha ao inserir página {page_number}: {e}"))?;
        }
    }

    conn.execute(
        "INSERT INTO file_index (file_id, status, error_message, file_size, file_modified_at, extractor_version, indexed_at)
         VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6)
         ON CONFLICT(file_id) DO UPDATE SET
            status = excluded.status,
            error_message = NULL,
            file_size = excluded.file_size,
            file_modified_at = excluded.file_modified_at,
            extractor_version = excluded.extractor_version,
            indexed_at = excluded.indexed_at",
        params![file_id, status, file_size, file_modified_at, extractor_version, now],
    )
    .map_err(|e| format!("Falha ao salvar estado de indexação: {e}"))?;

    Ok(())
}

/// Marks a failed indexing attempt with its error message.
pub fn set_file_index_failed(
    conn: &Connection,
    file_id: i64,
    file_size: i64,
    file_modified_at: &str,
    extractor_version: i64,
    error_message: &str,
) -> Result<(), String> {
    let now = Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO file_index (file_id, status, error_message, file_size, file_modified_at, extractor_version, indexed_at)
         VALUES (?1, 'failed', ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(file_id) DO UPDATE SET
            status = 'failed',
            error_message = excluded.error_message,
            file_size = excluded.file_size,
            file_modified_at = excluded.file_modified_at,
            extractor_version = excluded.extractor_version,
            indexed_at = excluded.indexed_at",
        params![file_id, error_message, file_size, file_modified_at, extractor_version, now],
    )
    .map_err(|e| format!("Falha ao registrar falha de indexação: {e}"))?;
    Ok(())
}

/// Index state of every PDF in the given collections (all when `None`).
pub fn list_index_status(
    conn: &Connection,
    collection_ids: Option<&[i64]>,
) -> Result<Vec<FileIndexStatusItem>, String> {
    let mut sql = String::from(
        "SELECT f.id, f.filename, COALESCE(fi.status, 'pending'), fi.error_message
         FROM files f
         LEFT JOIN file_index fi ON fi.file_id = f.id
         WHERE f.file_type = 'pdf'",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = Vec::new();

    if let Some(ids) = collection_ids {
        if !ids.is_empty() {
            let placeholders: Vec<String> = ids
                .iter()
                .enumerate()
                .map(|(index, id)| {
                    bind_values.push(rusqlite::types::Value::from(*id));
                    format!("?{}", index + 1)
                })
                .collect();
            sql.push_str(&format!(
                " AND f.collection_id IN ({})",
                placeholders.join(", ")
            ));
        }
    }

    sql.push_str(" ORDER BY f.filename COLLATE NOCASE");

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("Falha ao preparar estado de indexação: {e}"))?;

    let items = stmt
        .query_map(rusqlite::params_from_iter(bind_values.iter()), |row| {
            Ok(FileIndexStatusItem {
                file_id: row.get(0)?,
                filename: row.get(1)?,
                status: row.get(2)?,
                error_message: row.get(3)?,
            })
        })
        .map_err(|e| format!("Falha ao listar estado de indexação: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Falha ao ler estado de indexação: {e}"))?;

    Ok(items)
}

/// Full-text search over indexed page content. Returns document, page and a
/// highlighted snippet per hit. Every term is quoted so user input is treated
/// as plain words (never as FTS query syntax).
pub fn search_content(
    conn: &Connection,
    query: &str,
    limit: usize,
    collection_ids: Option<&[i64]>,
) -> Result<Vec<ContentSearchResult>, String> {
    let match_query = query
        .split_whitespace()
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ");

    if match_query.is_empty() {
        return Ok(Vec::new());
    }

    let mut sql = String::from(
        "SELECT f.id, f.collection_id, c.name, f.path, f.filename, pc.page_number, pc.extraction_method,
                snippet(page_content_fts, 0, '\u{E000}', '\u{E001}', '…', 12)
         FROM page_content_fts
         JOIN page_content pc ON pc.id = page_content_fts.rowid
         JOIN files f ON f.id = pc.file_id
         JOIN collections c ON c.id = f.collection_id
         WHERE page_content_fts MATCH ?1 AND pc.text != ''",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![match_query.into()];

    if let Some(ids) = collection_ids {
        if !ids.is_empty() {
            let placeholders: Vec<String> = ids
                .iter()
                .enumerate()
                .map(|(index, id)| {
                    bind_values.push(rusqlite::types::Value::from(*id));
                    format!("?{}", index + 2)
                })
                .collect();
            sql.push_str(&format!(
                " AND f.collection_id IN ({})",
                placeholders.join(", ")
            ));
        }
    }

    let limit_index = bind_values.len() + 1;
    bind_values.push(rusqlite::types::Value::from(limit as i64));
    sql.push_str(&format!(
        " ORDER BY bm25(page_content_fts) LIMIT ?{limit_index}"
    ));

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("Falha ao preparar busca de conteúdo: {e}"))?;

    let results = stmt
        .query_map(rusqlite::params_from_iter(bind_values.iter()), |row| {
            Ok(ContentSearchResult {
                file_id: row.get(0)?,
                collection_id: row.get(1)?,
                collection_name: row.get(2)?,
                path: row.get(3)?,
                filename: row.get(4)?,
                page_number: row.get(5)?,
                extraction_method: row.get(6)?,
                snippet: row.get(7)?,
            })
        })
        .map_err(|e| format!("Falha ao executar busca de conteúdo: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Falha ao ler resultados de conteúdo: {e}"))?;

    Ok(results)
}

// ── Tags & settings (LLM tagging) ──

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ItemTags {
    pub item_id: i64,
    pub tags: Vec<String>,
}

pub fn get_setting(conn: &Connection, key: &str) -> Result<Option<String>, String> {
    conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        params![key],
        |row| row.get(0),
    )
    .optional()
    .map_err(|e| format!("Falha ao ler configuração '{key}': {e}"))
}

pub fn set_setting(conn: &Connection, key: &str, value: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(|e| format!("Falha ao salvar configuração '{key}': {e}"))?;
    Ok(())
}

/// Replaces the AI-generated tags of an item. Manual tags (source = 'manual')
/// are preserved. Names are normalized (trim + lowercase) and deduplicated.
pub fn replace_ai_tags(conn: &Connection, file_id: i64, tags: &[String]) -> Result<(), String> {
    let mut clean: Vec<String> = Vec::new();
    for tag in tags {
        let name = tag.trim().to_lowercase();
        if name.is_empty() || name.len() > 64 || clean.contains(&name) {
            continue;
        }
        clean.push(name);
    }

    conn.execute(
        "DELETE FROM file_tags WHERE file_id = ?1 AND source = 'ai'",
        params![file_id],
    )
    .map_err(|e| format!("Falha ao remover tags anteriores: {e}"))?;

    for name in clean {
        conn.execute("INSERT OR IGNORE INTO tags (name) VALUES (?1)", params![name])
            .map_err(|e| format!("Falha ao inserir tag '{name}': {e}"))?;
        conn.execute(
            "INSERT OR IGNORE INTO file_tags (file_id, tag_id, source)
             SELECT ?1, id, 'ai' FROM tags WHERE name = ?2",
            params![file_id, name],
        )
        .map_err(|e| format!("Falha ao vincular tag '{name}': {e}"))?;
    }

    // Remove tags that no longer reference any file.
    conn.execute(
        "DELETE FROM tags WHERE id NOT IN (SELECT DISTINCT tag_id FROM file_tags)",
        [],
    )
    .map_err(|e| format!("Falha ao limpar tags órfãs: {e}"))?;

    Ok(())
}

/// Returns the tags of the given items (empty vec entries when the item has none).
/// Queries in chunks to stay well below SQLite's variable limit and groups
/// results in O(N + R) using an index map.
pub fn get_item_tags(conn: &Connection, file_ids: &[i64]) -> Result<Vec<ItemTags>, String> {
    let mut result: Vec<ItemTags> = file_ids
        .iter()
        .map(|id| ItemTags {
            item_id: *id,
            tags: Vec::new(),
        })
        .collect();
    if file_ids.is_empty() {
        return Ok(result);
    }

    let mut indices_by_id: std::collections::HashMap<i64, Vec<usize>> =
        std::collections::HashMap::with_capacity(file_ids.len());
    let mut unique_ids: Vec<i64> = Vec::with_capacity(file_ids.len());
    for (idx, &id) in file_ids.iter().enumerate() {
        if !indices_by_id.contains_key(&id) {
            unique_ids.push(id);
        }
        indices_by_id.entry(id).or_default().push(idx);
    }

    for chunk in unique_ids.chunks(500) {
        let placeholders = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        let sql = format!(
            "SELECT ft.file_id, t.name FROM file_tags ft
             JOIN tags t ON t.id = ft.tag_id
             WHERE ft.file_id IN ({placeholders})
             ORDER BY t.name"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| format!("Falha ao preparar consulta de tags: {e}"))?;
        let bind: Vec<&dyn rusqlite::ToSql> =
            chunk.iter().map(|id| id as &dyn rusqlite::ToSql).collect();
        let rows = stmt
            .query_map(bind.as_slice(), |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| format!("Falha ao consultar tags: {e}"))?;

        for row in rows {
            let (item_id, name) = row.map_err(|e| format!("Falha ao ler tag: {e}"))?;
            if let Some(indices) = indices_by_id.get(&item_id) {
                for (pos, &idx) in indices.iter().enumerate() {
                    if pos + 1 == indices.len() {
                        result[idx].tags.push(name);
                        break;
                    } else {
                        result[idx].tags.push(name.clone());
                    }
                }
            }
        }
    }

    Ok(result)
}

/// Ids of the pdf items of a collection, optionally only those without AI tags.
pub fn list_pdf_item_ids(conn: &Connection, collection_id: i64, only_missing: bool) -> Result<Vec<i64>, String> {
    let sql = if only_missing {
        "SELECT id FROM files
         WHERE collection_id = ?1 AND file_type = 'pdf'
           AND id NOT IN (SELECT file_id FROM file_tags WHERE source = 'ai')
         ORDER BY id"
    } else {
        "SELECT id FROM files WHERE collection_id = ?1 AND file_type = 'pdf' ORDER BY id"
    };
    let mut stmt = conn
        .prepare(sql)
        .map_err(|e| format!("Falha ao preparar consulta de itens: {e}"))?;
    let rows = stmt
        .query_map(params![collection_id], |row| row.get(0))
        .map_err(|e| format!("Falha ao listar itens: {e}"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Falha ao ler itens: {e}"))
}
#[cfg(test)]
mod tests {
    use super::*;

    fn test_conn() -> Connection {
        let conn = Connection::open_in_memory().expect("sqlite em memoria");
        init_schema(&conn).expect("schema");
        conn
    }

    fn seed_collection(conn: &Connection, name: &str) -> i64 {
        let paths = vec![format!("/tmp/{name}")];
        create_collection(conn, name, "icone", None, &paths, true)
            .expect("colecao")
            .id
    }

    #[test]
    fn init_schema_covers_every_migrated_column() {
        let conn = test_conn();

        let files_columns: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('files')
                 WHERE name IN ('file_type', 'is_favorite', 'stitch_count', 'color_count',
                                'color_changes', 'design_width_mm', 'design_height_mm')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(files_columns, 7);

        let collection_columns: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('collections')
                 WHERE name IN ('icon_path', 'is_pinned')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(collection_columns, 2);

        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'
                 AND name IN ('collections', 'collection_paths', 'files', 'tags',
                              'file_tags', 'settings')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 6);
    }

    #[test]
    fn init_schema_is_idempotent() {
        let conn = test_conn();
        init_schema(&conn).expect("segunda execucao");
    }

    #[test]
    fn content_index_saves_and_searches_by_page() {
        let conn = test_conn();
        let collection = seed_collection(&conn, "receitas");
        let item = insert_item(&conn, collection, "/r/receita.pdf", "receita.pdf", 10, "10", "pdf").unwrap();

        let pages = vec![
            (1i64, "native", "Receita de croche com linha número 10"),
            (2i64, "native", "Instrucoes: execute dois pontos altos"),
            (3i64, "native", ""),
        ];
        save_page_content(&conn, item, 10, "10", &pages, 1).unwrap();

        let results = search_content(&conn, "croche", 10, None).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].file_id, item);
        assert_eq!(results[0].page_number, 1);
        assert_eq!(results[0].extraction_method, "native");
        assert!(results[0].snippet.contains("croche"));
        assert!(results[0].snippet.contains('\u{E000}'));
        assert!(results[0].snippet.contains('\u{E001}'));

        // Multi-term search matches the page containing both words.
        let results = search_content(&conn, "instrucoes pontos", 10, None).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].page_number, 2);

        // Empty pages never match, other terms do not hit.
        assert!(search_content(&conn, "qualquer", 10, None).unwrap().is_empty());

        // Status: two text pages -> done.
        let status = list_index_status(&conn, None).unwrap();
        assert_eq!(status[0].status, "done");

        // Collection scope filter.
        assert!(search_content(&conn, "croche", 10, Some(&[collection + 100])).unwrap().is_empty());
    }

    #[test]
    fn content_index_marks_no_text_when_all_pages_are_empty() {
        let conn = test_conn();
        let collection = seed_collection(&conn, "visuais");
        let item = insert_item(&conn, collection, "/v/scan.pdf", "scan.pdf", 5, "5", "pdf").unwrap();

        save_page_content(&conn, item, 5, "5", &[(1i64, "native", "")], 1).unwrap();

        let status = list_index_status(&conn, None).unwrap();
        assert_eq!(status[0].status, "no_text");
    }

    #[test]
    fn content_index_reindexes_when_file_metadata_changes() {
        let conn = test_conn();
        let collection = seed_collection(&conn, "mutavel");
        let item = insert_item(&conn, collection, "/m/doc.pdf", "doc.pdf", 5, "5", "pdf").unwrap();

        save_page_content(&conn, item, 5, "5", &[(1i64, "native", "texto original da pagina")], 1).unwrap();
        assert_eq!(list_pending_pdf_index(&conn, 1, None).unwrap().len(), 0);

        // Same metadata, but a new extractor version -> pending again.
        assert_eq!(list_pending_pdf_index(&conn, 2, None).unwrap().len(), 1);

        // File changed on disk -> page content is dropped and file is pending.
        update_item_metadata(&conn, item, 99, "99").unwrap();
        assert!(search_content(&conn, "original", 10, None).unwrap().is_empty());
        let pending = list_pending_pdf_index(&conn, 1, None).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, item);
    }

    #[test]
    fn content_index_failed_files_are_pending_again() {
        let conn = test_conn();
        let collection = seed_collection(&conn, "falha");
        let item = insert_item(&conn, collection, "/f/err.pdf", "err.pdf", 5, "5", "pdf").unwrap();

        set_file_index_failed(&conn, item, 5, "5", 1, "PDF corrompido").unwrap();
        assert!(search_content(&conn, "qualquer", 10, None).unwrap().is_empty());

        let pending = list_pending_pdf_index(&conn, 1, None).unwrap();
        assert_eq!(pending.len(), 1);

        let status = list_index_status(&conn, None).unwrap();
        assert_eq!(status[0].status, "failed");
        assert_eq!(status[0].error_message.as_deref(), Some("PDF corrompido"));
    }

    #[test]
    fn index_lists_only_the_requested_collection() {
        let conn = test_conn();
        let first = seed_collection(&conn, "a");
        let second = seed_collection(&conn, "b");

        insert_item(&conn, first, "/x/one.pdf", "one.pdf", 10, "100", "pdf").unwrap();
        insert_item(&conn, first, "/x/two.pes", "two.pes", 20, "200", "embroidery").unwrap();
        insert_item(&conn, second, "/y/three.pdf", "three.pdf", 30, "300", "pdf").unwrap();

        let index = list_collection_index(&conn, first).unwrap();
        assert_eq!(index.len(), 2);
        assert!(index.iter().all(|entry| entry.path.starts_with("/x/")));

        let two = index.iter().find(|e| e.path == "/x/two.pes").unwrap();
        assert_eq!(two.size, 20);
        assert_eq!(two.modified_at, "200");
        assert_eq!(two.thumbnail_status, "pending");
        assert!(two.thumbnail_key.is_none());
    }

    #[test]
    fn index_reports_thumbnail_metadata() {
        let conn = test_conn();
        let collection = seed_collection(&conn, "c");
        let item = insert_item(&conn, collection, "/c/a.pdf", "a.pdf", 5, "5", "pdf").unwrap();

        set_item_thumbnail(&conn, item, Some(7), Some("abc.webp"), ThumbnailStatus::Ready)
            .unwrap();

        let index = list_collection_index(&conn, collection).unwrap();
        assert_eq!(index.len(), 1);
        assert_eq!(index[0].thumbnail_key.as_deref(), Some("abc.webp"));
        assert_eq!(index[0].thumbnail_status, "ready");
    }

    #[test]
    fn delete_items_by_ids_removes_only_requested_rows() {
        let conn = test_conn();
        let collection = seed_collection(&conn, "d");
        let keep = insert_item(&conn, collection, "/keep.pdf", "keep.pdf", 1, "1", "pdf").unwrap();
        let doomed: Vec<i64> = (0..3)
            .map(|i| {
                insert_item(&conn, collection, &format!("/doomed{i}.pdf"), "d.pdf", 1, "1", "pdf")
                    .unwrap()
            })
            .collect();

        assert_eq!(delete_items_by_ids(&conn, &doomed).unwrap(), 3);

        let remaining = list_items(&conn, collection).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, keep);
    }

    #[test]
    fn delete_items_by_ids_accepts_empty_and_multi_chunk_input() {
        let conn = test_conn();
        let collection = seed_collection(&conn, "e");
        assert_eq!(delete_items_by_ids(&conn, &[]).unwrap(), 0);

        let ids: Vec<i64> = (0..1200)
            .map(|i| {
                insert_item(&conn, collection, &format!("/f{i}.pdf"), "f.pdf", 1, "1", "pdf")
                    .unwrap()
            })
            .collect();

        assert_eq!(delete_items_by_ids(&conn, &ids).unwrap(), 1200);
        assert!(list_items(&conn, collection).unwrap().is_empty());
    }

    #[test]
    fn thumbnail_keys_skip_items_without_a_thumbnail() {
        let conn = test_conn();
        let collection = seed_collection(&conn, "f");
        let with_key =
            insert_item(&conn, collection, "/with.pdf", "with.pdf", 1, "1", "pdf").unwrap();
        let _without =
            insert_item(&conn, collection, "/without.pdf", "without.pdf", 1, "1", "pdf").unwrap();

        set_item_thumbnail(&conn, with_key, Some(2), Some("key.webp"), ThumbnailStatus::Ready)
            .unwrap();

        assert_eq!(
            list_all_thumbnail_keys(&conn).unwrap(),
            vec!["key.webp".to_string()]
        );
    }

    #[test]
    fn deleting_a_collection_cascades_to_items() {
        let conn = test_conn();
        let collection = seed_collection(&conn, "g");
        insert_item(&conn, collection, "/g/a.pdf", "a.pdf", 1, "1", "pdf").unwrap();

        delete_collection(&conn, collection).unwrap();

        assert!(list_items(&conn, collection).unwrap().is_empty());
        assert!(list_collection_index(&conn, collection).unwrap().is_empty());
    }

    #[test]
    fn update_item_metadata_resets_thumbnail_status() {
        let conn = test_conn();
        let collection = seed_collection(&conn, "h");
        let item = insert_item(&conn, collection, "/h/a.pdf", "a.pdf", 1, "1", "pdf").unwrap();
        set_item_thumbnail(&conn, item, Some(1), Some("h.webp"), ThumbnailStatus::Ready).unwrap();

        update_item_metadata(&conn, item, 99, "99").unwrap();

        let index = list_collection_index(&conn, collection).unwrap();
        assert_eq!(index[0].size, 99);
        assert_eq!(index[0].modified_at, "99");
        assert_eq!(index[0].thumbnail_status, "pending");
    }

    #[test]
    fn create_collection_with_multiple_paths_persists_all_paths() {
        let conn = test_conn();
        let paths = vec!["/pasta/a".to_string(), "/pasta/b".to_string()];
        let created = create_collection(&conn, "Bordados", "🧵", None, &paths, true).unwrap();

        let detail = get_collection(&conn, created.id).unwrap().unwrap();
        assert_eq!(detail.name, "Bordados");
        assert_eq!(detail.icon, "🧵");
        assert!(detail.include_subfolders);
        assert_eq!(detail.paths, paths);
    }

    #[test]
    fn update_collection_updates_metadata_and_paths() {
        let conn = test_conn();
        let initial_paths = vec!["/pasta/a".to_string(), "/pasta/b".to_string()];
        let created = create_collection(&conn, "Inicial", "📚", None, &initial_paths, true).unwrap();

        let next_paths = vec!["/pasta/c".to_string(), "/pasta/d".to_string()];
        update_collection(&conn, created.id, "Atualizada", "🎨", None, &next_paths, false).unwrap();

        let detail = get_collection(&conn, created.id).unwrap().unwrap();
        assert_eq!(detail.name, "Atualizada");
        assert_eq!(detail.icon, "🎨");
        assert!(!detail.include_subfolders);
        assert_eq!(detail.paths, next_paths);
    }

    #[test]
    fn duplicate_paths_are_rejected_without_partial_create() {
        let conn = test_conn();
        let dup_paths = vec!["/pasta/a".to_string(), "/pasta/a".to_string()];

        let err = create_collection(&conn, "Duplicada", "📚", None, &dup_paths, true).unwrap_err();
        assert!(err.contains("duplicado"));
        assert!(list_collections(&conn).unwrap().is_empty());
    }

    #[test]
    fn update_collection_preserves_previous_data_when_duplicate_path_fails() {
        let conn = test_conn();
        let original_paths = vec!["/pasta/orig1".to_string(), "/pasta/orig2".to_string()];
        let created = create_collection(&conn, "Original", "📚", None, &original_paths, true).unwrap();

        let bad_paths = vec!["/pasta/novo".to_string(), "/pasta/novo".to_string()];
        let err = update_collection(&conn, created.id, "Alterada", "🔥", None, &bad_paths, false).unwrap_err();
        assert!(err.contains("duplicado"));

        let detail = get_collection(&conn, created.id).unwrap().unwrap();
        assert_eq!(detail.name, "Original");
        assert_eq!(detail.icon, "📚");
        assert!(detail.include_subfolders);
        assert_eq!(detail.paths, original_paths);
    }

    #[test]
    fn update_collection_rolls_back_completely_on_insert_failure() {
        let conn = test_conn();
        let original_paths = vec!["/pasta/orig1".to_string(), "/pasta/orig2".to_string()];
        let created = create_collection(&conn, "Original", "📚", None, &original_paths, true).unwrap();

        // Force a failure during INSERT INTO collection_paths (after UPDATE + DELETE already ran)
        conn.execute_batch(
            "CREATE TRIGGER fail_on_second_path
             BEFORE INSERT ON collection_paths
             WHEN NEW.path = '/pasta/fail'
             BEGIN
                 SELECT RAISE(ABORT, 'falha simulada');
             END;",
        )
        .unwrap();

        let next_paths = vec!["/pasta/ok".to_string(), "/pasta/fail".to_string()];
        let err = update_collection(&conn, created.id, "Alterada", "🔥", None, &next_paths, false).unwrap_err();
        assert!(err.contains("falha simulada"));

        let detail = get_collection(&conn, created.id).unwrap().unwrap();
        assert_eq!(detail.name, "Original");
        assert_eq!(detail.icon, "📚");
        assert!(detail.include_subfolders);
        assert_eq!(detail.paths, original_paths);
    }

    #[test]
    fn get_item_tags_handles_empty_input() {
        let conn = test_conn();
        assert!(get_item_tags(&conn, &[]).unwrap().is_empty());
    }

    #[test]
    fn get_item_tags_handles_small_collection_with_and_without_tags() {
        let conn = test_conn();
        let collection = seed_collection(&conn, "tags-small");
        let a = insert_item(&conn, collection, "/a.pdf", "a.pdf", 1, "1", "pdf").unwrap();
        let b = insert_item(&conn, collection, "/b.pdf", "b.pdf", 1, "1", "pdf").unwrap();

        replace_ai_tags(
            &conn,
            a,
            &["zebra".to_string(), "amigurumi".to_string(), "crochet".to_string()],
        )
        .unwrap();

        let rows = get_item_tags(&conn, &[b, a, b]).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].item_id, b);
        assert!(rows[0].tags.is_empty());
        assert_eq!(rows[1].item_id, a);
        assert_eq!(rows[1].tags, vec!["amigurumi", "crochet", "zebra"]);
        assert_eq!(rows[2].item_id, b);
        assert!(rows[2].tags.is_empty());
    }

    #[test]
    fn get_item_tags_supports_more_than_1000_ids_across_chunks() {
        let conn = test_conn();
        let collection = seed_collection(&conn, "tags-large");
        let ids: Vec<i64> = (0..1250)
            .map(|i| {
                insert_item(&conn, collection, &format!("/t{i}.pdf"), "t.pdf", 1, "1", "pdf")
                    .unwrap()
            })
            .collect();

        replace_ai_tags(&conn, ids[0], &["first".to_string()]).unwrap();
        replace_ai_tags(&conn, ids[600], &["mid-b".to_string(), "mid-a".to_string()]).unwrap();
        replace_ai_tags(&conn, ids[1249], &["last".to_string()]).unwrap();

        let rows = get_item_tags(&conn, &ids).unwrap();
        assert_eq!(rows.len(), 1250);
        assert_eq!(rows[0].tags, vec!["first"]);
        assert!(rows[1].tags.is_empty());
        assert_eq!(rows[600].tags, vec!["mid-a", "mid-b"]);
        assert_eq!(rows[1249].tags, vec!["last"]);
    }

    #[test]
    fn file_backed_db_activates_wal_and_normal_synchronous() {
        let dir = std::env::temp_dir().join(format!("pcv_wal_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let db_path = dir.join("test_wal.sqlite");

        {
            let conn = Connection::open(&db_path).unwrap();
            init_schema(&conn).unwrap();

            let journal_mode: String = conn
                .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
                .unwrap();
            let synchronous: i64 = conn
                .query_row("PRAGMA synchronous;", [], |row| row.get(0))
                .unwrap();

            assert_eq!(journal_mode.to_lowercase(), "wal");
            assert_eq!(synchronous, 1);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn batched_transactions_insert_5000_items_under_wal() {
        let dir = std::env::temp_dir().join(format!("pcv_batch_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let db_path = dir.join("test_batch.sqlite");

        {
            let conn = Connection::open(&db_path).unwrap();
            init_schema(&conn).unwrap();
            let collection = seed_collection(&conn, "5k");

            for batch_start in (0..5000).step_by(250) {
                let tx = conn.unchecked_transaction().unwrap();
                for i in batch_start..(batch_start + 250) {
                    insert_item(
                        &tx,
                        collection,
                        &format!("/col/item_{i}.pdf"),
                        &format!("item_{i}.pdf"),
                        1024,
                        "1700000000",
                        "pdf",
                    )
                    .unwrap();
                }
                tx.commit().unwrap();
            }

            let items = list_items(&conn, collection).unwrap();
            assert_eq!(items.len(), 5000);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}