# MoBe Twins

A Windows app that finds duplicate files in one or more folders: by exact content, by similar names, and by similar photos and videos. Files only go to the Recycle Bin, and only after you tick them and confirm.

![Three similar photos compared side by side in MoBe Twins](docs/screenshot.png)

## Download

Get the latest `MoBeTwins-…-windows-x64.exe` from [Releases](https://github.com/MoBeReal/mobe-twins/releases). There's nothing to install: put it anywhere and double-click it. Windows may warn about an unknown publisher the first time, because the program isn't digitally signed: choose **More info**, then **Run anyway**.

## How to use it

1. Drop one or more folders on the window, or click **Add folder…**, then click **Scan**.
2. Tick the files you don't need. **Compare** shows the files of a group side by side, and **Tick the extra copies** ticks all but one of each group of exact copies.
3. Click **Move to Recycle Bin…** and confirm.

**To compare a few files without a scan**, drop them on the window or click **Compare files…**. They open side by side, up to 12 at a time. Dropping other files starts a new comparison, and **Add files…** adds to it. **Reset** clears it, and **Back** returns to the results of your scan.

**Never remove from here** protects a folder, such as your main archive: its files are compared, but can't be ticked. To clear out of Downloads what the archive already has, add both folders, protect the archive, scan, and tick the extra copies.

**Skip list…** leaves out folders, file types or small files. **Save list…** writes the results to a CSV file for Excel.

## What it compares

| Method | What it finds |
|---|---|
| **Exact copies** | Files with the same content, whatever their names |
| **Similar names** | Names that look alike, ignoring marks such as `(1)`, `- Copy` and `Copy of`. Different numbers and dates count as different files, unless you turn off **Same numbers and dates** |
| **Similar photos** | Resized, re-saved, converted, black-and-white or lightly edited copies. Off to start with. It doesn't find turned, mirrored or heavily cropped copies, and photos taken right after each other can match, so compare before removing |
| **Similar videos** | Copies that were made smaller, compressed or saved in another format, and copies that lack some of their end. Off to start with. It doesn't find turned, mirrored or cropped copies, or most copies that start later. The sound isn't compared, and recordings of the same place by a fixed camera can match, so compare before removing |

Sliders set how alike names, photos and videos must be. Empty files are ignored, and so are OneDrive files that are online only, so nothing gets downloaded.

## What keeps your files safe

- At least one file stays in every group, and of the files you compare yourself.
- Files that changed since the scan are left alone.
- Nothing is ever deleted for good. Where there is no Recycle Bin, such as network drives and most USB sticks, files stay where they are.
- Folders left empty go to the Recycle Bin too. You can untick that when you confirm.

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

## Tray and Explorer

- Closing the window keeps the app in the system tray, with the results still there. Right-click the icon and choose **Exit** to quit, or untick **Stay in the tray when closed**.
- **Explorer right-click menu**, at the bottom left, adds **Find duplicates with MoBe Twins** to folders. On Windows 11 it's under **Show more options**. If you move the app, tick the box again; untick it before you delete the app.

## Updates

Once a day, the app asks GitHub for a newer version and shows a button when there is one. Nothing is installed until you click **Update now**. Untick **Check for updates daily** to turn this off.

## Your data

Settings and the fingerprints of photos and videos are in `%APPDATA%\MoBe Twins\data`. Nothing about your files is sent anywhere.

## Build

Install [Rust](https://rustup.rs), then:

```
cargo run --release
```

See [DEVELOPING.md](docs/DEVELOPING.md) for how matching works, the code and releases, and [CHANGELOG.md](CHANGELOG.md) for what's new.

## License

[MIT](LICENSE)
