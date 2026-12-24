//! Lists the files in a folder.

use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use crate::Progress;

#[derive(Clone, Debug)]
pub struct FileEntry {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Kept in the cloud (e.g. OneDrive "online-only"). Reading it would download it.
    pub online_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScanOptions {
    pub subfolders: bool,
    pub skip_hidden: bool,
}

#[derive(Default, Debug)]
pub struct Listing {
    pub files: Vec<FileEntry>,
    /// Folders and files that couldn't be read, with the reason.
    pub problems: Vec<String>,
}

/// Files that Windows and macOS create by themselves in many folders.
const SYSTEM_FILES: [&str; 3] = ["thumbs.db", "desktop.ini", ".ds_store"];
const SYSTEM_FOLDERS: [&str; 2] = ["$recycle.bin", "system volume information"];

/// Lists the files in `root`. Links and junctions are not followed, so a file is
/// never found twice and the scan never leaves the chosen folder.
pub fn list_files(
    root: &Path,
    options: ScanOptions,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
) -> Result<Listing, String> {
    if !root.is_dir() {
        return Err(format!("This folder doesn't exist or can't be opened: {}", root.display()));
    }
    fs::read_dir(root).map_err(|e| format!("Could not open {}: {e}", root.display()))?;

    let mut out = Listing::default();
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) => {
                out.problems.push(format!("{}: {e}", dir.display()));
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    out.problems.push(format!("{}: {e}", dir.display()));
                    continue;
                }
            };
            let path = entry.path();
            // On Windows this costs nothing extra: the folder listing includes it.
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(e) => {
                    out.problems.push(format!("{}: {e}", path.display()));
                    continue;
                }
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let lower = name.to_lowercase();
            if meta.file_type().is_symlink() || (options.skip_hidden && is_hidden(&name, &meta)) {
                continue;
            }
            if meta.is_dir() {
                if options.subfolders && !SYSTEM_FOLDERS.contains(&lower.as_str()) {
                    todo.push(path);
                }
            } else if meta.is_file() && !SYSTEM_FILES.contains(&lower.as_str()) {
                out.files.push(FileEntry {
                    path,
                    name,
                    size: meta.len(),
                    modified: meta.modified().ok(),
                    online_only: is_online_only(&meta),
                });
            }
        }
        progress(Progress { stage: "Listing files", done: out.files.len() as u64, total: 0, bytes: false });
    }
    // A steady order, whatever order the disk returned.
    out.files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

#[cfg(windows)]
fn is_hidden(_name: &str, meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
}

#[cfg(not(windows))]
fn is_hidden(name: &str, _meta: &Metadata) -> bool {
    name.starts_with('.')
}

#[cfg(windows)]
fn is_online_only(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
    const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x4_0000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    let flags = FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    meta.file_attributes() & flags != 0
}

#[cfg(not(windows))]
fn is_online_only(_meta: &Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(root: &Path, options: ScanOptions) -> Vec<String> {
        let listing = list_files(root, options, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert!(listing.problems.is_empty());
        listing.files.into_iter().map(|f| f.name).collect()
    }

    #[test]
    fn lists_subfolders_and_skips_system_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("sub/deeper")).unwrap();
        for name in ["a.txt", "Thumbs.db", "sub/b.txt", "sub/deeper/c.txt", "sub/desktop.ini"] {
            fs::write(dir.path().join(name), "x").unwrap();
        }
        let all = ScanOptions { subfolders: true, skip_hidden: true };
        assert_eq!(names(dir.path(), all), ["a.txt", "b.txt", "c.txt"]);
        assert_eq!(names(dir.path(), ScanOptions { subfolders: false, ..all }), ["a.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_links() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("real")).unwrap();
        fs::write(dir.path().join("real/a.txt"), "x").unwrap();
        std::os::unix::fs::symlink(dir.path(), dir.path().join("loop")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("real/a.txt"), dir.path().join("link.txt")).unwrap();
        assert_eq!(names(dir.path(), ScanOptions { subfolders: true, skip_hidden: false }), ["a.txt"]);
    }

    #[test]
    fn a_missing_folder_is_an_error() {
        let options = ScanOptions { subfolders: true, skip_hidden: true };
        assert!(list_files(Path::new("/no/such/folder"), options, &AtomicBool::new(false), &mut |_| {}).is_err());
    }
}
