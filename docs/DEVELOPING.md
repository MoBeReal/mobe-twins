# Developing MoBe Twins

- `cargo run --release` builds and starts the app. Close it first (tray icon → **Exit**), or Windows won't let the program be replaced.
- `cargo test` runs the tests.
- `mobe-twins.exe "C:\Some\Folder"` scans that folder right away, together with the protected ones.

## How exact copies are found

1. Files are grouped by size. A file with a size of its own can't have a copy.
2. Files over 128 KB are first compared by a hash of their first and last 64 KB.
3. Whatever still looks the same is hashed in full with BLAKE3 (256 bits).

Empty files are ignored. Hard links (one file with two names) don't count as copies.
OneDrive files that are online only are left out, so nothing gets downloaded.
The window says so when anything was left out.

## How similar names are found

1. **Clean up.** The extension, capitals, accents and punctuation are ignored, and so are
   copy marks: `(1)`, `- Copy`, `- Copy (2)`, `Copy of`, `Copie de`, `- Copie`, `_DUPLICATE`.
2. **Set numbers aside.** Numbers, months (English and French), Roman numerals and a last
   single letter usually tell *different* files apart: `IMG_0001` / `IMG_0002`,
   `June` / `July`, `Part II` / `Part III`, `Annex A` / `Annex B`. They must be the same
   unless you turn off **Same numbers and dates**.
3. **Score.** The score is based on how many letters must be added, removed, replaced or
   swapped to turn one name into the other (the "optimal string alignment" distance).
   It is worked out twice, with the words as they are and in alphabetical order, so
   `Artist - Song` matches `Song - Artist`. The better score counts.
4. **Group.** Every file in a group is similar enough to every other one.

The slider sets how alike names must be (85% to start with). Changing it updates the
results without another scan.

The list below the slider says which file types are compared:

* **Same kind of file** (to start with): pictures with pictures, videos with videos, and
  likewise for music, documents (Word, text, PDF and web pages), spreadsheets (Excel and
  CSV), presentations, e-books, emails and archives. So `Beach.jpg` matches `Beach.png`, and
  `Letter.docx` matches `Letter.txt` or `Letter.pdf`, but `Beach.jpg` never matches
  `Beach.mp4`. Other types, such as program code, are only compared with the same type.
  The full list is in `KINDS` at the top of `src/names.rs`, and shows when you point at the list.
* **Same file type only**: `.jpg` with `.jpg` (and `.jpeg`), `.docx` with `.docx`.
* **Any file type**: everything with everything.

## How similar photos are found

1. **Fingerprint.** Each picture is made very small and grey and taken apart into waves of
   different widths. One bit for each of the 255 widest says whether it is stronger than
   most. Resizing a picture or saving it again hardly changes this.
2. **Score.** Unrelated pictures share about half of their bits, which counts as 0%. Waves
   too weak to say anything, as in a clear sky, aren't counted.
3. **Group.** Every picture in a group is similar enough to every other one.

This finds resized, re-saved, converted, black-and-white and lightly edited copies, and at
70% (to start with) most copies that were cropped a little. It doesn't find copies that were
turned, mirrored or cropped a lot. Photos taken right after each other can match, so
compare them before removing any. Empty pages and pictures under 48 pixels are left out.

HEIC and raw photos are read through Windows, if it has the codec for them.

Reading the photos takes most of the time, so the fingerprints are kept in
`photo-fingerprints.bin`, next to the settings in `%APPDATA%\MoBe Twins\data`. There are no
names or pictures in it, and it can be deleted at any time.

## How similar videos are found

1. **Frames.** 8 to 15 frames are taken from each video, however long it is, and each gets a
   fingerprint like a photo's. The time between two frames is a power of two (1/2, 1, 2, 4…
   seconds), so videos that differ in length still have frames at the same times.
