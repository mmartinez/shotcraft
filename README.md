# ShotCraft

A cross-platform (Linux, Windows, macOS) screenshot tool in pure Rust.
The UI is egui/eframe; there is no webview.

![The ShotCraft editor with numbered steps, a callout arrow, a highlighted line and a pixelated secret key on a gradient background](assets/screenshots/editor.png)

## Features

| Feature | ShotCraft |
|---|---|
| One shortcut, every capture mode (All-In-One) | `all-in-one`: area, fullscreen, window, scrolling, timer and OCR from one bar, with resize handles, typed size and locked aspect ratio |
| Area, previous area, fullscreen, window capture | `capture-area`, `capture-previous-area`, `capture-fullscreen`, `capture-window` over a frozen screen, with crosshair and magnifier; windows can get a shadow or a background |
| Self-timer | `self-timer`: select, then a countdown beside the region |
| Annotate, redact and polish | Editor with arrow (4 styles, curved), rectangle, filled rectangle, ellipse, line, pen with smoothing, highlighter, text (7 styles), counter, spotlight, blur, pixelate and solid redaction, crop with aspect ratios, image drop-in, colour palette and picker |
| Background tool | Gradients, solid, image and blurred fills, padding, corner radius, shadow, aspect ratio, alignment, auto-balance, saved presets |
| Editable project files | `.shotcraft` (JSON with the base image and every annotation) |
| Scrolling capture | Stitches frames while you or auto-scroll move the content; a scroll bar in the area does no harm. If it loses track, scroll back up to where the preview ends, then go slower |
| Quick Access Overlay | Floating card after each capture: copy, save, annotate, pin, upload, OCR, or drag the file into another app |
| Text recognition | On-device OCR (ocrs); QR codes are read first |
| Pin screenshots | Always-on-top image with zoom, opacity (1 to 0 keys) and arrow-key nudging |
| Capture history | One month of captures with filters, restore, copy, save, annotate and pin |
| Screenshots for AI agents | Connect Claude Code, Codex or Cursor with one click in Settings, Agents; they can then capture, read text and hand pictures back to you |
| Upload and share a link | Multipart POST to an endpoint you configure; the link from the response is copied |

Not covered: hosted cloud sharing with comment threads, screen recording, and hiding desktop icons.

## Commands

Every mode is a subcommand of one binary (`shotcraft capture-area`), so any of them can be bound to an OS shortcut.
Running `shotcraft` with no subcommand starts the tray daemon with global shortcuts.

| Command | Options |
|---|---|
| `all-in-one` | `--x --y --width --height --display` |
| `capture-area` | `--x --y --width --height --display --action copy\|save\|annotate\|upload` |
| `capture-previous-area` | `--action` |
| `capture-fullscreen` | `--display --action` |
| `capture-window`, `self-timer` | `--action` |
| `scrolling-capture` | `--x --y --width --height --display --start --autoscroll` |
| `capture-text` | `--filepath --x --y --width --height --display --linebreaks true\|false` |
| `pin`, `open-annotate`, `add-quick-access-overlay` | `--filepath` |
| `open-from-clipboard`, `open-history`, `restore-recently-closed` | |
| `open-settings` | `--tab general\|shortcuts\|quickaccess\|screenshots\|cloud\|agents\|advanced\|about` |
| `mcp` | Serves AI agents over stdin and stdout, see below |

Coordinates are pixels of the chosen display with the origin at its top-left corner.
`--display 1` is the main display.

## Use with AI agents

