# Reviewing

## Branch diff

Each repository gets a pinned **Changes since `<base>`** tab. Click the base branch in the toolbar to compare against a different one.

The diff loads the first time you open the tab.

## Comments

Hover a line and click **+** in the gutter. Drag to comment on several lines.

To comment with an error or warning from a language server, hover it and click **+** next to the message.

Comments stay until a send succeeds. See [Sending reviews](./sending-reviews.md).

## Test files

The funnel button in the diff toolbar hides test files. Hidden files aren't loaded, so you can't comment on them until you show them again.

Test files are anything in a `test`, `tests`, `__tests__`, `spec`, `specs`, or `e2e` directory, plus files named `test_*`, `*_test`, `*_tests`, `*.test.*`, `*.spec.*`, or `conftest.py`.

To hide them by default:

```json
"git_panel": { "hide_test_files_diff": true }
```

## Shortcuts

| Shortcut | Action |
| --- | --- |
| `Cmd-K` | Switch worktree |
| `Cmd-Enter` | Send review (in a diff) |
