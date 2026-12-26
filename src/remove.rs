//! Moves ticked files to the Recycle Bin, never the last copy, and then the folders
//! this left empty.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::scan::{FileEntry, is_inside};

#[derive(Default, Debug)]
pub struct Removal {
    /// Positions in the file list.
    pub removed: Vec<usize>,
    /// How many folders were removed because nothing was left in them.
    pub folders: usize,
    /// Files left alone, and why.
    pub problems: Vec<String>,
    /// Empty folders that couldn't be removed, and why.
    pub folder_problems: Vec<String>,
}

/// Groups in which every file is ticked. Nothing should be removed while there are any.
pub fn fully_ticked<'a>(groups: impl Iterator<Item = &'a [usize]>, ticked: &HashSet<usize>) -> usize {
    groups.filter(|g| g.iter().all(|i| ticked.contains(i))).count()
}

/// Removes the ticked files with `recycle`. A file is left alone if it changed since the
/// scan, or if one of its groups (`groups`) no longer has an unchanged file to keep.
/// `protected` files are never removed, whatever is ticked.
pub fn remove(
    files: &[FileEntry],
    groups: &[Vec<usize>],
    ticked: &HashSet<usize>,
    protected: impl Fn(usize) -> bool,
    recycle: impl Fn(&Path) -> Result<(), String>,
    mut progress: impl FnMut(usize),
) -> Removal {
    let mut out = Removal::default();
    let mut groups_of: HashMap<usize, Vec<&[usize]>> = HashMap::new();
    for g in groups {
        for i in g.iter().filter(|i| ticked.contains(i)) {
            groups_of.entry(*i).or_default().push(g);
        }
    }
    let mut order: Vec<usize> = ticked.iter().copied().collect();
    order.sort_unstable();
    for (n, i) in order.into_iter().enumerate() {
        progress(n);
        let path = &files[i].path;
        let kept = groups_of.get(&i).into_iter().flatten().all(|g| {
            g.iter().any(|k| !ticked.contains(k) && unchanged(&files[*k]) && !same_file(&files[*k].path, path))
        });
        let result = if protected(i) {
            Err("in a folder marked \"Never remove from here\", so it was left alone".to_string())
        } else if !unchanged(&files[i]) {
            Err("changed or moved since the scan, so it was left alone".to_string())
        } else if !kept {
            Err("the copy to keep is no longer there, so this one was left alone".to_string())
        } else {
            recycle(path)
        };
        match result {
            Ok(()) => out.removed.push(i),
            Err(e) => out.problems.push(format!("{}: {e}", path.display())),
        }
    }
    out
}

/// Removes the folders inside `roots` that are empty now that the files in `out` are gone,
/// and the folders around them if that leaves those empty too. The `roots` themselves always
/// stay, and so do folders that were already empty before.
pub fn remove_empty_folders(
    roots: &[PathBuf],
    files: &[FileEntry],
    out: &mut Removal,
    recycle: impl Fn(&Path) -> Result<(), String>,
) {
    let mut candidates: HashSet<PathBuf> = HashSet::new();
    for &i in &out.removed {
        // Up to the first chosen folder, which may itself be inside another one.
        let inside = |p: &Path| roots.iter().any(|r| is_inside(p, r)) && !roots.iter().any(|r| is_inside(r, p));
        candidates.extend(files[i].path.ancestors().skip(1).take_while(|p| inside(p)).map(Path::to_path_buf));
    }
    // Inner folders first, so that a folder holding only empty ones counts as empty.
    let mut candidates: Vec<PathBuf> = candidates.into_iter().collect();
    candidates.sort_by_cached_key(|p| std::cmp::Reverse(p.components().count()));
    let mut empty: HashSet<PathBuf> = HashSet::new();
    for folder in candidates {
        if is_empty(&folder, &empty) {
            empty.insert(folder);
        }
    }

    // The outermost folder takes the ones inside along, as one item in the Recycle Bin.
    let mut outermost: Vec<&PathBuf> =
        empty.iter().filter(|p| p.parent().is_none_or(|parent| !empty.contains(parent))).collect();
    outermost.sort();
    for folder in outermost {
        match recycle(folder) {
            Ok(()) => out.folders += empty.iter().filter(|p| p.starts_with(folder)).count(),
            Err(e) => out.folder_problems.push(format!("{}: {e}", folder.display())),
        }
    }
}

/// Nothing in it but folders already known to be empty and thumbnails that Windows or
/// macOS made. Hidden files count as content. So does desktop.ini: it marks folders that
/// Windows or the user gave a special look or role, such as Pictures.
fn is_empty(folder: &Path, known_empty: &HashSet<PathBuf>) -> bool {
    let Ok(entries) = std::fs::read_dir(folder) else { return false };
    for entry in entries {
        let Ok(entry) = entry else { return false };
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if !matches!(name.as_str(), "thumbs.db" | ".ds_store") && !known_empty.contains(&entry.path()) {
            return false;
        }
    }
    true
}

