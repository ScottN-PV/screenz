<!-- This file is the README of the releases repository ScottN-PV/screenz-releases. -->
# Screenz

Screenz is a fast screenshot tool for Windows.

- **Edge widget**: a thin strip at the screen edge that opens at once when you point at it. Drag its center grip to move it along any screen edge.
- **Region capture**: freezes all monitors immediately so you can drag a box and copy the image to the clipboard.
- **Scrolling capture**: captures long pages automatically or as you scroll, with a live preview.
- **History and Editor**: keeps recent captures locally so you can crop, blur, draw arrows and boxes, add text, pick any pixel color from the screen with the eyedropper, and copy either the image (**Copy image**, `Ctrl+C`) or the saved file path (**Copy path**, `Ctrl+Shift+C`, or right-click).
- **Command line (`screenz-cli.exe`)**: installed beside `screenz.exe` (find its full path in **Settings > Capture**, or select **Add screenz-cli to PATH for this user** during setup). Supports `capture` (`--window`, `--hwnd`, `--active`, `--region`, `--monitor`, plus `--max-dim` for full-resolution backing with a downscaled overview), `crop` (full-resolution box crops with `unit`, `permille`, or `px` coordinates and `--pad`), `pages` (overlapping page slices for tall scrolling captures), `last`, and `list` with plain text or `--json` output (including desktop `origin`). CLI captures without `--out` save to a dedicated **Agent Store** (`%LOCALAPPDATA%\Screenz\agent\`, 200 items / 256 MiB / 24-hour TTL) so automated runs never evict your personal History; `last` and `list` read user History by default and accept `--agent` to inspect the Agent Store. See [docs/AGENTS.md](https://github.com/ScottN-PV/screenz/blob/main/docs/AGENTS.md) for copyable AI agent workflows.
- **Smart clipboard (image + file path)**: optional setting in **Settings > Capture** (**Also copy the file path as text**) puts `PNG`, `CF_DIB`, `CF_HDROP`, and `CF_UNICODETEXT` on the clipboard so picture-capable apps (such as PowerPoint and Outlook) paste the image, File Explorer pastes the saved PNG file directly, and text editors and terminals paste the file path.

## Install

1. Open the [Latest release](https://github.com/ScottN-PV/screenz-releases/releases/latest).
2. Download the installer (`Screenz-Setup-*.exe`) from that release page.
3. Run the installer. Screenz installs for your Windows account only and does not require administrator rights. Setup also includes an optional **Add screenz-cli to PATH for this user** task (`HKCU\Environment\Path`).

### If Windows shows "Windows protected your PC"

Screenz is an independent release without a commercial Authenticode code-signing certificate, so Microsoft Defender SmartScreen may show a blue prompt the first time you run the installer:

1. Click **More info**.
2. Click **Run anyway**.

You can verify the download SHA-256 digest against the `sha256` field in `latest.json` on the same release page.

## First start

After the first install, Screenz opens a short Welcome window once to show where the edge widget is, your current hotkeys, and an optional **Start with Windows** switch. You can open it again later from **Settings > About > Show welcome page**, and view the quick reference in **Settings > Help**.

## Update

- Screenz checks this repository for new releases automatically (you can turn this off in **Settings > Updates**).
- Every update manifest (`latest.json`) is signed with an ECDSA P-256 signature (`latest.json.sig`) verified by Screenz before downloading or installing.
- When an update is ready, an amber dot appears on the widget. Click the **Update** badge on the widget or open **Settings > Updates** to install and restart.
- If a new version fails to start after an update, Screenz restores the previous version automatically.

## Uninstall

1. Open Windows **Settings > Apps > Installed apps**.
2. Select **Screenz** and click **Uninstall**.
3. During uninstall, Screenz asks whether to delete or keep your local capture history and settings. Files you exported separately stay in their folders.

## Privacy

- Captures stay on your computer.
- Screenz sends no captures, no telemetry, and no personal data.
- The update check reads two small files (`latest.json` and `latest.json.sig`) from GitHub over HTTPS with cookies and authentication disabled, and sends nothing else. When a verified newer release is found, Screenz downloads the installer (verified by SHA-256) and installs it only when you choose to update.

## License and source

Screenz is free software. The installers on this page, from version 0.12.0, are licensed under the GNU General Public License, version 3 or any later version, unless the release notes state a different license. From version 0.13.0, the installer includes the full `LICENSE` text, which you can also open from **Settings > About**. The source code and license are at [github.com/ScottN-PV/screenz](https://github.com/ScottN-PV/screenz).
