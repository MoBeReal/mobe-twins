//! Method 4: videos that look alike, such as copies that were made smaller, compressed or
//! saved in another format.
//!
//! 1. Frames are taken at fixed times, 8 to 15 of them however long the video is, and each
//!    gets a fingerprint like a photo's (see photos.rs).
//! 2. Two videos are compared at the times they have in common. The time between two frames
//!    is always a power of two (…, 1/2, 1, 2, 4… seconds). So also when one video is a bit
//!    longer, and its frames are further apart, each of them has a partner in the other one.
//! 3. The score is how alike those frames are on average. If one video is shorter, it is
//!    lowered by as much: without its last 20%, a copy is at most 80% alike.
//!
//! The sound isn't compared.

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use image::RgbaImage;

use crate::Progress;
use crate::look::{self, Fingerprint, LookResult, Reading};
use crate::names::kind_of;
use crate::photos::{self, Print, print, same_shape, shrink};
use crate::scan::FileEntry;
use crate::video::Video;

pub type Memory = look::Memory<Clip>;

/// A video has at least this many frames taken, unless it is very short.
const FRAMES: f64 = 8.0;
/// The least time between two of them, in seconds.
const MIN_STEP: f64 = 0.125;
/// Fewer frames with something to see in them say too little.
const MIN_COMPARED: usize = 3;
/// Saving a video again can change its length by this many seconds, or this part of it.
const SAME_SECONDS: f64 = 0.5;
const SAME_PART: f64 = 0.01;
/// The end of the pictures can come a little before the end of the video.
const LAST: f64 = 0.97;

/// The fingerprint of a video.
#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    seconds: f64,
    /// Width divided by height.
    shape: f32,
    /// Those at `step(seconds)`, at twice that, and so on. `None` where the video can't be
    /// read, as at the end of a download that was broken off.
    frames: Vec<Option<Print>>,
}

/// The time between two frames.
fn step(seconds: f64) -> f64 {
    let step = (seconds * LAST / FRAMES).max(MIN_STEP).log2().floor().exp2();
    step.max(MIN_STEP)
}

/// When the frames are taken. Not at the very start, which is black in many videos.
fn times(seconds: f64) -> impl Iterator<Item = f64> {
    let step = step(seconds);
    (1..).map(move |n| n as f64 * step).take_while(move |t| *t <= seconds * LAST)
}

fn is_video(file: &FileEntry) -> bool {
    let extension = file.path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
    kind_of(&extension) == Some("Videos") && (extension != "ts" || file.online_only || is_transport_stream(&file.path))
}

/// Most files that end in .ts are program code. In videos, every 188th byte is a G.
fn is_transport_stream(path: &Path) -> bool {
    let mut start = [0; 189];
    let read = std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut start));
    read.is_ok() && start[0] == b'G' && start[188] == b'G'
}

/// Finds the videos that are at least `min_score` alike (0.0 to 1.0).
pub fn find(
    files: &[FileEntry],
    min_score: f64,
    memory: &Memory,
    cancel: &AtomicBool,
    progress: &(dyn Fn(Progress) + Sync),
) -> LookResult {
    let reading = Reading {
        stage: "Looking at videos",
        problem: "this video can't be read",
        // Reading one video already keeps several processor cores busy.
        threads: std::thread::available_parallelism().map_or(1, |n| n.get() / 2).clamp(1, 4),
        read: &|path| read(path, cancel),
    };
    look::find(files, is_video, reading, min_score, memory, cancel, progress)
}

fn read(path: &Path, cancel: &AtomicBool) -> Option<Clip> {
    let video = Video::open(path)?;
    let info = video.info();
    if !info.frames {
        return None;
    }
    let mut frames = Vec::new();
    for time in times(info.seconds) {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        frames.push(video.frame(time).and_then(|(rgba, [w, h])| {
            let image = RgbaImage::from_raw(w as u32, h as u32, rgba)?;
            Some(print(&shrink(&image), 1.0))
        }));
    }
    let any = frames.is_empty() || frames.iter().any(Option::is_some);
    any.then_some(Clip { seconds: info.seconds, shape: info.width as f32 / info.height as f32, frames })
}

