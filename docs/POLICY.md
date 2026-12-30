# Screenz Administrator Policies

IT administrators can control Screenz on managed Windows computers through Windows Registry policy keys, Group Policy (ADMX/ADML), or Microsoft Intune.

## Scope and Honest Limit

A policy controls the installed Screenz programs. It does not stop a user who runs a different program.

With `DisableSharing` and `DisableUpdateCheck` set, Screenz starts no network request by itself. Two user actions still use the network: deleting an existing shared link (one or two requests to the user's own storage: the picture and, if present, its viewer page), and the Source code, help page and bug report links in Settings, which open the web browser.

The only runtime network calls in Screenz are:
- S3 / R2 sharing in `crates/screenz/src/share/s3.rs` (blocked by `DisableSharing`, except deleting an existing shared link to lower exposure)
- Update checks and downloads in `crates/screenz/src/update/http.rs` (blocked by `DisableUpdateCheck`)

`screenz-cli`, `screenz-mcp`, and the Screenz installer scripts make no network requests at runtime.

## Registry Key Path

Screenz reads policy values from the 64-bit Registry view (`KEY_READ | KEY_WOW64_64KEY`) and never creates or modifies these keys:

- Machine policy: `HKLM\Software\Policies\Screenz`
- User policy: `HKCU\Software\Policies\Screenz`

## Policy Values

All six values use type `REG_DWORD`:

| Value name | Type | Allowed values | Effect when set |
| --- | --- | --- | --- |
| `DisableSharing` | `REG_DWORD` | `0` (off) or non-zero (on) | Blocks all sharing uploads and connection tests from every entry point (History share, capture-and-share, automatic sharing, queued jobs waiting when policy arrives). Does not register the capture-and-share hotkey. Deleting an existing shared link stays allowed. Locks **Settings > Sharing** and shows `"Sharing is turned off by your organization."` |
| `DisableAgentServer` | `REG_DWORD` | `0` (off) or non-zero (on) | Blocks every `screenz-cli mcp` tool call before reading `config.txt`, returning `isError: true` with `"The Screenz agent server is turned off by your organization."` Shows the switch Off and locked in **Settings > AI agents**. |
| `DisableCli` | `REG_DWORD` | `0` (off) or non-zero (on) | Blocks every `screenz-cli` command before any capture, History, or Agent Store access, returning exit code `4` and `"screenz-cli is turned off by your organization."` on `stderr` (with `--json`: `{"error":"policy_disabled","message":"screenz-cli is turned off by your organization."}` on `stderr`). Implies the agent server is turned off. Exceptions that continue to work: `--version`, `--help`, and `screenz-cli policy [--json]`. |
| `DisableUpdateCheck` | `REG_DWORD` | `0` (off) or non-zero (on) | Stops automatic, manual, and tray update checks and downloads. Prevents any downloaded update waiting on disk from being applied. Locks **Settings > Updates** and shows `"Updates are managed by your organization."` Uninstall cleanup of update files stays unchanged. |
| `HistoryMaxItems` | `REG_DWORD` | `10` to `100000` | Caps the maximum number of captures retained in History. |
| `HistoryMaxMegabytes` | `REG_DWORD` | `64` to `1048576` | Caps the maximum total size of History in megabytes (`1 MiB = 1,048,576 bytes`). |

## Evaluation Rules

Screenz follows the rule: **restrictions fail closed, deletion fails safe.**

1. **`Disable*` flags**:
   - Absent or `REG_DWORD 0` = no restriction.
   - Any other present value (any non-zero `REG_DWORD`, or any other registry value type or size such as `REG_SZ`, `REG_QWORD`, or `REG_BINARY`) = restricted.
   - Across `HKLM` and `HKCU`, the most restrictive value wins (logical OR). If both hives set a restriction, `HKLM` is reported as the source.
2. **Unreadable policy key or value**:
   - If `Software\Policies\Screenz` exists in **any** hive (`HKLM` or `HKCU`) but cannot be opened, or a value cannot be read for a reason other than not-found, **all four `Disable*` restrictions turn on** and **all History limits turn off** (including a valid limit from the other hive) for that read, and `unreadable` is reported as `true`.
   - For a `Disable*` value that already has a valid restriction in the other hive (for example `HKLM`), that value reports `state: "on"` with `source: "HKLM"` while `unreadable` remains `true` overall; values without a restriction in the readable hive report `state: "unreadable"` with the unreadable hive as `source`.
3. **History retention limits (`HistoryMaxItems`, `HistoryMaxMegabytes`)**:
   - Only a valid `REG_DWORD` inside the allowed range takes effect.
   - An out-of-range value or wrong value type is ignored and listed in `invalid`; it never causes deletion.
   - Across `HKLM` and `HKCU`, the lower valid value wins.
   - Effective limit = `min(user setting, policy value)` per dimension when user retention is active; when user retention or History is turned off, user dimensions impose no limit and only the policy dimensions apply. Lower user limits stay in effect; the user cannot raise a limit above the policy value.
   - When at least one valid History limit policy is set, History retention is forced on (even if the user turned History or retention off, or if `config.txt` is damaged or unreadable). Eviction uses the existing oldest-first rules unchanged, without a confirmation prompt, and records one count line in the log on the first policy-driven removal pass (no file names).
   - If Screenz settings (`config.txt`) are damaged or unreadable, any valid policy History limit still applies with the user's dimensions treated as no limit (only the policy value applies). Invalid or unreadable policy values, and damaged settings with no policy limit, never evict captures.

## When Policy Changes Take Effect

Screenz never reads policy keys during capture, on the hotkey-to-overlay path, or while drawing UI frames.

- **Gated actions take effect at once:** share upload start (right before the first network byte), update check/download/apply, each History retention pass, every `screenz-cli` invocation, and every `screenz-cli mcp` tool call read the registry fresh.
- **UI, menus, hotkeys, and timers update on refresh:** the GUI keeps one cached policy copy for drawing, tray menus, and capture-path decisions, and refreshes it at startup, on Windows policy/setting change notifications (`WM_SETTINGCHANGE`), when opening **Settings** or switching Settings pages, after any fresh gate read that differs from the cache, or on restart.

When any policy is active or unreadable, **Settings > About** displays:
`Some settings are managed by your organization.`

## Inspecting Effective Policy (`screenz-cli policy`)

Run `screenz-cli policy` (or `screenz-cli policy --json`) to inspect the effective policy and source hives. This command always exits with code `0`, even when `DisableCli` is set, and reads nothing outside the policy keys.

Example JSON output (`screenz-cli policy --json`):

```json
{
  "any": true,
  "unreadable": false,
  "invalid": [],
  "disable_sharing": { "state": "on", "value": true, "source": "HKLM" },
  "disable_agent_server": { "state": "off", "value": false, "source": "none" },
  "disable_cli": { "state": "off", "value": false, "source": "none" },
  "disable_update_check": { "state": "on", "value": true, "source": "HKLM" },
  "history_max_items": { "state": "valid", "value": 500, "source": "HKLM" },
  "history_max_megabytes": { "state": "off", "value": null, "source": "none" }
}
```

Stable JSON keys (all `snake_case`, flat top-level object):
- `any`: Boolean (`true` if any policy restriction, valid History limit, or read error is present).
- `unreadable`: Boolean (`true` if a policy key or value in either hive failed to read with an error other than not-found).
- `invalid`: Array of strings listing registry value names whose data was invalid (wrong type or out of range).
- `disable_sharing`, `disable_agent_server`, `disable_cli`, `disable_update_check`: Objects with:
  - `state`: `"off"`, `"on"`, or `"unreadable"`
  - `value`: Boolean (`false` when `"off"`, `true` when `"on"` or `"unreadable"`)
  - `source`: `"HKLM"`, `"HKCU"`, or `"none"`
- `history_max_items`, `history_max_megabytes`: Objects with:
  - `state`: `"off"`, `"valid"`, `"invalid"`, or `"unreadable"`
  - `value`: Unsigned integer when `state` is `"valid"`, otherwise `null`
  - `source`: `"HKLM"`, `"HKCU"`, or `"none"`

## Group Policy and Intune Templates

Administrative template files are included in this repository:
- `docs/policy/Screenz.admx`
- `docs/policy/en-US/Screenz.adml`

### Group Policy (Local or Active Directory)

1. Copy `Screenz.admx` to `%SystemRoot%\PolicyDefinitions\` (local) or `\\<domain>\SYSVOL\<domain>\Policies\PolicyDefinitions\` (Central Store).
2. Copy `en-US\Screenz.adml` to the matching `en-US\` subfolder.
3. Open Group Policy Management Editor and browse to **Computer Configuration** or **User Configuration** > **Administrative Templates** > **Screenz**.

### Microsoft Intune

1. In the Microsoft Intune admin center, open **Devices** > **Configuration** > **Import ADMX**.
2. Upload `docs/policy/Screenz.admx` and `docs/policy/en-US/Screenz.adml`.
3. Create a configuration profile using **Templates** > **Imported Administrative templates** and configure the values under **Screenz**.
