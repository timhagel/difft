<!--
Solve one underlying problem or change per PR. The same requirements apply to drafts.
Use a clear, imperative PR title with an optional crate prefix (for example, "git_ui: Add whole-file review comments").
-->

## Problem

<!-- Explain the problem or goal in a sentence or two. Include expected behavior and
reproduction steps or platform details where relevant. Link resolved issues with "Closes #123". -->

## Change

<!-- Explain what changed and why. If it spans multiple crates or subsystems,
explain why those changes belong in the same PR. Split independent changes. -->

## Verification

<!-- Describe the focused tests or manual checks you ran (for example, `cargo test -p <crate>`
or manual steps in `cargo build -p epact`) and the observed results. State anything you could
not check. "Tests pass" alone is insufficient; broad workspace-wide checks are not required.

For UI changes, include clear before/after screenshots, or a short recording when motion,
timing, or interaction details matter. Publish longer reports, comparisons, or walkthroughs
to the PR Artifacts tab (`gh pr-artifact publish`), or attach/link them here. Never commit
PR-only assets. -->

## Checklist

- [ ] Built and manually tested in Epact (`cargo build -p epact`)
- [ ] Added or updated focused tests for changed behavior (when applicable)
- [ ] Checked `./script/clippy -p <crate>` and `cargo fmt --check` on touched crates
- [ ] Updated docs in `docs/epact/` if user-facing behavior or settings changed
- [ ] (Optional) Published verification artifacts (screenshots, recordings, walkthroughs, or reports) via `gh pr-artifact publish`

<!-- If you used an agent, end with the model and harness that did the work. -->
