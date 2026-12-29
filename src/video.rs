//! Details and single frames of videos, for the previews. Read with Media Foundation, which
//! is part of Windows, and with ffmpeg if that is installed and Windows can't read the file.

use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    /// Length in seconds.
    pub seconds: f64,
    /// As shown, so a phone video held upright is higher than wide.
    pub width: u32,
    pub height: u32,
    /// Frames per second, if known.
    pub rate: Option<f64>,
    pub video: String,
    pub audio: Option<String>,
    /// Frames can be shown. `false` when the codec isn't installed.
    pub frames: bool,
}

/// RGBA pixels and their size.
pub type Frame = (Vec<u8>, [usize; 2]);

/// Longest side of a frame, in pixels.
const MAX_SIDE: u32 = 640;

/// Times are rounded in different ways. Less than this, in seconds, is no difference.
const ROUNDING: f64 = 0.001;

/// A video being read.
pub enum Video {
    #[cfg(windows)]
    Windows(media_foundation::Reader),
    Ffmpeg(std::path::PathBuf, Info),
}

impl Video {
    pub fn open(path: &Path) -> Option<Self> {
        #[cfg(windows)]
        let windows = media_foundation::Reader::open(path);
        #[cfg(windows)]
        if windows.as_ref().is_some_and(|w| w.info.frames) {
            return windows.map(Video::Windows);
        }
        if let Some(info) = probe(path) {
            return Some(Video::Ffmpeg(path.to_path_buf(), info));
        }
        // Without frames, but the details are still useful.
        #[cfg(windows)]
        return windows.map(Video::Windows);
        #[cfg(not(windows))]
        None
    }

    pub fn info(&self) -> &Info {
        match self {
            #[cfg(windows)]
            Video::Windows(reader) => &reader.info,
            Video::Ffmpeg(_, info) => info,
        }
    }

    /// The frame nearest to this time. The later one if two are just as near, however the
    /// video is read, so that the frames of a video and of its copies match.
    pub fn frame(&self, seconds: f64) -> Option<Frame> {
        match self {
            #[cfg(windows)]
            Video::Windows(reader) => reader.frame(seconds),
            Video::Ffmpeg(path, info) => ffmpeg_frame(path, info, seconds),
        }
    }
}

/// The size of a frame that fits in `MAX_SIDE`, in even numbers.
fn fit(width: u32, height: u32) -> (u32, u32) {
    let scale = (MAX_SIDE as f64 / width.max(height).max(1) as f64).min(1.0);
    let side = |n: u32| ((n as f64 * scale / 2.0).round() as u32 * 2).max(2);
    (side(width), side(height))
}

/// The usual name of a codec, from ffmpeg's name or the four letters Windows uses.
fn codec_name(id: &str) -> String {
    let id = id.trim_matches(['\0', ' ']).to_lowercase();
    match id.as_str() {
        "h264" | "avc1" | "x264" => "H.264",
        "hevc" | "hvc1" | "hev1" | "h265" | "hevs" => "H.265 (HEVC)",
        "vp8" | "vp80" => "VP8",
        "vp9" | "vp90" => "VP9",
        "av1" | "av01" => "AV1",
        "mpeg4" | "mp4v" | "mp4s" | "m4s2" | "divx" | "dx50" | "xvid" => "MPEG-4",
        "msmpeg4v2" | "mp42" => "MS MPEG-4 v2",
        "msmpeg4v3" | "mp43" => "MS MPEG-4 v3",
        "mpeg2video" => "MPEG-2",
        "mpeg1video" | "mpg1" => "MPEG-1",
        "mjpeg" | "mjpg" => "Motion JPEG",
        "wmv1" => "WMV 7",
        "wmv2" => "WMV 8",
        "wmv3" => "WMV 9",
        "vc1" | "wvc1" => "VC-1",
        "aac" => "AAC",
        "mp3" => "MP3",
        "mp2" => "MP2",
        "ac3" => "AC-3 (Dolby)",
        "eac3" => "E-AC-3 (Dolby)",
        "opus" => "Opus",
        "vorbis" => "Vorbis",
        "flac" => "FLAC",
        "alac" => "ALAC",
        "wmav1" | "wmav2" => "WMA",
        "wmapro" => "WMA Pro",
        "wmalossless" => "WMA Lossless",
        "" => "unknown",
        pcm if pcm.starts_with("pcm") => "PCM",
        _ => return id.to_uppercase(),
    }
    .to_string()
}

