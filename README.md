> [!IMPORTANT]
> Remove this line to confirm you've reviewed this PR before submitting.
# Difft

[![CI](https://github.com/timhagel/zed-diff/actions/workflows/run_tests.yml/badge.svg)](https://github.com/timhagel/zed-diff/actions/workflows/run_tests.yml)

Difft is a stripped-down [Zed](https://zed.dev) fork focused on reviewing T3 Code worktrees. It keeps the editor and git/diff tooling, drops the built-in agent UI, and wires diffs into T3 threads.

Fork: [timhagel/zed-diff](https://github.com/timhagel/zed-diff) (from [zed-industries/zed](https://github.com/zed-industries/zed)).

## What it adds

- **T3 thread switcher** in the title bar, listing T3 projects and their threads. Choosing a thread opens that worktree.
- **Pinned “Changes since &lt;base&gt;”** tab for the active repository.
- **Send Review / Copy Review** on branch and project diffs, with delivery to T3 (`t3 thread send`) or a configured command.
- **Hide test files** in diffs (`git_panel.hide_test_files_diff`), with a toolbar toggle.
- Defaults tuned for this fork (for example Sign In is off in the title bar).

## Shortcuts

| Shortcut | Action |
| --- | --- |
| `Cmd-K` | Open the T3 threads list |
| `Cmd-Enter` | Send review comments from a focused diff |

## Config and data

Difft uses its own paths so settings survive rebuilds:

| Kind | Path |
| --- | --- |
| Settings / keymap | `~/.config/difft/` |
| Application data | `~/Library/Application Support/Difft/` (macOS) |

LSP and language settings can be copied from vanilla Zed’s `~/.config/zed/settings.json` into `~/.config/difft/settings.json`.

## Building

Same as upstream Zed for your platform:

- [macOS](./docs/src/development/macos.md)
- [Linux](./docs/src/development/linux.md)
- [Windows](./docs/src/development/windows.md)

```sh
cargo build -p difft
./target/debug/difft
```

## Licensing

Difft inherits Zed’s licensing: primarily GPL-3.0-or-later, with Apache-2.0 components where marked. See upstream license docs and `script/licenses/` for dependency license handling.
