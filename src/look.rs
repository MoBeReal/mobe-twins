//! What similar photos and similar videos have in common: reading the files, remembering
//! their fingerprints and grouping the ones that look alike.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rayon::prelude::*;

use crate::Progress;
use crate::names::{MAX_PAIRS, Pair, SimilarGroup, cluster};
use crate::preview;
use crate::scan::FileEntry;

#[derive(Default, Debug)]
pub struct LookResult {
    pub groups: Vec<SimilarGroup>,
    pub cut_short: bool,
    pub problems: Vec<String>,
    /// Online-only files left out so they aren't downloaded.
    pub online_only: usize,
}

/// What is remembered of a file's looks.
pub trait Fingerprint: Clone + Send + Sync {
    /// First bytes of the file they are kept in. The number in it changes when fingerprints
    /// are made in another way.
    const HEADER: &'static [u8; 8];

    /// How alike two files are, from 0.0 to 1.0. `None` if one of them says nothing, such as
    /// an empty page.
    fn alike(&self, other: &Self) -> Option<f64>;

    fn write(&self, out: &mut Vec<u8>);

    /// Takes one from the start of `bytes`. `None` if there is no whole one.
    fn read(bytes: &mut &[u8]) -> Option<Self>;
}

/// How the files of one kind are read.
pub(crate) struct Reading<'a, P> {
    pub stage: &'static str,
    /// Such as "this picture can't be read".
    pub problem: &'static str,
    pub threads: usize,
    pub read: &'a (dyn Fn(&Path) -> Option<P> + Sync),
}

/// Finds the files that are at least `min_score` alike, among those that `is_kind` picks.
pub(crate) fn find<P: Fingerprint>(
    files: &[FileEntry],
    is_kind: impl Fn(&FileEntry) -> bool,
    reading: Reading<P>,
    min_score: f64,
    memory: &Memory<P>,
    cancel: &AtomicBool,
    progress: &(dyn Fn(Progress) + Sync),
) -> LookResult {
    let mut out = LookResult::default();
    // Files removed since the scan have an empty name.
    let mut chosen: Vec<usize> =
        (0..files.len()).filter(|&i| !files[i].name.is_empty() && is_kind(&files[i])).collect();
    chosen.retain(|&i| {
        out.online_only += files[i].online_only as usize;
        !files[i].online_only
    });

    let done = AtomicUsize::new(0);
    // Those that were read before take no time, so they aren't counted.
    let total = chosen.iter().filter(|&&i| !memory.knows(&files[i])).count() as u64;
    let remembered = chosen.len() as u64 - total;
    let report = |done: usize, file: Option<PathBuf>| {
        progress(Progress { stage: reading.stage, done: done as u64, total, bytes: false, file, remembered });
    };
    let problems = Mutex::new(Vec::new());
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(reading.threads)
        .start_handler(|_| preview::init_thread())
        .build()
        .expect("threads can be started");
    let prints: Vec<(usize, P)> = pool.install(|| {
        chosen
            .par_iter()
            .with_max_len(1)
            .filter_map(|&i| {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let mut was_read = false;
                let print = memory.get(&files[i], || {
                    was_read = true;
                    report(done.load(Ordering::Relaxed), Some(files[i].path.clone()));
                    // A damaged file must not end the scan.
                    let read = std::panic::AssertUnwindSafe(|| (reading.read)(&files[i].path));
                    std::panic::catch_unwind(read).ok().flatten()
                });
                if was_read {
                    report(done.fetch_add(1, Ordering::Relaxed) + 1, None);
                }
                // When it was stopped halfway, there is nothing wrong with the file.
                if print.is_none() && !cancel.load(Ordering::Relaxed) {
                    let text = format!("{}: {}, so it wasn't compared", files[i].path.display(), reading.problem);
                    problems.lock().unwrap().push(text);
                }
                Some((i, print?))
            })
            .collect()
    });
    memory.save();
    out.problems = problems.into_inner().unwrap();
    out.problems.sort();
    if cancel.load(Ordering::Relaxed) {
        return out;
    }

    // Exact copies have the same print. Comparing it once is enough.
    let mut same: HashMap<Vec<u8>, (P, Vec<usize>)> = HashMap::new();
    // One that says nothing isn't even like itself.
    for (i, print) in prints.into_iter().filter(|(_, p)| p.alike(p).is_some()) {
        let mut bytes = Vec::new();
        print.write(&mut bytes);
        same.entry(bytes).or_insert_with(|| (print, Vec::new())).1.push(i);
    }
    let mut keys: Vec<(P, Vec<usize>)> = same.into_values().collect();
    keys.sort_by(|a, b| a.1.cmp(&b.1));

    let found = AtomicUsize::new(0);
    let pairs: Vec<Pair> = (0..keys.len())
        .into_par_iter()
        .flat_map_iter(|a| {
            let mut out = Vec::new();
            if !cancel.load(Ordering::Relaxed) && found.load(Ordering::Relaxed) < MAX_PAIRS {
                for b in a + 1..keys.len() {
                    if let Some(score) = keys[a].0.alike(&keys[b].0).filter(|s| *s >= min_score) {
                        out.push(Pair { a: a as u32, b: b as u32, score: score as f32 });
                    }
                }
                found.fetch_add(out.len(), Ordering::Relaxed);
            }
            out
        })
        .collect();
    let files: Vec<Vec<usize>> = keys.into_iter().map(|(_, files)| files).collect();
    out.groups = cluster(&files, pairs);
    out.groups.sort_by(|a, b| a.files.cmp(&b.files));
    out.cut_short = found.into_inner() >= MAX_PAIRS;
    out
}

