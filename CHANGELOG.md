# Changelog

## 2.5.0

### Added

- **The Steam row names each game.** Expanding it lists every game under its library, such as `Counter-Strike 2  412 MB`, largest first, with the name taken from Steam's own app manifest. A game Steam has no manifest for shows its app ID. The clean still empties each library's whole `shadercache` folder, exactly as before.

### Changed

- The Steam row is measured in one pass instead of two. The per game list used to walk each `shadercache` folder again after the total, which on an 18,000 file test cache took 149 ms instead of 72 ms.

### Fixed

- **Stop during the first moment of a clean now works.** A stop sent before the clean had started on its worker was wiped when it did start, so the clean ran to the end. Each clean now has a number that Stop carries, so a stop reaches the run it was meant for, even before that run starts, and a stop that lands just after a clean ends no longer stops the next one.
- The restart and cancel restart buttons turn the shutdown privilege back off after asking Windows, instead of leaving it on for the rest of the session.
- Keyboard focus no longer drops to the page after **Stop** or after **Open** says **Not found**. It stays on the result or on that button.
- A second damaged `state.json` is kept as `state.json.bad2` instead of replacing the first, and a record that fails to save no longer leaves a temporary file behind.
- On FAT and exFAT drives, a read only file that cannot be deleted keeps its read only flag.
- Cloud placeholders, deduplicated files and other reparse points that hold data are no longer treated as links. They are sized, entered and freed like the files and folders they are, still deleted without being followed. Only symlinks, junctions, mount points and other name surrogates count as links.
- A cloud or archived file whose data is not on this PC no longer counts toward the size or the space freed.
- A file on a volume Windows cannot name with a drive letter, such as some RAM disks, is counted as left behind instead of as already gone. Caches on such volumes are still skipped, since every safety check works on drive letter paths.
- **Options no longer runs off the top of the window at high Windows zoom.** In a short window the panel now stops below the top edge and scrolls inside.
- Escape closes the Options panel and puts focus back on Options.
- After **Restart now**, focus moves to **Cancel restart** and a screen reader hears that the countdown started. Cancelling says so and puts focus on the main button instead of the page.
- When a stopped clean finishes, focus moves from the result to **Scan again**.
- A folder button that says **Not found** is now also named that way for a screen reader.
- A file deleted into the Recycle Bin while the bin was being emptied no longer shows as a failure. Items left in the bin count as failed only when Windows reports that the empty did not work.
## 2.4.0

### Added

- **NVIDIA App web cache.** The Cache and Code Cache folders of the NVIDIA App and its overlay, 14 MB on the test PC. The rest of their browser profile, where the sign in lives, is not touched, and neither are DLSS overrides or the NVIDIA App's own data.
- **Steam library artwork and web responses.** The Steam client row now also clears `appcache\librarycache` and `appcache\httpcache`, which Steam downloads again. That was 331 MB on the test PC. `appinfo.vdf` and `stats` beside them stay.
- **Steam logs and crash dumps**, off by default like the other diagnostic rows. 210 MB on the test PC.

### Fixed

- **The Temp row no longer counts or clears NVIDIA's cache.** Older drivers keep NV_Cache under `Temp\NVIDIA Corporation`, so those bytes showed in both the NVIDIA row and the Temp row and the total was too high. The Temp row also cleared them when NVIDIA was unticked. They now belong to the NVIDIA row only.
- **A damaged `state.json` is kept as `state.json.bad`** instead of being replaced without a word, since it holds the total freed and the files waiting for a restart. The window and a scheduled command line run now take turns writing it, so one can no longer overwrite the other.
- **Files with very long paths can be queued for a restart.** A locked file deeper than 260 characters was deleted fine when free but reported as failed when it needed the restart queue.
- **Stopping a clean, or a Recycle Bin that did not empty, is reported honestly.** Locked files found before the stop now count as left behind, and items still in the bin count as failed, so neither result looks more complete than it was.
- **A file another program is deleting at the same moment is no longer called stuck.** The clean waits up to about 90 ms for that delete to finish, but only when the file is really waiting to be deleted, so a running program's file is reported at once.
- On the result screen the drive line reads `C: 8.27 GB more free` instead of `C:8.27 GB`.
- The restart dialog opens with **Not now** focused, so pressing Enter cannot start the countdown by accident.
- A rescan still running after a clean can no longer replace the numbers of a newer scan or clean.
- Keyboard focus moves to the main button when the control you used goes away, such as **Dismiss**, **Switch to a real clean** or a ticked row that becomes disabled at the start of a clean. Before, it dropped to the page.
- **Open** on a folder that no longer exists now says **Not found** instead of doing nothing.
- A second **Copy report** click inside two seconds no longer has its "Copied" label cut short.
- Checkbox and switch borders now meet the 3:1 contrast minimum, and rows for caches that were not found are dimmed by colour so their text stays readable. Notices no longer run past the window edge at high zoom, and each one has a name for screen readers.

