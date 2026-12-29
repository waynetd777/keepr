# Development

Tauri 2, with a React and TypeScript frontend (Vite) and a Rust backend. The backup engine, `src-tauri/engine/` (the `keepr-engine` crate), does the chunking, packs, encryption, snapshots, restore, checks and pruning, with no knowledge of the app. The app, `src-tauri/src/`, holds the plans and destinations, the job queue and scheduler, places (folders, SMB shares, cloud folders, S3), the Keychain and the menu bar, and their Windows versions (see [Windows](#windows)). The frontend is everything you see.

## Commands

| Command | What it does |
|---|---|
| `make dev` | Run the app with the frontend hot-reloading; Rust changes need it run again (`--no-watch`), since each relaunch asks for the Keychain password |
| `make check` | The engine's and the app's Rust tests, the TypeScript check and tests, the tools' Python tests (`tools/*_test.py`), then `make lint` |
| `make lint` | rustfmt, Clippy (warnings are errors), Prettier, ESLint, ruff and SwiftLint, and a licence header on every source file; checks only |
| `make fmt` | Reformat the Rust and TypeScript, and add the licence header where it's missing |
| `make app` | Bump the version (1.0.0 → 1.0.1) once the current one has a release, and build the .app, signed with the identity in `signing.local` if there is one (not notarised) |
| `make install-app` | Build it and replace the copy in /Applications |
| `make dmg` | Pack the built app into `Keepr.dmg` for a release, and write the update files beside it |
| `make release NOTES="…"` | Publish a release: bump, build, notarise, DMG, commit, push, GitHub release, install (`tools/release.py`) |
| `make screenshots` | Retake the screenshots in `docs/images/` |
| `make icons` | Redraw the icon artwork and regenerate the icon set |
| `make sign-check` | Show how the installed app is signed |

- Quit the installed Keepr before `make dev`: two Keeprs share `~/Library/Application Support/Keepr` and would both run the schedule.
- On macOS 27, release builds link with Rust's lld against the macOS 26 SDK, because macOS 27's linker sometimes breaks proc-macro builds ("can't find crate"). The Makefile explains.
- Tests never take APFS snapshots of the Mac.

A release build moves to the next patch version once the current one has been released, that is, once `v<version>` is tagged on GitHub (`tools/bump_version.py`, which keeps `tauri.conf.json`, `package.json`, `Cargo.toml` and the lock files in step), so local builds between releases share a version. Every build gets its own build number, stamped on the app and the binary; Settings shows both. For a minor or major step, give the version: `make app VERSION=1.1.0`. Commit the bump with the release.

To publish one: `make release NOTES="What's new"` (`tools/release.py`). It refuses to start without notes, with uncommitted changes, or unless `tools/notarize.py check` finds the Developer ID certificate and the notarytool profile ([Signing and permissions](#signing-and-permissions)), then bumps and builds the app, has Apple notarise it and staples the ticket (`tools/notarize.py app`, before the updater packs it), makes the DMG and update files (the notes go in the update offer), signs, notarises and staples the DMG (`tools/notarize.py dmg`), commits the bump as `Keepr <version>`, pushes, creates the GitHub release with `Keepr.dmg`, `Keepr.app.tar.gz` and `latest.json` (the notes, then an Installing section, with getting past SmartScreen on Windows: `FIRST_RUN`), and installs the app, opening it again if it was running. `INSTALL=0` skips the install, `VERSION=1.1.0` sets the version, and `DRY_RUN=1` prints the steps without doing them. After a failure, run it again: the unreleased version is kept. The README's download link points at the latest release's `Keepr.dmg`, so keep that name. `tools/dmg/make_dmg.py` draws the window's background from `tools/dmg/background.html` (rendered by WebKit) and has Finder lay out the icons, so the first run asks to let the terminal control Finder. macOS 27's Finder shows a disk image's dot-named items (`.background`, `.fseventsd`) and moves the icons down to make room for them, so the script flags them invisible and its layout puts them outside the window. Before uploading a DMG, open it and check the window: only the app, the arrow and Applications, level with each other.

## Updates

The app checks `releases/latest/download/latest.json` on GitHub 20 seconds after it starts and then once a day, and Keepr › **Check for Updates…** checks at once (`src-tauri/src/updates.rs`; release builds only). `make dmg` runs `tools/update_files.py`, which packs the app as `Keepr.app.tar.gz`, signs it, and writes `latest.json` with the version, the signature and the download link; `--notes "…"` adds what's new, shown in the app's offer. The release needs both files beside the DMG.

The package is signed with the private key in `~/.tauri/waynetd777-updater.key` (no password; `TAURI_SIGNING_PRIVATE_KEY_PATH` for another), and the app installs only what matches the public key in `tauri.conf.json` (`plugins.updater`). Keep a copy of the key somewhere safe: without it, no installed Keepr will accept another update, and everyone would have to download the next one by hand. Ordinary builds don't need it.

Installing waits while a job is running or queued, then holds the job queue until the restart, so a restart never cuts a backup short. The restart skips the normal quit, so the install does what Quit does (`quitting` in `lib.rs`) first; anything added to quitting goes there.

## Windows

Keepr builds and runs on Windows 10 and 11 (64-bit) too. The Makefile's targets are macOS's; on Windows use npm, Cargo and the Tauri CLI directly.

You need Rust with the MSVC toolchain (rustup), Node, Python 3, and Visual Studio Build Tools with the "Desktop development with C++" workload. WebView2 ships with Windows 10 and 11.

```powershell
git clone https://github.com/waynetd777/keepr
cd keepr
npm ci
npx tauri dev                        # hot reload
npx tauri build --debug --no-bundle  # a debug build, src-tauri\target\debug\Keepr.exe
npx tauri build                      # the installer, in src-tauri\target\release\bundle\nsis
cd src-tauri; cargo test --workspace # the engine's and the app's tests
```

- The installer is NSIS, installed per user with no administrator (`src-tauri/tauri.windows.conf.json`, with `src-tauri/windows/hooks.nsh`, which takes Open at Login's Run entry away on uninstall and, with Delete the application data ticked, `%APPDATA%\Keepr` and the updater's leftovers in Temp). Updates install in passive mode, with a progress window; Windows' installer closes the app as it starts, so the install does what quitting does first (`updates.rs`).
- CI runs Clippy and the tests on `windows-latest` for every push to main that touches the code (`.github/workflows/windows-tests.yml`), so code that only builds on macOS is caught on the push that adds it. Every macOS-only call needs a `cfg` and a Windows version or stand-in, or the Windows build breaks.
- CodeQL code scanning (`.github/workflows/codeql.yml`) checks the Rust, TypeScript, Python and workflows on every push to main, on pull requests and weekly; its alerts are under the repository's Security tab. GitHub's default CodeQL setup can't scan Rust, so it's off and this workflow replaces it.
- Text is checked out with LF on Windows too (`.gitattributes`): the help is built into the app, and a CRLF checkout would put a carriage return in every line of it.
- A release made on the Mac (`make release`) starts `.github/workflows/windows-release.yml`, which builds the tag on `windows-latest` and runs `tools/update_windows.py`: the installer is uploaded as `Keepr_x64-setup.exe` (the README and website link to `releases/latest/download/` of that name), signed with the updater key from the repository secrets `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`, and `windows-x86_64` is added to the release's `latest.json`. `windows-cache.yml` builds main after each push so a release starts with its crates compiled. A Windows update reaches a release some minutes after the Mac's; until then Check for Updates… on Windows says there's no update for this system yet.
- Windows' code lives in `*_win.rs` modules beside the macOS ones, under the same module names (`lib.rs`): `keychain_win.rs` (Credential Manager, one generic credential per secret, `Keepr/<account>`), `smb_win.rs` (WNetAddConnection2 with no drive letter, NetShareEnum, DNS-SD browsing), `places_win.rs` (drives, free space, the sync roots Windows registers), `system_win.rs` (battery, metered connection), `login_win.rs` (the Run key, and Settings › Apps › Startup's switch). `still_win.rs` and `fsevents_win.rs` are the still copy and the change record, asked of Keepr Helper (`helper_win.rs` talks to it and installs it, `helper_service_win.rs` is the service: a copy of Keepr.exe in Program Files run by SYSTEM as `--helper-service`, answering on `\\.\pipe\keepr-helper` the users it was installed for; shadow copies through WMI's Win32_ShadowCopy, deleted when the connection asking closes; the change journal through FSCTL_READ_USN_JOURNAL). Its tests against the installed helper are ignored by default: `cargo test --lib through_the_helper -- --ignored`, as an administrator. `process.rs` runs other programs without a console window, and the plan's commands in PowerShell.
- Paths keep macOS's form inside the app, in snapshots and in plans, with `/` the system drive's root (`/Users/alex` is `C:\Users\alex`, another drive is `D:/…`, a share `//server/share`), converted at the file system only (`src-tauri/engine/src/paths.rs`), and shown in Windows' form by `shown` in `src/platform.ts`. So a Mac's backup reads the same on a PC. The words and keys that differ (Finder or File Explorer, Keychain or Credential Manager, ⌘ or Ctrl) are in `src/platform.ts` too.
- There's no menu bar on Windows: Help and Check for Updates… are in the notification-area panel, Check for Updates… and About in Settings too, and the window takes the keys a menu would have given it.
- On Windows a second launch brings the running copy forward, in release builds only and not with `KEEPR_DATA` set, so a debug build runs beside the installed copy. It's settled first thing in `run` (`single_instance_win.rs`), not by tauri-plugin-single-instance alone: the plugin takes its mutex inside the builder and makes its hidden hand-over window only afterwards, so a copy started in that gap found the mutex taken and no window and ran on as a full instance over the same data. The guard owns a second named mutex (`<identifier>-launch`) from the start; a copy that can't take it waits for the first copy's plugin window, hands its arguments over through it (in the plugin's own NUL-separated format, kind 1543 in 2.5.4: check it when the plugin is updated) so the plugin's callback brings the window forward, and exits, retrying while the first copy is still in the builder, and after a minute without an answer says so and exits rather than run on. `python tools/single_instance_burst.py --exe src-tauri/target/release/Keepr.exe` launches a build eight times in a burst and checks one copy is left.
- The main window has no native title bar on Windows either (`decorations: false` in `src-tauri/tauri.windows.conf.json`, which repeats the whole `windows` list, as a platform file replaces a list rather than merging it). `src/WindowControls.tsx` draws minimise, maximise and close at the top right, over the toolbar's right end (`html.windows .toolbar` keeps clear of them), and close goes through the window's close request so `lib.rs` hides the window as for the native X. The toolbar and its empty middle drag the window (`dragRegion()` in `src/platform.ts`): Tauri's script acts on a press on the element itself, which then no longer takes clicks, and leaves its buttons and search alone. Tao keeps the resize borders, Alt+F4 and Win+arrow snapping for an undecorated window. Windows 11's snap layouts need the maximise button to answer the system's hit-test as `HTMAXBUTTON`, which the page can't (the pointer there is WebView2's window, another process's), so `snap_win.rs` puts a child window of the app's over the button, placed by `window_max_button` from `src/WindowControls.tsx`; it maximises on a click and reports hover back as `window-controls-hover`. The tray panel is unchanged.
- The command line attaches to the terminal it was started from, as the app has no console of its own (`cli.rs`).
- Ask's prompts go to the CLIs on stdin on Windows, with the instructions in the first message, as the instructions and the guide pass Windows' 32,767-character command line (`assistant/mod.rs`); npm's `.cmd` shims are passed over for the program inside the package.

### Writing for both platforms

The in-app help (`src/help/*.md`, also Ask's guide) and these docs are written once for both. Mark what only one platform has:

- `<!-- mac -->…<!-- /mac -->` for macOS only, `<!-- windows -->…<!-- /windows -->` for Windows only, and `<!-- github -->…<!-- /github -->` for the words that join the two on GitHub, which shows both; the help never shows them. For example `<!-- mac -->Finder<!-- /mac --><!-- github --> (Mac) or <!-- /github --><!-- windows -->File Explorer<!-- /windows --><!-- github --> (Windows)<!-- /github -->`.
- Markers are written exactly so, don't nest, and each opener has its closer. `forPlatform` in `src/help/index.ts` (and `src-tauri/src/assistant/mod.rs` for Ask's copy) drops the github parts, then the other platform's, then the markers, and squeezes blank lines. To keep a list or a table whole, put the opener at the end of the line before a platform's bullet or row and the closer at the end of that bullet or row; a whole `##` section of one platform's can go between markers on lines of their own. `src/help/help.test.ts` checks every page's markers are closed and that each page reads whole on both.
- Write shortcuts as macOS does (⌘1, ⌘⇧R, ⌘-click, not `⌘`-click): the help shows Ctrl on Windows (`shortcut` in `src/platform.ts`), and Return as Enter. Prefer neutral words ("your computer", "the disk") to markers where they read naturally.
- A `##` heading the drawer looks up by title (the keyboard list's **Anywhere** and **Restore**, `KEY_SECTION` in `HelpDrawer.tsx`) must be the same on both.
- The docs here are read on GitHub: say what's different on Windows in words ("on Windows, …") rather than markers, and keep [On Windows](day-to-day.md#on-windows) up to date.

## Where things live

| What | Where |
|---|---|
| Plans, destinations and settings | `~/Library/Application Support/Keepr/config.json`, on Windows `%APPDATA%\Keepr\config.json` (`KEEPR_DATA` overrides the folder) |
| Run state and history | `~/Library/Application Support/Keepr/state.json` |
| When updates were last checked, and a skipped version | `~/Library/Application Support/Keepr/updates.json` |
| Each run's log | `~/Library/Application Support/Keepr/logs/` |
| Passwords, keys and recovery keys | One login-keychain item, service `Keepr`, account `secrets`; on Windows a Credential Manager generic credential per secret, `Keepr/<account>` |
| Still copies while a backup reads them | `~/Library/Caches/Keepr/still/` (macOS only) |
| Paths in the app's form, and the native ones | `src-tauri/engine/src/paths.rs`; shown on the page by `src/platform.ts` |
| Platform words, keys and paths shown on the page | `src/platform.ts` |
| Windows' versions of the macOS modules | `src-tauri/src/*_win.rs`, `other.rs`, `process.rs` |
| The Windows installer | `src-tauri/tauri.windows.conf.json`, `src-tauri/windows/hooks.nsh` |
| Windows CI and releases | `.github/workflows/windows-tests.yml`, `windows-release.yml`, `windows-cache.yml`, `tools/update_windows.py` |
| A plan's backup | `<destination>/<Plan-Name id>/`: `keepr-repo.json`, `packs/`, `index/`, `snapshots/`, `locks/` |

## Command line

The app's binary also runs without a window, as `keepr <command>`. `make install-cli` links it into `~/.local/bin` (`BIN_DIR=…` for elsewhere); without that, link it yourself:

```sh
ln -s /Applications/Keepr.app/Contents/MacOS/Keepr ~/.local/bin/keepr
```

On Windows the program is `%LOCALAPPDATA%\Keepr\Keepr.exe`; it writes to the terminal it was started from. Command Prompt doesn't wait for a windowed program, so its prompt can come back before the output ends: `start /wait Keepr.exe status`, or pipe it (`| more`). PowerShell waits when the output is piped.

| Command | What it does |
|---|---|
| `keepr plans` | List the plans with their ids, destinations and schedules |
| `keepr destinations` | List the destinations with their ids and where they are |
| `keepr status [plan…]` | How each plan is doing: status, last backup, next backup and why. Exits 1 if any needs attention (failed, waiting, stale or never backed up), so it works as a health check |
| `keepr snapshots <plan>` | A plan's snapshots, oldest first: id, time, kind, files, size and what each added |
| `keepr back-up <plan>… \| --all [--full]` | Back up now, whatever the schedule and wait conditions; `--full` reads every file again. Exits 1 if any didn't complete (one with warnings counts as complete) |
| `keepr check <plan> [--all-data]` | Check the stored data: a 5% sample, or every pack with `--all-data` |
| `keepr tidy <plan>` | Apply the plan's version rules now and free the space of what they let go |
| `keepr restore <plan> [path…] --to <folder> \| --original` | Restore those original full paths (everything if none) from the newest snapshot, or `--snapshot <id>` (the start of an id is enough). `--conflict keep-both\|replace\|skip` says what happens to a file already there; keep-both is the default |
| `keepr verify-restore <plan> <folder>` | Restore the newest snapshot into the folder and compare it byte for byte with the sources, counting a file that changed since the backup as expected. Exits 3 on a mismatch |
| `keepr remove-path <plan> <path> --yes` | Take a file or folder, by its original full path, out of every snapshot and free the space only it used; a source's own path removes that whole source. Asks for `--yes`, since it can't be undone |
| `keepr rename-plan-folder <plan>` | Rename a plan's backup folder to match its name, and print the new name |
| `keepr list-objects <destination>` | List every object in an S3, B2 or R2 destination's bucket |
| `keepr copy-password <from> <to>` | Copy one plan's password in the Keychain (Credential Manager on Windows) to another |
| `keepr completions <shell>` | Print a completion script for zsh, bash, fish, elvish or PowerShell |

A plan or destination is named by its id or its name, in any case. `keepr --help` and `keepr <command> --help` say the rest; `keepr --version` prints the version.

Results go to stdout, and `--json` makes them JSON for scripts; progress, warnings and errors go to stderr, and `--quiet` (`-q`) leaves out the progress. Exit status: 0 done, 1 failed, 2 the command line was wrong, 3 a restore didn't match its sources, 130 stopped with Ctrl-C. Ctrl-C stops a job at a safe point, as Stop does in the app; a second one quits at once. With no arguments the binary opens the app.

The commands that change a backup or the history (`back-up`, `check`, `tidy`, `restore`, `remove-path`, `rename-plan-folder`) refuse to run while Keepr is open, so quit it first: the app and the command would otherwise both work on the same backup and the same history. The app holds `.keepr.lock` in its settings folder for as long as it runs. The others only read, and run beside it.

The flags of earlier versions (`--back-up`, `--verify-restore`, `--rename-plan-folder`, `--list-destination`, `--copy-plan-password`, `--remove-path`) still work, each as its command, with a note on stderr; they'll go in a later version.

`KEEPR_DATA` points Keepr at another settings folder instead of `~/Library/Application Support/Keepr` (`%APPDATA%\Keepr` on Windows), for the app and the commands alike. `KEEPR_NO_SCHEDULE` stops the scheduler and `KEEPR_NO_STILL` the still copies; `KEEPR_SCENE` is the screenshot mode.

## Signing and permissions

Ad-hoc builds make macOS forget Keepr's Full Disk Access and Keychain permission after every rebuild. To stop that:

1. Create a self-signed code-signing certificate (`signing.local.example` says how). Keepr has its own, `Keepr Dev`; don't share one between apps.
2. Copy `signing.local.example` to `signing.local` (untracked) and put the certificate's name in it.
3. Give the installed app Full Disk Access once (System Settings › Privacy & Security).

The Keychain still asks once after each new build, since a self-signed app has no Team ID; Keepr reads its item at startup so the prompt comes then.

Releases are signed with a Developer ID Application certificate and notarised, so Gatekeeper opens them without a warning. Setting that up, once per Mac that releases:

1. Xcode → Settings → Accounts → Manage Certificates → + → Developer ID Application (the team's Account Holder only). Check `security find-identity -v -p codesigning` lists it.
2. Make an app-specific password at account.apple.com (Sign-In and Security), then store it in the keychain as a notarytool profile: `xcrun notarytool store-credentials apple-notary --apple-id <Apple ID> --team-id <Team ID>`, which asks for the password.
3. In `signing.local`, set `APPLE_SIGNING_IDENTITY` to the Developer ID certificate's full name and `NOTARY_PROFILE = apple-notary`. `python3 tools/notarize.py check` says whether it's ready.

Notarising takes a few minutes per submission, twice a release. `make app` and `make install-app` sign with the same certificate but don't notarise: an app built on this Mac isn't quarantined, so Gatekeeper doesn't ask. A Developer ID certificate has a Team ID, so the Keychain trusts every build signed with it; switching to it means granting Full Disk Access again and allowing the Keychain prompt once.

## Open at Login

On macOS it works only in the app from `make install-app`, not under `make dev`. It registers the installed bundle with SMAppService, which survives rebuilds while the bundle identifier stays `com.wayned.keepr`. Screenshot scenes show it as available and on, so Settings and the menu bar panel look as they do installed. On Windows it's the Run key (`login_win.rs`), with `--login` so a login launch stays in the notification area; it works in any build, and records that build's program.

## Help

The window's help drawer (`?`, the toolbar's ? button, or **Keepr Help**, ⌘?, in the Help menu; on Windows Ctrl+? and the notification-area panel's Keepr Help) shows a topic per screen and step-by-step guides from `src/help/*.md`: frontmatter (`title`, `kind`: `screen` or `guide`, `screens`, `order`, `summary`) and a `##` section per part, or per step of a guide. Adding a topic is dropping a file in; `src/help/help.test.ts` (`npx vitest run`, in `make check`) checks every screen has one, every guide step links into the app, and every `app:` and `help:` link goes somewhere. `app:` links open a screen (`app:restore`, `app:plans/new`, `app:destinations/add`); `help:` links another topic. Getting started and the All topics picker sit under the drawer's search box; Keyboard shortcuts (`src/help/keyboard.md`) is a topic like the rest, opened at the screen's section (`KEY_SECTION` in `src/help/HelpDrawer.tsx`), and a topic shows one section open at a time. `src/help/GuideOffer.tsx` offers Getting started when the window opens, while Settings' `offerGuide` is on. Each page shows only this computer's parts; see [Writing for both platforms](#writing-for-both-platforms).

## Writing the docs

Every new or changed feature updates its guide in `docs/` and its help topic in `src/help/` in the same change. Keep both short:

- Only what someone needs to use the feature: what it does, how to do it, the keys.
- Short sentences in plain words. One idea per sentence or bullet.
- In `docs/`, a `##` section per topic, with `###` headings to split up anything longer. A help topic is shorter: what the screen is for and how to do each thing on it, without the reference detail.
- Developer detail goes here, not in the user guides or the help.
- Both platforms at once: what differs on Windows is marked in the help and said in the docs (see [Writing for both platforms](#writing-for-both-platforms)).

## Screenshots

`make screenshots` (macOS only) retakes every image in `docs/images/`, in both themes, from demo data it makes in `.demo/` (gitignored): sample folders in a demo home folder, a backup folder as the destination, a drive that isn't connected, and a few backups with edits between them. The app runs with `HOME` set to the demo's home, so paths show as `~/Documents`, and nothing outside `.demo/` is read or written. `--fresh` remakes the demo, and `-j N` sets how many apps run side by side (4 by default, each with its own copy of the demo's app data). Scenes are in `tools/screenshots/scenes.json`, and `{home}` in a scene is the demo home's path. `KEEPR_SCENE` is the screenshot mode: the window is invisible and takes no focus, so nothing flashes on screen, and the app saves its webview's snapshot to the file in `KEEPR_SNAPSHOT`; the script draws the window's buttons and rounded corners back on, and takes a blank shot again. It needs Pillow.

The docs show each screenshot in the reader's theme with a `<picture>` element, linked to `docs/images/index.md`, which lists them all. A new screenshot goes in that list too.
