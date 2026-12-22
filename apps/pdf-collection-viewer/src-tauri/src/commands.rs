use crate::db::{self, DbState, ThumbnailStatus, UpdateResult};
use crate::file_types::FileType;
use crate::scan;
use crate::scanner;
use crate::thumbnails;
use crate::ScanCancels;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

// Collections

#[tauri::command]
pub fn list_collections(state: State<DbState>) -> Result<Vec<db::Collection>, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::list_collections(&conn)
}

#[tauri::command]
pub fn create_collection(
    app: AppHandle,
    state: State<DbState>,
    name: String,
    icon: String,
    icon_path: Option<String>,
    paths: Vec<String>,
    include_subfolders: bool,
) -> Result<db::Collection, String> {
    if name.trim().is_empty() {
        return Err("O nome da coleção é obrigatório".to_string());
    }
    if paths.is_empty() || paths.iter().any(|path| path.trim().is_empty()) {
        return Err("Adicione pelo menos um caminho de pasta".to_string());
    }

    validate_collection_paths(&paths, true)?;

    let resolved_icon_path = resolve_icon_path(&app, icon_path.as_deref())?;

    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::create_collection(&conn, &name, &icon, resolved_icon_path.as_deref(), &paths, include_subfolders)
}

#[tauri::command]
pub fn update_collection(
    app: AppHandle,
    state: State<DbState>,
    id: i64,
    name: String,
    icon: String,
    icon_path: Option<String>,
    paths: Vec<String>,
    include_subfolders: bool,
) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("O nome da coleção é obrigatório".to_string());
    }
    if paths.is_empty() || paths.iter().any(|path| path.trim().is_empty()) {
        return Err("Adicione pelo menos um caminho de pasta".to_string());
    }

    validate_collection_paths(&paths, false)?;


    let resolved_icon_path = resolve_icon_path(&app, icon_path.as_deref())?;

    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::update_collection(&conn, id, &name, &icon, resolved_icon_path.as_deref(), &paths, include_subfolders)
}

/// Paths that are already generated covers living in the app cache are stored
/// as-is; anything else is treated as a raw user image and copied to the cache.
fn resolve_icon_path(app: &AppHandle, icon_path: Option<&str>) -> Result<Option<String>, String> {
    let Some(path) = icon_path else {
        return Ok(None);
    };

    let file_name = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if file_name.starts_with("collection_cover_") {
        // Cover already lives in the app cache. If it went missing (e.g. wiped
        // by an older orphan-cleanup), degrade gracefully instead of failing
        // the whole collection save.
        if Path::new(path).exists() {
            return Ok(Some(path.to_string()));
        }
        eprintln!("[resolve_icon_path] capa não encontrada no cache, ignorando: {path}");
        return Ok(None);
    }

    db::copy_icon_to_cache(app, path)
}

/// Generates the collection cover from a picked image: crops and resizes it
/// into a fixed 800x450 WebP stored in the app cache directory. The image work
/// runs on the blocking pool so the UI stays smooth.
#[tauri::command]
pub async fn save_collection_cover(
    app: AppHandle,
    src_path: String,
    crop_x: f64,
    crop_y: f64,
    crop_w: f64,
    crop_h: f64,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        db::save_cover_to_cache(&app, &src_path, crop_x, crop_y, crop_w, crop_h)
    })
    .await
    .map_err(|e| format!("Falha ao gerar a capa: {e}"))?
}

#[tauri::command]
pub fn delete_collection(state: State<DbState>, id: i64) -> Result<(), String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::delete_collection(&conn, id)
}

#[tauri::command]
pub fn get_collection(state: State<DbState>, id: i64) -> Result<Option<db::CollectionDetail>, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::get_collection(&conn, id)
}

// Items

#[tauri::command]
pub fn list_items(state: State<DbState>, collection_id: i64) -> Result<Vec<db::CollectionItem>, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::list_items(&conn, collection_id)
}

// Scan / Update

const SCAN_DB_BATCH_SIZE: usize = 250;
const THUMBNAIL_DB_BATCH_SIZE: usize = 50;

enum ScanWriteOp<'a> {
    InsertNew {
        item: &'a scanner::ScannedItem,
        preexisting_thumb_key: Option<String>,
    },
    UpdateModified {
        existing_id: i64,
        item: &'a scanner::ScannedItem,
    },
}

enum ThumbnailDbUpdate {
    Success {
        item_id: i64,
        page_count: Option<i64>,
        thumbnail_key: String,
        embroidery_stats: Option<crate::embroidery::EmbroideryStats>,
    },
    Error {
        item_id: i64,
    },
}

fn flush_thumbnail_updates(
    conn: &rusqlite::Connection,
    updates: &mut Vec<ThumbnailDbUpdate>,
) -> Result<(), String> {
    if updates.is_empty() {
        return Ok(());
    }
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("Falha ao iniciar transação de miniaturas: {e}"))?;
    for update in updates.drain(..) {
        match update {
            ThumbnailDbUpdate::Success {
                item_id,
                page_count,
                thumbnail_key,
                embroidery_stats,
            } => {
                db::set_item_thumbnail(
                    &tx,
                    item_id,
                    page_count,
                    Some(&thumbnail_key),
                    ThumbnailStatus::Ready,
                )?;
                if let Some(stats) = embroidery_stats {
                    db::set_item_embroidery_stats(
                        &tx,
                        item_id,
                        stats.stitch_count,
                        stats.color_count,
                        stats.color_changes,
                        stats.width_mm,
                        stats.height_mm,
                    )?;
                }
            }
            ThumbnailDbUpdate::Error { item_id } => {
                db::set_item_thumbnail(&tx, item_id, None, None, ThumbnailStatus::Error)?;
            }
        }
    }
    tx.commit()
        .map_err(|e| format!("Falha ao confirmar transação de miniaturas: {e}"))?;
    Ok(())
}

