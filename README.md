# MoBe Twins

A small Windows app, written in Rust, that finds duplicate files in one or more folders.
Drop folders on the window, or choose them, and it looks for duplicates in three ways:

| Method | What it finds |
|---|---|
| **Exact copies** | Files with exactly the same content, whatever their names. |
| **Similar names** | Files whose names look alike, whatever their content. |
| **Similar photos** | Pictures that look alike, whatever their names or type. Off to start with. |

A scan only reads. Files are moved to the Recycle Bin only when you tick them,
click **Move to Recycle Bin…** and confirm.

## Several folders

The folders to check are listed at the top left. The first ones are scanned right away. Add
more with **Add folder…** or by dropping them on the window, then click **Scan**. Files are
compared across all of them. When folders overlap, each file still counts only once.

Tick **Never remove from here** for a folder such as your main archive. Its files are compared
with the others and shown with a lock, but they can't be ticked or moved to the Recycle Bin,
and neither can those in its subfolders. For example, to clear out of Downloads what the
archive already has:

1. Add both folders, and tick **Never remove from here** for the archive.
2. Scan, and choose **Tick the extra copies**. When a protected folder has a copy, all the
   other copies are ticked, whichever file you chose to keep.

Groups with files in protected folders only are hidden, because nothing can be done with
them. Untick **Hide … groups that can't be changed** above the list to see them.

Protected folders stay on the list, also after **Clear results** and after a restart, until you
take them off with **×**. If one isn't there, such as a disk that isn't plugged in, the scan
stops and says so.

## Skip list

Click **Skip list…** on the left to choose what every scan leaves out:

* **Folders**, with everything in them. Add them with **Add folder…** or drop them on the
  skip list's window.
* **File types**, such as `tmp, log, iso`. Types that are the same count as one, so `jpg` also
  skips `.jpeg`.
* **Small files**, under 10 KB, 100 KB, 1 MB, 10 MB or 100 MB.

The skip list is kept after a restart and also counts in **Never remove from here** folders. A
folder that you put on the list of folders to check yourself is always scanned, even if it's also on the
skip list. The line above the results says how much was skipped, and whether the list changed
since the scan. Skipped files are never touched, and a folder that still has some in it
doesn't count as empty.

## Build and run (Windows)

```
cargo run --release
```

The program is written to `target\release\mobe-twins.exe`.
`mobe-twins.exe "C:\Some\Folder"` opens the window and scans that folder right away,
together with the protected folders on the list.

Close the app before you build it again (tray icon → **Exit**), or Windows won't let the
program be replaced.

## In the system tray

Closing the window keeps the app running in the system tray, with the results still there.
A scan or a move to the Recycle Bin that is under way carries on. Click the tray icon to
bring the window back, or right-click it for **Launch UI** and **Exit**. To make closing the
window quit the app, untick **Stay in the tray when closed** at the bottom left.

Only one copy of the app runs. Starting it again brings back the window of the first one,
and scans the folder if one was given. The results are gone once you choose **Exit**; the
settings are kept.

## Keyboard

| Key | In the list | In the Compare view |
|---|---|---|
| ↑ ↓ | Select the file above or below | Previous or next group |
| ← → | | Select the file on the left or right |
| Page Up, Page Down | | Scroll the selected file's preview (or all of them) |
| Space | Tick or untick the selected file | Tick or untick the selected file |
| Enter | Open the selected file | Open the selected file |
| C | Compare the selected file's group | |
| Esc | | Back to the list |

## Updates

Once a day, the app asks GitHub whether there is a newer version. If there is, a button at the
top left says so. It opens a window with what's new, and **Update now** there downloads the new
.exe, checks it against the SHA-256 that GitHub lists, puts it in place of the old one and
restarts the app. The results are cleared, and the settings are kept. If anything goes wrong, the
old version stays. The .exe keeps the name it had, also if that name has an old version number in it.

Nothing is installed until you click **Update now**, and only the app's name and version are sent.
Untick **Check for updates daily** at the bottom left to turn this off, or click **Check now** to
look right away. This works while the repository is public.