/// Two ways to one file, such as a network path and a drive letter. Removing one removes both.
fn same_file(a: &Path, b: &Path) -> bool {
    same_file::is_same_file(a, b).unwrap_or(false)
}

fn unchanged(file: &FileEntry) -> bool {
    std::fs::symlink_metadata(&file.path)
        .is_ok_and(|m| m.is_file() && m.len() == file.size && m.modified().ok() == file.modified)
}

/// Moves a file or folder to the Recycle Bin. Where there is none (network drives, most
/// USB sticks) this fails and it stays: it is never deleted for good.
pub fn to_recycle_bin(path: &Path) -> Result<(), String> {
    trash::delete(path).map_err(|e| match e {
        trash::Error::Os { description, .. } => description,
        other => other.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{ScanOptions, list_files};
    use std::fs;
    use std::sync::atomic::AtomicBool;

    fn setup() -> (tempfile::TempDir, Vec<FileEntry>) {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b", "c"] {
            fs::write(dir.path().join(name), "hello").unwrap();
        }
        let options = ScanOptions { subfolders: true, skip_hidden: false };
        let files =
            list_files(dir.path(), options, &Default::default(), &AtomicBool::new(false), &mut |_| {}).unwrap().files;
        (dir, files)
    }

    fn delete(path: &Path) -> Result<(), String> {
        fs::remove_file(path).map_err(|e| e.to_string())
    }

    #[test]
    fn removes_the_ticked_files() {
        let (_dir, files) = setup();
        let result = remove(&files, &[vec![0, 1, 2]], &HashSet::from([0, 2]), |_| false, delete, |_| {});
        assert_eq!(result.removed, [0, 2]);
        assert!(!files[0].path.exists() && files[1].path.exists() && !files[2].path.exists());
    }

    #[test]
    fn keeps_files_when_the_other_copy_is_gone_or_changed() {
        let (_dir, files) = setup();
        fs::remove_file(&files[1].path).unwrap();
        fs::write(&files[2].path, "something else").unwrap();
        let result = remove(&files, &[vec![0, 1, 2]], &HashSet::from([0]), |_| false, delete, |_| {});
        assert!(result.removed.is_empty() && files[0].path.exists());
        assert_eq!(result.problems.len(), 1);
        // The same for a changed file that is itself ticked.
        let result = remove(&files, &[vec![0, 2]], &HashSet::from([2]), |_| false, delete, |_| {});
        assert!(result.removed.is_empty() && files[2].path.exists());
    }

    #[test]
    fn protected_files_stay_even_when_ticked() {
        let (_dir, files) = setup();
        let result = remove(&files, &[vec![0, 1, 2]], &HashSet::from([0, 1]), |i| i == 0, delete, |_| {});
        assert_eq!(result.removed, [1]);
        assert!(files[0].path.exists());
        assert!(result.problems[0].contains("Never remove"));
    }

    #[test]
    fn a_second_name_of_the_same_file_does_not_count_as_a_copy() {
        let (dir, mut files) = setup();
        let second = dir.path().join("second");
        fs::hard_link(&files[0].path, &second).unwrap();
        files.push(FileEntry { path: second, ..files[0].clone() });
        let result = remove(&files, &[vec![0, 3]], &HashSet::from([0]), |_| false, delete, |_| {});
        assert!(result.removed.is_empty() && files[0].path.exists());
        let result = remove(&files, &[vec![0, 1, 3]], &HashSet::from([0]), |_| false, delete, |_| {});
        assert_eq!(result.removed, [0], "there is a real copy");
    }

    #[test]
    fn a_chosen_folder_inside_another_stays_when_empty() {
        let dir = tempfile::tempdir().unwrap();
        let inner = dir.path().join("outer/inner");
        fs::create_dir_all(inner.join("sub")).unwrap();
        fs::write(inner.join("sub/a"), "hello").unwrap();
        let options = ScanOptions { subfolders: true, skip_hidden: false };
        let files =
            list_files(dir.path(), options, &Default::default(), &AtomicBool::new(false), &mut |_| {}).unwrap().files;
        let mut result = remove(&files, &[], &HashSet::from([0]), |_| false, delete, |_| {});
        let roots = [dir.path().to_path_buf(), inner.clone()];
        remove_empty_folders(&roots, &files, &mut result, |p| fs::remove_dir_all(p).map_err(|e| e.to_string()));
        assert!(inner.exists() && !inner.join("sub").exists());
        assert_eq!(result.folders, 1);
    }

    /// Removes `ticked` and then the empty folders. Returns what is left, and the result.
    fn run_folders(all: &[&str], ticked: &[&str]) -> (Vec<String>, Removal, Vec<PathBuf>) {
        let dir = tempfile::tempdir().unwrap();
        for name in all {
            let path = dir.path().join(name);
            fs::create_dir_all(if name.ends_with('/') { &path } else { path.parent().unwrap() }).unwrap();
            if !name.ends_with('/') {
                fs::write(path, "hello").unwrap();
            }
        }
        let options = ScanOptions { subfolders: true, skip_hidden: true };
        let files =
            list_files(dir.path(), options, &Default::default(), &AtomicBool::new(false), &mut |_| {}).unwrap().files;
        let ticked = (0..files.len()).filter(|&i| ticked.iter().any(|t| files[i].path == dir.path().join(t))).collect();
        let mut result = remove(&files, &[], &ticked, |_| false, delete, |_| {});
        let recycled = std::cell::RefCell::new(Vec::new());
        remove_empty_folders(&[dir.path().to_path_buf()], &files, &mut result, |p| {
            recycled.borrow_mut().push(p.strip_prefix(dir.path()).unwrap().to_path_buf());
            fs::remove_dir_all(p).map_err(|e| e.to_string())
        });
        let mut left: Vec<String> = Vec::new();
        let mut todo = vec![dir.path().to_path_buf()];
        while let Some(d) = todo.pop() {
            for e in fs::read_dir(d).expect("the scanned folder stays").map(|e| e.unwrap().path()) {
                left.push(e.strip_prefix(dir.path()).unwrap().to_string_lossy().replace('\\', "/"));
                if e.is_dir() {
                    todo.push(e);
                }
            }
        }
        left.sort();
        (left, result, recycled.into_inner())
    }

    #[test]
    fn removes_folders_left_empty_and_those_around_them() {
        let (left, result, recycled) = run_folders(
            &["keep/a", "old/x/deep/a", "old/y/b", "old/y/Thumbs.db", "mixed/a", "mixed/other"],
            &["old/x/deep/a", "old/y/b", "mixed/a"],
        );
        assert_eq!(left, ["keep", "keep/a", "mixed", "mixed/other"]);
        assert_eq!(result.folders, 4); // old, old/x, old/x/deep, old/y
        assert_eq!(recycled, [PathBuf::from("old")]); // in one go
        assert!(result.folder_problems.is_empty());
    }

    #[test]
    fn keeps_folders_with_anything_else_in_them() {
        let all =
            ["a", "hidden/a", "hidden/.secret", "special/a", "special/desktop.ini", "with/a", "with/empty/", "empty/"];
        let (left, result, _) = run_folders(&all, &["a", "hidden/a", "special/a", "with/a"]);
        assert_eq!(left, ["empty", "hidden", "hidden/.secret", "special", "special/desktop.ini", "with", "with/empty"]);
        assert_eq!((result.removed.len(), result.folders), (4, 0));
    }

    #[test]
    fn the_scanned_folder_stays_even_when_empty() {
        let (left, result, _) = run_folders(&["a", "b"], &["a", "b"]);
        assert!(left.is_empty());
        assert_eq!((result.removed.len(), result.folders), (2, 0));
    }

    #[test]
    fn a_file_that_was_not_removed_keeps_its_folder() {
        let (dir, files) = setup();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        let mut files = files;
        files[0].path = sub.join("a");
        fs::write(&files[0].path, "hello").unwrap();
        files[0].modified = fs::metadata(&files[0].path).unwrap().modified().ok();
        let mut result = remove(&files, &[], &HashSet::from([0]), |_| false, |_| Err("in use".into()), |_| {});
        remove_empty_folders(&[dir.path().to_path_buf()], &files, &mut result, |_| panic!("nothing to remove"));
        assert!(files[0].path.exists());
    }

    #[test]
    fn a_folder_with_skipped_files_is_not_empty() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        for name in ["kept.txt", "sub/copy.txt", "sub/skipped.tmp"] {
            fs::write(dir.path().join(name), "same").unwrap();
        }
        let options = ScanOptions { subfolders: true, skip_hidden: false };
        let skip = crate::skip::Skip { types: vec!["tmp".into()], ..Default::default() };
        let files = list_files(dir.path(), options, &skip, &AtomicBool::new(false), &mut |_| {}).unwrap().files;
        let copy = files.iter().position(|f| f.name == "copy.txt").unwrap();
        fs::remove_file(&files[copy].path).unwrap();
        let mut out = Removal { removed: vec![copy], ..Default::default() };
        remove_empty_folders(&[dir.path().to_path_buf()], &files, &mut out, |_| panic!("not empty"));
        assert!(dir.path().join("sub/skipped.tmp").exists());
    }

    #[test]
    fn notices_groups_with_nothing_left_to_keep() {
        let groups = [vec![0, 1], vec![1, 2, 3]];
        let count =
            |ticked: &[usize]| fully_ticked(groups.iter().map(|g| g.as_slice()), &ticked.iter().copied().collect());
        assert_eq!(count(&[0, 2]), 0);
        assert_eq!(count(&[0, 1]), 1);
        assert_eq!(count(&[0, 1, 2, 3]), 2);
    }
}