#[tauri::command]
pub async fn update_collection_scan(
    app: AppHandle,
    cancels: State<'_, ScanCancels>,
    collection_id: i64,
) -> Result<UpdateResult, String> {
    if !cancels.try_mark_active(collection_id) {
        return Err("Já existe uma atualização em andamento para esta coleção.".to_string());
    }
    let _guard = OwnedScanClearGuard {
        app: app.clone(),
        collection_id,
    };

    let worker_app = app.clone();
    tauri::async_runtime::spawn_blocking(move || run_collection_scan(&worker_app, collection_id))
        .await
        .map_err(|e| format!("Falha ao executar atualização da coleção: {e}"))?
}

fn run_collection_scan(app: &AppHandle, collection_id: i64) -> Result<UpdateResult, String> {
    let state = app.state::<DbState>();
    let cancels = app.state::<ScanCancels>();

    // 1. Read collection configuration under a short lock.
    let collection = {
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        db::get_collection(&conn, collection_id)?
            .ok_or_else(|| "Coleção não encontrada".to_string())?
    };

    let cache = db::cache_dir(app)?;
    let resource_dir = app
        .path()
        .resource_dir()
        .map_err(|e| format!("Não foi possível localizar os recursos do aplicativo: {e}"))?;

    let supported: Vec<String> = FileType::enabled_extensions()
        .iter()
        .map(|s| s.to_string())
        .collect();

    let mut result = UpdateResult {
        found: 0,
        added: 0,
        removed: 0,
        updated: 0,
        unchanged: 0,
        cancelled: false,
        thumbnails_generated: 0,
        unavailable_paths: Vec::new(),
        errored_paths: Vec::new(),
        thumbnail_failed_paths: Vec::new(),
    };

    // 2. Scan all configured paths (no DB lock held during filesystem walk).
    let mut all_items: Vec<scanner::ScannedItem> = Vec::new();

    for path in &collection.paths {
        if cancels.is_cancelled(collection_id) {
            break;
        }

        let (items, unavailable, errored) =
            scanner::scan_items(path, collection.include_subfolders, &supported);
        if unavailable {
            result.unavailable_paths.push(path.clone());
        }
        for errored_dir in errored {
            if !result.errored_paths.contains(&errored_dir) {
                result.errored_paths.push(errored_dir);
            }
        }

        all_items.extend(items);
    }

    result.found = all_items.len();
    let _ = app.emit(
        "update-progress",
        db::ScanProgress {
            stage: "Arquivos encontrados".to_string(),
            current: result.found,
            total: result.found,
        },
    );

    // 3. Load the collection index with a single query and reconcile it against
    //    the discovery result in memory (pure function, unit-tested in scan.rs).
    let indexed = {
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        db::list_collection_index(&conn, collection_id)?
    };

    let mut protected_paths = result.unavailable_paths.clone();
    protected_paths.extend(result.errored_paths.iter().cloned());
    let reconciliation = scan::reconcile(&all_items, &indexed, &protected_paths);

    // 4. Classify filesystem work outside the DB lock, then persist DB writes
    //    in bounded transactions (batches of 250) so UI reads can interleave.
    let by_path: HashMap<&str, &db::IndexedItem> = indexed
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect();

    let mut thumbnails_to_generate: Vec<(i64, String, String)> = Vec::new();
    let mut write_ops: Vec<ScanWriteOp<'_>> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::with_capacity(all_items.len());

    for (item, change) in all_items.iter().zip(&reconciliation.changes) {
        if cancels.is_cancelled(collection_id) {
            break;
        }

        // Repeats of the same path were classified as Unchanged by the
        // reconciliation; skip them so nothing is written or counted twice.
        if !seen.insert(item.path.as_str()) {
            continue;
        }

        match change {
            scan::ChangeKind::New => {
                let key = thumbnails::thumbnail_key(&item.path);
                let preexisting_thumb_key = if thumbnails::thumbnail_exists(&cache, &key) {
                    Some(key)
                } else {
                    None
                };
                write_ops.push(ScanWriteOp::InsertNew {
                    item,
                    preexisting_thumb_key,
                });
            }
            scan::ChangeKind::Modified => {
                let existing = by_path[item.path.as_str()];
                write_ops.push(ScanWriteOp::UpdateModified {
                    existing_id: existing.id,
                    item,
                });
            }
            scan::ChangeKind::Unchanged => {
                result.unchanged += 1;
                let existing = by_path[item.path.as_str()];
                if !ThumbnailStatus::from_str(&existing.thumbnail_status).is_ready() {
                    thumbnails_to_generate.push((
                        existing.id,
                        item.path.clone(),
                        item.file_type.clone(),
                    ));
                } else if let Some(key) = existing.thumbnail_key.as_deref() {
                    if !thumbnails::thumbnail_exists(&cache, key) {
                        thumbnails_to_generate.push((
                            existing.id,
                            item.path.clone(),
                            item.file_type.clone(),
                        ));
                    }
                }
            }
        }
    }

    let total_writes = write_ops.len();
    for (batch_idx, batch) in write_ops.chunks(SCAN_DB_BATCH_SIZE).enumerate() {
        if cancels.is_cancelled(collection_id) {
            break;
        }

        let processed = (batch_idx * SCAN_DB_BATCH_SIZE).min(total_writes);
        let _ = app.emit(
            "update-progress",
            db::ScanProgress {
                stage: "Analisando arquivos".to_string(),
                current: processed,
                total: total_writes,
            },
        );

        let mut batch_new_thumbs: Vec<(i64, String, String)> = Vec::new();
        let mut batch_added = 0usize;
        let mut batch_updated = 0usize;

        {
            let conn = state.0.lock().map_err(|e| e.to_string())?;
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| format!("Falha ao iniciar transação de scan: {e}"))?;

            for op in batch {
                match op {
                    ScanWriteOp::InsertNew {
                        item,
                        preexisting_thumb_key,
                    } => {
                        let id = db::insert_item(
                            &tx,
                            collection_id,
                            &item.path,
                            &item.filename,
                            item.size,
                            &item.modified_at,
                            &item.file_type,
                        )?;
                        batch_added += 1;

                        if let Some(key) = preexisting_thumb_key {
                            db::set_item_thumbnail(
                                &tx,
                                id,
                                None,
                                Some(key),
                                ThumbnailStatus::Ready,
                            )?;
                        } else {
                            batch_new_thumbs.push((
                                id,
                                item.path.clone(),
                                item.file_type.clone(),
                            ));
                        }
                    }
                    ScanWriteOp::UpdateModified { existing_id, item } => {
                        db::update_item_metadata(
                            &tx,
                            *existing_id,
                            item.size,
                            &item.modified_at,
                        )?;
                        batch_updated += 1;
                        batch_new_thumbs.push((
                            *existing_id,
                            item.path.clone(),
                            item.file_type.clone(),
                        ));
                    }
                }
            }

            tx.commit()
                .map_err(|e| format!("Falha ao confirmar lote do scan: {e}"))?;
        }

        result.added += batch_added;
        result.updated += batch_updated;
        thumbnails_to_generate.extend(batch_new_thumbs);
    }

    // 5. Remove items that no longer exist. The reconciliation already kept
    //    items under unavailable/errored roots so a transient failure does not
    //    delete healthy records or their favorites.
    if !cancels.is_cancelled(collection_id) {
        result.removed = {
            let conn = state.0.lock().map_err(|e| e.to_string())?;
            db::delete_items_by_ids(&conn, &reconciliation.missing_ids)?
        };
    }

    // 6. Generate thumbnails for new/changed items (no DB lock during rendering).
    //    Reuse a single Pdfium instance on this blocking thread for the batch.
    let pdfium = crate::pdfium_loader::load_pdfium(&resource_dir).ok();
    let total = thumbnails_to_generate.len();
    let mut pending_thumb_updates: Vec<ThumbnailDbUpdate> =
        Vec::with_capacity(THUMBNAIL_DB_BATCH_SIZE);

    for (index, (item_id, item_path, file_type)) in thumbnails_to_generate.iter().enumerate() {
        if cancels.is_cancelled(collection_id) {
            break;
        }

        let _ = app.emit(
            "update-progress",
            db::ScanProgress {
                stage: "Gerando miniaturas".to_string(),
                current: index + 1,
                total,
            },
        );

        match thumbnails::render_thumbnail_with_pdfium(
            item_path,
            file_type,
            &cache,
            &resource_dir,
            pdfium.as_ref(),
        ) {
            Ok(output) => {
                pending_thumb_updates.push(ThumbnailDbUpdate::Success {
                    item_id: *item_id,
                    page_count: output.page_count,
                    thumbnail_key: output.thumbnail_key,
                    embroidery_stats: output.embroidery_stats,
                });
                result.thumbnails_generated += 1;
            }
            Err(e) => {
                eprintln!("[thumbnail] Erro ao gerar miniatura para {}: {}", item_path, e);
                result.thumbnail_failed_paths.push(item_path.clone());
                pending_thumb_updates.push(ThumbnailDbUpdate::Error { item_id: *item_id });
            }
        }

        if pending_thumb_updates.len() >= THUMBNAIL_DB_BATCH_SIZE {
            let conn = state.0.lock().map_err(|e| e.to_string())?;
            flush_thumbnail_updates(&conn, &mut pending_thumb_updates)?;
        }
    }

    if !pending_thumb_updates.is_empty() {
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        flush_thumbnail_updates(&conn, &mut pending_thumb_updates)?;
    }

    // 7. Update collection timestamp (short lock).
    {
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        db::update_collection_timestamp(&conn, collection_id)?;
    }

    // 8. Cleanup orphan thumbnail cache files.
    if !cancels.is_cancelled(collection_id) {
        let known_keys = {
            let conn = state.0.lock().map_err(|e| e.to_string())?;
            db::list_all_thumbnail_keys(&conn)
        };
        match known_keys {
            Ok(known_keys) => {
                scanner::cleanup_orphan_cache(&cache, &known_keys);
            }
            Err(e) => {
                eprintln!("[cache] Aviso: não foi possível listar thumbnail keys: {}", e);
            }
        }
    }

    result.cancelled = cancels.is_cancelled(collection_id);

    let _ = app.emit(
        "update-progress",
        db::ScanProgress {
            stage: if result.cancelled {
                "Cancelado".to_string()
            } else {
                "Concluído".to_string()
            },
            current: total,
            total,
        },
    );

    Ok(result)
}