impl Fingerprint for Clip {
    const HEADER: &'static [u8; 8] = b"MBTCLIP1";

    fn alike(&self, other: &Self) -> Option<f64> {
        // Too short, or (nearly) nothing to see.
        let clear = |c: &Clip| c.frames.iter().flatten().filter(|p| p.bits_alike(p).is_some()).count();
        if clear(self) < MIN_COMPARED || clear(other) < MIN_COMPARED {
            return None;
        }
        if !same_shape(self.shape, other.shape) {
            return Some(0.0);
        }
        // How many frames of each there are to one that both have.
        let (mine, theirs) = (step(self.seconds), step(other.seconds));
        let every = |step: f64| (mine.max(theirs) / step) as usize;
        let shared =
            |c: &Clip, step: f64| c.frames.iter().skip(every(step) - 1).step_by(every(step)).copied().collect();
        let (a, b): (Vec<_>, Vec<_>) = (shared(self, mine), shared(other, theirs));
        let scores: Vec<f64> = a
            .iter()
            .zip(&b)
            .filter_map(|pair| match pair {
                (Some(a), Some(b)) => a.bits_alike(b),
                (None, None) => None,
                // One of them is damaged here, so it isn't as good a copy.
                _ => Some(0.0),
            })
            .collect();
        if scores.len() < MIN_COMPARED {
            return Some(0.0);
        }
        let (short, long) = (self.seconds.min(other.seconds), self.seconds.max(other.seconds));
        let same_length = long - short <= SAME_SECONDS.max(long * SAME_PART);
        let length = if same_length { 1.0 } else { short / long };
        Some(scores.iter().sum::<f64>() / scores.len() as f64 * length)
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend(self.seconds.to_le_bytes());
        out.extend(self.shape.to_le_bytes());
        out.push(self.frames.len() as u8);
        for frame in &self.frames {
            out.push(frame.is_some() as u8);
            if let Some(print) = frame {
                print.write(out);
            }
        }
    }

