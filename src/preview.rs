//! Previews for the Compare view: pictures, PDF pages, frames of videos, the text of
//! documents and spreadsheets and, on Windows, the thumbnail Explorer shows for the rest
//! (HEIC photos, older Office files…).

use std::fs::File;
use std::io::Read;
use std::path::Path;

use hayro::hayro_syntax::Pdf;

use crate::documents::{self, Block, REST};
use crate::names::kind_of;
use crate::scan::FileEntry;
use crate::video::{self, Video};

/// Pictures are made smaller than this on their longest side, to save memory.
pub const MAX_SIDE: u32 = 1000;
/// How much of a text file is shown.
const TEXT_BYTES: u64 = 256 * 1024;
const TEXT_LINES: usize = 4000;
const LINE_CHARS: usize = 1000;
/// Lines in one block. Blocks out of view aren't drawn.
const LINES_PER_BLOCK: usize = 40;
/// Width of a drawn PDF page, in pixels.
const PAGE_WIDTH: f32 = 1000.0;
/// PDFs and spreadsheets above this size aren't read, only their thumbnail is shown.
const MAX_FILE: u64 = 200 * 1024 * 1024;
/// PDFs kept open, so that their next pages come quickly.
const OPEN_PDFS: usize = 6;
const OPEN_VIDEOS: usize = 8;

pub enum Content {
    /// RGBA pixels, not premultiplied.
    Image {
        rgba: Vec<u8>,
        size: [usize; 2],
    },
    Text {
        blocks: Vec<Block>,
        layout: Layout,
    },
    /// The width and height of each page. The pages are drawn one by one, with
    /// [`Loader::page`].
    Pdf(Vec<[f32; 2]>),
    /// The frames are made one by one, with [`Loader::frame`].
    Video(video::Info),
    /// Why there is nothing to show.
    Nothing(&'static str),
}

/// How text is set out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Layout {
    /// Paragraphs.
    Prose,
    /// Letters of equal width.
    Code,
    /// Letters of equal width, and lines aren't wrapped.
    Table,
}

pub struct Preview {
    pub content: Content,
    /// Width and height of a picture, before it was made smaller.
    pub dimensions: Option<(u32, u32)>,
}

impl Preview {
    fn nothing(reason: &'static str) -> Self {
        Preview { content: Content::Nothing(reason), dimensions: None }
    }
}

pub(crate) const PICTURES: [&str; 12] =
    ["jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "tif", "tiff", "webp", "ico", "avif"];
const TEXT: [&str; 44] = [
    "txt",
    "text",
    "md",
    "markdown",
    "csv",
    "tsv",
    "log",
    "json",
    "xml",
    "yaml",
    "yml",
    "toml",
    "ini",
    "cfg",
    "conf",
    "html",
    "htm",
    "css",
    "js",
    "ts",
    "rs",
    "py",
    "java",
    "c",
    "h",
    "cpp",
    "hpp",
    "cs",
    "go",
    "sql",
    "sh",
    "bat",
    "cmd",
    "ps1",
    "vbs",
    "bas",
    "cls",
    "srt",
    "vtt",
    "nfo",
    "tex",
    "properties",
    "reg",
    "eml",
];

/// Files kept open. The one used last is at the end.
type Open<T> = Vec<(FileEntry, T)>;

/// Makes the previews. Slow: use it on a thread of its own.
pub struct Loader {
    pdfs: Open<Pdf>,
    videos: Open<Video>,
}

/// Gets the file from those that are open, or opens it. At most `max` stay open.
fn keep_open<'a, T>(
    open: &'a mut Open<T>,
    file: &FileEntry,
    max: usize,
    read: impl FnOnce(&Path) -> Option<T>,
) -> Option<&'a T> {
    // The same file, and not changed since.
    let same = |f: &FileEntry| (&f.path, f.size, f.modified) == (&file.path, file.size, file.modified);
    let this = match open.iter().position(|(f, _)| same(f)) {
        Some(n) => open.remove(n),
        None => (file.clone(), read(&file.path)?),
    };
    open.push(this);
    if open.len() > max {
        open.remove(0);
    }
    open.last().map(|(_, t)| t)
}