- **A folder swapped for a link above a cache can no longer steer a clean somewhere else.** The allow list read only the folder names in a path and checked only the last folder for a link. Because every profile on the PC is cleaned, another user could turn a folder such as `EA Desktop` into a junction and the clean would empty a `Cache` folder wherever it pointed. Each cache is now followed to its real place and that place must pass the allow list too. A cache moved on purpose, such as a Steam library linked to another drive, still ends in the same folder names and is still cleaned. Two paths that lead to the same folder are now counted once. A folder whose parent is swapped for a junction between the scan and the clean is skipped, because its real place is no longer the one that was checked.
- **Every delete now proves where the file is before it goes.** A subfolder swapped for a link while a clean was running could send deletes outside the cache, because each file was deleted by its path after the walk had looked at it. Each file is now opened without following links, checked to lie inside the cache through that same handle, and deleted through it. A file that turns out to be elsewhere is left alone and counted as failed. A locked file is only queued for the next restart after the same check, under its real path. Clearing 50,000 files takes about 2.1 s instead of 1.9 s for this.
- **Links inside a cache follow the same rules as files.** The thumbnail clean removed any link in the Explorer folder, and the Temp clean removed links only minutes old despite the one day rule. A link is now removed only if its name and age pass, it is counted, and a link that cannot be removed is reported instead of ignored.

## 2.3.1

### Changed

- Starting a clean scrolls the list back to the top, so the running total, the progress bar and the file feed are on screen for the whole run even if the list was scrolled down.
- After a clean, the restart notice folds to one line with its **Restart now** button beside it, and the explanation opens on a click. The freed total now starts about 100 px higher in the window.
- During a clean, a row that has finished keeps its check mark and size, and its blue bar fades out instead of repeating the same fact.

### Fixed

- **A file that another program deletes mid-clean is no longer reported as stuck.** Temp and launcher folders change while a clean runs, and a file that vanished between being found and being deleted used to count as a failure. With the restart queue on, its missing path was also queued for the next boot. Such a file is now counted as neither freed nor stuck. When the cleaner and another program delete the same file at the same moment, Windows answers the loser with access denied for an instant, so that one case is looked at a second time before a file is called stuck. In a test that removes the files under the cleaner, 392 of 400 were reported as failed before and none are now, and 3,000 repeats of that test under load had no failures.

## 2.3.0

### Changed

- **A big clean no longer piles up in memory.** The walker that finds files is far faster than the threads that delete them, and it used to queue every path it found. Clearing 200,000 files peaked at 43 MB. The queue now holds at most 1,024 paths, and the same run peaks at 8.2 MB with no change in speed (about 19,500 files a second either way).
- Notes that are only good to know, such as running apps or a pending restart, fold down to one line, so the list of caches stays on screen. Anything that needs attention stays in full.
- The window redraws only what changed and keeps keyboard focus on the same control, and progress is drawn once per frame.
- The timer behind the elapsed time and the restart countdown now runs only while one of them is showing, so an idle window does no work.
- Links in the footer and in Options have icons, and so do the drive lines. A drive with under a tenth of its space free is tinted amber.

### Added

- **Every drive with a cache is shown, not just C:.** A Steam library on D: or a World of Warcraft install on E: puts its caches on that drive, so the header now lists free space for each drive that holds one, system drive first. After a real clean the result says how much each drive gained, for example `D: 3.54 GB more free, now 1.42 TB`. It appears once the rescan reads the drives, and only for a drive that really gained space. A drive whose Recycle Bin holds items is listed too, since emptying the bin gives space back there.
- F5 and Ctrl+R scan again. Before, they reloaded the page and wiped the result on screen. They do nothing while a dialog is open.

### Fixed

- **Screen readers no longer read the clean out loud as it runs.** The big number was a live region, and it changes many times a second while cleaning. A screen reader now hears one sentence when a scan finishes and one when a clean finishes, such as "Clean finished. 11.81 GB freed." The restart countdown is a timer, so it is not read out every second either. Errors still interrupt.

### Checked

- No leaks. 400 scans in a row held steady at about 3.5 MB and 250 handles. Filling and clearing a folder 30 times held at about 1.6 MB and 161 handles. 60 clean and scan cycles in the window left the DOM at the same 580 nodes.
- The real app at idle is the 3.2 MB exe plus six WebView2 processes, about 190 MB of committed memory in all and under 1% of one core.