/// Fingerprints of files that were read before, also in earlier scans. The file on the disk
/// has no names or pictures in it: a file is known by a hash of its path, size and date.
pub struct Memory<P> {
    path: Option<PathBuf>,
    known: Mutex<HashMap<[u8; 16], P>>,
    changed: AtomicBool,
    saved: Mutex<Instant>,
}

/// When there are more, it starts afresh. About 80 MB of photos.
const MAX_KNOWN: usize = 1_000_000;
/// Saved this often during a scan, so that little is lost if the app is closed halfway.
const SAVE_EVERY: Duration = Duration::from_secs(30);

impl<P: Fingerprint> Memory<P> {
    /// Remembers them in this file, or only while the app runs.
    pub fn new(path: Option<PathBuf>) -> Self {
        let mut known = HashMap::new();
        let bytes = path.as_ref().and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
        let mut rest = bytes.strip_prefix(P::HEADER).unwrap_or_default();
        while let Some((key, after)) = rest.split_first_chunk::<16>() {
            rest = after;
            let Some(print) = P::read(&mut rest) else { break };
            known.insert(*key, print);
        }
        Self { path, known: Mutex::new(known), changed: AtomicBool::new(false), saved: Mutex::new(Instant::now()) }
    }

    /// What a file is known by.
    fn key(file: &FileEntry) -> [u8; 16] {
        let mut hasher = blake3::Hasher::new();
        hasher.update(file.path.as_os_str().as_encoded_bytes());
        hasher.update(&file.size.to_le_bytes());
        let modified = file.modified.and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok());
        hasher.update(&modified.map_or(0, |d| d.as_nanos()).to_le_bytes());
        hasher.finalize().as_bytes()[..16].try_into().unwrap()
    }

    fn knows(&self, file: &FileEntry) -> bool {
        self.known.lock().unwrap().contains_key(&Self::key(file))
    }

    pub(crate) fn get(&self, file: &FileEntry, read: impl FnOnce() -> Option<P>) -> Option<P> {
        let key = Self::key(file);
        if let Some(print) = self.known.lock().unwrap().get(&key) {
            return Some(print.clone());
        }
        let print = read()?;
        self.known.lock().unwrap().insert(key, print.clone());
        self.changed.store(true, Ordering::Relaxed);
        let due = self.saved.lock().unwrap().elapsed() > SAVE_EVERY;
        if due {
            self.save();
        }
        Some(print)
    }

    /// How alike two files look, if both were read before.
    pub fn alike(&self, a: &FileEntry, b: &FileEntry) -> Option<f64> {
        self.get(a, || None)?.alike(&self.get(b, || None)?)
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        // Held to the end, so that two threads never write at the same time.
        let mut known = self.known.lock().unwrap();
        *self.saved.lock().unwrap() = Instant::now();
        if !self.changed.swap(false, Ordering::Relaxed) {
            return;
        }
        if known.len() > MAX_KNOWN {
            known.clear();
        }
        let mut bytes = P::HEADER.to_vec();
        for (key, print) in known.iter() {
            bytes.extend(key);
            print.write(&mut bytes);
        }
        // It only saves time, so a problem here is not worth a message.
        let new = path.with_extension("new");
        let _ = path.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(&new, bytes).and_then(|()| std::fs::rename(&new, path));
    }
}