// ----- ffmpeg -----

fn run(program: &str, args: impl FnOnce(&mut Command)) -> Option<Vec<u8>> {
    let mut command = Command::new(program);
    args(&mut command);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    (output.status.success() && !output.stdout.is_empty()).then_some(output.stdout)
}

/// "30000/1001"
fn ratio(s: &str) -> Option<f64> {
    let (a, b) = s.split_once('/')?;
    let rate = a.parse::<f64>().ok()? / b.parse::<f64>().ok()?;
    (rate.is_finite() && rate > 0.0).then_some(rate)
}

fn probe(path: &Path) -> Option<Info> {
    let json = run("ffprobe", |c| {
        c.args(["-v", "error", "-of", "json", "-show_streams", "-show_format"]).arg(path);
    })?;
    let json: serde_json::Value = serde_json::from_slice(&json).ok()?;
    let streams = json["streams"].as_array()?;
    let of_type = |kind: &str| {
        // A cover picture is stored as a video too.
        streams.iter().find(|s| s["codec_type"] == kind && s["disposition"]["attached_pic"] != 1)
    };
    let video = of_type("video")?;
    let side = |name: &str| video[name].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0);
    let (mut width, mut height) = (side("width")?, side("height")?);
    let turned = video["side_data_list"].as_array().into_iter().flatten().find_map(|d| d["rotation"].as_f64());
    if turned.is_some_and(|degrees| (degrees.abs() as i64 / 90) % 2 == 1) {
        (width, height) = (height, width);
    }
    let length = |v: &serde_json::Value| v["duration"].as_str()?.parse::<f64>().ok().filter(|d| *d > 0.0);
    Some(Info {
        seconds: length(&json["format"]).or_else(|| length(video))?,
        width,
        height,
        rate: video["avg_frame_rate"].as_str().and_then(ratio),
        video: codec_name(video["codec_name"].as_str().unwrap_or_default()),
        audio: of_type("audio").map(|a| codec_name(a["codec_name"].as_str().unwrap_or_default())),
        frames: true,
    })
}

fn ffmpeg_frame(path: &Path, info: &Info, seconds: f64) -> Option<Frame> {
    let (width, height) = fit(info.width, info.height);
    // ffmpeg gives the first frame from a time on.
    let seconds = (seconds - 0.5 / info.rate.unwrap_or(25.0) + ROUNDING).max(0.0);
    let rgba = run("ffmpeg", |c| {
        c.args(["-v", "error", "-ss", &format!("{seconds:.3}"), "-i"]).arg(path).args([
            "-map",
            "0:V:0",
            "-frames:v",
            "1",
            "-vf",
            &format!("scale={width}:{height}"),
            "-pix_fmt",
            "rgba",
            "-f",
            "rawvideo",
            "pipe:1",
        ]);
    })?;
    let size = [width as usize, height as usize];
    (rgba.len() == size[0] * size[1] * 4).then_some((rgba, size))
}

// ----- Windows -----

#[cfg(windows)]
pub mod media_foundation {
    use std::ffi::c_void;
    use std::path::Path;
    use std::sync::OnceLock;

    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    use windows::core::{GUID, HRESULT, HSTRING, Interface, PCSTR, PCWSTR, s, w};

    use super::{Frame, Info, ROUNDING, codec_name, fit};

    const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
    /// Windows counts time in steps of 100 nanoseconds.
    const SECOND: f64 = 10_000_000.0;
    /// A video can only be read from certain frames on. Give up after this many.
    const MAX_STEPS: usize = 600;

    /// The functions of Media Foundation. Looked up while running, because some editions of
    /// Windows come without it, and the app couldn't start there otherwise.
    struct Api {
        attributes: unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT,
        media_type: unsafe extern "system" fn(*mut *mut c_void) -> HRESULT,
        reader: unsafe extern "system" fn(PCWSTR, *mut c_void, *mut *mut c_void) -> HRESULT,
    }

