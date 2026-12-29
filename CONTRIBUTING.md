# Working with the Screenz project

Screenz is open source under the GNU General Public License, version 3 or later. One person maintains it. This page tells you how to get help, report a problem, suggest an idea, or offer a code change in a way that the project can keep up with.

## Where things go

| You have | Use |
| --- | --- |
| A bug that you can reproduce | A [bug report](https://github.com/ScottN-PV/screenz/issues/new?template=bug_report.yml) |
| A question about how to use Screenz, its license, or its name and icon | [Discussions, Q&A](https://github.com/ScottN-PV/screenz/discussions/categories/q-a) |
| An idea or a request | [Discussions, Ideas](https://github.com/ScottN-PV/screenz/discussions/categories/ideas) |
| A security problem | A [private report](https://github.com/ScottN-PV/screenz/security/advisories/new), never a public post |

Issues are the work list of the project. They are for bugs that can be reproduced. A question or an idea that arrives as an issue is moved to Discussions or closed with a pointer.

## What to expect

- One person reads new reports and discussions when time permits, often in one weekly session. It can take longer, and not every post gets a reply. There is no guaranteed response time.
- Before you post, search the open issues and discussions. If your bug is there, add a thumbs-up reaction to the issue. If your idea or question is there, select the upvote arrow of the discussion. Please do not add a "+1" comment.
- Upvotes on an idea help to decide what is built next. An open idea is not a promise and has no date.
- Some ideas do not fit a small, fast, local tool. The maintainer says so and closes them. This is not a judgment of you or of the idea.
- There is no support by e-mail or direct message. For a security problem, use the [private report form](https://github.com/ScottN-PV/screenz/security/advisories/new).

## A good bug report

Use the bug form. Give the Screenz version (Settings > About), the Windows version, your display setup (resolution, scaling, number of monitors), and the exact steps. Do not attach captures that show personal information, credentials, or private documents. If the steps are missing, the maintainer can ask for them. If you do not answer within 14 days, the report is closed. You can add the steps later and ask to open it again.

## Code changes

Pull requests are turned off in this repository. The public source is published from a separate development tree, so a pull request cannot be merged here. This also keeps review work at a level that one person can do.

You can offer a change in this way:

1. Describe the problem or the idea first, in a bug report or in Discussions. Wait until the maintainer asks for code before you write more than a few lines. This is not a promise that your code will be used. Large features are usually written by the maintainer.
2. When the maintainer asks for the code, post a link to one commit in your fork (with the full commit hash), or attach a `.patch` file, in the same thread.
3. In the same post, write: "I agree to the Screenz Contributor Agreement, version 1.1". Read the [agreement](CLA.md) first. If you change the code later, post the new commit or patch in the same thread. A change without this statement is not used.
4. Name each part that is not your original work, with its source and its license. Say so if an AI tool or another code generator created a substantial part.

If the maintainer decides to use your change, it is applied in the development tree, sometimes in a rewritten form, and published in a later source update. The public commit message credits your GitHub user name for the contribution. If you do not want this, say so in the post that offers the change.

## AI tools

You can use AI tools. A person must understand and test everything that is sent to this project, and must be able to answer questions about it. Reports, ideas, or patches that an automated agent sends without this check can be closed without a reply.

## Build and test

Prerequisites:

- Windows 10 or Windows 11 (x64)
- Rust `1.100.0` with `clippy` and `rustfmt` (pinned in [rust-toolchain.toml](rust-toolchain.toml))
- Visual Studio Build Tools with **Desktop development with C++** and a **Windows 10 or 11 SDK** (`rc.exe` and MSVC linker)
- Git

The optional fixture-generation scripts in `tools\scroll-corpus` (`glass.py`, `render.py`) need Python, Pillow, Playwright, and Microsoft Edge; a normal build and test run do not need them.

Run all commands from the repository root:

```powershell
# Build the release binary
cargo build -j 1 --locked --release -p screenz

# Run the workspace test suite
cargo test --workspace -j 1 -- --test-threads=2
```

Tests that need a visible window on a real display, render sample PNGs into `docs/screens`, run live capture, tray, or scrolling checks, measure handle/latency budgets, saturate CPU, or use locally generated fixtures under `target/` are marked `#[ignore]`. The default `cargo test --workspace` run opens no visible windows, sends no input, plays no sound, and does not write to the real clipboard; some default `screenz-win` and `screenz` tests still need an active Windows display and a Direct3D 11 GPU.

## Style and quality rules

These rules apply to every change, including a patch that you offer:

- **Formatting**: Format all Rust code with `cargo fmt --all` and verify with `cargo fmt --all -- --check`.
- **Linting**: Keep Clippy clean with warnings denied:
  ```powershell
  cargo clippy --workspace --all-targets -j 1 -- -D warnings
  ```
- **Rust edition and toolchain**: Follow Rust edition 2024 and the toolchain pinned in `rust-toolchain.toml`.
- **Tests**: Add or update unit tests for behavioral changes and bug fixes.
- **Minimal dependencies**: `screenz.exe` intentionally depends only on the workspace crates and `windows`. Discuss any new runtime dependency before you add it. A new dependency must have a permissive license that is compatible with GPL version 3, for example MIT, Apache-2.0, or BSD, and needs an entry in `THIRD-PARTY-NOTICES.txt`.
- **Privacy and safety**: Screenz keeps captures local, sends no telemetry, and never collects personal data. Automated tests must never read or modify a user's `%LOCALAPPDATA%\Screenz` or `%APPDATA%\Screenz` data, write to the real clipboard, or open visible windows by default.

## Licensing

Screenz is licensed under the [GNU General Public License, version 3 or (at your option) any later version](LICENSE).

Contributions are accepted under the [Screenz Contributor Agreement](CLA.md). You keep the copyright in your contribution. You give the project owner the right to distribute it under the GNU General Public License and under other license terms. This keeps later license decisions possible, for example a more permissive license, or separately licensed editions that help to pay for the project.

To agree, write "I agree to the Screenz Contributor Agreement, version 1.1" in the post that offers your change. A change without this agreement is not used.