2. **Score.** How alike the frames at the same times are, on average. If one video is shorter,
   the score is lowered by as much: a copy without its last 20% is at most 80% alike. Frames
   that can't be read, as in a download that was broken off, count as 0%.
3. **Group.** Every video in a group is similar enough to every other one.

On 17 real clips read with ffmpeg, copies that were compressed, made smaller or saved as MPEG-2
scored 57% to 100%, and unrelated videos at most 7%. The low scores were fast videos saved with
fewer frames a second, so the slider starts at 60%. It doesn't find copies that were turned,
mirrored or cropped, or most of those that start later. The sound isn't compared, so two songs
with the same still picture can match, and so can recordings by a fixed camera.

The videos are read the same way as for the previews (see below), a few at a time. The
fingerprints are kept in `video-fingerprints.bin`, next to those of the photos.

## Previews

| File | Preview |
|---|---|
| Pictures | The picture, turned the right way up, with its size in pixels |
| PDF | Its pages |
| Videos | Frames from start to end, with the length, size, frame rate, codecs and bit rate |
| Word (docx), PowerPoint (pptx), OpenDocument (odt, odp) | The text, without pictures or page layout |
| Excel (xlsx, xlsm, xlsb, xls), OpenDocument (ods) | The sheets as tables, up to 500 rows each |
| Text, CSV, code | The first 256 KB |
| Others, such as HEIC photos and older Word files | The thumbnail Explorer shows, on Windows |

Frames are taken at the same times in all videos of a group, at most 60 for the longest
one, so the same moment is on the same row. They are read with Media Foundation, which is
part of Windows. If Windows can't read a video and `ffmpeg` and `ffprobe` are installed (on
the PATH), those are used.

## Code

* `src/scan.rs` lists the files. `src/skip.rs` is the skip list and `src/app/skip_ui.rs` its window.
* `src/content.rs` finds exact copies, `src/names.rs` similar names, `src/photos.rs` similar
  photos and `src/clips.rs` similar videos. `src/look.rs` has what the last two share, such as
  remembering fingerprints.
* `src/remove.rs` moves files and emptied folders to the Recycle Bin. `src/export.rs` writes the CSV file.
* `src/app.rs` is the window, `src/app/results.rs` the list of results and
  `src/app/compare.rs` the Compare view and the keyboard shortcuts.
* `src/app/pick.rs` compares files that were dropped or chosen, without a scan. It sets the scan's
  results aside (`swap_scan`) and shows the files as one group in the Compare view.
* `src/app/progress.rs` shows how far a scan is. The time left goes by the speed of the last minute.
* `src/preview.rs` makes the previews and `src/documents.rs` reads documents for
  them. `src/video.rs` reads videos; its tests use `clip.mp4` and `turned.mp4` in
  `assets/test`. The tests of `src/clips.rs` use the other clips there, which ffmpeg drew.
* `src/context_menu.rs` is the entry in Explorer's right-click menu.
* `src/tray.rs` is the tray icon and `src/single_instance.rs` makes sure only one copy runs.
* `src/update.rs` finds, checks and installs updates, and `src/app/update_ui.rs` shows them.
* `CHANGELOG.md` says what's new. A release takes its notes from there, and so does the app.
* `src/theme.rs` and `src/widgets.rs` are the look, shared with MoBe Bookmarks.
* `assets/draw_icon.py` draws the icons: `app.ico` for the .exe and `icon16.png` to
  `icon512.png` (`pip install cairocffi`, then `python assets/draw_icon.py assets`).
  The window uses `icon256.png`, the tray uses `icon32.png`.
* `src/system.rs` opens files and folders with the system's own programs.

## Releases

1. Set the version in `Cargo.toml`, run `cargo build`, and add a section to `CHANGELOG.md`: it becomes the release notes, which the app shows too.
2. Commit and push, then push a matching tag, such as `v0.12.0`.

GitHub builds the `.exe` and publishes it. It stops if the tag doesn't match the version. The update check only works while the repository is public.