    fn api() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        // SAFETY: the functions are given the types they are documented to have.
        let load = || unsafe {
            let function = |library: PCWSTR, name: PCSTR| {
                let library = LoadLibraryExW(library, None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
                GetProcAddress(library, name)
            };
            let startup = function(w!("mfplat.dll"), s!("MFStartup"))?;
            let startup: unsafe extern "system" fn(u32, u32) -> HRESULT = std::mem::transmute(startup);
            startup(MF_VERSION, MFSTARTUP_LITE).ok().ok()?;
            let attributes = function(w!("mfplat.dll"), s!("MFCreateAttributes"))?;
            let media_type = function(w!("mfplat.dll"), s!("MFCreateMediaType"))?;
            let reader = function(w!("mfreadwrite.dll"), s!("MFCreateSourceReaderFromURL"))?;
            Some(Api {
                attributes: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT,
                >(attributes),
                media_type: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn(*mut *mut c_void) -> HRESULT,
                >(media_type),
                reader: std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn(PCWSTR, *mut c_void, *mut *mut c_void) -> HRESULT,
                >(reader),
            })
        };
        API.get_or_init(load).as_ref()
    }

    /// Calls a function that creates an object.
    unsafe fn create<T: Interface>(function: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Option<T> {
        let mut object = std::ptr::null_mut();
        function(&mut object).ok().ok()?;
        // SAFETY: the function succeeded, so this is a new object of the type asked for.
        (!object.is_null()).then(|| unsafe { T::from_raw(object) })
    }

    pub struct Reader {
        reader: IMFSourceReader,
        pub info: Info,
    }

    impl Reader {
        pub fn open(path: &Path) -> Option<Self> {
            let api = api()?;
            // SAFETY: plain Media Foundation calls; objects release themselves.
            unsafe {
                let attributes: IMFAttributes = create(|out| (api.attributes)(out, 1))?;
                // Converts the colors and the size, and turns videos filmed sideways upright.
                attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1).ok()?;
                let path = HSTRING::from(path.as_os_str());
                let reader: IMFSourceReader =
                    create(|out| (api.reader)(PCWSTR(path.as_ptr()), attributes.as_raw(), out))?;

                let stored = reader.GetNativeMediaType(VIDEO, 0).ok()?;
                let pair = |key: &GUID| stored.GetUINT64(key).ok().map(|v| ((v >> 32) as u32, v as u32));
                let (width, height) = pair(&MF_MT_FRAME_SIZE).filter(|(w, h)| *w > 0 && *h > 0)?;
                // Stored sideways: Windows turns the frames, so ask for them in the upright size.
                let sideways = stored.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0) % 180 == 90;
                let (width, height) = if sideways { (height, width) } else { (width, height) };
                let rate = pair(&MF_MT_FRAME_RATE).filter(|(a, b)| *a > 0 && *b > 0).map(|(a, b)| a as f64 / b as f64);
                let audio = reader.GetNativeMediaType(AUDIO, 0).ok();
                let codec = |t: &IMFMediaType| t.GetGUID(&MF_MT_SUBTYPE).map_or("unknown".into(), |g| name(&g));
                let source = MF_SOURCE_READER_MEDIASOURCE.0 as u32;
                let length = reader.GetPresentationAttribute(source, &MF_PD_DURATION).ok()?;
                let seconds = u64::try_from(&length).ok()? as f64 / SECOND;

                let info = Info {
                    seconds,
                    width,
                    height,
                    rate,
                    video: codec(&stored),
                    audio: audio.as_ref().map(codec),
                    frames: set_output(api, &reader, fit(width, height)).is_some(),
                };
                // Only the pictures. Sound that nobody asks for would pile up in memory.
                reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).ok()?;
                reader.SetStreamSelection(VIDEO, true).ok()?;
                Some(Self { reader, info })
            }
        }

        pub fn frame(&self, seconds: f64) -> Option<Frame> {
            if !self.info.frames {
                return None;
            }
            let target = (seconds * SECOND) as i64;
            let half_a_frame = SECOND / self.info.rate.unwrap_or(25.0) / 2.0;
            let earliest = target - (half_a_frame - ROUNDING * SECOND) as i64;
            // SAFETY: as above. The pointers are to variables that outlive the calls.
            unsafe {
                self.reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(target)).ok()?;
                let mut found: Option<IMFSample> = None;
                for _ in 0..MAX_STEPS {
                    let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
                    self.reader
                        .ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample))
                        .ok()?;
                    let end = flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0;
                    if sample.is_some() {
                        found = sample;
                        if time >= earliest {
                            break;
                        }
                    }
                    if end {
                        break;
                    }
                }
                let kind = self.reader.GetCurrentMediaType(VIDEO).ok()?;
                let size = kind.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
                let (width, height) = ((size >> 32) as usize, size as u32 as usize);
                let stride = kind.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(width as i32 * 4, |s| s as i32);

                let buffer = found?.ConvertToContiguousBuffer().ok()?;
                let (mut data, mut length) = (std::ptr::null_mut(), 0u32);
                buffer.Lock(&mut data, None, Some(&mut length)).ok()?;
                let pixels = std::slice::from_raw_parts(data, length as usize).to_vec();
                let _ = buffer.Unlock();
                super::to_frame(&pixels, width, height, stride)
            }
        }
    }

    /// Asks for pictures of this size, 4 bytes for each pixel.
    unsafe fn set_output(api: &Api, reader: &IMFSourceReader, (width, height): (u32, u32)) -> Option<()> {
        // SAFETY: as above.
        unsafe {
            let kind = |size: Option<(u32, u32)>| {
                let t: IMFMediaType = create(|out| (api.media_type)(out))?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok()?;
                t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).ok()?;
                if let Some((w, h)) = size {
                    t.SetUINT64(&MF_MT_FRAME_SIZE, (w as u64) << 32 | h as u64).ok()?;
                    // Rows from the top down.
                    t.SetUINT32(&MF_MT_DEFAULT_STRIDE, w * 4).ok()?;
                }
                Some(t)
            };
            // Some converters can't change the size. Then the frames come in full size.
            reader
                .SetCurrentMediaType(VIDEO, None, &kind(Some((width, height)))?)
                .or_else(|e| match kind(None) {
                    Some(t) => reader.SetCurrentMediaType(VIDEO, None, &t),
                    None => Err(e),
                })
                .ok()
        }
    }

    fn name(id: &GUID) -> String {
        let known = [
            (MFVideoFormat_MPEG2, "mpeg2video"),
            (MFAudioFormat_AAC, "aac"),
            (MFAudioFormat_MP3, "mp3"),
            (MFAudioFormat_MPEG, "mp2"),
            (MFAudioFormat_PCM, "pcm"),
            (MFAudioFormat_Float, "pcm"),
            (MFAudioFormat_ALAC, "alac"),
            (MFAudioFormat_FLAC, "flac"),
            (MFAudioFormat_Opus, "opus"),
            (MFAudioFormat_Vorbis, "vorbis"),
            (MFAudioFormat_Dolby_AC3, "ac3"),
            (MFAudioFormat_Dolby_DDPlus, "eac3"),
            (MFAudioFormat_WMAudioV8, "wmav2"),
            (MFAudioFormat_WMAudioV9, "wmapro"),
            (MFAudioFormat_WMAudio_Lossless, "wmalossless"),
        ];
        if let Some((_, name)) = known.iter().find(|(g, _)| g == id) {
            return codec_name(name);
        }
        // Most others start with four letters, such as "HEVC".
        let letters = id.data1.to_le_bytes();
        if letters.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
            codec_name(&String::from_utf8_lossy(&letters))
        } else {
            codec_name("")
        }
    }
}

