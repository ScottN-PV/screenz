<!-- This file is the README of the releases repository ScottN-PV/screenz-releases. -->
# Screenz

Screenz is a fast screenshot tool for Windows.

- **Edge widget**: a thin strip at the screen edge that opens at once when you point at it. Drag its center grip to move it along any screen edge.
- **Region capture**: freezes all monitors immediately so you can drag a box and copy the image to the clipboard.
- **Scrolling capture**: captures long pages automatically or as you scroll, with a live preview.
- **History and Editor**: keeps recent captures locally so you can crop, blur, draw arrows and boxes, add text, pick any pixel color from the screen with the eyedropper, and copy either the image (**Copy image**, `Ctrl+C`) or the saved file path (**Copy path**, `Ctrl+Shift+C`, or right-click). **Make edits permanent…** (right-click an edited capture) replaces the capture with the edited picture and deletes the original picture and its related files without the Recycle Bin.
- **Find captures by their text**: History reads the text in each capture on your computer with the Windows text recognition, and you can search for it (`Ctrl+F`). A frame shows each place of the word in the picture. Text that you blur, cover with a text box, or crop out is not found. On by default; turn it off in **Settings > History** to delete the stored text. Screenz reads the languages that are installed for Windows text recognition.
- **Command line (`screenz-cli.exe`)**: installed beside `screenz.exe` (find its full path in **Settings > Capture**, or select **Add screenz-cli to PATH for this user** during setup). Supports `capture` (`--window`, `--hwnd`, `--active`, `--region`, `--monitor`, plus `--max-dim` for full-resolution backing with a downscaled overview), `crop` (full-resolution box crops with `unit`, `permille`, or `px` coordinates and `--pad`), `pages` (overlapping page slices for tall scrolling captures), `last`, and `list` with plain text or `--json` output (including desktop `origin`). CLI captures without `--out` save to a dedicated **Agent Store** (`%LOCALAPPDATA%\Screenz\agent\`, 200 items / 256 MiB / 24-hour TTL) so automated runs never evict your personal History; `last` and `list` read user History by default and accept `--agent` to inspect the Agent Store. `capture --text` returns the text of a window, the states of its controls, and the position of each element in the picture. See [docs/AGENTS.md](https://github.com/ScottN-PV/screenz/blob/main/docs/AGENTS.md) for copyable AI agent workflows.
- **Optional local MCP server for AI agents (`screenz-cli mcp`)**: off by default. When you turn it on in **Settings > AI agents**, an AI client that you connect (for example Claude Code, Claude Desktop, Cursor, or VS Code) can take screenshots, read the text of a window, and read your captures with five tools over `stdio`. The server opens no network port, uploads nothing, saves only to the Agent Store, and never changes your History or settings. When a capture has edits (blur, crop, marks), an agent gets only the edited picture. See [docs/AGENTS.md](https://github.com/ScottN-PV/screenz/blob/main/docs/AGENTS.md) for the setup of each client.
- **Optional sharing (own S3 / Cloudflare R2 bucket)**: off by default, with zero network activity from the resident app when off. Configure your own S3-compatible or Cloudflare R2 bucket in **Settings > Sharing** (credentials are stored encrypted via Windows DPAPI and all uploads/deletes run inside an isolated `--share-worker` process) to share captures on demand or right after capture, with optional static HTML viewer pages (`{id}.html`), durable delete handles, and one-click Undo / Delete shared link.
- **Smart clipboard (image + file path)**: optional setting in **Settings > Capture** (**Also copy the file path as text**) puts `PNG`, `CF_DIB`, `CF_HDROP`, and `CF_UNICODETEXT` on the clipboard so picture-capable apps (such as PowerPoint and Outlook) paste the image, File Explorer pastes the saved PNG file directly, and text editors and terminals paste the file path.
- **Administrator policies**: Registry policy values under `Software\Policies\Screenz` turn off sharing, the agent server, `screenz-cli`, and the update check, and set limits for History. See [docs/POLICY.md](https://github.com/ScottN-PV/screenz/blob/main/docs/POLICY.md).

## Install

1. Select [Download Screenz for Windows](https://screenz.org/download?src=github-releases). The link gives you the newest signed installer (`Screenz-Setup-*.exe`) from the [Latest release](https://github.com/ScottN-PV/screenz-releases/releases/latest). You can also download it from that release page directly.
2. Run the installer. Screenz installs for your Windows account only and does not require administrator rights. Setup also includes an optional **Add screenz-cli to PATH for this user** task (`HKCU\Environment\Path`).

The download link above goes through the product page at [screenz.org](https://screenz.org) and counts the download. It sets no cookie and does not store your IP address or user agent; the [privacy page](https://screenz.org/privacy) lists what is counted.

### Verification and code signing

Official Screenz installers, `screenz.exe`, `screenz-cli.exe`, and the uninstaller are Authenticode-signed with Microsoft Artifact Signing (`Michael Norteman`) and RFC 3161 timestamped. You can also verify the download SHA-256 digest against the `sha256` field in `latest.json` (signed with ECDSA P-256 in `latest.json.sig`) on the same release page.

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

- Captures stay on your computer unless you explicitly configure and share them to your own S3 / R2 bucket (off by default; zero network traffic from the resident app).
- The optional local MCP server (off by default) gives screenshots and captures from History to the AI client that you connect. That client can send them to its AI service. Screenz itself uploads nothing for this function.
- The window text that an agent asks for goes to that agent only. Screenz does not store it. When Screenz reads a window through Windows UI Automation, a password field shows `<redacted>`. Text recognition on the picture cannot identify password fields. Text that Screenz recognizes as a secret (keys, tokens, passwords) is replaced by a marker. This filter cannot find every secret.
- The text search stores the recognized text of each capture in a small file beside that capture, on your computer only. Screenz sends this text nowhere. When you turn off **Settings > History > Find captures by their text**, Screenz deletes these files.
- Screenz sends no telemetry and no personal data.
- The update check reads two small files (`latest.json` and `latest.json.sig`) from GitHub over HTTPS with cookies and authentication disabled, and sends nothing else. When a verified newer release is found, Screenz downloads the installer (verified by SHA-256) and installs it only when you choose to update.

## License and source

Screenz is free software. The installers on this page, from version 0.12.0, are licensed under the GNU General Public License, version 3 or any later version, unless the release notes state a different license. From version 0.13.0, the installer includes the full `LICENSE` text, which you can also open from **Settings > About**. The source code and license are at [github.com/ScottN-PV/screenz](https://github.com/ScottN-PV/screenz).
