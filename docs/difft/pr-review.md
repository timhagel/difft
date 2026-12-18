# Reviewing pull requests

Open the **Pull Requests** panel from the status bar to list the repository's open GitHub pull requests: those waiting for your review, your own, or all of them. To open one that isn't listed, run `pull requests: open pull request` and enter its number or link.

Difft reads GitHub with your `gh auth login` token, or `GH_TOKEN` or `GITHUB_TOKEN` if set.

A pull request opens as a diff with its existing review threads. Your checkout doesn't change.

## Run a review agent

Click **Start Review**. The agent's comments appear in the diff, where you can edit or delete them and add your own. Comments on lines outside the diff are listed above it. **Review Again** replaces the agent's comments and keeps yours.

By default the agent is a new [T3 Code](./t3-code.md) thread, in a worktree T3 Code creates. Difft adds the repository to T3 Code if it isn't a project yet.

To run a different agent:

```json
"pr_review": {
  "agent": "command",
  "command": { "program": "claude", "args": ["-p"] }
}
```

The program gets the prompt on stdin and runs in your checkout, which may be on another branch. It writes the review as JSON to the file named by `DIFFT_REVIEW_OUTPUT`; the prompt describes the format.

## Edit the prompt

Click the pencil to edit the review prompt. It's saved as `pr-review-prompt.md` in Difft's config directory, or at `pr_review.prompt_file` if set.

`{{number}}`, `{{title}}`, `{{body}}`, `{{author}}`, `{{url}}`, `{{base_ref}}`, `{{head_ref}}` and `{{head_sha}}` are filled in. To include a skill, put `{{skill:name}}` on its own line. Difft looks in `~/.agents/skills`, then `~/.claude/skills`.

## Limits

Comments and replies stay in the tab. Difft can't submit them to GitHub yet, and closing the tab discards them.