#[tauri::command]
pub fn cancel_scan(cancels: State<'_, ScanCancels>, collection_id: Option<i64>) -> bool {
    if let Some(id) = collection_id {
        cancels.cancel(id)
    } else {
        // Fallback: cancel all active scans if no specific collection provided
        if let Ok(map) = cancels.0.lock() {
            for (_, b) in map.iter() {
                b.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        true
    }
}

struct OwnedScanClearGuard {
    app: AppHandle,
    collection_id: i64,
}

impl Drop for OwnedScanClearGuard {
    fn drop(&mut self) {
        if let Some(cancels) = self.app.try_state::<ScanCancels>() {
            cancels.clear(self.collection_id);
        }
    }
}

// Open file

#[tauri::command]
pub fn open_file(app: AppHandle, path: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;

    app.opener()
        .open_path(path, None::<&str>)
        .map_err(|e| format!("Falha ao abrir arquivo: {e}"))?;
    Ok(())
}

// Folder picker

#[tauri::command]
pub async fn pick_folder(app: AppHandle) -> Result<Option<String>, String> {
    use std::sync::mpsc::channel;

    let (tx, rx) = channel();

    let _ = app
        .dialog()
        .file()
        .set_title("Selecionar pasta")
        .pick_folder(move |path: Option<tauri_plugin_dialog::FilePath>| {
            let _ = tx.send(path);
        });

    let picked = tauri::async_runtime::spawn_blocking(move || rx.recv())
        .await
        .map_err(|e| format!("Falha ao aguardar seleção de pasta: {e}"))?;

    match picked {
        Ok(Some(path)) => Ok(path.into_path().ok().map(|p| p.display().to_string())),
        Ok(None) => Ok(None),
        Err(e) => Err(format!("Falha ao obter pasta: {e}")),
    }
}

fn validate_collection_paths(paths: &[String], require_accessible: bool) -> Result<(), String> {
    if paths.is_empty() {
        return Err("Adicione pelo menos um caminho de pasta".to_string());
    }
    for path in paths {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err("O caminho da pasta não pode ser vazio".to_string());
        }
        if require_accessible && !Path::new(trimmed).is_dir() {
            return Err(format!("A pasta não existe ou não está acessível: {trimmed}"));
        }
    }
    Ok(())
}


#[tauri::command]
pub fn get_cache_dir(app: AppHandle) -> Result<String, String> {
    Ok(db::cache_dir(&app)?.display().to_string())
}

// ── Duplicate analysis ──

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateItem {
    pub item_id: i64,
    pub path: String,
    pub filename: String,
    pub size: i64,
    pub modified_at: String,
    pub page_count: Option<i64>,
    pub file_type: String,
    pub thumbnail_key: Option<String>,
    pub thumbnail_status: String,
    pub hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateGroup {
    pub hash: String,
    pub size: i64,
    pub items: Vec<DuplicateItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateAnalysis {
    pub groups: Vec<DuplicateGroup>,
    pub unreadable_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoveDuplicateResult {
    pub removed_from_disk: bool,
    pub file_missing: bool,
    pub hash_changed: bool,
    pub affected_other_collections: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegenerateThumbnailsResult {
    pub requested: usize,
    pub regenerated: usize,
    pub failed: usize,
    pub failed_paths: Vec<String>,
}

fn sha256_file(path: &str) -> Result<String, String> {
    let file = File::open(path).map_err(|e| format!("Não foi possível abrir o arquivo: {e}"))?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];

    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|e| format!("Falha ao ler o arquivo: {e}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }

    Ok(format!("{:x}", hasher.finalize()))
}

#[tauri::command]
pub async fn analyze_duplicates(
    app: AppHandle,
    collection_ids: Option<Vec<i64>>,
) -> Result<DuplicateAnalysis, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DbState>();
        // Acquire the lock only to read the items; hashing happens without it.
        let items = {
            let conn = state.0.lock().map_err(|e| e.to_string())?;
            db::list_items_filtered(&conn, collection_ids.as_deref(), false)?
        };

        let total = items.len();
        let mut groups: Vec<DuplicateGroup> = Vec::new();
        let mut unreadable_count = 0usize;

        // Pass 1 — bucket by file size. Two identical files necessarily have the
        // same byte length, so any file whose size occurs only once cannot be a
        // duplicate and never needs a full content hash. This turns a large
        // collection of mostly-unique files into a tiny hashing workload.
        let mut size_counts: HashMap<i64, usize> = HashMap::new();
        for item in &items {
            *size_counts.entry(item.size).or_insert(0) += 1;
        }

        // Maps (size, content hash) -> index in `groups` for O(1) lookups while
        // grouping, instead of a linear search over every group per item.
        let mut group_index: HashMap<(i64, String), usize> = HashMap::new();

        for (index, item) in items.iter().enumerate() {
            let _ = app.emit(
                "analyze-progress",
                db::ScanProgress {
                    stage: "Calculando hashes".to_string(),
                    current: index + 1,
                    total,
                },
            );

            // Skip files that share their byte size with no other file.
            if size_counts.get(&item.size).copied().unwrap_or(0) < 2 {
                continue;
            }

            let hash = match sha256_file(&item.path) {
                Ok(h) => h,
                Err(e) => {
                    eprintln!("[duplicates] Erro ao calcular hash de {}: {}", item.path, e);
                    unreadable_count += 1;
                    continue;
                }
            };

            let dup_item = DuplicateItem {
                item_id: item.id,
                path: item.path.clone(),
                filename: item.filename.clone(),
                size: item.size,
                modified_at: item.modified_at.clone(),
                page_count: item.page_count,
                file_type: item.file_type.clone(),
                thumbnail_key: item.thumbnail_key.clone(),
                thumbnail_status: item.thumbnail_status.clone(),
                hash: hash.clone(),
            };

            match group_index.get(&(item.size, hash.clone())) {
                Some(&group_id) => groups[group_id].items.push(dup_item),
                None => {
                    let group_id = groups.len();
                    groups.push(DuplicateGroup {
                        hash,
                        size: item.size,
                        items: vec![dup_item],
                    });
                    group_index.insert((item.size, groups[group_id].hash.clone()), group_id);
                }
            }
        }

        // Keep only groups with 2+ items
        groups.retain(|g| g.items.len() >= 2);

        // Sort items within each group: shortest path first, then alphabetical
        for group in &mut groups {
            group
                .items
                .sort_by(|a, b| a.path.len().cmp(&b.path.len()).then_with(|| a.path.cmp(&b.path)));
        }

        // Sort groups by size descending (largest duplicates first)
        groups.sort_by(|a, b| b.size.cmp(&a.size));

        let _ = app.emit(
            "analyze-progress",
            db::ScanProgress {
                stage: "Concluído".to_string(),
                current: total,
                total,
            },
        );

        Ok(DuplicateAnalysis {
            groups,
            unreadable_count,
        })
    })
    .await
    .map_err(|e| format!("Falha ao analisar duplicados: {e}"))?
}

/// Removes a duplicate item. The hash revalidation and the file deletion run
/// without holding the database lock, so the UI (and other commands) stay
/// responsive while a large file is hashed or moved to the trash.
#[tauri::command]
pub async fn remove_duplicate(
    app: AppHandle,
    collection_id: Option<i64>,
    item_id: i64,
    delete_from_disk: bool,
    expected_hash: Option<String>,
) -> Result<RemoveDuplicateResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DbState>();
        let item = {
            let conn = state.0.lock().map_err(|e| e.to_string())?;
            db::get_item_by_id(&conn, item_id)?
                .ok_or_else(|| "Item não encontrado".to_string())?
        };

        // Safety: when a collection is given, ensure the item belongs to it
        if let Some(expected_collection) = collection_id {
            if item.collection_id != expected_collection {
                return Err("O item não pertence a esta coleção".to_string());
            }
        }

        if !delete_from_disk {
            let conn = state.0.lock().map_err(|e| e.to_string())?;
            db::delete_item(&conn, item.id)?;
            return Ok(RemoveDuplicateResult {
                removed_from_disk: false,
                file_missing: false,
                hash_changed: false,
                affected_other_collections: 0,
            });
        }

        // Delete from disk flow with revalidation
        let path = Path::new(&item.path);

        if !path.exists() {
            // File already gone: clean up records across all collections
            let affected = {
                let conn = state.0.lock().map_err(|e| e.to_string())?;
                db::delete_item_by_path_all_collections(&conn, &item.path)?
            };
            return Ok(RemoveDuplicateResult {
                removed_from_disk: false,
                file_missing: true,
                hash_changed: false,
                affected_other_collections: affected.saturating_sub(1),
            });
        }

        // Revalidate content hash before deleting
        if let Some(expected) = expected_hash {
            let current_hash = sha256_file(&item.path)?;
            if current_hash != expected {
                return Err(
                    "O arquivo foi alterado após a análise. Reexecute a análise de duplicados."
                        .to_string(),
                );
            }
        }

        trash::delete(path)
            .map_err(|e| format!("Não foi possível enviar o arquivo para a Lixeira: {e}"))?;

        let affected = {
            let conn = state.0.lock().map_err(|e| e.to_string())?;
            db::delete_item_by_path_all_collections(&conn, &item.path)?
        };

        Ok(RemoveDuplicateResult {
            removed_from_disk: true,
            file_missing: false,
            hash_changed: false,
            affected_other_collections: affected.saturating_sub(1),
        })
    })
    .await
    .map_err(|e| format!("Falha ao remover duplicado: {e}"))?
}

