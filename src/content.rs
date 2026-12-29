//! Method 1: files with exactly the same content.
//!
//! Three steps, each on fewer files than the one before:
//! 1. Group by size. Files of different sizes can't be identical.
//! 2. For big files, hash only the start and the end. Most differ there.
//! 3. Hash the whole file (BLAKE3, 256 bits) for those that still look alike.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use blake3::Hash;
use rayon::prelude::*;

use crate::Progress;
use crate::scan::FileEntry;

#[derive(Clone, Debug, PartialEq)]
pub struct ExactGroup {
    /// Positions in the file list.
    pub files: Vec<usize>,
    pub size: u64,
    pub hash: Hash,
}

#[derive(Default, Debug)]
pub struct ExactResult {
    pub groups: Vec<ExactGroup>,
    pub problems: Vec<String>,
    /// Online-only files left out so they aren't downloaded.
    pub online_only: usize,
    /// Second names of a file that is on the disk only once (hard links).
    pub hard_links: usize,
}

/// How much of the start and of the end is hashed in step 2.
const SAMPLE: u64 = 64 * 1024;
/// Files above this size are read one at a time, which hard disks need to be fast.
const BIG: u64 = 16 * 1024 * 1024;
const BUFFER: usize = 1024 * 1024;

type ReportProgress<'a> = &'a (dyn Fn(Progress) + Sync);

/// Finds the files with the same content. Empty files are ignored.
pub fn find(files: &[FileEntry], cancel: &AtomicBool, progress: ReportProgress) -> ExactResult {
    let mut out = ExactResult::default();
    let problems = Mutex::new(Vec::new());

    // Step 1: size.
    let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, f) in files.iter().enumerate() {
        if f.size > 0 {
            by_size.entry(f.size).or_default().push(i);
        }
    }
    by_size.retain(|_, v| v.len() > 1);
    let mut candidates: Vec<usize> = by_size.into_values().flatten().collect();
    candidates.retain(|&i| {
        out.online_only += files[i].online_only as usize;
        !files[i].online_only
    });
    candidates.sort_unstable();

    // Step 2: start and end. Small files are hashed whole right away.
    let done = AtomicU64::new(0);
    let total = candidates.len() as u64;
    let samples: Vec<(usize, Hash)> = pool().install(|| {
        candidates
            .par_iter()
            .filter_map(|&i| {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let f = &files[i];
                let report = |done| {
                    let file = Some(f.path.clone());
                    progress(Progress {
                        stage: "Comparing files of the same size",
                        done,
                        total,
                        file,
                        ..Default::default()
                    });
                };
                report(done.load(Ordering::Relaxed));
                let hash =
                    if f.size <= 2 * SAMPLE { hash_file(f, cancel, &|_| {}) } else { hash_ends(&f.path, f.size) };
                report(done.fetch_add(1, Ordering::Relaxed) + 1);
                keep_or_note(i, f, hash, &problems)
            })
            .collect()
    });

    let mut groups = group(files, samples);
    let (finished, unsure): (Vec<_>, Vec<_>) = groups.drain(..).partition(|g| g.size <= 2 * SAMPLE);

    // Step 3: the whole file.
    let mut big: Vec<usize> = unsure.iter().flat_map(|g| g.files.iter().copied()).collect();
    big.sort_unstable();
    let total: u64 = big.iter().map(|&i| files[i].size).sum();
    let read = AtomicU64::new(0);
    let report = |n: u64, file: Option<PathBuf>| {
        let done = read.fetch_add(n, Ordering::Relaxed) + n;
        progress(Progress { stage: "Checking contents", done, total, bytes: true, file, remembered: 0 });
    };
    let full = |&i: &usize| {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        report(0, Some(files[i].path.clone()));
        keep_or_note(i, &files[i], hash_file(&files[i], cancel, &|n| report(n, None)), &problems)
    };
    let (one_by_one, together): (Vec<usize>, Vec<usize>) = big.into_iter().partition(|&i| files[i].size > BIG);
    let mut hashes: Vec<(usize, Hash)> = pool().install(|| together.par_iter().filter_map(full).collect());
    hashes.extend(one_by_one.iter().filter_map(full));

    out.groups = finished;
    out.groups.extend(group(files, hashes));
    for g in &mut out.groups {
        out.hard_links += drop_hard_links(files, &mut g.files);
    }
    out.groups.retain(|g| g.files.len() > 1);
    out.groups.sort_by(|a, b| a.files[0].cmp(&b.files[0]));
    out.problems = problems.into_inner().unwrap();
    out
}

/// A few threads are enough: the disk is the slow part.
fn pool() -> rayon::ThreadPool {
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).min(4);
    rayon::ThreadPoolBuilder::new().num_threads(threads).build().expect("threads can be started")
}

fn keep_or_note(
    i: usize,
    file: &FileEntry,
    hash: io::Result<Hash>,
    problems: &Mutex<Vec<String>>,
) -> Option<(usize, Hash)> {
    match hash {
        Ok(hash) => Some((i, hash)),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => None, // canceled
        Err(e) => {
            problems.lock().unwrap().push(format!("{}: {e}", file.path.display()));
            None
        }
    }
}

