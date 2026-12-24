# Contributing to Epact

All activity in this repository is subject to the [Code of Conduct](./CODE_OF_CONDUCT.md).

## Before you start

- **Report bugs in [issues](https://github.com/timhagel/epact/issues/new/choose).** Search for an existing report first.
- **Discuss larger features first.** Propose the feature in [Ideas](https://github.com/timhagel/epact/discussions/new?category=ideas) before you write the code.
- **Keep each pull request about one thing.** Leave unrelated features and refactoring for another one.

We typically don't merge:

- Features whose complexity outweighs their benefit.
- Giant refactorings.
- Non-trivial changes without tests.
- Style-only code changes that don't alter app logic.
- Generated work whose overarching technical idea the author doesn't understand.

## Build and test

[Install](./docs/epact/install.md) covers building Epact and running the tests. Before you open a pull request:

1. Build Epact and try your change by hand.
2. Run the tests for each crate you touched: `cargo nextest run -p <crate>`.
3. Run `./script/clippy -p <crate>` and `cargo fmt --all -- --check`.

[AGENTS.md](./AGENTS.md) has the coding guidelines and UI copy rules. They apply to people and agents.

## Send a pull request

- Fill in the [pull request template](./.github/pull_request_template.md?plain=1).
- For UI changes, attach screenshots or a recording and work through the [UI/UX checklist](./docs/src/development/ui-checklist.md).
- Update [`docs/epact/`](./docs/epact/) if user-facing behavior or settings changed.

Opening a pull request doesn't guarantee a merge.

## AI use

Coding agents are allowed, including for opening pull requests, if:

- You understand the overarching technical idea behind the change.
- The pull request description ends with the model and harness that did the work.