impl Loader {
    /// Call this on the thread that will use it.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        init_thread();
        Self { pdfs: Vec::new(), videos: Vec::new() }
    }

    /// Reads what can be shown of a file.
    pub fn load(&mut self, file: &FileEntry) -> Preview {
        if file.online_only {
            return Preview::nothing("Kept online only. Open it to download it.");
        }
        let extension = file.path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
        if TEXT.contains(&extension.as_str()) {
            match text(&file.path) {
                Some(preview) => return preview,
                None if extension == "ts" => {} // a video, not program code
                None => return Preview::nothing("This file can't be read."),
            }
        }
        // A damaged file must not take the previews of the others down with it.
        let read = std::panic::AssertUnwindSafe(|| self.read(file, &extension));
        if let Some(preview) = std::panic::catch_unwind(read).ok().flatten() {
            return preview;
        }
        #[cfg(windows)]
        if let Some(preview) = windows_thumbnail::get(&file.path, MAX_SIDE) {
            return preview;
        }
        if PICTURES.contains(&extension.as_str()) {
            Preview::nothing("This picture can't be read.")
        } else {
            Preview::nothing("No preview for this type. Open it to see it.")
        }
    }

    fn read(&mut self, file: &FileEntry, extension: &str) -> Option<Preview> {
        let show = |blocks: Vec<Block>, layout| {
            Some(if blocks.iter().all(|b| b.text.trim().is_empty()) {
                Preview::nothing("There is no text in this document. Open it to see it.")
            } else {
                Preview { content: Content::Text { blocks, layout }, dimensions: None }
            })
        };
        match extension {
            _ if PICTURES.contains(&extension) => picture(&file.path).ok(),
            _ if kind_of(extension) == Some("Videos") => {
                let info = self.video(file)?.info().clone();
                Some(Preview { content: Content::Video(info), dimensions: None })
            }
            _ if file.size > MAX_FILE => None,
            "pdf" => {
                let pages: Vec<[f32; 2]> =
                    self.pdf(file)?.pages().iter().map(|p| p.render_dimensions().into()).collect();
                let fine = !pages.is_empty() && pages.iter().flatten().all(|side| *side > 0.0 && side.is_finite());
                fine.then_some(Preview { content: Content::Pdf(pages), dimensions: None })
            }
            "xlsx" | "xlsm" | "xlsb" | "xls" | "ods" => show(documents::sheets(&file.path)?, Layout::Table),
            _ => show(documents::text(&file.path, extension)?, Layout::Prose),
        }
    }

    fn pdf(&mut self, file: &FileEntry) -> Option<&Pdf> {
        keep_open(&mut self.pdfs, file, OPEN_PDFS, |path| Pdf::new(std::fs::read(path).ok()?).ok())
    }

    fn video(&mut self, file: &FileEntry) -> Option<&Video> {
        keep_open(&mut self.videos, file, OPEN_VIDEOS, Video::open)
    }

    /// The frame of a video at this time.
    pub fn frame(&mut self, file: &FileEntry, seconds: f64) -> Option<video::Frame> {
        let read = std::panic::AssertUnwindSafe(|| self.video(file)?.frame(seconds));
        std::panic::catch_unwind(read).ok().flatten()
    }

    /// Draws a page of a PDF: RGBA pixels and their size.
    pub fn page(&mut self, file: &FileEntry, n: usize) -> Option<(Vec<u8>, [usize; 2])> {
        let draw = std::panic::AssertUnwindSafe(|| {
            let page = self.pdf(file)?.pages().get(n)?;
            let (width, height) = page.render_dimensions();
            // Very long pages are drawn less sharp, to stay within what a graphics card takes.
            let scale = (PAGE_WIDTH / width).min(4000.0 / height);
            let settings = hayro::PixmapSettings {
                x_scale: scale,
                y_scale: scale,
                bg_color: hayro::vello_cpu::color::palette::css::WHITE,
            };
            let cache = hayro::RenderCache::new();
            let image = hayro::render(page, &cache, &Default::default(), &Default::default(), &settings);
            let size = [image.width() as usize, image.height() as usize];
            // On a white background every pixel is opaque.
            let rgba: Vec<u8> = image.data().iter().flat_map(|p| [p.r, p.g, p.b, 255]).collect();
            (rgba.len() == size[0] * size[1] * 4 && !rgba.is_empty()).then_some((rgba, size))
        });
        std::panic::catch_unwind(draw).ok().flatten()
    }
}

