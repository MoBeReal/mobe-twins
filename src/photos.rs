//! Method 3: photos that look alike, such as resized, re-saved or converted copies.
//!
//! 1. Each picture is turned upright, made very small and grey, and taken apart into waves
//!    of different widths (a cosine transform, as in JPEG). The widest waves hold the
//!    composition, and hardly change when a picture is resized or saved again.
//! 2. One bit for each wave says whether it is stronger than most. That gives a fingerprint
//!    of 255 bits.
//! 3. The score is based on how many bits of two fingerprints are the same. Unrelated
//!    pictures share about half of them, which counts as 0%. Waves that are too weak to say
//!    anything in both pictures, as in a clear sky, aren't counted.
//! 4. As with names, everything in a group is similar enough to everything else in it.
//!
//! Reading the pictures takes nearly all of the time, so fingerprints are remembered.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use image::RgbaImage;
use rayon::prelude::*;

use crate::Progress;
use crate::names::{MAX_PAIRS, Pair, SimilarGroup, cluster};
use crate::preview::{self, PICTURES};
use crate::scan::FileEntry;

/// Read through Windows, if it has the codec.
const WITH_WINDOWS: [&str; 12] =
    ["heic", "heif", "avif", "raw", "dng", "cr2", "cr3", "nef", "arw", "orf", "rw2", "raf"];
/// The picture is made this small before it is taken apart.
const SIDE: usize = 64;
/// Waves used in each direction.
const WAVES: usize = 16;
/// Smaller pictures, such as icons, are left out.
const MIN_SIDE: u32 = 48;
/// Pictures with less contrast than this (in shades of grey) are left out: an empty page
/// looks like any other.
const MIN_CONTRAST: f32 = 3.0;
/// Rounding and saving as a JPEG can change the strength of a wave by about this much.
const NOISE: f32 = 60.0;
/// Fewer waves than this say too little.
const MIN_CLEAR: u32 = 40;
/// How different the ratio of width to height can be, for a small crop.
const MAX_SHAPE: f32 = 1.06;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Print {
    bits: [u64; 4],
    /// Which waves differ enough from the middle for their bit to mean something.
    clear: [u64; 4],
    /// Width divided by height. 0 for a picture that can't be compared.
    shape: f32,
}

const PLAIN: Print = Print { bits: [0; 4], clear: [0; 4], shape: 0.0 };

#[derive(Default, Debug)]
pub struct PhotoResult {
    pub groups: Vec<SimilarGroup>,
    pub cut_short: bool,
    pub problems: Vec<String>,
    /// Online-only files left out so they aren't downloaded.
    pub online_only: usize,
}

fn is_photo(file: &FileEntry) -> bool {
    let extension = file.path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
    let e = extension.as_str();
    !file.name.is_empty() && e != "ico" && (PICTURES.contains(&e) || WITH_WINDOWS.contains(&e))
}