### Project

- `main.ts` is split into state, dom, render, actions and one file per view. `providers.rs` is split into gpu, launchers and housekeeping modules.
- Three ignored benchmark tests, `bench_clear`, `bench_scan` and `bench_repeat`, print time, peak memory and handle counts. Set `SHADERSWEEP_BENCH=1` and run them with `cargo test --release bench_ -- --ignored --nocapture`. Without the variable they do nothing, so CI skips the work.

## 2.2.0

### Changed

- **Cleaning is about three times faster.** Files are now deleted by up to eight threads at once instead of one, and deleting starts while the folder is still being read. A delete spends most of its time waiting on the file system and on antivirus, so this scales. Measured through the app's own code on a 16 thread PC, clearing 10,000 files of 8 KB took 1.35 seconds with one thread and 0.46 with eight, the same on repeat runs. A plain delete loop gained little past eight threads, so eight is the cap. Progress, Cancel and the freed-space count behave exactly as before, and the total is still the sum of files actually deleted.
- A preview now ends with a **Switch to a real clean** button, so there is no trip into Options to turn Preview only off.

### Added

- **Select Recommended or None** above the list, to get back to the default ticks or clear them all in one click. Recommended never ticks a row for an app that is running.
- **A confirmation before anything irreversible.** If the Recycle Bin or Event Viewer logs are ticked, a real clean first names them and says they cannot be brought back. The safe button has focus, so pressing Enter does nothing risky.
- Intel's shader cache is also looked for under `AppData\Local\Intel\ShaderCache`, which some driver builds use, as well as the long standing `LocalLow` folder.

### Project

- New tests for a large nested folder cleared by many threads and counted exactly, and a cancel test that holds up under threads.

## 2.1.1

### Fixed

- Clicking a row near the bottom of the list, such as Discord, could scroll the whole window out of view and leave it looking blank. The invisible checkbox behind each row was not anchored to its row, so focusing it made the browser scroll the entire page to reach it. It now sits inside its own row, and a guard puts the page straight back if anything ever scrolls it. Checked by focusing every row in a long list and confirming the page never moves.

## 2.1.0

### Added

- **Live progress.** While it cleans, the window shows the space freed counting up, a progress bar with a percentage, files removed, elapsed time, a streaming feed of the file being deleted, and a live total on each row. The scan shows which cache it is checking.
- **Cancel.** Stops a clean between files. What is already gone stays gone, and a stopped run is never recorded as a finished clean.
- **Game launcher caches.** Discord (including PTB and Canary), Epic Games Launcher, Battle.net, the Steam client web cache, the EA app, Ubisoft Connect, GOG Galaxy and the World of Warcraft `Cache` folder. Each is matched by the tail of its path, so logins, settings, `WTF`, `Interface` and the games themselves are never in scope.
- **Running app detection.** A row for a program that is open right now starts unticked, says which app to close, and is skipped by default in headless mode. Launcher files are never queued for a restart.
- **Windows housekeeping**, with the risky rows off by default: temporary files (only files a day old), the thumbnail cache, Delivery Optimization files, Windows Update downloads, Prefetch, error reports and crash dumps, GPU crash dumps, the Recycle Bin and the Event Viewer logs. The Security log is never cleared.
- **Restart now.** Asks you to save your work, then starts a 60 second countdown you can cancel. It uses the Windows restart API with force turned off, so an app with unsaved changes makes Windows stop and ask. It deliberately avoids `shutdown /r /t`, which Microsoft documents as implying `/f`.
- **Restart verification.** The files queued for deletion are remembered, and on the next launch the app tells you how many Windows removed and how many were still there.
- **Install from a terminal.** A PowerShell installer that checks the SHA-256 hash and needs no administrator rights, a Scoop manifest, and a Chocolatey package. The release workflow keeps the manifests pointing at the newest release.
- Links to Kkthnx's GitHub and website in the app and the README, opened from a fixed list in the backend.
- `--include` for headless mode, to add rows that start off.

### Changed

- Rows are grouped into shader caches, launchers and housekeeping. Rows with nothing to clear in the last two are hidden.
- The size shown for a row is only what a clean can really remove, so skipped recent files are not promised.
- The driver update notice now says that drivers ignore shaders built for an older version, so cleaning mainly reclaims space and helps when something is wrong.

### Safety

- Allow list rules are now the tail of a path, so a bare `Cache` folder is never trusted on its own.
- The Explorer folder is only ever cleared through a filter that names the thumbnail database files.
- Tests for the allow list now name the folders beside each cache that must never match.

### Project

- Rust backend with 99 tests, including complete scan and clean runs against a made up machine.

