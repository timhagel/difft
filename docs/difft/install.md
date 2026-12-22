# Install

Difft is built from source. Follow Zed's setup for [macOS](../src/development/macos.md), [Linux](../src/development/linux.md), or [Windows](../src/development/windows.md), then:

```sh
cargo build -p difft
./target/debug/difft
```

## Run the tests

Install [cargo-nextest](https://nexte.st/docs/installation/pre-built-binaries/), then:

```sh
cargo nextest run --workspace --no-fail-fast
```

To run one crate's tests, replace `--workspace` with `-p git_ui`.

## Settings

| | Path |
| --- | --- |
| Settings and keymap | `~/.config/difft/` |
| App data (macOS) | `~/Library/Application Support/Difft/` |

These are separate from Zed's, so rebuilding Difft doesn't touch them.

## Reuse your Zed language servers

Copy the `lsp` and `languages` sections from `~/.config/zed/settings.json` into `~/.config/difft/settings.json`.

Language servers only start in trusted projects. To trust new projects without asking, turn on **Trust All Projects By Default** in onboarding.