#[tauri::command]
pub fn toggle_favorite(state: State<'_, DbState>, item_id: i64) -> Result<bool, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::toggle_item_favorite(&conn, item_id)
}

#[tauri::command]
pub fn reveal_in_folder(app: AppHandle, path: String) -> Result<(), String> {
    use std::process::Command;

    #[cfg(target_os = "windows")]
    {
        Command::new("explorer")
            .arg("/select,")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("Falha ao abrir o Explorer: {e}"))?;
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg("-R")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("Falha ao abrir o Finder: {e}"))?;
    }

    #[cfg(target_os = "linux")]
    {
        let dir = Path::new(&path)
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| path.clone());
        Command::new("xdg-open")
            .arg(&dir)
            .spawn()
            .map_err(|e| format!("Falha ao abrir o gerenciador de arquivos: {e}"))?;
    }

    let _ = app;
    Ok(())
}

// Image file picker for collection icon

#[tauri::command]
pub async fn pick_image_file(app: AppHandle) -> Result<Option<String>, String> {
    use std::sync::mpsc::channel;

    let (tx, rx) = channel();

    let _ = app
        .dialog()
        .file()
        .set_title("Selecionar imagem para o ícone")
        .add_filter("Imagens", &["png", "jpg", "jpeg", "gif", "webp", "bmp"])
        .pick_file(move |path: Option<tauri_plugin_dialog::FilePath>| {
            let _ = tx.send(path);
        });

    let app_clone = app.clone();
    tauri::async_runtime::spawn_blocking(move || match rx.recv() {
        Ok(Some(path)) => {
            let picked = path.into_path().ok().map(|p| p.display().to_string());
            eprintln!("[pick_image_file] caminho selecionado: {:?}", picked);

            // Copy the picked image into the app cache and return that path:
            // the asset protocol scope may not cover the original location,
            // but always covers the cache directory.
            let cached = match picked {
                Some(ref p) => Some(db::stage_image_in_cache(&app_clone, p)?),
                None => None,
            };
            Ok(cached)
        }
        Ok(None) => Ok(None),
        Err(e) => Err(format!("Falha ao obter imagem: {e}")),
    })
    .await
    .map_err(|e| format!("Falha ao aguardar seleção de imagem: {e}"))?
}