/// Call this once on a thread before [`thumbnail`].
pub(crate) fn init_thread() {
    #[cfg(windows)]
    windows_thumbnail::init_thread();
}

/// The picture Explorer shows for a file, on Windows.
pub(crate) fn thumbnail(path: &Path, side: u32) -> Option<image::RgbaImage> {
    #[cfg(windows)]
    if let Content::Image { rgba, size: [w, h] } = windows_thumbnail::get(path, side)?.content {
        return image::RgbaImage::from_raw(w as u32, h as u32, rgba);
    }
    let _ = (path, side);
    None
}

/// Reads a picture and turns it the right way up.
pub(crate) fn read_picture(path: &Path) -> image::ImageResult<image::DynamicImage> {
    use image::ImageDecoder;
    let mut decoder = image::ImageReader::open(path)?.with_guessed_format()?.into_decoder()?;
    // Phones store photos sideways with a note on how to turn them.
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image = image::DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    Ok(image)
}

fn picture(path: &Path) -> image::ImageResult<Preview> {
    let mut image = read_picture(path)?;
    let dimensions = (image.width(), image.height());
    if dimensions.0 > MAX_SIDE || dimensions.1 > MAX_SIDE {
        image = image.thumbnail(MAX_SIDE, MAX_SIDE);
    }
    let rgba = image.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    Ok(Preview { content: Content::Image { rgba: rgba.into_raw(), size }, dimensions: Some(dimensions) })
}

fn text(path: &Path) -> Option<Preview> {
    let mut bytes = Vec::new();
    File::open(path).ok()?.take(TEXT_BYTES).read_to_end(&mut bytes).ok()?;
    let cut = bytes.len() as u64 == TEXT_BYTES;
    let text = decode(&bytes, cut)?;
    let mut lines: Vec<String> = Vec::new();
    for line in text.lines().take(TEXT_LINES) {
        let line = line.replace('\t', "    ");
        let mut chars = line.chars();
        let mut shown: String = chars.by_ref().take(LINE_CHARS).collect();
        if chars.next().is_some() {
            shown.push('…');
        }
        lines.push(shown);
    }
    if lines.iter().all(|l| l.trim().is_empty()) {
        return Some(Preview::nothing("Only blank lines at the start."));
    }
    let mut blocks: Vec<Block> = lines.chunks(LINES_PER_BLOCK).map(|c| Block::body(c.join("\n"))).collect();
    if cut || text.lines().nth(TEXT_LINES).is_some() {
        blocks.push(Block::heading(REST));
    }
    Some(Preview { content: Content::Text { blocks, layout: Layout::Code }, dimensions: None })
}

/// UTF-8 (or Windows' older encoding) and UTF-16 with a byte order mark. `None` for
/// files that aren't text after all.
fn decode(bytes: &[u8], cut: bool) -> Option<String> {
    let utf16 = |bytes: &[u8], le: bool| {
        let units = bytes
            .chunks_exact(2)
            .map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) });
        char::decode_utf16(units).map(|c| c.unwrap_or('\u{fffd}')).collect()
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => return Some(utf16(rest, true)),
        [0xFE, 0xFF, rest @ ..] => return Some(utf16(rest, false)),
        _ => {}
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if bytes.contains(&0) {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text.to_string()),
        // The last character was cut in half.
        Err(e) if cut && e.error_len().is_none() => {
            Some(String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned())
        }
        // Windows-1252, close enough for a preview.
        Err(_) => Some(bytes.iter().map(|&b| b as char).collect()),
    }
}

