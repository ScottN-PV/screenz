# Screenz

Screenz is a native Rust screenshot tool for Windows. It freezes displays immediately for region capture, stitches scrolling pages automatically or manually, and keeps a local history with a built-in editor. Captures stay on your computer unless you share them, with no telemetry and no account required.

![Screenz editor](docs/screens/editor-top-bar.png)

Welcome window shown on first install:

![Screenz Welcome window](docs/screens/welcome-100.png)

Built-in quick reference in Settings > Help:

![Screenz Settings Help page](docs/screens/settings-help-100.png)

## Features

- **Edge widget**: a thin strip on any screen edge that opens on hover and can be dragged to any edge or monitor.
- **Region capture**: freezes all monitors immediately using Desktop Duplication and Direct3D 11, then copies the selected region to the clipboard.
- **Scrolling capture**: captures long pages automatically or as you scroll manually, with a live preview, undo support, and overlap verification.
- **Local history and editor**: browse recent captures locally, crop, blur, draw arrows and boxes, add text, pick exact screen colors with an eyedropper magnifier, and copy either the image (**Copy image**, `Ctrl+C`) or the saved file path (**Copy path**, `Ctrl+Shift+C`, or right-click). You can also enable **Also copy the file path as text** in Settings > Capture so image-capable apps (such as PowerPoint and Outlook) paste the picture, text editors paste the saved file path, and File Explorer pastes the saved PNG file directly (`CF_HDROP`).
  - **Make edits permanent**: right-click an edited capture in History or the editor and choose **Make edits permanent…** to replace the capture with its rendered edited picture and permanently delete the original picture, preview thumbnail, edit sidecar, recognized text, and derived Agent Store crops/pages without sending them to the Recycle Bin (if an old file or derived Agent Store item is in use, Screenz retries at the next start). This removes those files from Screenz, but does not securely overwrite disk sectors or SSD flash, and does not change Volume Shadow Copies, backups, cloud-synced copies, earlier Recycle Bin items, copies you saved or shared earlier, or the clipboard.
- **Command line (`screenz-cli.exe`) and local MCP server (`screenz-cli mcp`)**: capture a window (`--window`, `--hwnd`, `--active`), region (`--region`), or display (`--monitor`) with optional `--max-dim` overview, crop full-resolution captures (`crop`), slice tall scrolling captures (`pages`), or query Screenz History (`last`, `list`) and the dedicated Agent Store (`--agent`) with plain text or `--json` output, without needing a running Screenz instance. Add `--text` (or `--text-only`) to `capture` to get the text of a window, the states of its controls, and the position of each element in the picture: password fields are redacted when Screenz reads through Windows UI Automation (text recognition on the picture cannot identify password fields), and text that Screenz recognizes as a secret is replaced by `[secret:<kind>]` markers (this filter cannot find every secret). Also includes an optional local read-only MCP server over `stdio` (`screenz-cli mcp`), off by default until turned on in **Settings > AI agents**. See [docs/AGENTS.md](docs/AGENTS.md) for CLI and MCP setup.
- **Administrator policies**: six Registry policy values under `Software\Policies\Screenz` (machine or user) turn off sharing, the agent server, `screenz-cli`, and the update check, and set limits for History. Group Policy template files are in `docs/policy`. See [docs/POLICY.md](docs/POLICY.md).
- **Optional sharing (own S3 / Cloudflare R2 bucket)**: off by default, with zero network traffic from the resident app when off. Configure your own S3-compatible or Cloudflare R2 bucket in **Settings > Sharing** (credentials stay DPAPI-encrypted on disk and all uploads/deletes run inside an isolated `--share-worker` helper) to share captures on demand from History/Editor or right after capture, with optional static HTML viewer pages (`{id}.html`), pre-flight bucket security checks, durable delete handles (`share-state.json`), clipboard protection, and one-click Undo / Delete shared link.
- **Signed updates**: background update checks (on by default; you can turn them off in Settings > Updates) read a signed manifest (`latest.json` and `latest.json.sig`) from GitHub over HTTPS with cookies and authentication disabled. Screenz downloads a verified newer installer in the background and installs it only when you choose to update.

## Install