// Thumbnail regeneration for selected items

/// Regenerates thumbnails for the given items using the standard render
/// pipeline. The cached thumbnail (and the DB record) is only replaced after
/// the new render succeeded, so a failure keeps the current thumbnail intact
/// and processing continues with the remaining items.
#[tauri::command]
pub async fn regenerate_thumbnails(
    app: AppHandle,
    collection_id: i64,
    item_ids: Vec<i64>,
) -> Result<RegenerateThumbnailsResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<DbState>();
        let cache = db::cache_dir(&app)?;
        let resource_dir = app
            .path()
            .resource_dir()
            .map_err(|e| format!("Não foi possível localizar os recursos do aplicativo: {e}"))?;
        let pdfium = crate::pdfium_loader::load_pdfium(&resource_dir).ok();

        let total = item_ids.len();
        let mut regenerated = 0usize;
        let mut failed = 0usize;
        let mut failed_paths: Vec<String> = Vec::new();

        for (index, item_id) in item_ids.iter().enumerate() {
            let _ = app.emit(
                "regenerate-progress",
                db::ScanProgress {
                    stage: "Gerando miniaturas".to_string(),
                    current: index + 1,
                    total,
                },
            );

            let item = {
                let conn = state.0.lock().map_err(|e| e.to_string())?;
                db::get_item_by_id(&conn, *item_id)?
            };

            let Some(item) = item else {
                eprintln!("[regenerate] Item {item_id} não encontrado, ignorando");
                failed += 1;
                continue;
            };

            if item.collection_id != collection_id {
                eprintln!("[regenerate] Item {item_id} não pertence à coleção {collection_id}, ignorando");
                failed += 1;
                continue;
            }

            match thumbnails::render_thumbnail_with_pdfium(
                &item.path,
                &item.file_type,
                &cache,
                &resource_dir,
                pdfium.as_ref(),
            ) {
                Ok(output) => {
                    {
                        let conn = state.0.lock().map_err(|e| e.to_string())?;
                        db::set_item_thumbnail(
                            &conn,
                            item.id,
                            output.page_count,
                            Some(&output.thumbnail_key),
                            ThumbnailStatus::Ready,
                        )?;
                    }
                    if let Some(stats) = output.embroidery_stats {
                        let conn = state.0.lock().map_err(|e| e.to_string())?;
                        db::set_item_embroidery_stats(
                            &conn,
                            item.id,
                            stats.stitch_count,
                            stats.color_count,
                            stats.color_changes,
                            stats.width_mm,
                            stats.height_mm,
                        )?;
                    }
                    regenerated += 1;
                }
                Err(e) => {
                    eprintln!("[regenerate] Erro ao regenerar miniatura de {}: {}", item.path, e);
                    failed_paths.push(item.path.clone());
                    failed += 1;
                }
            }
        }

        let _ = app.emit(
            "regenerate-progress",
            db::ScanProgress {
                stage: "Concluído".to_string(),
                current: total,
                total,
            },
        );

        Ok(RegenerateThumbnailsResult {
            requested: total,
            regenerated,
            failed,
            failed_paths,
        })
    })
    .await
    .map_err(|e| format!("Falha ao regenerar miniaturas: {e}"))?
}

