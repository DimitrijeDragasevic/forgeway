use std::fs;
use std::path::Path;

fn emit_rerun_recursive(path: &Path) {
    println!("cargo:rerun-if-changed={}", path.display());
    if let Ok(entries) = fs::read_dir(path) {
        let mut child_paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        child_paths.sort();
        for child in child_paths {
            if child.is_dir() {
                emit_rerun_recursive(&child);
            } else {
                println!("cargo:rerun-if-changed={}", child.display());
            }
        }
    }
}

fn main() {
    emit_rerun_recursive(Path::new("../../ui/dist"));
    emit_rerun_recursive(Path::new("../../ui/public"));
}
