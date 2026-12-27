# FoldTrace

**See what filled your drive, and when.**

Your drive was fine yesterday. Today it is full. FoldTrace reads the change history Windows already keeps on each NTFS drive. It shows where the space went in the last hour, the last day, a specific day, a week, or any custom period.

![FoldTrace screenshot](docs/screenshot.png)

## Why FoldTrace is light

FoldTrace does not walk your disk. It does not run a background service. It does not build its own file index and it does not upload anything.

- **No full disk scan.** It reads the NTFS Change Journal (USN journal), a compact log Windows already writes when files change.
- **On demand.** Nothing runs until you open the app. It scans the selected drive once at startup, then again when you change the drive or the period. When you close it, nothing is left running.
- **One pass per scan.** Each journal record is read once in a 1 MB buffer. Records are grouped by file ID in memory, then the app asks Windows for the current size of each file that still exists.
- **No cache or database.** Results live in memory only. There are no temporary index files to grow over time.

## Features

- Works on each local NTFS partition separately. Pick the drive from the drive cards.
- Shows free space, used space, and usage for every local NTFS drive.
- The app scans the selected drive as soon as it opens. You do not need to press anything to see the first answer.
- Four summary cards answer the main question: size of **new files**, files that **grew**, **other changes**, and number of **deleted files**.
- **Where the space went** view (default): folders sorted by the size of new files. Each row shows the folder path, new-file size, number of new files, total changed size, and a bar. Click a folder to open it in File Explorer.
- **Files** view: every changed file, new files first, then files that grew, then the rest. Each row shows the file name, full path, change type, last change time (relative and absolute), size, and its share of the total. The **Open** button jumps to the file in File Explorer.
- **Deleted** view: paths of files that were deleted in the period.
- Presets: **Last hour**, **Last 6 hours**, **Last 24 hours**, **Last 7 days**, **Last 30 days**.
- Custom period with local date and time: scan a specific day, a weekend, a work week, or any exact range. Quick buttons: **Today**, **Yesterday**, **This week**, **Last week**.
- Change types: Created, Grew, Rewritten, Shrank, Moved, Linked, Changed.
- Shows how far back the drive's journal goes and warns when your period starts before the oldest record.
- Counts protected files that Windows would not open, and shows the scan time and the number of journal records read.

## How it works

1. You choose an NTFS drive and a period.
2. FoldTrace opens the volume as an administrator and queries its USN journal.
3. It reads the journal from the oldest valid record to the newest, keeping only records with size-related reasons and timestamps inside your period.
4. Records are grouped by NTFS file ID. For each file that still exists, FoldTrace opens it by file ID, reads its current size, and gets its current path.
5. Files are grouped by folder and by change type. Folders are sorted by new-file size, and the app shows the totals in the summary cards and the folder view.
6. For deleted files, FoldTrace keeps the file name from the journal and looks up the parent folder path. The Deleted view lists these paths.

Windows Search index, MFT scanners, and tools like WizTree are good at finding what is big **now**. They do not tell you what changed **when**. The USN journal is the part of NTFS built for that question, and Windows already maintains it.

## Requirements

- Windows 10 or Windows 11, 64-bit.
- A local **NTFS** drive. FAT32, exFAT, ReFS, and network drives do not use the NTFS USN journal and are not listed.
- Administrator rights. Windows requires an elevated process to open a volume and read its journal. FoldTrace asks for elevation through the normal UAC prompt. If you decline, the app still opens in limited mode and explains the problem.
- The journal must be active on the drive. Windows usually enables it automatically. If a drive has no journal, the app shows a clear message.

## Download

Get the latest Windows build from the [Releases page](https://github.com/DetectiveLon/FoldTrace/releases/latest).

1. Download `FoldTrace-windows-x64.zip`.
2. Extract it anywhere.
3. Run `FoldTrace.exe` and accept the UAC prompt.

The release build is one self-contained executable. It needs no installer and no runtime.

## Build from source

You need a stable Rust toolchain for Windows. On Windows, the default MSVC toolchain or the GNU toolchain both work for this project.

```powershell
git clone https://github.com/DetectiveLon/FoldTrace.git
cd FoldTrace
cargo build --release --locked
```

The executable is written to `target\release\FoldTrace.exe`. The release profile uses size optimization, link-time optimization, and strips symbols.

## Project layout

```text
FoldTrace/
├─ .github/workflows/release.yml   Build and publish the Windows zip on a version tag
├─ docs/screenshot.png             App preview used in this README
├─ examples/scan_cli.rs            Developer diagnostic that runs the scanner without the GUI
├─ src/main.rs                     egui interface, drive cards, period controls, results list
├─ src/usn.rs                      Read-only NTFS USN journal reader and file-by-ID lookup
├─ Cargo.toml
├─ Cargo.lock
└─ LICENSE
```

## Diagnostics

To check the scanner without opening the window, run the diagnostic example from an elevated prompt:

```powershell
cargo run --release --example scan_cli -- C: D: E: --hours=24
```

It prints one line per drive with the number of files, total size, gone and locked counts, journal coverage, scan time, and the three largest files. Leave out the drive letters to scan every local NTFS drive.

## Reading the results correctly

The journal records **when** a file changed, its file ID, and **why** it changed. It does not store the file's size or the number of bytes added. FoldTrace is honest about this:

- **Sizes are current file sizes**, not the exact number of bytes added during the period. If a 2 GB file was created before your period and one byte was written to it during the period, the row shows 2 GB. The change type is **Grew** or **Rewritten**, not **Created**.
- **Created** means the journal contains a create record for that file inside the period. This is the strongest sign that the file took new space during the period. The **NEW FILES** card and the **NEW FILES** column add up the current sizes of created files.
- **Files that grew** and **other changes** show the current size of those files. The amount they grew by is not in the journal, so the app does not guess it.
- **Deleted files show no size.** If a file was deleted inside the period and no longer exists, Windows no longer has a handle to read its size from. FoldTrace shows the path from the journal record instead of guessing. NTFS internal entries under `$Extend` are left out.
- **Hard links are counted once** per file ID. Alternate data streams are folded into their base file.
- **Journal history is limited.** Windows keeps a rolling journal with a fixed maximum size. Busy drives can overwrite old records in hours or days. The app reads the oldest record still present and shows its date. If your period starts earlier, FoldTrace shows a warning and lists only changes the journal still knows about.
- **Protected or locked files may be skipped.** These are counted as **locked** in the results. Running as administrator keeps this number small.
- **Folder entries hold no file data** and are not listed.
- **Free space can change without files.** Windows updates, shadow copies, hibernation files, page files, and NTFS metadata may change free space without showing up as an ordinary file row. The journal still shows many of these changes when they are ordinary files (for example `pagefile.sys` or `hiberfil.sys`).

## Privacy

FoldTrace has no network code, no telemetry, no analytics, and no auto-update. File paths and sizes stay in the app's memory on your PC.

## License

MIT. See [LICENSE](LICENSE).
