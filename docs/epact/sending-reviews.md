# Sending reviews

**Send Review** (`Cmd-Enter`) sends your comments to an agent. **Copy Review** copies them as Markdown.

To comment on a whole file, hover its header and click **Comment on File**. These comments are sent as `### path (whole file)` in Markdown, and without the line fields (`start_line`, `end_line`, `start_side`, `side`) in JSON.

## Send to a program

Epact writes the review to the program's stdin:

```json
"review_export": {
  "command": { "program": "my-agent", "args": ["review"], "format": "markdown" }
}
```

`format` is `markdown` or `json`. The program runs with `EPACT_REPO_ROOT` and `EPACT_WORKTREE_ROOT` set. Comments are cleared when it exits with status 0, and kept otherwise.

## Choose where reviews go

```json
"review_export": { "target": "auto" }
```

| `target` | Sends to |
| --- | --- |
| `auto` | `command` if set, otherwise [T3 Code](./t3-code.md) |
| `command` | `command` only |
| `t3` | T3 Code only |
| `none` | Nowhere. Hides Send Review |
