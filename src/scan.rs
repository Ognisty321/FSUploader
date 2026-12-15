//! Zamiana upuszczonych ścieżek na listę plików (foldery są rozwijane rekurencyjnie).
//!
//! Wywoływane w puli wątków blokujących, nigdy z wątku interfejsu.

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::{fs, path::PathBuf, time::SystemTime};

pub struct FoundFile {
    pub path: PathBuf,
    pub name: String,
    pub version: FileVersion,
}

/// Jedna wersja dla wszystkich hostingów i kolejnych prób tej samej wysyłki.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileVersion {
    pub size: u64,
    pub modified: Option<SystemTime>,
    #[cfg(windows)]
    pub created: Option<SystemTime>,
    #[cfg(unix)]
    pub identity: (u64, u64, i64, i64),
}

impl From<&fs::Metadata> for FileVersion {
    fn from(meta: &fs::Metadata) -> Self {
        Self {
            size: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(windows)]
            created: meta.created().ok(),
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        }
    }
}

/// Pliki, które systemy same dokładają do folderów — nikt nie chce ich wysyłać.
const JUNK: [&str; 3] = ["desktop.ini", "Thumbs.db", ".DS_Store"];

pub fn collect(paths: Vec<PathBuf>) -> Vec<FoundFile> {
    let mut found = Vec::new();
    for path in paths {
        match fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => walk(path, &mut found),
            Ok(meta) if meta.is_file() => push(path, &meta, &mut found),
            _ => {}
        }
    }
    found
}

fn walk(root: PathBuf, found: &mut Vec<FoundFile>) {
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
        entries.sort_by_key(|entry| entry.file_name());

        let mut subdirs = Vec::new();
        for entry in entries {
            // `file_type` nie podąża za dowiązaniami, więc pętle z symlinków nam nie grożą.
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                subdirs.push(entry.path());
            } else if kind.is_file() {
                if JUNK.iter().any(|junk| entry.file_name() == *junk) {
                    continue;
                }
                if let Ok(meta) = entry.metadata() {
                    push(entry.path(), &meta, found);
                }
            }
        }
        // Stos odwraca kolejność, więc podfoldery wkładamy od końca.
        stack.extend(subdirs.into_iter().rev());
    }
}

fn push(path: PathBuf, meta: &fs::Metadata, found: &mut Vec<FoundFile>) {
    let Some(name) = path.file_name().map(|name| name.to_string_lossy().into_owned()) else { return };
    found.push(FoundFile { path, name, version: meta.into() });
}
