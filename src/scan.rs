//! Lists the files in the chosen folders.

use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use crate::Progress;
use crate::skip::Skip;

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
    /// Left out because of the skip list. What is in the folders isn't counted.
    pub skipped_files: Vec<PathBuf>,
    pub skipped_folders: Vec<PathBuf>,
}

/// One file that was chosen by itself.
pub fn single_file(path: &Path) -> std::io::Result<FileEntry> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return Err(std::io::Error::other("it isn't a file"));
    }
    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
    let (size, modified) = (meta.len(), meta.modified().ok());
    Ok(FileEntry { path: path.to_path_buf(), name, size, modified, online_only: is_online_only(&meta) })
}

/// Files that Windows and macOS create by themselves in many folders.
const SYSTEM_FILES: [&str; 3] = ["thumbs.db", "desktop.ini", ".ds_store"];
const SYSTEM_FOLDERS: [&str; 2] = ["$recycle.bin", "system volume information"];

/// Lists the files in all of `folders`. When one is inside another, or two are different ways
/// to the same place (a mapped drive, other capitals), each file is still listed only once:
/// listed twice, it would look like a copy of itself.
pub fn list_folders(
    folders: &[PathBuf],
    options: ScanOptions,
    skip: &Skip,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
) -> Result<Listing, String> {
    let real: Vec<PathBuf> = folders.iter().map(|f| real_path(f)).collect();
    let chosen: HashSet<PathBuf> = real.iter().map(|r| comparable(r)).collect();
    let mut out = Listing::default();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for (n, folder) in folders.iter().enumerate() {
        let before = out.files.len() as u64;
        let mut found =
            list_files(folder, options, skip, cancel, &mut |p| progress(Progress { done: before + p.done, ..p }))?;
        let overlaps =
            (0..real.len()).any(|m| m != n && (is_inside(&real[m], &real[n]) || is_inside(&real[n], &real[m])));
        if overlaps {
            // Links aren't followed, so below the folder itself the path is the real one.
            let place = |path: &Path| comparable(&real[n].join(path.strip_prefix(folder).unwrap_or(path)));
            found.files.retain(|f| seen.insert(place(&f.path)));
            found.skipped_files.retain(|f| seen.insert(place(f)));
            // A folder that was chosen itself is scanned after all.
            found.skipped_folders.retain(|f| !chosen.contains(&place(f)) && seen.insert(place(f)));
            found.problems.retain(|p| !out.problems.contains(p));
        }
        out.files.append(&mut found.files);
        out.problems.append(&mut found.problems);
        out.skipped_files.append(&mut found.skipped_files);
        out.skipped_folders.append(&mut found.skipped_folders);
    }
    out.files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// Where a file or folder really is, with mapped drives, links and short names worked out.
/// If that can't be found out, the full path.
pub fn real_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).or_else(|_| std::path::absolute(path)).unwrap_or_else(|_| path.to_path_buf())
}

/// Whether `path` is `folder` or somewhere inside it. Both are real or both are full paths.
pub fn is_inside(path: &Path, folder: &Path) -> bool {
    comparable(path).starts_with(comparable(folder))
}