1. Select [Download Screenz for Windows](https://screenz.org/download?src=github-readme). The link gives you the newest signed installer, `Screenz-Setup-<version>.exe`, from the [latest release page](https://github.com/ScottN-PV/screenz-releases/releases/latest). You can also download it from that page directly.
2. Run the installer. Screenz installs for the current Windows user (`%LOCALAPPDATA%\Programs\Screenz`) and does not require administrator rights.

Official installers, `screenz.exe`, `screenz-cli.exe`, and the uninstaller are Authenticode-signed with Microsoft Artifact Signing (`Michael Norteman`) and RFC 3161 timestamped. You can also verify the installer SHA-256 hash against the `sha256` field in `latest.json` (signed with ECDSA P-256 in `latest.json.sig`) on the same release page.

The download link above goes through the product page at [screenz.org](https://screenz.org) and counts the download. It sets no cookie and does not store your IP address or user agent; the [privacy page](https://screenz.org/privacy) lists what is counted.

## Build from source

### Prerequisites

- **OS**: Windows 10 or Windows 11 (64-bit, `x86_64-pc-windows-msvc`).
- **Rust toolchain**: `1.100.0` with `clippy` and `rustfmt` (pinned in [rust-toolchain.toml](rust-toolchain.toml); `rustup` installs it automatically).
- **C++ / Windows SDK**: Visual Studio Build Tools with the **Desktop development with C++** workload and a **Windows 10 or 11 SDK** (provides the MSVC linker and `rc.exe` used by `crates/screenz/build.rs` and `crates/screenz-cli/build.rs`).
- **Git**: used by `build.rs` to embed the commit hash in the executable.

### Commands

Clone the repository and run the release build and test suite from the workspace root:

```powershell
git clone https://github.com/ScottN-PV/screenz.git
cd screenz
cargo build -j 1 --locked --release -p screenz -p screenz-cli
cargo test --workspace -j 1 -- --test-threads=2
```

The compiled executables are at `target\release\screenz.exe` and `target\release\screenz-cli.exe`.

To check formatting and lints:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -j 1 -- -D warnings
```

## Crate map

| Path | Role |
| --- | --- |
| `crates/screenz` | Main Windows GUI application: edge widget, tray icon, hotkeys, clipboard, sound, scrolling HUD, local history, editor, eyedropper, optional own-bucket S3/R2 sharing (`--share-worker` + DPAPI credentials), Settings, Welcome window, and signed updater. |
| `crates/screenz-cli` | Standalone console tool (`screenz-cli.exe`): `capture`, `crop`, `pages`, `last`, `list`, and `mcp` (local stdio MCP server) using `screenz-mcp`, `screenz-win`, and `screenz-core` directly. |
| `crates/screenz-core` | Platform-independent image buffers (`Bgra8Image`), pixel helpers, rectangles, and statistics. |
| `crates/screenz-mcp` | Platform-independent pure-Rust MCP protocol core (stdio JSON-RPC 2.0 framing, dual-era `2026-07-28` + legacy negotiation, zero external dependencies). |
| `crates/screenz-stitch` | Scrolling capture stitcher: overlap alignment, stationary/translucent overlay detection, patch masks, and undo history. |
| `crates/screenz-win` | Windows capture and display layer: DXGI Desktop Duplication, Direct3D 11 / DirectComposition overlays, Windows Graphics Capture (used by `screenz-cli` for window capture), GDI capture, DPI, monitor layout, and system event handling. |
| `installer` | Inno Setup script (`Screenz.iss`) and PowerShell packaging, import-audit, and privacy-check scripts. |
| `tools/scroll-corpus` | Synthetic scrolling test fixtures used by `screenz-stitch` and `screenz` tests. The Python fixture-generation scripts (`glass.py`, `render.py`) need Python, Pillow, Playwright, and Microsoft Edge; a normal build and `cargo test --workspace` do not need them. |

## License

Screenz is free software: you can redistribute it and/or modify it under the terms of the GNU General Public License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any later version.

Screenz is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the [GNU General Public License](LICENSE) for more details.

Copyright (C) 2026 Screenz contributors.

- Third-party component notices: [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt)
- Help, bug reports and ideas: [SUPPORT.md](SUPPORT.md)
- How to work with the project: [CONTRIBUTING.md](CONTRIBUTING.md) and the [Screenz Contributor Agreement](CLA.md)
- Name and icon: [TRADEMARKS.md](TRADEMARKS.md)

Source repository: [github.com/ScottN-PV/screenz](https://github.com/ScottN-PV/screenz)  
Binary releases: [github.com/ScottN-PV/screenz-releases](https://github.com/ScottN-PV/screenz-releases)

## How Screenz pays for itself

The Screenz app in this repository is free and open source under the GNU General Public License, version 3 or later. The project does not withdraw this license from versions that it released under it. To pay for the work, the project may later offer optional paid services, for example hosted sharing or team features, or separately licensed editions or components.