/// From rows of blue, green, red and an unused byte. With a negative `stride` the rows
/// come from the bottom up. The picture is made smaller if needed.
#[cfg_attr(not(windows), allow(dead_code))]
fn to_frame(pixels: &[u8], width: usize, height: usize, stride: i32) -> Option<Frame> {
    let row = stride.unsigned_abs() as usize;
    if width == 0 || height == 0 || row < width * 4 || pixels.len() < row * (height - 1) + width * 4 {
        return None;
    }
    let mut rgba = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        let y = if stride < 0 { height - 1 - y } else { y };
        for p in pixels[y * row..][..width * 4].chunks_exact(4) {
            rgba.extend([p[2], p[1], p[0], 255]);
        }
    }
    let mut image = image::RgbaImage::from_raw(width as u32, height as u32, rgba)?;
    let (w, h) = fit(width as u32, height as u32);
    if (w, h) < (image.width(), image.height()) {
        image = image::imageops::thumbnail(&image, w, h);
    }
    let size = [image.width() as usize, image.height() as usize];
    Some((image.into_raw(), size))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_names() {
        assert_eq!(fit(1920, 1080), (640, 360));
        assert_eq!(fit(1080, 1920), (360, 640));
        assert_eq!(fit(160, 120), (160, 120));
        assert_eq!(codec_name("HEVC"), "H.265 (HEVC)");
        assert_eq!(codec_name("pcm_s16le"), "PCM");
        assert_eq!(codec_name("ABCD"), "ABCD");
        assert_eq!(ratio("30000/1001").map(|r| (r * 100.0).round()), Some(2997.0));
        assert_eq!(ratio("0/0"), None);
    }

    #[test]
    fn pixels_from_windows() {
        // Two pixels wide, two high, with 4 unused bytes after each row. Top: red, green.
        let bottom_up = [255, 0, 0, 0, 0, 0, 0, 0, 9, 9, 9, 9, 0, 0, 255, 0, 0, 255, 0, 0, 9, 9, 9, 9];
        let (rgba, size) = to_frame(&bottom_up, 2, 2, -12).unwrap();
        assert_eq!(size, [2, 2]);
        assert_eq!(rgba, [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 0, 0, 0, 255]);
        assert!(to_frame(&bottom_up, 2, 3, -12).is_none());
    }

    /// Red, green, blue or black, near the middle of each side of the frame.
    fn colors((rgba, [w, h]): &Frame) -> [char; 4] {
        [(w / 2, h / 8), (w * 7 / 8, h / 2), (w / 2, h * 7 / 8), (w / 8, h / 2)].map(|(x, y)| {
            let p = &rgba[(y * w + x) * 4..][..3];
            match (p[0] > 128, p[1] > 128, p[2] > 128) {
                (true, false, false) => 'R',
                (false, true, false) => 'G',
                (false, false, true) => 'B',
                _ => '?',
            }
        })
    }

    /// The test videos are red at the top. The bottom is blue, and green from 2 seconds on.
    fn check(open: impl Fn(&Path) -> Option<Video>) -> bool {
        let file = |name: &str| Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/test").join(name);
        let Some(video) = open(&file("clip.mp4")) else { return false };
        let info = video.info();
        assert!((info.seconds - 4.0).abs() < 0.2, "{info:?}");
        assert_eq!((info.width, info.height, info.rate.map(f64::round)), (160, 120, Some(10.0)));
        assert_eq!((info.video.as_str(), info.audio.as_deref()), ("H.264", Some("AAC")));
        assert!(info.frames);
        for (seconds, bottom) in [(0.0, 'B'), (1.5, 'B'), (2.5, 'G'), (3.5, 'G'), (1.0, 'B')] {
            let frame = video.frame(seconds).unwrap_or_else(|| panic!("no frame at {seconds}"));
            assert_eq!(frame.1, [160, 120]);
            let [top, _, b, _] = colors(&frame);
            assert_eq!([top, b], ['R', bottom], "at {seconds}");
        }
        // The same video, marked as filmed with the camera on its side.
        let turned = open(&file("turned.mp4")).expect("opens like the other");
        assert_eq!((turned.info().width, turned.info().height), (120, 160));
        let frame = turned.frame(1.0).expect("a frame");
        assert_eq!(frame.1, [120, 160]);
        let [top, right, bottom, left] = colors(&frame);
        assert_eq!([left, right], ['R', 'B'], "top {top}, bottom {bottom}");
        // It fills the frame, without black bars.
        let (rgba, [w, h]) = &frame;
        for y in [4, h - 5] {
            assert!(rgba[(y * w + w / 8) * 4] > 128, "a bar at row {y}");
        }
        true
    }

    #[test]
    fn reads_videos_with_ffmpeg() {
        if !check(|p| Some(Video::Ffmpeg(p.to_path_buf(), probe(p)?))) {
            eprintln!("ffmpeg isn't installed, so it wasn't tested");
        }
    }

    #[cfg(windows)]
    #[test]
    fn reads_videos_with_windows() {
        if !check(|p| media_foundation::Reader::open(p).map(Video::Windows)) {
            eprintln!("This Windows has no Media Foundation, so it wasn't tested");
        }
    }

    #[test]
    fn not_a_video() {
        assert!(Video::open(&Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml")).is_none());
        assert!(Video::open(Path::new("/no/such/file.mp4")).is_none());
    }
}