#[tauri::command]
pub fn toggle_collection_pin(state: State<'_, DbState>, id: i64) -> Result<bool, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::toggle_collection_pin(&conn, id)
}

#[tauri::command]
pub fn list_favorites(
    state: State<'_, DbState>,
    collection_ids: Option<Vec<i64>>,
) -> Result<Vec<db::CollectionItem>, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::list_items_filtered(&conn, collection_ids.as_deref(), true)
}

#[tauri::command]
pub fn search_all_items(
    state: State<'_, DbState>,
    query: String,
    limit: Option<usize>,
    collection_ids: Option<Vec<i64>>,
) -> Result<Vec<db::GlobalSearchResultItem>, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::search_all_items(&conn, trimmed, limit.unwrap_or(50), collection_ids.as_deref())
}

// Tagging (LLM via llama.cpp)

use crate::tagging::{self, TagSettings};

#[derive(Debug, Clone, Serialize)]
pub struct TaggingProgress {
    pub collection_id: i64,
    pub stage: String,
    pub current: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaggingSummary {
    pub collection_id: i64,
    pub generated: usize,
    pub failed: usize,
    pub failed_paths: Vec<String>,
}

#[tauri::command]
pub fn get_default_tag_settings() -> TagSettings {
    TagSettings::default()
}

#[tauri::command]
pub fn get_tag_settings(state: State<'_, DbState>) -> Result<TagSettings, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    Ok(load_tag_settings(&conn))
}

fn load_tag_settings(conn: &rusqlite::Connection) -> TagSettings {
    let defaults = TagSettings::default();
    let read = |key: &str| -> Option<String> { db::get_setting(conn, key).ok().flatten() };
    TagSettings {
        base_url: read("tag_base_url").unwrap_or(defaults.base_url),
        model: read("tag_model").unwrap_or(defaults.model),
        pages: read("tag_pages").and_then(|v| v.parse().ok()).unwrap_or(defaults.pages),
        max_tokens: read("tag_max_tokens").and_then(|v| v.parse().ok()).unwrap_or(defaults.max_tokens),
        system_prompt: read("tag_system_prompt").unwrap_or(defaults.system_prompt),
        user_prompt: read("tag_user_prompt").unwrap_or(defaults.user_prompt),
    }
}

#[tauri::command]
pub fn set_tag_settings(state: State<'_, DbState>, settings: TagSettings) -> Result<(), String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::set_setting(&conn, "tag_base_url", settings.base_url.trim())?;
    db::set_setting(&conn, "tag_model", settings.model.trim())?;
    db::set_setting(&conn, "tag_pages", &settings.pages.to_string())?;
    db::set_setting(&conn, "tag_max_tokens", &settings.max_tokens.to_string())?;
    db::set_setting(&conn, "tag_system_prompt", settings.system_prompt.trim())?;
    db::set_setting(&conn, "tag_user_prompt", settings.user_prompt.trim())?;
    Ok(())
}

/// Runs on the async runtime (blocking pool) so the HTTP timeout never freezes
/// the window.
#[tauri::command]
pub async fn test_tag_connection(settings: TagSettings) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || tagging::test_connection(&settings.base_url))
        .await
        .map_err(|e| format!("Falha ao testar a conexão: {e}"))?
}

#[tauri::command]
pub fn get_item_tags(state: State<'_, DbState>, item_ids: Vec<i64>) -> Result<Vec<db::ItemTags>, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::get_item_tags(&conn, &item_ids)
}

/// Runs the vision model on a single item. The page rendering and the HTTP
/// round trip run on the blocking pool so the UI thread is never held.
#[tauri::command]
pub async fn generate_item_tags(
    app: AppHandle,
    state: State<'_, DbState>,
    item_id: i64,
) -> Result<Vec<String>, String> {
    let resource_dir = app
        .path()
        .resource_dir()
        .map_err(|e| format!("Falha ao localizar resource_dir: {e}"))?;

    let (item, settings) = {
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        let item = db::get_item_by_id(&conn, item_id)?
            .ok_or_else(|| "Item não encontrado".to_string())?;
        (item, load_tag_settings(&conn))
    };

    let tags = tauri::async_runtime::spawn_blocking(move || {
        tagging::generate_tags(
            &settings,
            &item.path,
            &item.filename,
            &resource_dir,
        )
    })
    .await
    .map_err(|e| format!("Falha ao executar a geração de tags: {e}"))??;

    {
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        db::replace_ai_tags(&conn, item_id, &tags)?;
    }
    Ok(tags)
}