On its first start, ShotCraft offers to connect the agents it finds in one step.
Later, open Settings, Agents, and choose Connect next to your agent.
It can then capture the screen, read text and hand captures back to you.
The page lists Claude Code, Codex and Cursor (now called Grok Build) if they are on your computer.
Start a new session in Claude Code or Codex afterwards; Cursor asks you to confirm.
Disconnect undoes it.
For any other agent that speaks the [Model Context Protocol](https://modelcontextprotocol.io), choose Copy Setup and paste the JSON where the agent lists its MCP servers.

To do it by hand, give the agent the full path of ShotCraft, because most installs do not put `shotcraft` on the `PATH`.
On a Mac that is `/Applications/ShotCraft.app/Contents/MacOS/shotcraft`, after the Linux packages `/usr/bin/shotcraft`; for an AppImage it is the file itself, and on Windows the path of `shotcraft.exe`.

```sh
claude mcp add --scope user shotcraft -- /Applications/ShotCraft.app/Contents/MacOS/shotcraft mcp
codex mcp add shotcraft -- /Applications/ShotCraft.app/Contents/MacOS/shotcraft mcp
```

```json
{ "mcpServers": { "shotcraft": { "command": "/Applications/ShotCraft.app/Contents/MacOS/shotcraft", "args": ["mcp"] } } }
```

The JSON form goes in `~/.cursor/mcp.json` (Cursor) or your agent's equivalent.

| Tool | What it does |
|---|---|
| `capture_screen` | Captures a display (`display` 1 is the main one, the default) or an `area` of it |
| `capture_window` | Captures one window by the id `list_windows` returns |
| `list_windows` | Lists the visible windows of other apps, topmost first |
| `list_captures`, `get_capture` | Browse the capture history and fetch an entry again, optionally cropped to an `area` |
| `read_text` | Returns the text or QR code contents of a capture |
| `copy_capture`, `save_capture`, `upload_capture` | Copy a capture to the clipboard, save it into your screenshots folder, or upload it to your configured endpoint |
| `show_capture` | Opens a capture for you in the editor, as a pin or in Quick Access |

Every capture goes into your capture history, and the other tools refer to it by its history id.
The image an agent sees is scaled down to 1568 pixels on its long edge; `area` coordinates are always full-resolution pixels, and the result's `path` is the full capture.
An agent's capture shows no notification or Quick Access and leaves the clipboard alone unless the agent calls `copy_capture`.
On macOS, grant Screen Recording permission to the app that runs the agent (Terminal, Cursor, Claude), not to ShotCraft.

## Install

Download the package for your system from the [releases page](https://github.com/mmartinez/shotcraft/releases); `SHA256SUMS` lists each file's checksum.
The builds are not code-signed yet, so Windows and macOS ask you to confirm the first launch.

| System | Packages | First launch |
|---|---|---|
| Linux x86_64 and aarch64, glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36 and later) | `.deb`, `.rpm`, `.AppImage`, `.tar.gz` | The `.deb` and `.rpm` add ShotCraft to the app menu. Make the AppImage executable (`chmod +x`) and run it. The `.tar.gz` holds `bin/shotcraft` and its `share/` files. |
| Windows 10 and 11, x64 and arm64 | `.msi` installer, `.zip` | When SmartScreen says "Windows protected your PC", choose More info, then Run anyway. The installer adds ShotCraft to the Start menu. |
| macOS 11 or later, Apple silicon and Intel | `.dmg` | Drag ShotCraft to Applications and open it. When macOS says it cannot verify the app, open System Settings, Privacy & Security, and choose Open Anyway. Then click Allow in ShotCraft's window, so that it may take pictures of the screen. |

ShotCraft runs in the background, with an icon in the menu bar or system tray.
Open it again at any time to see how to take a screenshot and where its icon is.
To start ShotCraft when you log in, turn on Start at login in that window or in Settings, General.
On a Mac this needs macOS 13 or later.

## Building

Build from source with Rust 1.95 or newer (<https://rustup.rs>).

```sh
cargo build --release
```

The binary is `target/release/shotcraft` (`shotcraft.exe` on Windows).
Each platform also needs a C toolchain and, on Linux, some development packages:

- Linux (Debian and Ubuntu package names): `build-essential pkg-config libclang-dev libxcb1-dev libgbm-dev libegl-dev libpipewire-0.3-dev libspa-0.2-dev libwayland-dev`.
- Windows: the MSVC toolchain, with the "Desktop development with C++" workload of the Visual Studio Build Tools (the rustup installer offers it).
  Building for arm64 also needs its optional C++ Clang tools.
- macOS: the Xcode Command Line Tools (`xcode-select --install`).

### Linux desktop integration

`packaging/linux/install.sh` installs the release binary, a desktop entry, the app icons and AppStream metadata into `~/.local` (set `PREFIX` for another location).
The launcher's right-click menu offers the capture modes directly.
`packaging/linux/install.sh --uninstall` removes them again; settings and capture history stay.

## Platform notes

- macOS: ShotCraft needs the Screen Recording permission and asks for it on its first start.
  Click Allow: System Settings opens, and a small card with ShotCraft's icon appears next to it.
  Drag the icon into the list "Screen & System Audio Recording" and enter your password.
  On macOS 11 and 12, the list may be locked: click the padlock below it first.
  Without a mouse, press Return on the card, then turn on ShotCraft in the list.
  From macOS 27.3 on, ShotCraft is in the list already and you only turn it on.
  macOS then restarts ShotCraft.
  The builds are not code-signed yet, so macOS may want the permission again after an update.
  ShotCraft then opens the same window, and Allow removes the old entry from the list first.
  Auto-scroll in scrolling capture also needs Accessibility permission, because it moves the pointer and scrolls.
  To use the Mac's own screenshot keys, Shift+Cmd+3, 4 and 5, choose them on the first start, or choose Use These Keys in Settings, Shortcuts.
  macOS keeps these keys until you turn off its three screenshot shortcuts, so ShotCraft opens that list and takes the keys once they are off.
  If you choose your own shortcuts, include Control or Command: macOS holds back all others while an app protects what you type, such as a terminal with Secure Keyboard Entry.
  VoiceOver uses Control+Option for its own commands, as ShotCraft's default shortcuts do.
  If you use VoiceOver, choose other shortcuts in ShotCraft's settings, or set the VoiceOver modifier to Caps Lock in VoiceOver Utility.
  On its first start, ShotCraft takes over the folder in which the Mac's own tool saves screenshots, if you have chosen one there.
  The capture overlay raises its windows above the menu bar and Dock.
- Wayland: ShotCraft's global shortcuts and window placement need X11.
  On a Wayland session, bind your desktop's shortcuts to the subcommands instead.
  Only X11 (including XWayland, with `WAYLAND_DISPLAY` unset) has been tested.
- Linux drag and drop out of Quick Access speaks XDND; it has been tested with X11 apps.
- Copying on Linux uses the Wayland clipboard in a Wayland session whose compositor offers the data-control protocol, such as sway.
  Everywhere else it needs a local X display with the X-Resource extension, which Xorg, XWayland and Xvfb provide: ShotCraft reports a copy only after confirming it owns the clipboard, so it refuses to copy over `ssh -X` or other network displays, where the X server cannot tell its clients apart.
- The OCR models (about 12 MB) download on first use into the folder shown in Settings, Advanced.

## Layout

```text
crates/doc        document model, tiny-skia rendering, pixel effects, scrolling-capture stitching (no UI, no I/O layout)
crates/engine     screen capture, settings and state, history, OCR, clipboard, save, upload, launching modes, agent operations, connecting agents
crates/ui-egui    every window: overlay, editor, Quick Access, pin, scrolling capture, history, settings, toasts
apps/shotcraft    the binary: CLI, tray daemon and MCP server
assets/app-icon   the app icon (SVG master and generated theme PNGs)
assets/welcome    the pictures of the first start (SVG masters and generated PNGs)
packaging         icon generation, the Linux desktop entry and installer, and the release packages for each platform
```

See [`AGENTS.md`](AGENTS.md) for the rules the code follows and [`CONTRIBUTING.md`](CONTRIBUTING.md) for how to contribute.
Report bugs and request features in the [issue tracker](https://github.com/mmartinez/shotcraft/issues).

## License

MIT OR Apache-2.0, at your option.
See [`NOTICE`](NOTICE) for the bundled third-party material, [`ATTRIBUTION.md`](ATTRIBUTION.md) for the per-file list, and [`THIRD-PARTY-LICENSES.md`](THIRD-PARTY-LICENSES.md) for the licenses of the Rust crates compiled into the app.

Contributions are dual-licensed the same way; see [`CONTRIBUTING.md`](CONTRIBUTING.md#license).
To report a vulnerability, see [`SECURITY.md`](SECURITY.md).
