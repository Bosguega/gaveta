pub mod commands;
pub mod db;
pub mod embroidery;
pub mod file_types;
pub mod indexing;
pub mod pdfium_loader;
pub mod scan;
pub mod scanner;
pub mod thumbnails;
pub mod tagging;

use db::DbState;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::Manager;

pub struct ScanCancels(Mutex<HashMap<i64, AtomicBool>>);

impl ScanCancels {
    pub fn new() -> Self {
        Self(Mutex::new(HashMap::new()))
    }

    pub fn mark_active(&self, collection_id: i64) {
        if let Ok(mut map) = self.0.lock() {
            map.insert(collection_id, AtomicBool::new(false));
        }
    }

    pub fn try_mark_active(&self, collection_id: i64) -> bool {
        let Ok(mut map) = self.0.lock() else {
            return false;
        };
        if map.contains_key(&collection_id) {
            return false;
        }
        map.insert(collection_id, AtomicBool::new(false));
        true
    }

    pub fn is_active(&self, collection_id: i64) -> bool {
        self.0
            .lock()
            .ok()
            .map(|map| map.contains_key(&collection_id))
            .unwrap_or(false)
    }

    pub fn is_cancelled(&self, collection_id: i64) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|map| map.get(&collection_id).map(|b| b.load(Ordering::Relaxed)))
            .unwrap_or(false)
    }

    pub fn cancel(&self, collection_id: i64) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|map| {
                map.get(&collection_id).map(|b| {
                    b.store(true, Ordering::Relaxed);
                    true
                })
            })
            .unwrap_or(false)
    }

    pub fn clear(&self, collection_id: i64) {
        if let Ok(mut map) = self.0.lock() {
            map.remove(&collection_id);
        }
    }
}

/// Cancel flags for the batch LLM tagging job (same pattern as ScanCancels).
#[derive(Default)]
pub struct TagCancels(Mutex<HashMap<i64, AtomicBool>>);

impl TagCancels {
    pub fn mark_active(&self, collection_id: i64) {
        if let Ok(mut map) = self.0.lock() {
            map.insert(collection_id, AtomicBool::new(false));
        }
    }

    pub fn try_mark_active(&self, collection_id: i64) -> bool {
        let Ok(mut map) = self.0.lock() else {
            return false;
        };
        if map.contains_key(&collection_id) {
            return false;
        }
        map.insert(collection_id, AtomicBool::new(false));
        true
    }

    pub fn is_active(&self, collection_id: i64) -> bool {
        self.0
            .lock()
            .ok()
            .map(|map| map.contains_key(&collection_id))
            .unwrap_or(false)
    }

    pub fn is_cancelled(&self, collection_id: i64) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|map| map.get(&collection_id).map(|b| b.load(Ordering::Relaxed)))
            .unwrap_or(false)
    }

    pub fn cancel(&self, collection_id: i64) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|map| {
                map.get(&collection_id).map(|b| {
                    b.store(true, Ordering::Relaxed);
                    true
                })
            })
            .unwrap_or(false)
    }

    pub fn clear(&self, collection_id: i64) {
        if let Ok(mut map) = self.0.lock() {
            map.remove(&collection_id);
        }
    }
}

/// Cancel flag for the content-indexing job (single job, single key).
/// Same pattern as `TagCancels`.
#[derive(Default)]
pub struct IndexCancels(Mutex<HashMap<i64, AtomicBool>>);

impl IndexCancels {
    pub fn mark_active(&self, job_key: i64) {
        if let Ok(mut map) = self.0.lock() {
            map.insert(job_key, AtomicBool::new(false));
        }
    }

    pub fn try_mark_active(&self, job_key: i64) -> bool {
        let Ok(mut map) = self.0.lock() else {
            return false;
        };
        if map.contains_key(&job_key) {
            return false;
        }
        map.insert(job_key, AtomicBool::new(false));
        true
    }

    pub fn is_active(&self, job_key: i64) -> bool {
        self.0
            .lock()
            .ok()
            .map(|map| map.contains_key(&job_key))
            .unwrap_or(false)
    }