/// The thumbnails Explorer shows, from the handlers installed on the computer.
#[cfg(windows)]
mod windows_thumbnail {
    use std::path::Path;

    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject,
        GetDIBits, GetObjectW, HGDIOBJ,
    };
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_THUMBNAILONLY,
    };
    use windows::core::HSTRING;

    use super::{Content, Preview};

    pub fn init_thread() {
        // SAFETY: called once, on the loading thread, before any other COM call there.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    }

    pub fn get(path: &Path, max: u32) -> Option<Preview> {
        let path = HSTRING::from(path.as_os_str());
        // SAFETY: plain Windows calls; every handle made here is released here.
        unsafe {
            let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&path, None).ok()?;
            let side = max as i32;
            let size = SIZE { cx: side, cy: side };
            let bitmap = factory.GetImage(size, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK).ok()?;
            let object = HGDIOBJ(bitmap.0);
            let mut info = BITMAP::default();
            let read = GetObjectW(object, size_of::<BITMAP>() as i32, Some((&raw mut info).cast()));
            let (width, height) = (info.bmWidth, info.bmHeight.abs());
            let mut pixels = vec![0u8; (width.max(0) * height * 4) as usize];
            let mut header = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height, // rows from the top down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dc = CreateCompatibleDC(None);
            let lines = if read == 0 || width <= 0 || height <= 0 {
                0
            } else {
                GetDIBits(dc, bitmap, 0, height as u32, Some(pixels.as_mut_ptr().cast()), &mut header, DIB_RGB_COLORS)
            };
            let _ = DeleteDC(dc);
            let _ = DeleteObject(object);
            if lines != height {
                return None;
            }
            Some(Preview { content: to_rgba(pixels, width as usize, height as usize), dimensions: None })
        }
    }

    /// Windows gives blue, green, red, alpha; the alpha is premultiplied, or all zero
    /// when the picture has none.
    fn to_rgba(mut pixels: Vec<u8>, width: usize, height: usize) -> Content {
        let no_alpha = pixels.chunks_exact(4).all(|p| p[3] == 0);
        for p in pixels.chunks_exact_mut(4) {
            p.swap(0, 2);
            if no_alpha {
                p[3] = 255;
            } else if p[3] > 0 && p[3] < 255 {
                let alpha = p[3] as u32;
                for c in &mut p[..3] {
                    *c = (*c as u32 * 255 / alpha).min(255) as u8;
                }
            }
        }
        Content::Image { rgba: pixels, size: [width, height] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn entry(path: &Path) -> FileEntry {
        FileEntry {
            path: path.to_path_buf(),
            name: path.file_name().unwrap().to_string_lossy().into(),
            size: 1,
            modified: None,
            online_only: false,
        }
    }

    #[test]
    fn pictures_are_made_smaller_and_keep_their_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wide.png");
        image::RgbImage::from_pixel(2400, 600, image::Rgb([200, 30, 30])).save(&path).unwrap();
        // A picture named as a JPEG is still read: the content decides.
        let misnamed = dir.path().join("really a png.jpg");
        fs::copy(&path, &misnamed).unwrap();
        for p in [path, misnamed] {
            let preview = Loader::new().load(&entry(&p));
            assert_eq!(preview.dimensions, Some((2400, 600)));
            let Content::Image { rgba, size } = preview.content else { panic!("no picture") };
            assert_eq!(size, [1000, 250]);
            assert_eq!(&rgba[..4], &[200, 30, 30, 255]);
        }
    }

    #[test]
    fn text_files_show_their_start() {
        let dir = tempfile::tempdir().unwrap();
        let cases: [(&str, &[u8], Option<&str>); 6] = [
            ("a.txt", b"Hello\tthere\r\nsecond line", Some("Hello    there\nsecond line\n")),
            ("b.csv", "\u{feff}été,1".as_bytes(), Some("été,1\n")),
            ("c.txt", &[0xFF, 0xFE, b'h', 0, b'i', 0], Some("hi\n")),
            ("d.txt", &[b'c', b'a', b'f', 0xE9], Some("café\n")),
            ("e.txt", b"\n\n  \n", None),
            ("f.txt", &[1, 0, 2, 0], None),
        ];
        for (name, bytes, expected) in cases {
            let path = dir.path().join(name);
            fs::write(&path, bytes).unwrap();
            match (Loader::new().load(&entry(&path)).content, expected) {
                (Content::Text { blocks, layout: Layout::Code }, Some(expected)) => {
                    assert_eq!(blocks, [Block::body(expected.trim_end())], "{name}");
                }
                (Content::Nothing(_), None) => {}
                _ => panic!("{name}"),
            }
        }
        let long = dir.path().join("long.log");
        fs::write(&long, format!("{}\n{}", "x".repeat(1500), "y\n".repeat(5000))).unwrap();
        let Content::Text { blocks, .. } = Loader::new().load(&entry(&long)).content else { panic!() };
        assert_eq!(blocks.len(), TEXT_LINES / LINES_PER_BLOCK + 1);
        assert!(blocks[0].text.starts_with(&format!("{}…\ny\n", "x".repeat(LINE_CHARS))));
        assert_eq!(blocks.last(), Some(&Block::heading(REST)));
    }

    /// A PDF with these page sizes and a black square at the bottom left of each page.
    fn write_pdf(path: &Path, pages: &[(u32, u32)]) {
        let kids: String = (0..pages.len()).map(|n| format!("{} 0 R ", 4 + n)).collect();
        let mut objects = vec![
            "<</Type/Catalog/Pages 2 0 R>>".to_string(),
            format!("<</Type/Pages/Count {}/Kids[{kids}]>>", pages.len()),
            "<</Length 22>>stream\n0 g 0 0 100 100 re f  \nendstream".to_string(),
        ];
        objects.extend(
            pages.iter().map(|(w, h)| format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 {w} {h}]/Contents 3 0 R>>")),
        );
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (n, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            out += &format!("{} 0 obj{object}endobj\n", n + 1);
        }
        let start = out.len();
        out += &format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1);
        for offset in &offsets {
            out += &format!("{offset:010} 00000 n \n");
        }
        out += &format!("trailer<</Size {}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF", offsets.len() + 1);
        fs::write(path, out).unwrap();
    }

    #[test]
    fn pdf_pages() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.pdf");
        write_pdf(&path, &[(200, 400), (400, 200)]);
        let mut loader = Loader::new();
        let Content::Pdf(pages) = loader.load(&entry(&path)).content else { panic!("no pages") };
        assert_eq!(pages, [[200.0, 400.0], [400.0, 200.0]]);
        let (rgba, size) = loader.page(&entry(&path), 0).unwrap();
        assert_eq!(size, [1000, 2000]);
        let pixel = |x: usize, y: usize| rgba[(y * 1000 + x) * 4];
        assert_eq!((pixel(250, 1750), pixel(750, 1750), pixel(250, 250)), (0, 255, 255));
        assert_eq!(loader.page(&entry(&path), 1).unwrap().1, [1000, 500]);
        assert!(loader.page(&entry(&path), 2).is_none());

        fs::write(&path, "%PDF-1.4 not really").unwrap();
        let mut changed = entry(&path);
        changed.size = 2;
        assert!(matches!(loader.load(&changed).content, Content::Nothing(_)));
    }

    #[test]
    fn nothing_for_missing_online_and_other_files() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("movie.mp4");
        fs::write(&other, b"not really").unwrap();
        let mut online = entry(&other);
        online.online_only = true;
        for file in [entry(&dir.path().join("gone.jpg")), entry(&dir.path().join("gone.txt")), entry(&other), online] {
            assert!(matches!(Loader::new().load(&file).content, Content::Nothing(_)), "{}", file.name);
        }
    }
}
