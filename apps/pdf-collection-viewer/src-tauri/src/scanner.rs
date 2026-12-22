use std::collections::HashSet;
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

use crate::file_types::FileType;

/// A file discovered by the scanner during a directory walk.
///
/// Formerly named `ScannedPdf`, this struct is generic — `file_type`
/// records what kind of content the file is so that downstream
/// processing (thumbnail generation, metadata extraction) can dispatch
/// appropriately.
#[derive(Debug, Clone)]
pub struct ScannedItem {
    pub path: String,
    pub filename: String,
    pub size: i64,
    pub modified_at: String,
    pub file_type: String,
}

/// Scans a directory for files whose extension appears in `extensions`,
/// optionally including subfolders.
///
/// `extensions` is passed explicitly so callers control which file types
/// are discoverable. For now only `["pdf"]` is passed, but the scanner
/// itself is agnostic to content type.
///
/// Returns the list of items found, whether the root path was unavailable
/// (missing/mis-typed folder), and the paths that could not be read during
/// the walk (directories or individual files).
///
/// Read errors are collected rather than silently dropped. Callers must
/// preserve indexed items at or under errored paths so that a transient
/// access failure does not wipe healthy records (including their
/// `is_favorite` flag).
pub fn scan_items(
    path: &str,
    include_subfolders: bool,
    extensions: &[String],
) -> (Vec<ScannedItem>, bool, Vec<String>) {
    let root = Path::new(path);

    if !root.exists() || !root.is_dir() {
        return (Vec::new(), true, Vec::new());
    }

    let mut items = Vec::new();
    let mut errored_paths: Vec<String> = Vec::new();

    let walker = if include_subfolders {
        WalkDir::new(root).min_depth(1)
    } else {
        WalkDir::new(root).min_depth(1).max_depth(1)
    };

    for entry in walker {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                let errored = err
                    .path()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.to_string());
                if !errored_paths.contains(&errored) {
                    errored_paths.push(errored);
                }
                continue;
            }
        };

        if !entry.file_type().is_file() {
            continue;
        }

        let ext = entry
            .path()
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());

        let Some(ext_str) = ext else {
            continue;
        };

        // Check if this extension is in the supported list for this scan.
        if !extensions.iter().any(|e| e.eq_ignore_ascii_case(&ext_str)) {
            continue;
        }

        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(_) => {
                // Keep the indexed record during reconciliation. A transient
                // metadata failure must not look like a file deletion.
                let errored = entry.path().to_string_lossy().to_string();
                if !errored_paths.contains(&errored) {
                    errored_paths.push(errored);
                }
                continue;
            }
        };

        let modified = metadata
            .modified()
            .ok()
            .map(|t| {
                let secs = t
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                secs.to_string()
            })
            .unwrap_or_default();

        let file_type = FileType::from_extension(&ext_str);

        items.push(ScannedItem {
            path: entry.path().to_string_lossy().to_string(),
            filename: entry.file_name().to_string_lossy().to_string(),
            size: metadata.len() as i64,
            modified_at: modified,
            file_type: file_type.as_str().to_string(),
        });
    }

    (items, false, errored_paths)
}

/// Removes orphaned cache files that no longer correspond to any item in the database.
pub fn cleanup_orphan_cache(cache_dir: &Path, known_keys: &[String]) {
    // An empty index means "nothing is known about any thumbnail", not "every
    // cached file is an orphan". Without this guard a fresh or emptied database
    // would wipe the whole cache of every collection on the next scan.
    if known_keys.is_empty() {
        return;
    }

    let Ok(entries) = fs::read_dir(cache_dir) else {
        return;
    };

    let known_set: HashSet<&str> = known_keys.iter().map(String::as_str).collect();

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        // Skip collection assets (icons and generated covers): they are not
        // item thumbnails and must survive the orphan cleanup.
        if name.starts_with("collection_icon_") || name.starts_with("collection_cover_") {
            continue;
        }
        if name.ends_with(".webp") && !known_set.contains(name.as_str()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::cleanup_orphan_cache;

    #[test]
    fn nao_remove_capas_de_colecao() {
        let dir = std::env::temp_dir().join(format!("cvc_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);

        let cover = dir.join("collection_cover_abc123.webp");
        let icon = dir.join("collection_icon_def456.png");
        let orphan = dir.join("deadbeef_thumbnail.webp");
        let known = dir.join("known_thumb.webp");

        std::fs::write(&cover, b"x").unwrap();
        std::fs::write(&icon, b"x").unwrap();
        std::fs::write(&orphan, b"x").unwrap();
        std::fs::write(&known, b"x").unwrap();

        cleanup_orphan_cache(&dir, &["known_thumb.webp".to_string()]);

        assert!(cover.exists(), "capa não deve ser removida pelo cleanup");
        assert!(icon.exists(), "ícone não deve ser removido pelo cleanup");
        assert!(!orphan.exists(), "thumbnail órfã deve ser removida");
        assert!(known.exists(), "thumbnail conhecida deve permanecer");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nao_apaga_cache_quando_o_indice_esta_vazio() {
        let dir = std::env::temp_dir().join(format!("cvc_test_empty_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);

        let thumb = dir.join("deadbeef_thumbnail.webp");
        let cover = dir.join("collection_cover_abc.webp");
        std::fs::write(&thumb, b"x").unwrap();
        std::fs::write(&cover, b"x").unwrap();

        cleanup_orphan_cache(&dir, &[]);

        assert!(thumb.exists(), "cache nao deve ser apagado com indice vazio");
        assert!(cover.exists(), "capa nao deve ser apagada com indice vazio");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_orphan_cache_preserves_large_known_set_and_removes_orphans() {
        let dir = std::env::temp_dir().join(format!("cvc_test_large_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);

        let mut known_keys: Vec<String> = (0..5000).map(|i| format!("known_{i}.webp")).collect();
        let kept = dir.join("known_4999.webp");
        let orphan = dir.join("orphan_extra.webp");
        std::fs::write(&kept, b"x").unwrap();
        std::fs::write(&orphan, b"x").unwrap();

        cleanup_orphan_cache(&dir, &known_keys);

        assert!(kept.exists(), "thumbnail conhecida deve permanecer");
        assert!(!orphan.exists(), "thumbnail órfã deve ser removida");
        known_keys.clear();

        let _ = std::fs::remove_dir_all(&dir);
    }
}
