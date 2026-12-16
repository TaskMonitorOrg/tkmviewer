# TkmViewer (Rust + egui)

A rewrite of TkmViewer in Rust with [egui](https://github.com/emilk/egui).
Instead of only opening TkmReader SQLite files, it connects to a
[TaskMonitor](https://gitlab.com/taskmonitor/taskmonitor) device over TCP,
shows its data live in htop/btop-style views, and records every connection as
a session in a SQLite file that uses the same schema TkmReader writes, or in a
PostgreSQL database with the tables TkmCollector writes.

## Interface version

TkmViewer uses
[LibTaskMonitor v1.4.1](https://gitlab.com/taskmonitor/libtaskmonitor/-/tags/v1.4.1)
as its interface. The `Envelope`,
`Collector`, `Monitor` and `Logger` schemas in `proto/` are vendored unchanged
from that release, and the About dialog and the session info compare a
device's `libtkm_version` against it.

LibTaskMonitor v1.2.0 removed the `Get*` collector requests: TkmViewer no
longer polls. After `CreateSession` it sends `GetStartupData` and
`StartCollecting`, and the device then sends every data source on its own lane
interval (`taskmonitor.conf`) until TkmViewer sends `StopCollecting` or
disconnects. The only other request it sends is `KeepAlive`. The same release
adds the Logger interface: the device forwards the log entries applications
send to its system logger as `LogPackage` data on the fast lane, which
TkmViewer records in `tkmLogs` and shows in the Logs tab. (v1.1.4 had already
dropped the protobuf Control module, `Control.proto`, which TkmViewer never
used.)

LibTaskMonitor v1.3.0 adds `cpid` to `LogEntry`: the process id as the logging
process sees it in its own pid namespace, while TaskMonitor sets `pid` to the
id in the root namespace. The fields after it are renumbered, so v1.2.0 and
v1.3.0 log entries are not wire compatible. TkmViewer stores it in the `CPID`
column of `tkmLogs` and shows it in the Logs tab.

LibTaskMonitor v1.4.0 adds `nstgid` to `ProcInfoEntry`: the process id in the
process's own pid namespace, used to map log entries to their process. It
likewise renumbers the fields after it, so process info from an older device
does not decode. TkmViewer stores it in a `CPID` column of `tkmProcInfo`,
after `PPID`, and shows it as the CPID column next to PID in the Processes
tab.

LibTaskMonitor v1.4.1 adds `system_time_usec` and `monotonic_time_usec` to
`LogEntry`: the microseconds of the entry's `system_time_sec` and
`monotonic_time_sec`. `monotonic_time_sec` moves to a new field number, so
the monotonic time of log entries from an older device does not decode.
TkmViewer stores them in the `SystemTimeUsec` and `MonotonicTimeUsec` columns
of `tkmLogs` and shows them in the Logs tab's Time column.

## Features

- **Live mode over TCP.** Speaks TaskMonitor's protobuf protocol directly
  (Descriptor, CreateSession, StartCollecting, KeepAlive, StopCollecting).
  Each connection is a new session; auto-reconnect starts a new one, as
  TkmReader does.
- **Device-driven streaming.** The device pushes each lane's sources on the
  lane's interval; lane intervals, the sources in each lane and the
  keep-alive come from its `SessionInfo` reply (taskmonitor.conf on the
  target). Nothing is polled or hard-coded; the silence timeout is derived
  from the longest lane.
- **Recording.** Samples are written in batches (about once a second, bound
  parameters, one transaction) to `tkmDevices`, `tkmSessions`, the 11 data
  tables and `tkmLogs`, with `CREATE TABLE` statements copied verbatim from
  TkmReader (see [Log entries](#log-entries) for `tkmLogs`).
- **Views** (keys 1 to 6):
  - *Overview*: CPU total and per core, memory and swap, PSI pressure, top
    processes, disk busy and process events.
  - *Processes*: sortable, filterable process table with tree mode and a
    detail pane (CPU and memory history, taskstats accounting).
  - *Contexts*: per-container or per-cgroup totals with history.
  - *Memory*: meminfo breakdown, VM paging rates, all vmstat counters, buddy info.
  - *Disks & Net*: per-disk busy % and ops/s, wireless link quality.
  - *Logs*: the log entries of the session, filtered by level and by text
    in the message, App and Context (plain or, for all three, regular
    expressions), with the context shown by name. Errors are highlighted in
    dark red, warnings in dark yellow. Right-click puts a colour tag (Green,
    Blue, Purple, Magenta, Cyan) on the selected entries or removes it; tags
    are kept in memory only. Ctrl/Cmd- and Shift-click select several
    entries, and Ctrl/Cmd+C (or the context menu) copies them as aligned
    text. Selecting an entry shows the data of that moment in the
    other tabs; picking a time on a chart scrolls the table there. See
    [Log entries](#log-entries).
- **Sessions window** (the database button next to Settings, or Cmd/Ctrl+O):
  the sessions in the database; open one to browse it with the same views,
  or delete it. Databases recorded by `tkmreader` open here too. The window
  closes when a session is opened, on Close or on Esc.
- **SQLite or PostgreSQL storage.** The connect dialog picks where sessions
  are recorded and listed: an SQLite file, or a PostgreSQL server (host,
  port, database, user, password; "Test connection" lists its sessions).
  PostgreSQL uses the same tables as
  [tkm-collector](https://gitlab.com/taskmonitor/tkm-collector)'s
  `PQDatabase`, so sessions recorded by the collector show up in the session
  picker and the sessions window, and the collector can share the database.
  The password is kept only while the app runs unless "Remember password" is
  ticked (it is then stored unencrypted in the settings file). Connections
  are plain TCP (no TLS yet).
- **Saved sessions with a timeline.** When no live session is running, the
  sessions window opens any recorded session. A timeline strip
  shows CPU total over the whole session on the device's SystemTime; click or
  drag it (or use the step buttons) to pick a point. Charts show the selected
  interval starting there, and tables and meters show each source's last
  value in that interval.
- Every chart shows exactly the interval picked in the top bar (10 s to 6 h,
  or the whole session): live, the last interval up to the newest sample.
  Tables and meters show the newest value of each source. Time axes can use
  device system time, device monotonic time or host receive time.
- Click any chart to pick a time: a line marks it on every chart, and tables
  and meters show each source's last value at or before it (live too, for
  up to the last hour). Esc or the × next to "values at" goes back.

## Log entries

TaskMonitor v1.8.0 runs a system logger (a datagram socket,
`/run/taskmonitor/logger.sock`, see LibTaskMonitor's `Logger` class) and
forwards what it collects as `LogPackage`s on the fast lane.

**Storage.** `tkmLogs` holds one row per log entry, linked to its session by
`SessionId` (foreign key to `tkmSessions.Id`, deleted with the session), the
same table TkmReader-Rust writes. Its other columns are the `Logger.LogEntry`
fields: `AppName`, `PID` (root pid namespace), `CPID` (the logger's pid
namespace, since v1.3.0), `ContextId` (the `cid`, as text like in
`tkmProcInfo`), `Priority` (0 fatal, 1 error, 2 warn, 3 notice, 4 info,
5 debug, 6 verbose, so `Priority <= 2` selects warnings and worse) and
`Message`, with the entry's own `system_time_sec` and `monotonic_time_sec` in
`SystemTime` and `MonotonicTime` and their microsecond parts
(`system_time_usec`, `monotonic_time_usec`, since v1.4.1) in `SystemTimeUsec`
and `MonotonicTimeUsec`. `ReceiveTime` is when the package arrived, as
in every other table. Databases from earlier versions get `tkmLogs` added on
first use, and a `tkmLogs` or `tkmProcInfo` without `CPID`, and a `tkmLogs`
without `SystemTimeUsec` or `MonotonicTimeUsec`, gets the column (old rows
read 0).

**Logs tab** (key 6):

- The table shows time (on the clock chosen for the charts, to the
  microsecond: `14:03:07.084512` for the system clock, `14634.209331` for the
  monotonic one; receive time is in whole seconds), level, app, PID,
  CPID, context and message. Live it keeps the newest 10,000 entries; a saved session
  shows all of them. *Follow* keeps the newest entry in view.
- *Level* shows one level and everything more severe ("WARN and worse", ...).
  *Message* filters on the message text, case-insensitive unless *Match case*
  is ticked; with *Regex* it is a
  [regular expression](https://docs.rs/regex/latest/regex/#syntax) (an invalid
  one turns red and keeps the previous result).
- The Context column shows the context *name*: the entry's `cid` looked up
  among the `ctx_id` / `ctx_name` pairs of the ProcInfo (and ContextInfo)
  samples of the session; when the id is unknown, the context of the entry's
  PID in the newest process list; otherwise the raw id in hex.
- Error and fatal entries are drawn on dark red, warnings on dark yellow.
- Selecting an entry picks its time, as a click on a chart does: every chart
  marks it, and tables and meters in every tab show the data received at that
  time in the current session. The Logs tab itself holds only the table. A saved session moves its timeline cursor when
  the entry is outside the chart interval. Live, an entry older than the
  interval cannot be picked. The reverse works too: picking a time on any
  chart scrolls the log table to the entries of that second and selects the
  first one.

## Assistant

The Assistant tab (key 7) is a chat with Claude or GitHub Copilot about the
recorded sessions. The model queries the database itself, read-only, and answers with text, charts,
log entries and tables drawn in the chat. A click on a log entry in an answer
shows that moment in the other tabs, opening its session if needed.

- **Scope**: the open session, a set of chosen sessions, or all; *Only the
  chart interval* limits the question to the interval the charts show. A time
  picked on a chart (System time) is passed along too.
- **Sign-in** (⚙ in the tab, or *Assistant…* in Settings): the Claude Console
  browser sign-in of the [`ant` CLI](https://platform.claude.com/docs/en/cli-sdks-libraries/cli/quickstart)
  (`brew install anthropics/tap/ant` on macOS; *Sign in…* runs
  `ant auth login`), or an API key from platform.claude.com, kept in the OS
  keychain. Usage is billed to the Claude Console organization.
- **Model**: `claude-opus-5-5` with effort `high` by default; any model id can
  be typed. Requests opt in to server-side refusal fallbacks
  (`fallbacks: "default"`) on the models that support them.
- **Knowledge**: a built-in skill (`src/assistant/taskmonitor.md`) describes
  the schema, units, TaskMonitor's `proc.event[...]` log lines (with exit
  status decoding) and analysis recipes for errors, OOM kills, memory and CPU
  pressure and memory growth. *Skills* adds Markdown files or links about the
  target device; the model reads them when they matter.
- **Tools**: `list_sessions`, `describe_schema`, `query_sql`, `show_chart`,
  `show_logs`, `show_table` and `read_skill`. Queries are read-only in the
  database itself (SQLite read-only connection with `query_only`, PostgreSQL
  `READ ONLY` transaction) and stop after 30 s.
- The chat lives in memory while the app runs; *New chat* starts over.
- **GitHub Copilot** (provider in the assistant settings): goes through
  GitHub's [Copilot SDK](https://github.com/github/copilot-sdk) and the
  [Copilot CLI](https://docs.github.com/en/copilot/how-tos/copilot-cli/set-up-copilot-cli/install-copilot-cli)
  installed on the computer (`npm install -g @github/copilot` or
  `brew install --cask copilot-cli`). Sign in with the CLI's browser sign-in
  (*Sign in…* runs `copilot login`) or a fine-grained GitHub token with the
  *Copilot Requests* permission, kept in the OS keychain. *Status* lists the
  models of the plan. Copilot gets the same tools and knowledge as Claude and
  none of the CLI's own shell, file or web tools. Answers use the Copilot
  plan's premium requests. Build without it with `--no-default-features`.

## Build and run

Needs Rust 1.95 or later (edition 2024, via [rustup](https://rustup.rs)). `protoc` comes
with the protoc-bin-vendored build dependency; set `PROTOC=/path/to/protoc`
to use another one.

```bash
cargo run --release -- board@192.168.1.10:3357
```

Without an argument the app opens the connect dialog. `--db FILE` picks the
database; the default is `tkmviewer/tkmviewer.db` in the platform data folder.
`--db postgresql://USER@HOST[:PORT]/DBNAME` uses a PostgreSQL database
instead, with the password from the `PGPASSWORD` environment variable.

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
  drags the window.
- Linux: a libadwaita-style header bar instead of the window manager's title
  bar. It holds the tabs and toolbar with the window buttons, drags the window,
  maximizes on double-click, and the window resizes from its edges. The
  buttons follow GNOME's `button-layout` setting. `TKMVIEWER_HEADERBAR=0`
  brings back the window manager's title bar. Rounded corners need a
  compositor; plain X11 shows them square-cut on black.
- Windows keeps its native title bar.
- Rendering through wgpu (Metal, Direct3D 12 or Vulkan). Window size and
  position are restored on the next start.
- The application id is `ro.tribootech.taskmonitor.viewer`: the Flatpak id,
  the macOS bundle identifier, the Wayland `app_id` and the X11 window class.
  On Linux the desktop file of that name gives the window its name and icon
  (see Packaging).

### Themes

Settings → Theme picks the look. **Native** (the default) is the platform look
described above, light or dark as chosen under Appearance. **Gruvbox**,
**Dracula**, **Nord** and **Monokai** are hardcoded dark color themes
(`src/ui/themes.rs`): they recolor the main window, panels, dialogs, widgets,
meters and chart series, and apply at once. Fonts, sizes and corner radii stay
native, and so does the OS title bar on macOS and Windows.

`TKMVIEWER_THEME=light` or `dark` overrides the appearance setting, and
`TKMVIEWER_COLOR_THEME=native`, `gruvbox`, `dracula`, `nord` or `monokai` the
theme (screenshots, testing).

### Icons

`assets/icon` holds the application icon. `tkmviewer.svg` (full bleed) and
`tkmviewer-macos.svg` (Apple's icon grid) are the masters; `build.sh`
regenerates everything else from them (needs `rsvg-convert`; `iconutil` for
the `.icns`).

- Window icon: embedded in the binary on every platform.
- Windows: `tkmviewer.ico` is embedded in `tkmviewer.exe` by `build.rs`.
- macOS: `tkmviewer.icns`, copied into `TkmViewer.app` by
  `packaging/macos/build-app.sh`.
- Linux: the Flatpak installs the SVG and PNGs into the hicolor theme as
  `ro.tribootech.taskmonitor.viewer`.
- Web: `favicon.ico` (16, 32, 48) and `favicon.svg`.

### Trying it without a device

```bash
cargo run --example mock_device -- --fast-ms 1000 --pace-ms 2000 --slow-ms 5000
cargo run --release -- demo@127.0.0.1:3357
```

`mock_device` answers the protocol with synthetic data, log entries of every
level included, streamed once `StartCollecting` arrives. `headless_record`
connects without the GUI, records for N seconds and prints a summary:

```bash
cargo run --example headless_record -- 127.0.0.1:3357 10 out.db
```

The database argument also takes a `postgresql://USER@HOST[:PORT]/DBNAME`
URL (password from `PGPASSWORD`). The store tests run their round trip
against a PostgreSQL server too when `TKMVIEWER_TEST_PG` holds such a URL:

```bash
TKMVIEWER_TEST_PG=postgresql://USER@HOST/DBNAME PGPASSWORD=... cargo test --lib postgres
```

## Packaging

The macOS, Flatpak and Snap packages run sandboxed with only what the app
needs: outgoing TCP to TaskMonitor devices and PostgreSQL servers, and the
database files. The default database lives in the app's own private folder.
In the macOS and Flatpak packages any other database is opened or created
through the system file dialog, which grants access to the chosen file only;
the snap can also reach the home folder and removable media directly.

### macOS: app bundle

```bash
packaging/macos/build-app.sh
```

builds `target/macos/TkmViewer.app` for this Mac's architecture, unsigned.
For one bundle that runs on both Apple silicon and Intel:

```bash
rustup target add aarch64-apple-darwin x86_64-apple-darwin
packaging/macos/build-app.sh --universal
```

The bundle id is `ro.tribootech.taskmonitor.viewer`; `packaging/macos/Info.plist`
is the template and `packaging/macos/TkmViewer.entitlements` holds the
sandbox entitlements:

| Entitlement | Why |
| --- | --- |
| `com.apple.security.app-sandbox` | App Sandbox on |
| `com.apple.security.network.client` | outgoing TCP to devices and PostgreSQL servers |
| `com.apple.security.files.user-selected.read-write` | databases picked in the open or save panel |

Entitlements take effect only when the bundle is signed, so the unsigned
bundle runs without the sandbox. In the sandbox the default database is in
`~/Library/Containers/ro.tribootech.taskmonitor.viewer/Data/Library/Application Support/tkmviewer/`.

#### Signing

For local testing, sign ad hoc (no certificate needed). This applies the
sandbox; the app runs on this Mac only:

```bash
codesign --force --sign - --options runtime \
    --entitlements packaging/macos/TkmViewer.entitlements target/macos/TkmViewer.app
```

To distribute outside the Mac App Store you need an Apple Developer account
and a "Developer ID Application" certificate in your keychain
(`security find-identity -v -p codesigning` lists it):

1. Sign with the hardened runtime and a secure timestamp:

   ```bash
   codesign --force --timestamp --options runtime \
       --entitlements packaging/macos/TkmViewer.entitlements \
       --sign "Developer ID Application: NAME (TEAMID)" target/macos/TkmViewer.app
   codesign --verify --strict --verbose=2 target/macos/TkmViewer.app
   ```

2. Notarize, with an app-specific password or an App Store Connect API key
   stored once by `xcrun notarytool store-credentials tkmviewer`:

   ```bash
   ditto -c -k --keepParent target/macos/TkmViewer.app target/macos/TkmViewer.zip
   xcrun notarytool submit target/macos/TkmViewer.zip --keychain-profile tkmviewer --wait
   xcrun stapler staple target/macos/TkmViewer.app
   spctl --assess --type execute --verbose target/macos/TkmViewer.app
   ```

3. Ship the stapled app, for example in a disk image:

   ```bash
   hdiutil create -volname TkmViewer -srcfolder target/macos/TkmViewer.app \
       -ov -format UDZO target/macos/TkmViewer.dmg
   ```

   Sign and notarize the `.dmg` the same way if you distribute it.

References: [Signing Mac software with Developer ID](https://developer.apple.com/developer-id/),
[Notarizing macOS software](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution),
[App Sandbox](https://developer.apple.com/documentation/security/app-sandbox).

### Linux: Flatpak

Linux is supported as a Flatpak. Install the tools and the Flathub remote.

Fedora:

```bash
sudo dnf install flatpak flatpak-builder git python3-aiohttp python3-tomlkit python3-pyyaml
```

Debian or Ubuntu:

```bash
sudo apt install flatpak flatpak-builder git python3-aiohttp python3-tomlkit python3-yaml
```

Then, on either:

```bash
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
git clone --depth 1 https://github.com/flatpak/flatpak-builder-tools.git ~/flatpak-builder-tools
export FLATPAK_CARGO_GENERATOR=~/flatpak-builder-tools/cargo/flatpak-cargo-generator.py
```

Flatpak builds run offline, so `flatpak-cargo-generator.py` turns
`Cargo.lock` into a list of crate downloads
(`packaging/linux/generated-cargo-sources.json`, not committed). It is a
single script, not an installable command: `pipx install` of that folder
succeeds but puts nothing on the `PATH`. `build-flatpak.sh` runs it with
`python3` from `FLATPAK_CARGO_GENERATOR`, or runs a `flatpak-cargo-generator`
command if one is on the `PATH`. Then build and install for the current user:

```bash
packaging/linux/build-flatpak.sh
flatpak run ro.tribootech.taskmonitor.viewer
```

`build-flatpak.sh --bundle` also writes a single-file bundle,
`target/ro.tribootech.taskmonitor.viewer.flatpak`, which installs elsewhere
with `flatpak install --user ro.tribootech.taskmonitor.viewer.flatpak`.
`flatpak-builder` downloads the freedesktop 25.08 runtime, SDK and Rust
extension the first time.

The manifest is `packaging/linux/ro.tribootech.taskmonitor.viewer.yml`,
with the desktop file and AppStream metadata next to it. Sandbox
permissions:

| Permission | Why |
| --- | --- |
| `--socket=wayland`, `--socket=fallback-x11`, `--share=ipc` | the window |
| `--device=dri` | GPU rendering (wgpu over Vulkan) |
| `--share=network` | TCP to devices (Flatpak has no finer network permission) |

There is no filesystem permission. The default database is in
`~/.var/app/ro.tribootech.taskmonitor.viewer/data/tkmviewer/`, and other
databases go through the file chooser portal. Inside the sandbox the app
cannot read the host's GNOME or KDE accent color, so it uses the default
accent.

References: [Flatpak manifests](https://docs.flatpak.org/en/latest/manifests.html),
[Sandbox permissions](https://docs.flatpak.org/en/latest/sandbox-permissions.html),
[flatpak-cargo-generator](https://github.com/flatpak/flatpak-builder-tools/tree/master/cargo).

### Linux: Snap

The snap targets Ubuntu 24.04 LTS (`base: core24`) on amd64 and arm64. Build
it on Ubuntu (or any Linux with snapd); snapcraft cannot build snaps on
macOS. Install snapcraft and LXD, which snapcraft builds in by default:

```bash
sudo snap install snapcraft --classic
sudo snap install lxd
sudo lxd init --auto
sudo usermod -aG lxd "$USER"   # then log out and back in
```

Then, from the repository root:

```bash
snapcraft pack
sudo snap install --dangerous ./tkmviewer_*_amd64.snap
tkmviewer
```

`snapcraft pack` downloads an Ubuntu 24.04 build container, installs Rust
stable with rustup inside it (the 24.04 archive's Rust is older than
edition 2024 needs) and writes `tkmviewer_<version>_<arch>.snap`, with the
version taken from `Cargo.toml`. Without LXD, `snapcraft pack
--destructive-mode` builds directly on an Ubuntu 24.04 host instead.
`--dangerous` is needed because a locally built snap is not signed by the
Snap Store. On first install snapd also installs the `mesa-2404` snap, which
provides the GPU drivers. `snapcraft clean` removes the build container.

The recipe is `snap/snapcraft.yaml`; it reuses the desktop file and icons
from `packaging/linux` and `assets/icon`. The snap is strictly confined, with
these plugs:

| Plug | Why |
| --- | --- |
| `desktop`, `desktop-legacy`, `wayland`, `x11` | the window, fonts and the file dialog portal |
| `opengl`, plus `mesa-2404` through the `gpu` extension | GPU rendering (wgpu over Vulkan or OpenGL) |
| `network` | TCP to devices and PostgreSQL servers |
| `home` | SQLite databases in the home folder (not hidden files or folders) |
| `removable-media` | SQLite databases under `/media` and `/mnt` |

All of them connect automatically except `removable-media`, which a locally
installed snap needs connected by hand:

```bash
sudo snap connect tkmviewer:removable-media
```

The default database is in
`~/snap/tkmviewer/current/.local/share/tkmviewer/`.

References: [Snapcraft Rust plugin](https://documentation.ubuntu.com/craft-parts/latest/common/craft-parts/reference/plugins/rust_plugin/),
[GPU extension](https://ubuntu.com/docs/snapcraft/latest/reference/extensions/gpu-extension/),
[Supported interfaces](https://snapcraft.io/docs/supported-interfaces).

### Windows

Not tested yet. Build on Windows 10 or 11 with the MSVC Rust toolchain
(rustup's default there; it needs the Visual Studio Build Tools with the
"Desktop development with C++" workload):

```powershell
cargo build --release
```

`target\release\tkmviewer.exe` is self-contained: the icon and version
information are embedded by `build.rs`, SQLite is compiled in, and rendering
uses Direct3D 12. It needs no installer:

- **Portable zip:** put `tkmviewer.exe`, `COPYING` and `README.md` in a zip.
  Settings and the default database go to `%APPDATA%\tkmviewer\`.
- **MSI installer** with [cargo-wix](https://github.com/volks73/cargo-wix)
  (needs the [WiX Toolset](https://wixtoolset.org) 3.x):

  ```powershell
  cargo install cargo-wix
  cargo wix init      # once: writes wix\main.wxs; commit it
  cargo wix           # target\wix\tkmviewer-<version>-x86_64.msi
  ```

  In `wix\main.wxs`, set the product name to TkmViewer and add a Start menu
  shortcut. `cargo wix init` reads the license from `Cargo.toml` and turns
  COPYING into the license page.

- **Signing:** with a code signing certificate, sign the exe before
  packaging and the MSI after, so SmartScreen shows a publisher:

  ```powershell
  signtool sign /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 /a target\release\tkmviewer.exe
  ```

A plain exe or MSI is not sandboxed on Windows; the app runs with the
user's rights.

## Releases

`.gitlab-ci.yml` runs on GitLab.com:

- **Merge requests and pushes to main:** `cargo clippy` (warnings are errors),
  the tests and the API docs, on Linux.
- **Version tags** (`v` + the version in `Cargo.toml`, such as `v2.0.0-alpha.1`):
  the same checks, then the builds in parallel:

  | Job | Runner | Output |
  | --- | --- | --- |
  | `macos` (disabled, see below) | a Mac runner | `TkmViewer-<tag>-macos-universal.zip` (unsigned `TkmViewer.app`, Apple silicon and Intel) |
  | `flatpak` | Linux, privileged Docker | `TkmViewer-<tag>-linux-x86_64.flatpak` |
  | `windows` | `saas-windows-medium-amd64` | `TkmViewer-<tag>-windows-x86_64.zip` (`tkmviewer.exe`, COPYING, README.md) |

  Each file goes to the project's generic package registry under
  `tkmviewer/<tag>`, and the `release` job creates a GitLab release for the
  tag that links to them.

To make a release, set `version` in `Cargo.toml`, commit, then tag and push:

```bash
git tag -a v2.0.0 -m "TkmViewer 2.0.0"
git push origin v2.0.0
```

A tag that does not match `Cargo.toml` fails the `tag-version` job and
builds nothing.

The `macos` job is off for now: GitLab's hosted macOS runners need a Premium
or Ultimate plan. To turn it on, register a GitLab Runner with the shell
executor on a Mac with the Xcode command line tools, give it a tag, set the
project's CI/CD variable `MACOS_RUNNER_TAG` to that tag, and uncomment the
macOS link in the `release` job of `.gitlab-ci.yml`. The job installs Rust
with rustup if needed.

The macOS bundle is unsigned. After downloading, clear the quarantine flag
before the first start, or macOS reports the app as damaged:

```bash
xattr -dr com.apple.quarantine TkmViewer.app
```

To ship it signed and notarized instead, see "macOS: app bundle", Signing;
the signing certificate and notary credentials would go in protected CI/CD
variables.

## Layout

| Module | Job |
| --- | --- |
| `proto` | prost types from the vendored LibTaskMonitor 1.4.1 `.proto` files |
| `wire` | frame codec (`varint32 N`, body, padding to `N + 8`) and `Any` packing |
| `client` | TCP session state machine on its own thread |
| `store` | recorder thread and reader for SQLite (TkmReader schema) and PostgreSQL (TkmCollector schema) |
| `model` | bounded time series, rates from cumulative counters, latest snapshots, log entries |
| `assistant` | Claude client and tool loop, read-only tools, built-in and user skills, keychain |
| `ui` | eframe app and the seven views |

Network and database work run on background threads; the UI drains a channel and is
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
  `TKMVIEWER_SNAPSHOT_SETTINGS=1`, `TKMVIEWER_SNAPSHOT_SESSIONS=1` or
  `TKMVIEWER_SNAPSHOT_CONNECT=1` opens the settings, sessions or connect
  window for the shots.
- PostgreSQL connections are plain TCP; TLS (`sslmode`) is not supported yet.

## License

TkmViewer is free software, licensed under the GNU General Public License,
version 3 or (at your option) any later version; see [COPYING](COPYING).
Each source file carries an SPDX header (`SPDX-License-Identifier:
GPL-3.0-or-later`). The `.proto` schemas in `proto/` are vendored from
LibTaskMonitor and keep its MIT license.