/// Finds the photos that are at least `min_score` alike (0.0 to 1.0).
pub fn find(
    files: &[FileEntry],
    min_score: f64,
    memory: &Memory,
    cancel: &AtomicBool,
    progress: &(dyn Fn(Progress) + Sync),
) -> PhotoResult {
    let mut out = PhotoResult::default();
    let mut photos: Vec<usize> = (0..files.len()).filter(|&i| is_photo(&files[i])).collect();
    photos.retain(|&i| {
        out.online_only += files[i].online_only as usize;
        !files[i].online_only
    });

    let done = AtomicUsize::new(0);
    let total = photos.len() as u64;
    let problems = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get()).min(8);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .start_handler(|_| preview::init_thread())
        .build()
        .expect("threads can be started");
    let prints: Vec<(usize, Print)> = pool.install(|| {
        photos
            .par_iter()
            .with_max_len(1)
            .filter_map(|&i| {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let print = memory.get(&files[i], || {
                    // A damaged file must not end the scan.
                    std::panic::catch_unwind(|| read(&files[i].path)).ok().flatten()
                });
                let done = done.fetch_add(1, Ordering::Relaxed) as u64 + 1;
                progress(Progress { stage: "Looking at photos", done, total, bytes: false });
                if print.is_none() {
                    let path = files[i].path.display();
                    problems.lock().unwrap().push(format!("{path}: this picture can't be read, so it wasn't compared"));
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
    let mut same: HashMap<[u8; PRINT], (Print, Vec<usize>)> = HashMap::new();
    for (i, print) in prints.into_iter().filter(|(_, p)| p.shape > 0.0) {
        same.entry(print.to_bytes()).or_insert((print, Vec::new())).1.push(i);
    }
    let mut keys: Vec<(Print, Vec<usize>)> = same.into_values().collect();
    keys.sort_by(|a, b| a.1.cmp(&b.1));

    let found = AtomicUsize::new(0);
    let pairs: Vec<Pair> = (0..keys.len())
        .into_par_iter()
        .flat_map_iter(|a| {
            let mut out = Vec::new();
            if !cancel.load(Ordering::Relaxed) && found.load(Ordering::Relaxed) < MAX_PAIRS {
                for b in a + 1..keys.len() {
                    let score = alike(&keys[a].0, &keys[b].0);
                    if score >= min_score {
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

/// How alike two pictures are, from 0.0 to 1.0.
fn alike(a: &Print, b: &Print) -> f64 {
    let ratio = a.shape / b.shape;
    if !(1.0 / MAX_SHAPE..=MAX_SHAPE).contains(&ratio) {
        return 0.0;
    }
    let (mut clear, mut different) = (0, 0);
    for n in 0..4 {
        let either = a.clear[n] | b.clear[n];
        clear += either.count_ones();
        different += ((a.bits[n] ^ b.bits[n]) & either).count_ones();
    }
    if clear < MIN_CLEAR {
        return 0.0;
    }
    (1.0 - 2.0 * different as f64 / clear as f64).max(0.0)
}

fn read(path: &Path) -> Option<Print> {
    let small = |image: image::DynamicImage| {
        let (w, h) = (image.width(), image.height());
        // Quick for the big step, then precise: the quick way is rough when little is left out.
        let image = if w.min(h) > 512 { image.thumbnail_exact(256, 256) } else { image };
        let filter = image::imageops::FilterType::Triangle;
        (image::imageops::resize(&image.to_rgba8(), SIDE as u32, SIDE as u32, filter), w, h)
    };
    let (image, w, h) = match preview::read_picture(path) {
        Ok(image) => small(image),
        Err(_) => small(preview::thumbnail(path, 256)?.into()),
    };
    Some(if w.min(h) < MIN_SIDE { PLAIN } else { print(&image, w as f32 / h as f32) })
}

/// The fingerprint of a picture that was made `SIDE` × `SIDE` small.
fn print(image: &RgbaImage, shape: f32) -> Print {
    let grey: Vec<f32> = image
        .pixels()
        .map(|p| {
            let [r, g, b, a] = p.0.map(|v| v as f32);
            // What is see-through becomes white, as when a PNG is saved as a JPEG.
            (0.299 * r + 0.587 * g + 0.114 * b) * a / 255.0 + 255.0 - a
        })
        .collect();
    let mean = grey.iter().sum::<f32>() / grey.len() as f32;
    let contrast = (grey.iter().map(|g| (g - mean).powi(2)).sum::<f32>() / grey.len() as f32).sqrt();
    if contrast < MIN_CONTRAST {
        return PLAIN;
    }

    let wave = |k: usize, x: usize| (std::f32::consts::PI * k as f32 * (x as f32 + 0.5) / SIDE as f32).cos();
    let waves: Vec<f32> = (0..WAVES * SIDE).map(|n| wave(n / SIDE, n % SIDE)).collect();
    // First along the rows, then down the columns.
    let mut rows = vec![0.0f32; SIDE * WAVES];
    for y in 0..SIDE {
        for k in 0..WAVES {
            rows[y * WAVES + k] = (0..SIDE).map(|x| grey[y * SIDE + x] * waves[k * SIDE + x]).sum();
        }
    }
    let mut strengths = Vec::with_capacity(WAVES * WAVES);
    for l in 0..WAVES {
        for k in 0..WAVES {
            strengths.push((0..SIDE).map(|y| rows[y * WAVES + k] * waves[l * SIDE + y]).sum::<f32>());
        }
    }
    // The first one is the overall brightness, which doesn't count.
    let mut sorted = strengths[1..].to_vec();
    sorted.sort_by(f32::total_cmp);
    let middle = sorted[sorted.len() / 2];
    let (mut bits, mut clear) = ([0u64; 4], [0u64; 4]);
    for (n, s) in strengths.iter().enumerate().skip(1) {
        bits[n / 64] |= ((*s > middle) as u64) << (n % 64);
        clear[n / 64] |= (((s - middle).abs() > NOISE) as u64) << (n % 64);
    }
    Print { bits, clear, shape }
}

/// Fingerprints of photos that were read before, also in earlier scans. The file on the disk
/// has no names or pictures in it: a photo is known by a hash of its path, size and date.
pub struct Memory {
    path: Option<PathBuf>,
    known: Mutex<HashMap<[u8; 16], Print>>,
    changed: AtomicBool,
}

/// First bytes of the file. The number changes when fingerprints are made in another way.
const HEADER: &[u8; 8] = b"MBTPRNT1";
const PRINT: usize = 32 + 32 + 4;
const RECORD: usize = 16 + PRINT;
/// About 80 MB. When there are more, it starts afresh.
const MAX_KNOWN: usize = 1_000_000;

impl Print {
    fn to_bytes(self) -> [u8; PRINT] {
        let mut out = [0; PRINT];
        for (n, word) in self.bits.iter().chain(&self.clear).enumerate() {
            out[n * 8..][..8].copy_from_slice(&word.to_le_bytes());
        }
        out[64..].copy_from_slice(&self.shape.to_le_bytes());
        out
    }

    fn from_bytes(bytes: &[u8]) -> Self {
        let word = |n: usize| u64::from_le_bytes(bytes[n * 8..][..8].try_into().expect("8 bytes"));
        Print {
            bits: std::array::from_fn(word),
            clear: std::array::from_fn(|n| word(n + 4)),
            shape: f32::from_le_bytes(bytes[64..68].try_into().expect("4 bytes")),
        }
    }
}

impl Memory {
    /// Remembers them in this file, or only while the app runs.
    pub fn new(path: Option<PathBuf>) -> Self {
        let mut known = HashMap::new();
        let bytes = path.as_ref().and_then(|p| std::fs::read(p).ok()).unwrap_or_default();
        if let Some(records) = bytes.strip_prefix(HEADER) {
            for r in records.chunks_exact(RECORD) {
                known.insert(r[..16].try_into().expect("16 bytes"), Print::from_bytes(&r[16..]));
            }
        }
        Self { path, known: Mutex::new(known), changed: AtomicBool::new(false) }
    }

    fn get(&self, file: &FileEntry, read: impl FnOnce() -> Option<Print>) -> Option<Print> {
        let mut hasher = blake3::Hasher::new();
        hasher.update(file.path.as_os_str().as_encoded_bytes());
        hasher.update(&file.size.to_le_bytes());
        let modified = file.modified.and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok());
        hasher.update(&modified.map_or(0, |d| d.as_nanos()).to_le_bytes());
        let key: [u8; 16] = hasher.finalize().as_bytes()[..16].try_into().unwrap();
        if let Some(print) = self.known.lock().unwrap().get(&key) {
            return Some(*print);
        }
        let print = read()?;
        self.known.lock().unwrap().insert(key, print);
        self.changed.store(true, Ordering::Relaxed);
        Some(print)
    }

    /// How alike two photos are, if both were read before.
    pub fn alike(&self, a: &FileEntry, b: &FileEntry) -> Option<f64> {
        let (a, b) = (self.get(a, || None)?, self.get(b, || None)?);
        // Empty pages and tiny pictures have no shape: they say nothing.
        (a.shape > 0.0 && b.shape > 0.0).then(|| alike(&a, &b))
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        if !self.changed.swap(false, Ordering::Relaxed) {
            return;
        }
        let mut known = self.known.lock().unwrap();
        if known.len() > MAX_KNOWN {
            known.clear();
        }
        let mut bytes = HEADER.to_vec();
        for (key, print) in known.iter() {
            bytes.extend(key);
            bytes.extend(print.to_bytes());
        }
        // It only saves time, so a problem here is not worth a message.
        let new = path.with_extension("new");
        let _ = path.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(&new, bytes).and_then(|()| std::fs::rename(&new, path));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{ScanOptions, list_files};
    use image::{Rgb, RgbImage, imageops};

    /// Some soft spots of light, different for each seed.
    fn scene(seed: u64, w: u32, h: u32) -> RgbImage {
        let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut random = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 11) as f32 / (1u64 << 53) as f32
        };
        let spots: Vec<[f32; 6]> = (0..14).map(|_| std::array::from_fn(|_| random())).collect();
        RgbImage::from_fn(w, h, |x, y| {
            let (x, y) = (x as f32 / w as f32, y as f32 / h as f32);
            let mut c = [40.0f32; 3];
            for [sx, sy, size, r, g, b] in &spots {
                let near = (-((x - sx).powi(2) + (y - sy).powi(2)) / (0.004 + size * 0.03)).exp();
                for (c, strength) in c.iter_mut().zip([r, g, b]) {
                    *c += near * strength * 90.0;
                }
            }
            Rgb(c.map(|v| v.min(255.0) as u8))
        })
    }

    fn find_in(dir: &Path, min_score: f64, memory: &Memory) -> (Vec<Vec<String>>, PhotoResult) {
        let options = ScanOptions { subfolders: true, skip_hidden: false };
        let files = list_files(dir, options, &Default::default(), &AtomicBool::new(false), &mut |_| {}).unwrap().files;
        let result = find(&files, min_score, memory, &AtomicBool::new(false), &|_| {});
        let names = result.groups.iter().map(|g| g.files.iter().map(|&i| files[i].name.clone()).collect()).collect();
        (names, result)
    }

    #[test]
    fn finds_changed_copies_and_keeps_others_apart() {
        let dir = tempfile::tempdir().unwrap();
        let save = |image: &RgbImage, name: &str| image.save(dir.path().join(name)).unwrap();
        for seed in 1..=6 {
            let photo = scene(seed, 900, 600);
            save(&photo, &format!("{seed} original.png"));
            save(&imageops::resize(&photo, 225, 150, imageops::FilterType::Triangle), &format!("{seed} small.jpg"));
            save(&imageops::brighten(&photo, 25), &format!("{seed} brighter.jpg"));
        }
        // Two empty pages look the same, but that says nothing. The same for icons.
        save(&RgbImage::from_pixel(300, 400, Rgb([250; 3])), "page 1.png");
        save(&RgbImage::from_pixel(300, 400, Rgb([250; 3])), "page 2.png");
        save(&scene(9, 32, 32), "icon a.png");
        save(&scene(9, 32, 32), "icon b.png");
        std::fs::write(dir.path().join("broken.jpg"), "not a picture").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "not a photo").unwrap();

        let (groups, result) = find_in(dir.path(), 0.7, &Memory::new(None));
        assert_eq!(groups.len(), 6, "{groups:?}");
        for g in &groups {
            assert!(g.len() == 3 && g.iter().all(|n| n[..1] == g[0][..1]), "{g:?}");
        }
        assert_eq!(result.problems.len(), 1);
        assert!(result.problems[0].contains("broken.jpg"));
    }

    #[test]
    fn remembers_photos() {
        let dir = tempfile::tempdir().unwrap();
        let photos = dir.path().join("photos");
        std::fs::create_dir(&photos).unwrap();
        scene(1, 300, 200).save(photos.join("a.png")).unwrap();
        scene(1, 300, 200).save(photos.join("b.bmp")).unwrap();
        let store = dir.path().join("sub/prints.bin");
        let before = find_in(&photos, 0.9, &Memory::new(Some(store.clone()))).0;
        assert_eq!(before, [["a.png", "b.bmp"]]);
        // Nothing in the file but the hashes and the prints.
        assert_eq!(std::fs::metadata(&store).unwrap().len() as usize, HEADER.len() + 2 * RECORD);

        let memory = Memory::new(Some(store.clone()));
        let options = ScanOptions { subfolders: true, skip_hidden: false };
        let files =
            list_files(&photos, options, &Default::default(), &AtomicBool::new(false), &mut |_| {}).unwrap().files;
        assert!(memory.get(&files[0], || panic!("it is known")).is_some());
        assert_eq!(memory.alike(&files[0], &files[1]), Some(1.0));
        // A changed file is read again.
        let mut changed = files[0].clone();
        changed.size += 1;
        assert!(memory.get(&changed, || None).is_none());
        assert_eq!(memory.alike(&files[0], &changed), None);
        // A damaged store is no problem.
        std::fs::write(&store, "MBTPRNT1 and then some").unwrap();
        assert_eq!(find_in(&photos, 0.9, &Memory::new(Some(store))).0, before);
    }
}
