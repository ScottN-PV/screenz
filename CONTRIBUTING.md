# Contributing to Screenz

Thank you for your interest in contributing to Screenz.

## Prerequisites

- Windows 10 or Windows 11 (x64)
- Rust `1.100.0` with `clippy` and `rustfmt` (pinned in [rust-toolchain.toml](rust-toolchain.toml))
- Visual Studio Build Tools with **Desktop development with C++** and a **Windows 10 or 11 SDK** (`rc.exe` and MSVC linker)
- Git

The optional fixture-generation scripts in `tools\scroll-corpus` (`glass.py`, `render.py`) need Python, Pillow, Playwright, and Microsoft Edge; a normal build and test run do not need them.

## Building and testing

Run all commands from the repository root:

```powershell
# Build the release binary
cargo build -j 1 --locked --release -p screenz

# Run the workspace test suite
cargo test --workspace -j 1 -- --test-threads=2
```

Tests that need a visible window on a real display, render sample PNGs into `docs/screens`, run live capture, tray, or scrolling checks, measure handle/latency budgets, saturate CPU, or use locally generated fixtures under `target/` are marked `#[ignore]`. The default `cargo test --workspace` run opens no visible windows, sends no input, plays no sound, and does not write to the real clipboard; some default `screenz-win` and `screenz` tests still need an active Windows display and a Direct3D 11 GPU.

## Style and quality rules

- **Formatting**: Format all Rust code with `cargo fmt --all` and verify with `cargo fmt --all -- --check`.
- **Linting**: Keep Clippy clean with warnings denied:
  ```powershell
  cargo clippy --workspace --all-targets -j 1 -- -D warnings
  ```
- **Rust edition and toolchain**: Follow Rust edition 2024 and the toolchain pinned in `rust-toolchain.toml`.
- **Minimal dependencies**: `screenz.exe` intentionally depends only on the workspace crates and `windows`. Discuss any new runtime dependency in an issue before adding it, and update `THIRD-PARTY-NOTICES.txt` if a new runtime crate is approved. A new dependency must have a permissive license that is compatible with GPL version 3, for example MIT, Apache-2.0, or BSD.
- **Privacy and safety**: Screenz keeps captures local, sends no telemetry, and never collects personal data. Automated tests must never read or modify a user's `%LOCALAPPDATA%\Screenz` or `%APPDATA%\Screenz` data, write to the real clipboard, or open visible windows by default.

## Sending a change

1. Fork the repository and create a branch from `main`.
2. Keep commits focused, with one logical change per commit and clear commit messages.
3. Add or update unit tests for behavioral changes and bug fixes.
4. Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -j 1 -- -D warnings`, and `cargo test --workspace -j 1 -- --test-threads=2`.
5. Open a pull request describing what changed, why, and how you tested it.

## Licensing

Screenz is licensed under the [GNU General Public License, version 3 or (at your option) any later version](LICENSE).

Contributions are accepted under the [Screenz Contributor Agreement](CLA.md). You keep the copyright in your contribution. You give the project owner the right to distribute it under the GNU General Public License and under other license terms. This keeps later license decisions possible, for example a more permissive license, or separately licensed editions that help to pay for the project.

To agree, tick the Contributor Agreement box in the pull request form, or write "I agree to the Screenz Contributor Agreement, version 1.0" in the pull request. A pull request without this agreement cannot be merged.