/// Batch tagging job: runs on a background thread, emits `tagging-progress`
/// and `tagging-done` events, and can be cancelled via `cancel_tagging`.
struct TagClearGuard {
    app: AppHandle,
    collection_id: i64,
}

impl Drop for TagClearGuard {
    fn drop(&mut self) {
        if let Some(cancels) = self.app.try_state::<crate::TagCancels>() {
            cancels.clear(self.collection_id);
        }
    }
}

#[tauri::command]
pub fn generate_collection_tags(
    app: AppHandle,
    collection_id: i64,
    only_missing: bool,
) -> Result<(), String> {
    if let Some(cancels) = app.try_state::<crate::TagCancels>() {
        if !cancels.try_mark_active(collection_id) {
            return Err("Já existe uma geração de tags em andamento para esta coleção.".to_string());
        }
    }
    let guard = TagClearGuard {
        app: app.clone(),
        collection_id,
    };

    let resource_dir = app
        .path()
        .resource_dir()
        .map_err(|e| format!("Falha ao localizar resource_dir: {e}"))?;

    let item_ids = {
        let state = app.state::<DbState>();
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        db::list_pdf_item_ids(&conn, collection_id, only_missing)?
    };

    if item_ids.is_empty() {
        // Nothing to tag: still emit the completion event, otherwise the
        // frontend would stay stuck in its "tagging in progress" state.
        let _ = app.emit(
            "tagging-done",
            TaggingSummary {
                collection_id,
                generated: 0,
                failed: 0,
                failed_paths: Vec::new(),
            },
        );
        return Ok(());
    }

    let total = item_ids.len();
    std::thread::spawn(move || {
        let _guard = guard;
        let state = app.state::<DbState>();
        let mut generated = 0usize;
        let mut failed = 0usize;
        let mut failed_paths: Vec<String> = Vec::new();

        for (index, item_id) in item_ids.iter().enumerate() {
            let cancelled = app
                .try_state::<crate::TagCancels>()
                .map(|s| s.is_cancelled(collection_id))
                .unwrap_or(false);
            if cancelled {
                break;
            }

            let _ = app.emit(
                "tagging-progress",
                TaggingProgress {
                    collection_id,
                    stage: "Gerando tags".to_string(),
                    current: index + 1,
                    total,
                },
            );

            // The closure carries the item path on failure so the summary can
            // report which files could not be tagged.
            let result = (|| -> Result<(), (String, String)> {
                let (item, item_settings) = {
                    let conn = state.0.lock().map_err(|e| (String::new(), e.to_string()))?;
                    let item = db::get_item_by_id(&conn, *item_id)
                        .map_err(|e| (String::new(), e))?
                        .ok_or_else(|| (String::new(), "Item não encontrado".to_string()))?;
                    (item, load_tag_settings(&conn))
                };
                let item_path = item.path.clone();
                let tags = tagging::generate_tags(
                    &item_settings,
                    &item.path,
                    &item.filename,
                    &resource_dir,
                )
                .map_err(|e| (item_path.clone(), e))?;
                let conn = state
                    .0
                    .lock()
                    .map_err(|e| (item_path.clone(), e.to_string()))?;
                db::replace_ai_tags(&conn, item.id, &tags).map_err(|e| (item_path, e))
            })();

            match result {
                Ok(()) => generated += 1,
                Err((path, message)) => {
                    eprintln!("[tagging] Erro no item {item_id}: {message}");
                    failed += 1;
                    if !path.is_empty() {
                        failed_paths.push(path);
                    }
                }
            }
        }

        let _ = app.emit(
            "tagging-progress",
            TaggingProgress {
                collection_id,
                stage: "Concluído".to_string(),
                current: total,
                total,
            },
        );
        let _ = app.emit(
            "tagging-done",
            TaggingSummary {
                collection_id,
                generated,
                failed,
                failed_paths,
            },
        );
    });

    Ok(())
}

#[tauri::command]
pub fn cancel_tagging(app: AppHandle, collection_id: i64) -> bool {
    app.try_state::<crate::TagCancels>()
        .map(|s| s.cancel(collection_id))
        .unwrap_or(false)
}

// ── Content indexing & search (FTS) ──

use crate::indexing;
use rusqlite::params;

/// Sentinel key for the single content-indexing job (only one runs at a time).
const INDEX_JOB_KEY: i64 = 0;

