//! Splitwise CSV import — host side of the file bridge.
//!
//! The core owns parsing and validation and receives the raw CSV text through
//! `Event::ImportSplitwiseCsv`. This module only reads the picked export file
//! (same pattern as the SSH key file in backend setup: the user enters a
//! path, the shell reads its contents).

/// Read the CSV export at `path` into a string.
pub fn read_csv_file(path: &str) -> Result<String, String> {
    let path = path.trim();
    if path.is_empty() {
        return Err("Enter the path of the Splitwise CSV export.".to_string());
    }
    std::fs::read_to_string(path)
        .map_err(|error| format!("Couldn't read '{path}': {error}. Check the path and try again."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_files_and_reports_errors_with_the_path() {
        let dir = std::env::temp_dir().join(format!("csv-import-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("40c3_2026-12-28_export.csv");
        std::fs::write(&file, "Datum,Beschreibung\n").unwrap();
        let text = read_csv_file(file.to_str().unwrap()).unwrap();
        assert_eq!(text, "Datum,Beschreibung\n");
        let err = read_csv_file(dir.join("missing.csv").to_str().unwrap()).unwrap_err();
        assert!(err.contains("Couldn't read"), "{err}");
        assert!(err.contains("missing.csv"), "{err}");
        assert_eq!(
            read_csv_file("   ").unwrap_err(),
            "Enter the path of the Splitwise CSV export."
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