    pub fn is_cancelled(&self, job_key: i64) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|map| map.get(&job_key).map(|b| b.load(Ordering::Relaxed)))
            .unwrap_or(false)
    }

    pub fn cancel(&self, job_key: i64) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|map| {
                map.get(&job_key).map(|b| {
                    b.store(true, Ordering::Relaxed);
                    true
                })
            })
            .unwrap_or(false)
    }

    pub fn clear(&self, job_key: i64) {
        if let Ok(mut map) = self.0.lock() {
            map.remove(&job_key);
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let conn = db::open_and_migrate(app.handle())
                .expect("Falha ao abrir e migrar SQLite");
            app.manage(DbState(Mutex::new(conn)));
            app.manage(ScanCancels::new());
            app.manage(TagCancels::default());
            app.manage(IndexCancels::default());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_collections,
            commands::create_collection,
            commands::update_collection,
            commands::delete_collection,
            commands::get_collection,
            commands::get_cache_dir,
            commands::list_items,
            commands::update_collection_scan,
            commands::cancel_scan,
            commands::open_file,
            commands::pick_folder,
            commands::list_favorites,
            commands::analyze_duplicates,
            commands::remove_duplicate,
            commands::toggle_favorite,
            commands::reveal_in_folder,
            commands::pick_image_file,
            commands::save_collection_cover,
            commands::regenerate_thumbnails,
            commands::toggle_collection_pin,
            commands::search_all_items,
            commands::search_content,
            commands::index_item,
            commands::index_pdfs,
            commands::cancel_indexing,
            commands::get_index_status,
            commands::get_tag_settings,
            commands::get_default_tag_settings,
            commands::set_tag_settings,
            commands::test_tag_connection,
            commands::get_item_tags,
            commands::generate_item_tags,
            commands::generate_collection_tags,
            commands::cancel_tagging,
        ])
        .run(tauri::generate_context!())
        .expect("erro ao executar o aplicativo Tauri");
}

#[cfg(test)]
mod tests {
    use super::{IndexCancels, ScanCancels, TagCancels};

    struct TestGuard<'a> {
        cancels: &'a ScanCancels,
        key: i64,
    }

    impl<'a> Drop for TestGuard<'a> {
        fn drop(&mut self) {
            self.cancels.clear(self.key);
        }
    }

    #[test]
    fn duplicate_job_launch_is_rejected_and_independent_keys_work() {
        let cancels = ScanCancels::new();

        assert!(cancels.try_mark_active(1));
        assert!(!cancels.try_mark_active(1));
        assert!(cancels.try_mark_active(2));
        assert!(cancels.is_active(1));
        assert!(cancels.is_active(2));

        cancels.clear(1);
        assert!(!cancels.is_active(1));
        assert!(cancels.is_active(2));
        assert!(cancels.try_mark_active(1));
    }

    #[test]
    fn cancellation_is_isolated_per_key() {
        let tags = TagCancels::default();
        assert!(tags.try_mark_active(10));
        assert!(tags.try_mark_active(20));

        assert!(tags.cancel(10));
        assert!(tags.is_cancelled(10));
        assert!(!tags.is_cancelled(20));

        tags.clear(10);
        assert!(!tags.is_active(10));
        assert!(tags.is_active(20));
    }

    #[test]
    fn raii_guard_releases_state_on_normal_return_error_and_panic() {
        let cancels = ScanCancels::new();

        // Normal completion
        {
            assert!(cancels.try_mark_active(1));
            let _guard = TestGuard { cancels: &cancels, key: 1 };
        }
        assert!(!cancels.is_active(1));
        assert!(cancels.try_mark_active(1));
        cancels.clear(1);

        // Early error return
        let res: Result<(), &str> = (|| {
            assert!(cancels.try_mark_active(2));
            let _guard = TestGuard { cancels: &cancels, key: 2 };
            Err("erro")
        })();
        assert!(res.is_err());
        assert!(!cancels.is_active(2));

        // Panic
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert!(cancels.try_mark_active(3));
            let _guard = TestGuard { cancels: &cancels, key: 3 };
            panic!("falha inesperada");
        }));
        assert!(panicked.is_err());
        assert!(!cancels.is_active(3));
        assert!(cancels.try_mark_active(3));
    }

    #[test]
    fn index_cancels_prevents_concurrent_global_job() {
        let index = IndexCancels::default();
        assert!(index.try_mark_active(0));
        assert!(!index.try_mark_active(0));
        assert!(index.cancel(0));
        assert!(index.is_cancelled(0));
        index.clear(0);
        assert!(index.try_mark_active(0));
    }
}