## 2.0.0

ShaderSweep, a small Windows app that replaces clicking through the script. The PowerShell script stays in `NvidiaShaderCleanup/` for automation and is unchanged.

### Added

- A single window that scans first and shows every cache with its size and exact folders before anything is deleted.
- AMD, Intel, Windows DirectX and Steam caches alongside NVIDIA, plus an opt-in row for driver installer leftovers in `C:\AMD` and `C:\NVIDIA\DisplayDriver`.
- Driver awareness. It records each GPU's driver version at the last clean and tells you when it changes, with honest wording about when cleaning is actually worth it and a note about NVIDIA's Auto Shader Compilation.
- Names the program holding any file it could not remove, using the Windows Restart Manager.
- Notices when files from an earlier clean are still waiting for a restart, and never queues the same file twice.
- Free disk space for the system drive, a plain explanation under every cache row, and a **Copy report** button.
- **Preview only** mode that measures and deletes nothing.
- Every user profile on the machine is covered, not just the current one, along with the system and service profiles.
- Headless mode (`--clean`, `--preview`, `--only`, `--installers`, `--no-restart-queue`) with exit codes, for chaining after a driver install.
- The result of each real clean is saved to `last-run.txt`, and the app shows how much it has freed in total.
- An **Open** button beside each folder, which only opens folders the app itself manages.
- A tip that NVIDIA caps its cache at 16 GB by default and where to change it.

### Changed

- It no longer stops any NVIDIA service or process. Testing showed stopping them made no difference to which files stayed locked, and the restart queue covers the rest, so the riskiest part of the script is gone.
- Freed space is counted per file actually deleted.

### Safety

- The interface only sends a row name. The backend rebuilds every path and checks it against a fixed allow list, refusing drive roots, `..` paths and junctions.
- Links inside a cache are removed without being followed, covered by a test.

### Project

- Rust backend with 54 tests, including full scan and clean runs against a made up machine, formatted with rustfmt and clean under clippy with warnings denied.
- CI builds and tests the app on every push, and a tagged release publishes the exe, a zip and a SHA-256 hash.

## 1.2.0

### Fixed

- Services are now stopped **before** the background processes. `nvcontainer.exe` is the host process for the NvContainer services, so killing it first made the service control manager restart the service immediately and re-lock the caches the tool was about to clear. `nvcontainer` has been removed from the process kill list for the same reason.
- Services that were running at the start are restarted even if they went down some other way, for example because their host process died.

### Added

- A handful of `.nvph` files are held open by the kernel mode display driver itself. No process or service can release them, so re-running the tool could never clear them. They are now queued for deletion on the next reboot with `MoveFileEx` and `MOVEFILE_DELAY_UNTIL_REBOOT`, the same mechanism Windows installers use. This is why NVIDIA's own instructions tell you to reboot.
- `-SkipRebootSchedule` leaves those files alone instead of queueing them.
- A folder whose only leftovers were queued no longer counts as a failure, so the tool stops telling you to close games that are not running.

## 1.1.0

### Added

- Cache folders are now discovered by name under the known NVIDIA roots instead of being hard coded, so new driver layouts such as `PerDriverVersion` are found without a code change.
- `%APPDATA%\NVIDIA\ComputeCache`, `OptixCache`, the `SysWOW64` system profile, and the `ServiceProfiles` accounts are now covered. These were being missed.
- `%__GL_SHADER_DISK_CACHE_PATH%\GLCache` is cleared when that NVIDIA variable has been used to move the OpenGL cache.
- `-AllUsers` clears every local user profile, not just the current one.
- `-IncludeD3DSCache` (on by default) to control whether the Windows DirectX cache is cleared.
- `-SkipServices` to run without touching any Windows service.
- `-LogPath` writes a full transcript of the run.
- `-WhatIf` and `-Confirm` support.
- Exit codes: `0` cleared, `1` partly cleared, `2` fatal error or declined elevation.
- A GitHub Actions workflow that runs PSScriptAnalyzer on every push.

### Fixed

- Stopped services are now restarted from a `finally` block, so a failure part way through can no longer leave the machine with the display service stopped.
- Services that were stopped as dependencies are recorded and started again in reverse order. Previously only the one named service came back.
- `NvContainerLocalSystem` and `NvContainerNetworkService` are handled, not just `NVDisplay.ContainerLocalSystem`.
- Space freed is measured as the size before minus the size after, so files that stayed locked are no longer counted as freed.
- The launcher passes its arguments through to the script, quotes paths that contain spaces, and returns the script's exit code.
- Elevation waits for the elevated run and returns its exit code instead of exiting immediately.

## 1.0.0

- First release.
