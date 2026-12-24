<p align="center">
  <img src="./docs/epact/logo.svg" width="80" height="80" alt="Epact logo" />
</p>

<h1 align="center">Epact</h1>

<p align="center">A diff reviewer with language servers, built on Zed.</p>

<p align="center">
  <a href="./docs/epact/install.md">Install</a> ·
  <a href="./docs/epact/reviewing.md">Reviewing</a> ·
  <a href="./docs/epact/sending-reviews.md">Sending reviews</a>
</p>

> [!WARNING]
> Epact is alpha software. Expect bugs, and expect settings and the review export format to change without notice.

Epact opens a branch's changes as one diff, with go-to-definition, diagnostics, and formatting from your language servers. Comment on any line, then send the comments to your coding agent.

<p align="center">
  <img src="./docs/epact/comment-demo.gif" width="820" alt="Leaving an inline review comment on a diff and sending it in Epact" />
</p>

## What you get

- **The whole branch in one tab.** Every repository gets a pinned diff against its base branch.
- **Real code intelligence.** Language servers, linters, and formatters work inside the diff.
- **Inline comments.** Comment on a line or a range, then send them all with `Cmd-Enter`.
- **Any agent.** Reviews go to any program on stdin, as Markdown or JSON. [T3 Code](./docs/epact/t3-code.md) support is built in.
- **Fast worktree switching.** `Cmd-K` jumps between worktrees and agent threads.

## Install

Epact is built from source. Follow Zed's setup for [macOS](./docs/src/development/macos.md), [Linux](./docs/src/development/linux.md), or [Windows](./docs/src/development/windows.md), then:

```sh
cargo build -p epact
./target/debug/epact
```

[Install](./docs/epact/install.md) covers settings paths and reusing your Zed language servers.

## Documentation

- [Install](./docs/epact/install.md)
- [Reviewing](./docs/epact/reviewing.md)
- [Reviewing pull requests](./docs/epact/pr-review.md)
- [Sending reviews](./docs/epact/sending-reviews.md)
- [T3 Code](./docs/epact/t3-code.md)

## Donations

Epact has no need for donations right now. If you want to give anyway, [donate to Zed](https://github.com/sponsors/zed-industries).

## License

Epact is a modified version of [Zed](https://github.com/zed-industries/zed), forked in December 2026. The git history records every change. It keeps Zed's licenses: GPL-3.0-or-later ([LICENSE-GPL](./LICENSE-GPL)), with Apache-2.0 components ([LICENSE-APACHE](./LICENSE-APACHE)) where marked in each crate's `Cargo.toml`.

Epact is not affiliated with or endorsed by Zed Industries. "Zed" is their trademark.