## In Windows Explorer

Tick **Explorer right-click menu** at the bottom left. Then right-click a folder, or the
empty space inside one, and choose **Find duplicates with MoBe Twins** to scan it,
together with the protected folders on the list. It takes the place of the other folders. On
Windows 11 it's under **Show more options**. If the app is already running, its window
comes back and the new scan replaces the results it was showing.

The menu starts the .exe that was running when you ticked the box. If you move the .exe,
tick the box again. Untick it before you delete the app, to remove the menu entry.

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

## The results

* Click a file to tick or untick it. **Open** on its row opens it (so does a double-click),
  and the folder button shows it in Explorer. Right-click for **Compare this group**,
  **Copy path** and **Keep this one, tick the others**.
* **Tick the extra copies** (Exact copies only) keeps the newest file, the oldest file or
  the one with the shortest path in every group shown, and ticks the rest.
* When you remove files, folders that this leaves empty go to the Recycle Bin too, and so
  do the folders around them if nothing else is in those. Untick **Also move folders that
  are left empty** in the confirmation to keep them.
* **Clear results** (on the left) empties the list and goes back to the start, without
  changing anything on the disk.
* **Compare** (on each group, or **C**) shows the files of a group side by side, with a
  preview of each. Labels point out the newest file, the largest one, the one with the most
  pixels, and files with the same content. The top line shows how alike the files are,
  and in larger groups of photos each one shows how much it looks like photo A. You can tick, open or show each file from there.
  The previews can be scrolled:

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

  **Scroll together** makes the previews of a group scroll as one. If two versions are out of
  step, untick it, line them up and tick it again.

* **Save list…** writes everything to a CSV file for Excel.

Safeguards when removing files:

* At least one file must stay in every group.
* Files in a **Never remove from here** folder can't be ticked, and are checked once more just
  before anything is moved.
* A file that changed since the scan is left alone, and so is one whose other copy is gone.
* A folder counts as empty only if nothing is left in it, hidden files included
  (`Thumbs.db` aside). The scanned folders always stay. So do folders that were already
  empty and folders with a `desktop.ini`, which Windows uses for special folders such as
  Pictures.
* Where there is no Recycle Bin (network drives, most USB sticks) files stay where they
  are. They are never deleted for good.

## Code

* `src/scan.rs` lists the files. `src/skip.rs` is the skip list and `src/app/skip_ui.rs` its window.
* `src/content.rs` finds exact copies and `src/names.rs` finds similar names,
  and `src/photos.rs` finds similar photos.
* `src/remove.rs` moves files and emptied folders to the Recycle Bin. `src/export.rs` writes the CSV file.
* `src/app.rs` is the window, `src/app/results.rs` the list of results and
  `src/app/compare.rs` the Compare view and the keyboard shortcuts.
* `src/preview.rs` makes the previews and `src/documents.rs` reads documents for
  them. `src/video.rs` reads videos; its tests use the two clips in `assets/test`.
* `src/context_menu.rs` is the entry in Explorer's right-click menu.
* `src/tray.rs` is the tray icon and `src/single_instance.rs` makes sure only one copy runs.
* `src/update.rs` finds, checks and installs updates, and `src/app/update_ui.rs` shows them.
* `CHANGELOG.md` says what's new. A release takes its notes from there, and so does the app.
* `src/theme.rs` and `src/widgets.rs` are the look, shared with MoBe Bookmarks.
* `assets/draw_icon.py` draws the icons: `app.ico` for the .exe and `icon16.png` to
  `icon512.png` (`pip install cairocffi`, then `python assets/draw_icon.py assets`).
  The window uses `icon256.png`, the tray uses `icon32.png`.

`cargo test` runs the tests. `.github/workflows/build.yml` builds and tests the app on
Windows for every push, and publishes a release when a tag such as `v0.11.0` is pushed.
The tag must match the version in `Cargo.toml`, and `CHANGELOG.md` needs a section for it.

## License

MIT, see [LICENSE](LICENSE).