    fn read(bytes: &mut &[u8]) -> Option<Self> {
        fn take<const N: usize>(bytes: &mut &[u8]) -> Option<[u8; N]> {
            let (this, rest) = bytes.split_first_chunk::<N>()?;
            *bytes = rest;
            Some(*this)
        }
        let seconds = f64::from_le_bytes(take(bytes)?);
        let shape = f32::from_le_bytes(take(bytes)?);
        let [count] = take(bytes)?;
        let mut frames = Vec::new();
        for _ in 0..count {
            let [there] = take(bytes)?;
            frames.push(if there == 1 { Some(<photos::Print as Fingerprint>::read(bytes)?) } else { None });
        }
        Some(Clip { seconds, shape, frames })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::single_file;
    use image::Rgba;

    /// A video of this length. Its pictures change, and are different for each `seed`.
    fn clip(seed: u32, seconds: f64) -> Clip {
        let frame = |time: f64| {
            let n = seed * 1000 + (time * 8.0) as u32;
            let shade =
                |x: u32, y: u32| ((x / 8 * 7 + y / 8 * 13 + n) ^ n.rotate_left(x / 8)).wrapping_mul(0x9E37_79B9);
            print(&RgbaImage::from_fn(64, 64, |x, y| Rgba([(shade(x, y) >> 24) as u8, 90, 120, 255])), 1.0)
        };
        Clip { seconds, shape: 1.5, frames: times(seconds).map(|t| Some(frame(t))).collect() }
    }

    #[test]
    fn frames_of_all_lengths_line_up() {
        for tenths in 11..100_000 {
            let seconds = tenths as f64 / 10.0;
            let count = times(seconds).count();
            assert!((8..=16).contains(&count), "{count} frames in {seconds} s");
        }
        assert_eq!(times(0.05).count(), 0);
        let (short, long): (Vec<f64>, Vec<f64>) = (times(60.0).collect(), times(70.0).collect());
        assert_eq!((short[0], long[0]), (4.0, 8.0));
        assert!(long.iter().take(7).all(|t| short.contains(t)));
    }

    #[test]
    fn scores() {
        let whole = clip(1, 60.0);
        let score = |other: &Clip| (whole.alike(other).unwrap() * 100.0).round();
        assert_eq!(score(&whole), 100.0);
        assert_eq!(score(&clip(1, 60.4)), 100.0, "saving it again can change the length a little");
        assert_eq!(score(&clip(1, 75.0)), 80.0, "the end is missing");
        assert_eq!(score(&clip(1, 45.0)), 75.0);
        assert!(score(&clip(2, 60.0)) < 30.0);
        assert_eq!(score(&Clip { shape: 0.7, ..whole.clone() }), 0.0);

        // A download that was broken off isn't as good a copy.
        let mut broken = whole.clone();
        broken.frames[7..].fill(None);
        assert_eq!(broken.frames.len(), 14);
        assert_eq!(score(&broken), 50.0);

        // Black all the way, or too short to say anything.
        let black = print(&RgbaImage::from_pixel(64, 64, Rgba([0, 0, 0, 255])), 1.0);
        let dark = Clip { frames: vec![Some(black); 14], ..whole.clone() };
        assert_eq!((dark.alike(&dark), whole.alike(&dark)), (None, None));
        assert_eq!(clip(1, 0.2).alike(&clip(1, 0.2)), None);
    }

    #[test]
    fn stored_and_read_again() {
        let mut clips = [clip(1, 60.0), clip(2, 5.0)];
        clips[0].frames[3] = None;
        let mut bytes = Vec::new();
        clips.iter().for_each(|c| Fingerprint::write(c, &mut bytes));
        let mut rest = &bytes[..];
        for c in &clips {
            assert_eq!(<Clip as Fingerprint>::read(&mut rest).as_ref(), Some(c));
        }
        assert!(rest.is_empty());
        assert_eq!(<Clip as Fingerprint>::read(&mut &bytes[..bytes.len() / 2]), None, "cut off");
    }

    #[test]
    fn finds_changed_copies_of_videos() {
        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/test");
        if Video::open(&assets.join("scene.mp4")).is_none_or(|v| !v.info().frames) {
            eprintln!("Neither Windows nor ffmpeg can read videos here, so it wasn't tested");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("broken.mp4"), "not a video").unwrap();
        std::fs::write(dir.path().join("code.ts"), "let gone = 'not a video either';\n".repeat(20)).unwrap();
        let mut files: Vec<FileEntry> = ["scene.mp4", "other.mp4", "scene small.mp4"]
            .map(|n| assets.join(n))
            .into_iter()
            .chain(["broken.mp4", "code.ts"].map(|n| dir.path().join(n)))
            .map(|p| single_file(&p).unwrap())
            .collect();
        files.push(FileEntry { online_only: true, ..files[0].clone() });

        let store = dir.path().join("prints.bin");
        let find = |memory: &Memory, stop: bool| find(&files, 0.6, memory, &AtomicBool::new(stop), &|_| {});
        let stopped = find(&Memory::new(None), true);
        assert!(stopped.groups.is_empty() && stopped.problems.is_empty());

        let found = find(&Memory::new(Some(store.clone())), false);
        assert_eq!(found.groups.len(), 1, "{found:?}");
        assert_eq!(found.groups[0].files, [0, 2]);
        assert!(found.groups[0].score > 0.8, "{found:?}");
        assert_eq!((found.online_only, found.problems.len()), (1, 1), "{found:?}");
        assert!(found.problems[0].contains("broken.mp4"));

        // The next time they don't have to be read.
        let memory = Memory::new(Some(store));
        assert_eq!(memory.alike(&files[0], &files[2]).map(|s| s as f32), Some(found.groups[0].score as f32));
        assert!(memory.alike(&files[0], &files[1]).unwrap() < 0.3);
    }
}
