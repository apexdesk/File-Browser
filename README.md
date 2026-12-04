# File Browser

A fast, lightweight, cross-platform file manager written in Rust with
[egui](https://github.com/emilk/egui). It runs on Linux, Windows, macOS and Android and is designed to
stay responsive in folders with hundreds of thousands of entries.

The crate, the binary and the library are called `filebrowser`. The interface is available in 10 languages
(English, Spanish, French, German, Portuguese, Italian, Russian, Chinese, Japanese, Korean) and follows
the system language by default.

## Build and run

```sh
cargo run --release [-- /initial/path]
```

### Windows (cross-compiled from Linux)

```sh
cargo install cargo-xwin
RUSTFLAGS="-C target-feature=+crt-static" \
  cargo xwin build --release --target x86_64-pc-windows-msvc
```

The result is a single self-contained `.exe`.

### Android

Requires the Android SDK (build-tools 34, platform 34), the NDK and the `aarch64-linux-android` Rust
target. Then:

```sh
./android/build-apk.sh        # produces target-android/FileBrowser.apk
```

`ANDROID_HOME` and `NDK` can be set to point at your SDK/NDK. Without `ANDROID_KEYSTORE` the APK is signed
with the local **debug key** and the script prints a warning: such an APK is only for testing (anyone can make
the same key, and it cannot be updated by an APK signed with a real key). To sign a release, set
`ANDROID_KEYSTORE`, `ANDROID_KS_ALIAS` and either `ANDROID_KS_PASS` or `ANDROID_KS_PASS_FILE` (a file with the
password); the password is passed to `apksigner` through the environment or that file, never on the command line.

### Web version (the same app in the browser)

The file manager itself, compiled to WebAssembly and drawn on a canvas, runs in any modern browser. It is
served by `filebrowser-server` (the `server/` crate), which shares the folders you choose over HTTP. Nothing is
reimplemented: the browser runs the same code as the desktop app, reading files from the server.

Build once (needs the `wasm32-unknown-unknown` target, the `rust-src` component and `wasm-bindgen-cli` 0.2.128):

```sh
rustup target add wasm32-unknown-unknown
rustup component add rust-src                 # for the multithreaded build (see below)
cargo install wasm-bindgen-cli --version 0.2.128
./server/build-web.sh                         # compiles the app to WebAssembly into server/webui/
cargo build --release -p filebrowser-server   # embeds it in the server binary
```

The script builds two variants. The multithreaded one runs searches, duplicates, thumbnails, previews, copies
and folder watching in Web Workers, so the page never freezes; browsers only allow it on an isolated page, that
is, over HTTPS (`--tls`) or on `localhost`. Elsewhere (plain HTTP on the local network) the page uses the
single-threaded variant automatically. `WEB_THREADS=0 ./server/build-web.sh` builds only the latter, and
appending `?nothreads` to the app address forces it.

Run it and open the printed link (it contains a secret token that only exists while the server runs):

```sh
filebrowser-server ~/Documents ~/Pictures      # read-only, only this computer (127.0.0.1)
# → http://127.0.0.1:41873/s/<token>/    open it and follow the app link, or append app/
```

| Option | Effect |
| --- | --- |
| `--bind 0.0.0.0` | listen on the local network (default: `127.0.0.1`) |
| `--port N` | fixed port (default: a free one) |
| `--ttl 2h` | the link expires after that time (`30s`, `90m`, `2h`, `1d`) |
| `--tls` | HTTPS with a self-signed certificate (the browser will warn; the fingerprint is printed) |
| `--user NAME` | also ask for a user name and password (HTTP Basic). The password comes from `FB_PASSWORD`, `--password-file FILE` or a prompt, at least 8 characters |
| `--write` | allow uploading, deleting, moving and copying (default: read-only). `--max-upload MiB` limits a file (default 2048) |
| `--hidden` | also serve names starting with `.` (hidden by default) |

Examples:

```sh
# on your LAN, with HTTPS, a password and a 2 hour link, allowing changes
FB_PASSWORD='a long password' filebrowser-server --bind 0.0.0.0 --tls --user me --write --ttl 2h ~/Shared
```

Using it: browse, preview, search (including file contents), sort and select exactly as in the desktop app.
With `--write` you can create, rename, delete, copy and paste, and upload by dragging files onto the window or
with *File → Upload files…*. Files open in a new browser tab. Settings (view, theme, bookmarks, recent
folders) are kept in the browser's local storage.

Notes and limits:

- Share specific folders; the filesystem root cannot be shared. Without `--tls` (or a tunnel such as
  WireGuard or Tailscale) the link, and the password if you set one, travel unencrypted, so use it on trusted
  networks only. Anyone who has the link (and the password) can see everything shared, and change it with `--write`.
- Not available in the browser: terminal, 3D GPU viewer, audio playback, RAR/7z archives and the trash
  (deleting is permanent). Copy, move and rename act within one shared folder.
- Every file operation is a request to the server, so very large folders are slower than on the desktop,
  and content search, duplicates and checksums run in the page and stop it while they work.
- More about the server and its security model: [`server/README.md`](server/README.md) and
  [`server/PLAN.md`](server/PLAN.md).

## Releases and CI

GitHub Actions (`.github/workflows/ci.yml`) runs the tests and builds every target on each push and pull
request: Linux x86-64 and aarch64, Windows x86-64 and ARM64, macOS (universal `.app`) and Android arm64.
Pushing a tag such as `v0.2.0` publishes a GitHub release with all binaries and `SHA256SUMS`.

To sign the Android APK with your own key instead of a throw-away debug key, add the repository secrets
`ANDROID_KEYSTORE_B64` (base64 of the keystore), `ANDROID_KS_PASS` and `ANDROID_KS_ALIAS`. Without them the
CI APKs are signed with a debug key and are for testing only. CI also runs Clippy and `cargo audit`.

### Automated screenshots (developers)

A small harness drives the app from environment variables and saves a screenshot, for visual checks of
dialogs and layouts. It is behind the non-default `selftest` feature: normal and release builds contain none
of it and ignore these variables.

```sh
FB_SHOT=/tmp/shot.png FB_DLG=opts cargo run --features selftest -- ~/Documents
```

| Variable | Effect |
|----------|--------|
| `FB_SHOT=file.png` | enables the harness: saves a PNG screenshot after `FB_WAIT` ms and exits; prints `[trace]` timings to stderr |
| `FB_WAIT=ms` | delay before the screenshot (default 2500) |
| `FB_DLG=name` | opens a dialog or state with sample content: `opts`, `cols`, `temas`, `temas_new`, `welcome`, `keys`, `keys_ask`, `keys_reset`, `keys_find`, `trash_ask`, `compress`, `run`, `toast`, `conflict`, `conflict_info`, `delete_many`, `del`, `share`, `filter_empty`, `hostkey`, `batch`, `pass`, `props`, `net`, `rename`, `rename_touch`, `selmode`, `palette`, `hash`, `openwith`, `openwith-search`, `openwith-browse`, `dups`, `trash`, `themeanim`, `newfile`, `netlogin`, `netshares`, `errors`, `about`, `quit`, `tasks`, `phonetabs`, `copyui`, `undotest`, `gear`, `foldericon`, `favlabel`, `btnall`, `deep`, `searchall`, `searchdir`, `addr`, `tabsplit`, `tab`; any other name opens the search |
| `FB_OW_QUERY=text` | search typed in the `openwith-search` dialog (default `text`) |
| `FB_COPY_SRC`, `FB_COPY_DST` | source and destination of the `copyui` copy |
| `FB_PREVIEW=n` | opens the preview of the n-th entry |
| `FB_PLAY` | starts playback in the preview |
| `FB_USAGE` | folder previews open on the «Disk usage» tab |
| `FB_TASKS=dir` | starts three copies of the current folder into `dir` (task centre) |
| `FB_DBL` | simulates a double click on the first entry |
| `FB_TERM` | opens the integrated terminal and runs a command |
| `FB_COLS` / `FB_LIST` | column view / list view at start-up |
| `FB_SPLIT[=dir]` | split view (in `dir` or the current folder) |
| `FB_FILTER=text` | initial filter text |
| `FB_PHONE` | phone layout on the desktop |
| `FB_INSETS=l,t,r,b` | simulated safe-area insets, in points |

Some cases (`conflict`, `undotest`, `FB_TASKS`, `copyui`) create or copy files: run them in a scratch folder.
`FB_POS` (window position of a new window) is not part of the harness.

## Performance design

- **Streaming directory listing** on a worker thread: the first chunk is painted in ~1 ms; 300,000
  entries load in ~0.25 s.
- **Sorting and filtering work on `u32` indices** on a separate thread, so the UI never blocks.
- **Virtualised grid/list**: only visible rows are drawn (plus one row of prefetch).
- **Thumbnails**: a "visible first" queue that is replaced every frame (scrolling fast drops stale
  work), a thread pool, JPEG decoding with DCT downscaling (1/2–1/8) and an LRU texture cache.
- **Vector icons** drawn with the painter: no image or icon fonts needed.
- **No continuous repainting**: the window only redraws on input or when something changes. At idle
  the only wake-up is a cheap check for changes in the open folders, every 2 s while focused and every
  6 s otherwise (none while minimised), so CPU use stays near zero.

## Features

- **Views**: icon grid and list. In the list, columns are configurable in *Options → Columns*
  (modified, size, type, extension, permissions, owner, group, item count, created, last access,
  octal mode, link target); they can be reordered and hidden columns drop out first on narrow windows.
- **Tabs** and a **split view** (two panes, side by side or stacked), with the full view saved per tab
  and restored at startup.
- **Menu bar / hamburger menu**, **command palette** (`Shift+Space`) and **remappable shortcuts**.
- **File operations**: copy, move, rename (including batch rename), duplicate, new file/folder, trash
  (browsable on Linux and Windows) and permanent delete, **undo/redo**, an operation queue with
  progress, speed, ETA and cancel, and a conflict dialog (replace / keep both / skip; replaced items go
  to the trash).
- **Properties** with recursive size computed in the background; name, modification time and
  permissions can be edited in place.
- **Tools**: ZIP compress/extract, hashes (MD5, SHA-1, SHA-256), duplicate finder, search in
  subfolders, "Open with…".
- **Quick preview** (`Space`) for images, text and video (video needs `ffmpeg`/`ffplay`), optionally in
  a separate window. Extra thumbnail formats (SVG, HEIC, video…) via `ffmpeg` or ImageMagick when
  installed.
- **Integrated terminal** (`F12`) with a real PTY and VT100 emulation (Linux/macOS).
- **Network locations** (Linux): connect to SMB/SFTP/FTP/WebDAV servers through gvfs, choose which
  share to mount, and unmount from the sidebar.
- **System icon theme** (freedesktop on Linux, Shell on Windows) or built-in vector icons.
- **Light/dark theme** that follows the system, with a smooth transition when switching.
- **Android**: touch-first UI with safe-area handling, a phone layout, long-press context menus,
  corner-tap selection and single-tap open (configurable on every platform).
- **Hidden files**: toggle them, and names listed in a folder's `.hidden` file are hidden too.

## Keyboard shortcuts

| Key | Action |
|---|---|
| `Space` | Quick preview (←/→ navigate, `Esc`/`Space` close, `Enter`/`O` open; in videos `Space`/`Enter` play/pause, ←/→ seek, `O` opens) |
| `Enter` / double click | Open |
| `Backspace`, `Alt+↑` | Parent folder · `Alt+←/→` back/forward |
| `F2` | Rename · `Del` trash · `Shift+Del` delete permanently |
| `Ctrl+C/X/V` | Copy/cut/paste · `Ctrl+A` select all |
| `Ctrl+L` | Edit path · `Ctrl+F` filter · `Ctrl+D` bookmark |
| `Ctrl+H` | Hidden files · `Ctrl+Shift+N` new folder · `F5` refresh |
| `Ctrl+B` | Show/hide the sidebar |
| `Ctrl+T` / `Ctrl+W` | New / close tab · `Ctrl+Tab` switch · `Ctrl+Shift+T` reopen |
| `Ctrl+Z` / `Ctrl+Y` | Undo / redo |
| `F9` | Split view · `Tab` switch pane · `F6`/`F7` copy/move to the other pane |
| `F12` | Terminal |
| Type a name | Filter the list to the matching entries |

Drag items onto a folder or onto the sidebar to move them; dropping them on another disk copies them
instead, and holding Ctrl (Option on macOS) always copies while holding Shift always moves. Drag on empty
space for a rubber-band selection. Dropping files from another application onto the window copies them to the current folder.

### Flatpak

Each release includes `filebrowser-x86_64.flatpak` (x86_64). Install it with:

```
flatpak install --user filebrowser-x86_64.flatpak
flatpak run io.github.apexdesk.FileBrowser
```

It runs sandboxed with access to your files (`--filesystem=host`); launching external programs from inside the sandbox is limited compared with the native binary.

## System integration

- **Command line**: `filebrowser [-n|--new-window] [PATH...]`. Folders open as tabs; a file opens its folder with the file selected. A second launch forwards its paths to the running instance (use `-n` to force a new window).
- **Default file manager**: Options → *Use as system file manager*, or `filebrowser --install` / `--uninstall`. Linux registers a `.desktop` entry and `inode/directory`; Windows adds *Open with File Browser* to the folder and folder-background context menus; macOS declares folder document types in the app bundle's `Info.plist`.
- **Show in folder** (Linux): implements `org.freedesktop.FileManager1`, so browsers, chat apps, etc. open File Browser; `--install` registers the D-Bus activation file.
- **Drag and drop**: selected items can be dragged out to other applications (Wayland, X11, Windows, macOS) and files dropped from other apps are copied into the current folder. Not available on mobile.
- **Running files**: double-clicking a program runs it directly; *Open with* is a submenu listing installed applications.

## Known limitations

- Dragging files **out** to other applications on Linux uses the app's own Wayland/X11 drag source (winit
  does not provide one); some applications may not accept it. Copy and paste works everywhere.
- On Windows and macOS, the file clipboard shared with other apps is not implemented (only paths as
  text). On Linux it needs `wl-copy`/`xclip`.
- Network locations rely on gvfs and are Linux-only.
- The Windows and macOS builds have received much less testing than Linux and Android.

## License

[PolyForm Strict License 1.0.0](LICENSE). The source is public so you can read and audit it, and you may use it for personal and other noncommercial purposes. Distributing it or making changes or derivative works is not permitted, nor is commercial use. This is a source-available licence, not an open-source one. Versions up to v0.8.3 were published under MIT and remain available under those terms. Third-party dependencies keep their own licences.