#[derive(Debug, Clone, Serialize)]
pub struct IndexingProgress {
    pub stage: String,
    pub current: usize,
    pub total: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct IndexingSummary {
    pub indexed: usize,
    pub no_text: usize,
    pub failed: usize,
    pub failed_paths: Vec<String>,
}

/// Extracts the page content of one PDF. Heavy, must run outside the DB lock.
fn extract_item(
    path: &str,
    resource_dir: &Path,
) -> Result<Vec<(i64, String, String)>, String> {
    let output = indexing::extract_pdf_text(path, resource_dir)?;
    Ok(output
        .pages
        .iter()
        .map(|p| (p.page_number, p.method.to_string(), p.text.clone()))
        .collect())
}

/// Persists extracted pages and returns the resulting index status. Holds the
/// DB lock only for the writes.
fn persist_item(
    conn: &rusqlite::Connection,
    item: &db::CollectionItem,
    pages: &[(i64, String, String)],
) -> Result<String, String> {
    let refs: Vec<(i64, &str, &str)> = pages
        .iter()
        .map(|(n, m, t)| (*n, m.as_str(), t.as_str()))
        .collect();
    db::save_page_content(
        conn,
        item.id,
        item.size,
        &item.modified_at,
        &refs,
        indexing::EXTRACTOR_VERSION,
    )?;

    let status: String = conn
        .query_row(
            "SELECT status FROM file_index WHERE file_id = ?1",
            params![item.id],
            |row| row.get(0),
        )
        .map_err(|e| format!("Falha ao ler estado de indexação: {e}"))?;
    Ok(status)
}

/// Indexes a single PDF item synchronously (used for one-off runs).
#[tauri::command]
pub async fn index_item(
    app: AppHandle,
    state: State<'_, DbState>,
    item_id: i64,
) -> Result<String, String> {
    let resource_dir = app
        .path()
        .resource_dir()
        .map_err(|e| format!("Falha ao localizar resource_dir: {e}"))?;

    let item = {
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        db::get_item_by_id(&conn, item_id)?.ok_or_else(|| "Item não encontrado".to_string())?
    };

    let item_path = item.path.clone();
    let pages = tauri::async_runtime::spawn_blocking(move || {
        extract_item(&item_path, &resource_dir)
    })
    .await
    .map_err(|e| format!("Falha ao executar a indexação: {e}"))??;

    let conn = state.0.lock().map_err(|e| e.to_string())?;
    persist_item(&conn, &item, &pages)
}

// ── Tags & settings (LLM tagging) anchor-kept ──

struct IndexClearGuard {
    app: AppHandle,
    job_key: i64,
}

impl Drop for IndexClearGuard {
    fn drop(&mut self) {
        if let Some(cancels) = self.app.try_state::<crate::IndexCancels>() {
            cancels.clear(self.job_key);
        }
    }
}

/// Indexes every pending PDF in the given collections (`None` = all), on a
/// background thread, emitting `indexing-progress` / `indexing-done`.
#[tauri::command]
pub fn index_pdfs(
    app: AppHandle,
    state: State<'_, DbState>,
    collection_ids: Option<Vec<i64>>,
) -> Result<(), String> {
    if let Some(cancels) = app.try_state::<crate::IndexCancels>() {
        if !cancels.try_mark_active(INDEX_JOB_KEY) {
            return Err("Já existe uma indexação de conteúdo em andamento.".to_string());
        }
    }
    let guard = IndexClearGuard {
        app: app.clone(),
        job_key: INDEX_JOB_KEY,
    };

    let resource_dir = app
        .path()
        .resource_dir()
        .map_err(|e| format!("Falha ao localizar resource_dir: {e}"))?;

    let pending = {
        let conn = state.0.lock().map_err(|e| e.to_string())?;
        db::list_pending_pdf_index(&conn, indexing::EXTRACTOR_VERSION, collection_ids.as_deref())?
    };

    if pending.is_empty() {
        let _ = app.emit("indexing-done", IndexingSummary {
            indexed: 0,
            no_text: 0,
            failed: 0,
            failed_paths: Vec::new(),
        });
        return Ok(());
    }

    let total = pending.len();
    std::thread::spawn(move || {
        let _guard = guard;
        let state = app.state::<DbState>();
        let mut indexed = 0usize;
        let mut no_text = 0usize;
        let mut failed = 0usize;
        let mut failed_paths: Vec<String> = Vec::new();

        for (index, pending_item) in pending.iter().enumerate() {
            let cancelled = app
                .try_state::<crate::IndexCancels>()
                .map(|s| s.is_cancelled(INDEX_JOB_KEY))
                .unwrap_or(false);
            if cancelled {
                break;
            }

            let _ = app.emit(
                "indexing-progress",
                IndexingProgress {
                    stage: "Indexando conteúdo".to_string(),
                    current: index + 1,
                    total,
                },
            );

            let item = {
                let conn = state.0.lock().map_err(|e| e.to_string());
                match conn {
                    Ok(conn) => db::get_item_by_id(&conn, pending_item.id),
                    Err(e) => Err(e),
                }
            };

            let result = match item {
                Ok(Some(item)) => extract_item(&item.path, &resource_dir).and_then(|pages| {
                    let conn = state.0.lock().map_err(|e| e.to_string())?;
                    persist_item(&conn, &item, &pages)
                }),
                Ok(None) => Err("Item não encontrado".to_string()),
                Err(e) => Err(e),
            };

            match result {
                Ok(status) if status == "no_text" => no_text += 1,
                Ok(_) => indexed += 1,
                Err(message) => {
                    eprintln!("[indexing] Erro em {}: {message}", pending_item.path);
                    let _ = {
                        let conn = state.0.lock();
                        match conn {
                            Ok(conn) => db::set_file_index_failed(
                                &conn,
                                pending_item.id,
                                pending_item.size,
                                &pending_item.modified_at,
                                indexing::EXTRACTOR_VERSION,
                                &message,
                            ),
                            Err(e) => Err(e.to_string()),
                        }
                    };
                    failed += 1;
                    failed_paths.push(pending_item.path.clone());
                }
            }
        }

        let _ = app.emit(
            "indexing-progress",
            IndexingProgress {
                stage: "Concluído".to_string(),
                current: total,
                total,
            },
        );
        let _ = app.emit(
            "indexing-done",
            IndexingSummary {
                indexed,
                no_text,
                failed,
                failed_paths,
            },
        );
    });

    Ok(())
}

#[tauri::command]
pub fn cancel_indexing(app: AppHandle) -> bool {
    app.try_state::<crate::IndexCancels>()
        .map(|s| s.cancel(INDEX_JOB_KEY))
        .unwrap_or(false)
}

#[tauri::command]
pub fn search_content(
    state: State<'_, DbState>,
    query: String,
    limit: Option<usize>,
    collection_ids: Option<Vec<i64>>,
) -> Result<Vec<db::ContentSearchResult>, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::search_content(&conn, trimmed, limit.unwrap_or(30), collection_ids.as_deref())
}

#[tauri::command]
pub fn get_index_status(
    state: State<'_, DbState>,
    collection_ids: Option<Vec<i64>>,
) -> Result<Vec<db::FileIndexStatusItem>, String> {
    let conn = state.0.lock().map_err(|e| e.to_string())?;
    db::list_index_status(&conn, collection_ids.as_deref())
}