/// Windows doesn't tell capitals apart in paths, but `Path` does. Real paths also start with
/// `\\?\` there, which other paths don't.
pub(crate) fn comparable(path: &Path) -> PathBuf {
    if !cfg!(windows) {
        return path.to_path_buf();
    }
    let text = path.to_string_lossy().to_lowercase();
    match (text.strip_prefix(r"\\?\unc\"), text.strip_prefix(r"\\?\")) {
        (Some(share), _) => format!(r"\\{share}").into(),
        (None, Some(rest)) => rest.into(),
        (None, None) => text.into(),
    }
}

/// Lists the files in `root`. Links and junctions are not followed, so a file is
/// never found twice and the scan never leaves the chosen folder. `root` itself is always
/// listed, even if it's on the skip list: it was chosen for this scan.
pub fn list_files(
    root: &Path,
    options: ScanOptions,
    skip: &Skip,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
) -> Result<Listing, String> {
    if !root.is_dir() {
        return Err(format!("This folder doesn't exist or can't be opened: {}", root.display()));
    }
    fs::read_dir(root).map_err(|e| format!("Could not open {}: {e}", root.display()))?;

    let mut out = Listing::default();
    let skip_folders = skip.comparable_folders();
    let real_root = if skip_folders.is_empty() { PathBuf::new() } else { real_path(root) };
    let skips_folder = |path: &Path| {
        !skip_folders.is_empty()
            && skip_folders.contains(&comparable(&real_root.join(path.strip_prefix(root).unwrap_or(path))))
    };
    let mut todo = vec![root.to_path_buf()];
    while let Some(dir) = todo.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        progress(Progress {
            stage: "Listing files",
            done: out.files.len() as u64,
            file: Some(dir.clone()),
            ..Default::default()
        });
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
                    if skips_folder(&path) {
                        out.skipped_folders.push(path);
                    } else {
                        todo.push(path);
                    }
                }
            } else if meta.is_file() && !SYSTEM_FILES.contains(&lower.as_str()) {
                if skip.skips_file(&name, meta.len()) {
                    out.skipped_files.push(path);
                    continue;
                }
                out.files.push(FileEntry {
                    path,
                    name,
                    size: meta.len(),
                    modified: meta.modified().ok(),
                    online_only: is_online_only(&meta),
                });
            }
        }
        progress(Progress { stage: "Listing files", done: out.files.len() as u64, ..Default::default() });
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
        let listing = list_files(root, options, &Skip::default(), &AtomicBool::new(false), &mut |_| {}).unwrap();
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
    fn several_folders_list_each_file_once() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("a/inner")).unwrap();
        fs::create_dir_all(dir.path().join("b")).unwrap();
        for name in ["a/1.txt", "a/inner/2.txt", "b/3.txt", "outside.txt"] {
            fs::write(dir.path().join(name), "x").unwrap();
        }
        let options = ScanOptions { subfolders: true, skip_hidden: true };
        let list = |folders: &[&str], options| {
            let folders: Vec<PathBuf> = folders.iter().map(|f| dir.path().join(f)).collect();
            let listing =
                list_folders(&folders, options, &Skip::default(), &AtomicBool::new(false), &mut |_| {}).unwrap();
            listing.files.into_iter().map(|f| f.name).collect::<Vec<_>>()
        };
        assert_eq!(list(&["b", "a"], options), ["1.txt", "2.txt", "3.txt"]);
        assert_eq!(list(&["a", "a/inner", "a"], options), ["1.txt", "2.txt"]);
        assert_eq!(list(&["a/inner", "a"], options), ["1.txt", "2.txt"]);
        // Without subfolders, the inner folder is listed because it was chosen itself.
        assert_eq!(list(&["a", "a/inner"], ScanOptions { subfolders: false, ..options }), ["1.txt", "2.txt"]);
        #[cfg(windows)]
        assert_eq!(list(&["a", "A"], options), ["1.txt", "2.txt"]);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("a"), dir.path().join("other way")).unwrap();
            assert_eq!(list(&["a", "other way"], options), ["1.txt", "2.txt"]);
        }
    }

    #[test]
    fn leaves_out_what_is_on_the_skip_list() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a/big.txt", "a/small.txt", "a/x.tmp", "a/cache/1.txt", "a/cache/in/2.txt", "a/cache 2/3.txt"] {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, if name.contains("small") { "x" } else { "larger" }).unwrap();
        }
        let options = ScanOptions { subfolders: true, skip_hidden: true };
        let skip = Skip { folders: vec![dir.path().join("a/cache")], types: vec!["tmp".into()], smaller_than: 3 };
        let list = |folders: &[&str], skip: &Skip| {
            let folders: Vec<PathBuf> = folders.iter().map(|f| dir.path().join(f)).collect();
            let l = list_folders(&folders, options, skip, &AtomicBool::new(false), &mut |_| {}).unwrap();
            let names = l.files.into_iter().map(|f| f.name).collect::<Vec<_>>();
            (names.join(" "), l.skipped_files.len(), l.skipped_folders.len())
        };
        assert_eq!(list(&["a"], &skip), ("big.txt 3.txt".into(), 2, 1));
        // Overlapping folders don't count anything twice.
        assert_eq!(list(&["a", "."], &skip), ("big.txt 3.txt".into(), 2, 1));
        // A folder chosen for this scan is scanned, also when it's on the skip list or inside such a folder.
        assert_eq!(list(&["a/cache"], &skip), ("1.txt 2.txt".into(), 0, 0));
        assert_eq!(list(&["a/cache/in"], &skip), ("2.txt".into(), 0, 0));
        for folders in [["a", "a/cache"], ["a/cache", "a"]] {
            let (names, files, skipped) = list(&folders, &skip);
            assert_eq!((names.split(' ').count(), files, skipped), (4, 2, 0));
        }
        // Another way to write the folder, and one that isn't there.
        let other = dir.path().join("a/cache 2/../cache");
        let skip = Skip { folders: vec![other, "/no/such/folder".into()], ..Default::default() };
        assert_eq!(list(&["a"], &skip), ("big.txt 3.txt small.txt x.tmp".into(), 0, 1));
        #[cfg(windows)]
        {
            let skip = Skip { folders: vec![dir.path().join("A/CACHE")], ..Default::default() };
            assert_eq!(list(&["a"], &skip).2, 1);
        }
    }

    #[test]
    fn inside_goes_by_whole_folder_names() {
        let inside = |a: &str, b: &str| is_inside(Path::new(a), Path::new(b));
        assert!(inside("/x/Photos", "/x/Photos") && inside("/x/Photos/2020/a.jpg", "/x/Photos"));
        assert!(!inside("/x/Photos 2/a.jpg", "/x/Photos") && !inside("/x", "/x/Photos"));
        assert_eq!(inside("/x/photos/a.jpg", "/x/Photos"), cfg!(windows));
        #[cfg(windows)]
        {
            assert!(inside(r"\\?\D:\Photos\a.jpg", r"D:\photos") && inside(r"d:\a.jpg", r"\\?\D:\"));
            assert!(inside(r"\\?\UNC\nas\share\a.jpg", r"\\NAS\share"));
        }
    }

    #[test]
    fn a_missing_folder_is_an_error() {
        let options = ScanOptions { subfolders: true, skip_hidden: true };
        assert!(
            list_files(Path::new("/no/such/folder"), options, &Skip::default(), &AtomicBool::new(false), &mut |_| {})
                .is_err()
        );
    }
}
