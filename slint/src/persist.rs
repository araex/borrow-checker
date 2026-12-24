//! Persistence of the core's model to a local file.
//!
//! POC: JSON file in `$XDG_RUNTIME_DIR/borrowchecker/state.json`
//! (falls back to the system temp dir when `XDG_RUNTIME_DIR` is unset,
//! e.g. on non-Linux desktops).

use std::fs;
use std::path::PathBuf;

use borrowchecker_core::Model;

fn state_file() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("borrowchecker").join("state.json")
}

/// Load the persisted model, if a valid state file exists.
pub fn load() -> Option<Model> {
    let path = state_file();
    let bytes = fs::read(&path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Persist the model, creating the state directory if needed.
pub fn save(model: &Model) -> std::io::Result<()> {
    let path = state_file();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(model).map_err(std::io::Error::other)?;
    fs::write(&path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_then_load_roundtrips() {
        let model = Model { count: 42 };
        save(&model).expect("save should succeed");
        let loaded = load().expect("a state file should exist after save");
        assert_eq!(loaded, model);
    }
}