/// Puts files with the same size and hash together; drops those that are alone.
fn group(files: &[FileEntry], hashes: Vec<(usize, Hash)>) -> Vec<ExactGroup> {
    let mut map: HashMap<(u64, [u8; 32]), Vec<usize>> = HashMap::new();
    for (i, hash) in hashes {
        map.entry((files[i].size, *hash.as_bytes())).or_default().push(i);
    }
    map.into_iter()
        .filter(|(_, v)| v.len() > 1)
        .map(|((size, hash), mut files)| {
            files.sort_unstable();
            ExactGroup { files, size, hash: Hash::from_bytes(hash) }
        })
        .collect()
}

/// Hashes the whole file. Fails if its size changed since it was listed.
fn hash_file(file: &FileEntry, cancel: &AtomicBool, on_read: &dyn Fn(u64)) -> io::Result<Hash> {
    let mut f = File::open(&file.path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0; BUFFER.min(file.size as usize + 1)];
    let mut total = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = match f.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        hasher.update(&buffer[..n]);
        total += n as u64;
        on_read(n as u64);
    }
    if total != file.size {
        return Err(io::Error::other("the file changed during the scan"));
    }
    Ok(hasher.finalize())
}

fn hash_ends(path: &Path, size: u64) -> io::Result<Hash> {
    let mut f = File::open(path)?;
    let mut buffer = vec![0; SAMPLE as usize];
    let mut hasher = blake3::Hasher::new();
    f.read_exact(&mut buffer)?;
    hasher.update(&buffer);
    f.seek(SeekFrom::Start(size - SAMPLE))?;
    f.read_exact(&mut buffer)?;
    hasher.update(&buffer);
    Ok(hasher.finalize())
}

/// Two hard links are the same file under two names; removing one frees nothing.
fn drop_hard_links(files: &[FileEntry], group: &mut Vec<usize>) -> usize {
    let before = group.len();
    let mut seen = HashSet::new();
    group.retain(|&i| match same_file::Handle::from_path(&files[i].path) {
        Ok(handle) => seen.insert(handle),
        Err(_) => true,
    });
    before - group.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{ScanOptions, list_files};
    use std::fs;

    fn run(dir: &Path) -> (Vec<Vec<String>>, ExactResult) {
        let options = ScanOptions { subfolders: true, skip_hidden: false };
        let files = list_files(dir, options, &Default::default(), &AtomicBool::new(false), &mut |_| {}).unwrap().files;
        let result = find(&files, &AtomicBool::new(false), &|_| {});
        let names = result.groups.iter().map(|g| g.files.iter().map(|&i| files[i].name.clone()).collect()).collect();
        (names, result)
    }

    #[test]
    fn finds_copies_whatever_their_names() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        for (name, content) in [
            ("a.txt", "hello"),
            ("b.txt", "world"), // same size, other content
            ("sub/zzz.bin", "hello"),
            ("alone.txt", "something else"),
            ("empty1", ""),
            ("empty2", ""),
        ] {
            fs::write(dir.path().join(name), content).unwrap();
        }
        let (names, result) = run(dir.path());
        assert_eq!(names, [["a.txt", "zzz.bin"]]);
        assert_eq!(result.groups[0].hash, blake3::hash(b"hello"));
        assert_eq!(result.groups[0].size, 5);
    }

    #[test]
    fn big_files_that_differ_only_in_the_middle_are_not_copies() {
        let dir = tempfile::tempdir().unwrap();
        for size in [2 * SAMPLE as usize, 2 * SAMPLE as usize + 1, 700_000, BIG as usize + 5] {
            let content: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            let mut other = content.clone();
            other[size / 2] ^= 1;
            fs::write(dir.path().join(format!("{size}-a")), &content).unwrap();
            fs::write(dir.path().join(format!("{size}-b")), &content).unwrap();
            fs::write(dir.path().join(format!("{size}-c")), &other).unwrap();
        }
        let (names, result) = run(dir.path());
        assert_eq!(names.len(), 4);
        for g in &names {
            assert!(g.len() == 2 && g[0].ends_with("-a") && g[1].ends_with("-b"), "{names:?}");
        }
        assert!(result.problems.is_empty());
    }

    #[test]
    fn hard_links_are_not_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), "hello").unwrap();
        fs::hard_link(dir.path().join("a"), dir.path().join("b")).unwrap();
        let (names, result) = run(dir.path());
        assert!(names.is_empty());
        assert_eq!(result.hard_links, 1);
        // A real copy next to them is still found.
        fs::write(dir.path().join("c"), "hello").unwrap();
        assert_eq!(run(dir.path()).0, [["a", "c"]]);
    }

    #[test]
    fn unreadable_and_online_only_files_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b", "c"] {
            fs::write(dir.path().join(name), "hello").unwrap();
        }
        let options = ScanOptions { subfolders: true, skip_hidden: false };
        let mut files =
            list_files(dir.path(), options, &Default::default(), &AtomicBool::new(false), &mut |_| {}).unwrap().files;
        files[0].online_only = true;
        fs::remove_file(&files[2].path).unwrap();
        let result = find(&files, &AtomicBool::new(false), &|_| {});
        assert!(result.groups.is_empty());
        assert_eq!((result.online_only, result.problems.len()), (1, 1));
    }
}
