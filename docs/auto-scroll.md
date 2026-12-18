# Automatic scrolling on Windows

Manual scrolling starts after selection. Auto requires a press and release on the pill outside the selection. A full-display selection has no space for interactive controls. It keeps manual scrolling and the existing hotkey and Escape controls.

## Wheel delivery

Screenz posts [WM_MOUSEWHEEL](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-mousewheel) to the window at the centre of the selection. The parameters carry signed screen coordinates and a wheel delta. The pointer stays on the pill. Windows normally routes wheel messages through the focus window and its parents. [PostMessageW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-postmessagew) confirms only that it queued the message. Screenz checks the pixels for movement.

| Application | Evidence and limits |
| --- | --- |
| Chrome and Edge | The [Chromium Windows handler](https://github.com/chromium/chromium/blob/main/ui/views/win/hwnd_message_handler.cc) handles wheel events. [Routing](https://chromium.googlesource.com/chromium/src/+/HEAD/ui/base/win/mouse_wheel_util.h) can change the recipient. A browser build or a page can handle the message differently. |
| Electron | [webContents](https://www.electronjs.org/docs/latest/api/web-contents#contentssendinputeventinputevent) documents an in-app API with a focus requirement. It gives no guarantee for an external wheel post. |
| File Explorer | The [Shell folder view](https://learn.microsoft.com/en-us/windows/win32/api/shobjidl_core/nn-shobjidl_core-ifolderview) gives no contract for a posted wheel message to a child window. |
| Office | The [legacy MSH_MOUSEWHEEL example for Word and Excel](https://learn.microsoft.com/en-us/windows/win32/inputdev/using-mouse-input) shows that a control can decline the message. It gives no guarantee for current Office versions. |
| Classic edit controls | Microsoft documents [EM_LINESCROLL](https://learn.microsoft.com/en-us/windows/win32/controls/em-linescroll) for multiline edits. Screenz sends only wheel messages. The control or parent must handle them. |

Screenz has no live compatibility results for these programs. If the first post gives no movement for 300 ms, Screenz permits a [SendInput](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput) fallback only with the original target in the foreground and the pointer on the pill. One batch moves the pointer to the target, sends a wheel event and restores the pointer. This API has no target window parameter. A foreground or routing change in the interval after the last check remains a risk. Windows can also deliver an earlier post after a pause. The automated test build replaces this fallback path with an error.

## Control and limits

- Auto starts with one notch. It measures the shift per notch and aims for 41% of the moving area. It waits for two quiet refresh periods, up to 850 ms. For forward movements up to 60%, Screenz checks the entire overlap. It requires unique rows and checks for a longer match on repeated pages. A prediction alone cannot decide a tie. Auto pauses before adding an ambiguous step. Identical content can still hide a large jump or give no visible movement.
- Stop, a key, a click or a wheel event returns to manual mode. A delayed click within 700 ms of stopping and the second press of a double-click cannot start Auto. A raw modifier event can pause Auto before Windows delivers the capture hotkey. Screenz consumes the first corresponding trigger as Stop. A second trigger finishes the capture. Escape cancels.
- The window under the centre of the selection must still match the original window and its bounds. Select again to change targets. Screenz checks the desktop, foreground and focus before sending. It refuses elevated foreground and target processes. It checks native window classes up to the root for combo boxes, sliders, spinners and date controls. It does not query UI Automation providers synchronously on the capture thread. A web or custom control can share a window with the rest of the page. Keep the selection centre away from these controls.
- During Auto, raw keyboard, pen and touch-screen input stops the run when Windows delivers a device report. Screenz reads only the device type for these reports. Pen proximity can pause a run. Some devices deliver pointer input only to the application under the contact. Screenz cannot guarantee interruption for those devices. There is no global hook. Plain mouse motion defers a send until Screenz has classified the pending input.
- After loss of overlap, Auto allows up to three shorter reverse steps. Three stationary checks finish the capture. A page that takes longer to load can finish early. Auto pauses after 1,024 requests. The existing 60,000 px, 400 MB and 120 s without progress limits still apply.
- The ignored test `live_auto` checks all output pixels on a 10,000-row document. The test build checks process ownership before each post and replaces the injection path with an error.

## Repeat the tests locally

Run these commands from the workspace root. The first command generates the five synthetic card pages. The second runs 48 sessions per page at 100%, 150% and 200% scale. The last command shows a temporary test window on each display. It posts only to that window.

```powershell
powershell.exe -NoProfile -File crates/screenz-stitch/tests/render-cards.ps1
cargo test -j 1 --release -p screenz --bin screenz -- --ignored auto_card_pages --nocapture --test-threads=1
cargo test -j 1 --release -p screenz --bin screenz -- --ignored live_auto --nocapture --test-threads=1
```
