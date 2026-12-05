# TkmViewer (Rust + egui)

A rewrite of TkmViewer in Rust with [egui](https://github.com/emilk/egui).
Instead of only opening TkmReader SQLite files, it connects to a
[TaskMonitor](https://gitlab.com/taskmonitor/taskmonitor) device over TCP,
shows its data live in htop/btop-style views, and records every connection as
a session in a SQLite file that uses the same schema TkmReader writes.

## Features

- **Live mode over TCP.** Speaks TaskMonitor's protobuf protocol directly
  (Descriptor, CreateSession, lane polling, KeepAlive). Each connection is a
  new session; auto-reconnect starts a new one, as TkmReader does.
- **Device-driven polling.** Lane intervals, the sources in each lane and the
  keep-alive come from the device's `SessionInfo` reply (taskmonitor.conf on
  the target). Nothing is hard-coded; the silence timeout is derived from the
  longest lane.
- **Recording.** Samples are written in batches (about once a second, bound
  parameters, one transaction) to `tkmDevices`, `tkmSessions` and the 11 data
  tables, with `CREATE TABLE` statements copied verbatim from TkmReader.
- **Views** (keys 1 to 6):
  - *Overview*: CPU total and per core, memory and swap, PSI pressure, top
    processes, disk busy and process events.
  - *Processes*: sortable, filterable process table with tree mode and a
    detail pane (CPU and memory history, taskstats accounting).
  - *Contexts*: per-container or per-cgroup totals with history.
  - *Memory*: meminfo breakdown, VM paging rates, all vmstat counters, buddy info.
  - *Disks & Net*: per-disk busy % and ops/s, wireless link quality.
  - *Sessions*: sessions in the database; open one to browse it with the same
    views, or delete it. Databases recorded by `tkmreader` open here too.
- **Saved sessions with a timeline.** When no live session is running, the
  session picker under the tabs opens any recorded session. A timeline strip
  shows CPU total over the whole session on the device's SystemTime; click or
  drag it (or use the step buttons) to pick a point. Tables and meters show the
  values at that point, and charts show the selected interval starting there.
- Live CPU and memory charts always show the last 10 s; other live charts use
  the window selector (10 s to the whole session). Live time axes can use
  device system time, device monotonic time or host receive time.

## Build and run

Needs Rust (edition 2024) and `protoc` on `PATH` (`brew install protobuf`,
`apt install protobuf-compiler`).

```bash
cargo run --release -- board@192.168.1.10:3357
```

Without an argument the app opens the connect dialog. `--db FILE` picks the
database; the default is `tkmviewer/tkmviewer.db` in the platform data folder.

### Settings

The gear button in the top bar (or Cmd+, on macOS, Ctrl+, elsewhere) opens
the settings window:

- Theme: Follow System Settings, Light or Dark.
- Default time source and default interval: what the charts use at every
  start. The combo boxes in the top bar change them for the current run only.

### Native look

The app follows the platform it runs on (macOS, Windows, Linux on Wayland or
X11):

- Light or dark from the OS setting, or fixed in the settings window. The OS accent color is used for selection and
  highlights (macOS accent, Windows accent from the DWM settings, GNOME 47+
  `accent-color` or KDE `AccentColor`).
- The system UI and monospace fonts (SF Pro / SF Mono on macOS, Segoe UI /
  Cascadia Mono or Consolas on Windows, the fontconfig defaults on Linux), with
  missing glyphs filled from other system fonts.
- Platform surface colors, corner radii and text sizes after AppKit, WinUI 3
  and libadwaita.
- macOS: unified title bar; the tabs sit next to the traffic lights and the bar
  drags the window. Windows and Linux keep their native title bars.
- Rendering through wgpu (Metal, Direct3D 12 or Vulkan). Window size and
  position are restored on the next start.
- Linux: the Wayland `app_id` is `tkmviewer`; install
  `packaging/linux/tkmviewer.desktop` so the compositor shows the right name
  and icon (see Icons below).

`TKMVIEWER_THEME=light` or `dark` overrides the theme setting.

### Icons

`assets/icon` holds the application icon. `tkmviewer.svg` (full bleed) and
`tkmviewer-macos.svg` (Apple's icon grid) are the masters; `build.sh`
regenerates everything else from them (needs `rsvg-convert`; `iconutil` for
the `.icns`).

- Window icon: embedded in the binary on every platform.
- Windows: `tkmviewer.ico` is embedded in `tkmviewer.exe` by `build.rs`.
- macOS: `tkmviewer.icns`, used by `cargo bundle` for `TkmViewer.app`.
- Linux: install the PNGs into the hicolor theme next to the desktop file:

  ```sh
  for s in 16 24 32 48 64 128 256 512; do
      install -Dm644 assets/icon/png/tkmviewer-$s.png \
          ~/.local/share/icons/hicolor/${s}x${s}/apps/tkmviewer.png
  done
  install -Dm644 assets/icon/tkmviewer.svg ~/.local/share/icons/hicolor/scalable/apps/tkmviewer.svg
  install -Dm644 packaging/linux/tkmviewer.desktop ~/.local/share/applications/tkmviewer.desktop
  ```
- Web: `favicon.ico` (16, 32, 48) and `favicon.svg`.

### Trying it without a device

```bash
cargo run --example mock_device -- --fast-ms 1000 --pace-ms 2000 --slow-ms 5000
cargo run --release -- demo@127.0.0.1:3357
```

`mock_device` answers the protocol with synthetic data. `headless_record`
connects without the GUI, records for N seconds and prints a summary:

```bash
cargo run --example headless_record -- 127.0.0.1:3357 10 out.db
```

## Layout

| Module | Job |
| --- | --- |
| `proto` | prost types from the vendored LibTaskMonitor 1.1.3 `.proto` files |
| `wire` | frame codec (`varint32 N`, body, padding to `N + 8`) and `Any` packing |
| `client` | TCP session state machine on its own thread |
| `store` | SQLite recorder thread and reader (TkmReader schema) |
| `model` | bounded time series, rates from cumulative counters, latest snapshots |
| `ui` | eframe app and the six views |

Network and SQLite run on background threads; the UI drains a channel and is
repainted when a sample lands.

## Internal API documentation

Every module, type, constant and function, private ones included, carries
rustdoc comments. Build the HTML reference with:

```bash
cargo doc --document-private-items --no-deps --open
```

The pages land in `target/doc/tkmviewer/index.html`; `--open` opens them in
the browser. Drop `--no-deps` to also document egui, prost, rusqlite and the
other dependencies, cross-linked from our pages (slower). The search box at
the top of the pages finds any item by name.

To build them as CI would, failing on broken links or other doc warnings:

```bash
RUSTDOCFLAGS="-D warnings" cargo doc --document-private-items --no-deps
```

The examples in the comments run as tests with `cargo test --doc`.

### Conventions

The comments follow the Doxygen layout in rustdoc's own syntax (Markdown):

| Doxygen | rustdoc |
| --- | --- |
| `@file` / `@brief` on a file | `//!` module comment at the top of the file; the first line is the summary |
| `@brief` + details on an item | `///` comment; first line summary, then paragraphs |
| `@param` | `# Arguments` list: `` * `name` - meaning `` |
| `@return` | `# Returns` |
| `@throws` / error codes | `# Errors` (what a `Result::Err` means) |
| `@pre`, `@warning` | `# Panics` (when the function panics) |
| `@code` / `@endcode` | `# Examples` with a fenced block, compiled and run as a doctest |
| `@see`, `@ref` | `# See also`, with intra-doc links such as ``[`store::load_session`]`` and URLs to specs (proc(5), PSI, protobuf, platform guidelines) |

Sections appear only where they add something: a one-line getter keeps a
one-line comment.

`src/lib.rs` turns on `missing_docs` and `clippy::missing_docs_in_private_items`,
so `cargo clippy` warns about any new item without a comment. The generated
protobuf module (`proto`) is exempt, since its `.proto` sources carry no
comments.

Doxygen itself is not used because it has no Rust parser; rustdoc reads the
same comments, resolves links between items, checks them, and runs the
examples. The binary's own docs (`src/main.rs`) are not in the HTML because
it shares the crate name with the library; read them in the source.

## Status and limits

- Tested against `mock_device` and against a small server built on the real
  LibTaskMonitor `EnvelopeReader`/`EnvelopeWriter`; not yet against a running
  TaskMonitor on a target.
- UDP push mode and the TkmCollector control protocol are not implemented.
- `TKMVIEWER_SNAPSHOT_DIR=dir` makes the app visit every tab, save a PPM
  screenshot of each and quit (used for UI checks).
  `TKMVIEWER_SNAPSHOT_SIZE=WxH` sets the window size and
  `TKMVIEWER_SNAPSHOT_SETTINGS=1` opens the settings window for the shots.
