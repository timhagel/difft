# T3 Code

If [T3 Code](https://t3.codes) is installed, Difft finds the thread that owns the open worktree.

- **Send Review** posts your comments to that thread.
- `Cmd-K` lists T3 Code projects and their threads. Pick a thread to open its worktree.
- The title bar shows the current thread's title.

Difft reads T3 Code's database read-only. Without T3 Code, `Cmd-K` lists git worktrees instead.

To send only to T3 Code, set `"review_export": { "target": "t3" }`.
