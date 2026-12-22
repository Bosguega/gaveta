use pdfium_render::prelude::*;
use std::path::{Path, PathBuf};

/// Resolves and binds the PDFium dynamic library using the standard candidate
/// order: app `resource_dir`, `resource_dir/resources`, executable directory,
/// and finally the system library path.
///
/// The returned `Pdfium` instance is intended for use on the calling thread
/// only (e.g. reused across a single-threaded batch) and must not be shared
/// across threads.
pub fn load_pdfium(resource_dir: &Path) -> Result<Pdfium, String> {
    let executable_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(PathBuf::from));
    let resource_candidates = [resource_dir.to_path_buf(), resource_dir.join("resources")];

    let bindings = resource_candidates
        .iter()
        .find_map(|dir| {
            Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path(dir)).ok()
        })
        .or_else(|| {
            executable_dir.as_ref().and_then(|dir| {
                Pdfium::bind_to_library(Pdfium::pdfium_platform_library_name_at_path(dir)).ok()
            })
        })
        .map(Ok)
        .unwrap_or_else(Pdfium::bind_to_system_library)
        .map_err(|e| format!("Não foi possível carregar o Pdfium: {e}"))?;

    Ok(Pdfium::new(bindings))
}
