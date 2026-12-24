//! Delivers diff review comments to agents and harnesses.
//!
//! The editor flattens comments into [`ReviewCommentExport`]s. This module
//! formats that list and hands it to a [`ReviewTarget`]:
//!
//! - a user-configured **command** (any CLI agent, hook, or harness)
//! - optional built-in adapters such as **T3 Code** (`t3 thread send`)
//!
//! Prefer configuring `review_export.command` for custom integrations. T3 is
//! one adapter among others, selected when `target` is `t3` or when `auto`
//! finds a linked thread and no command is set.

use crate::diff_multibuffer::DiffMultibuffer;
use anyhow::{Context as _, Result, anyhow, bail};
use editor::{ReviewCommentExport, ReviewCommentSide};
use futures::AsyncWriteExt as _;
use git_ui_core::t3_threads::{self, RepoRoots, T3Thread, normalize_path};
use gpui::{AppContext as _, Context, Entity, SharedString, Subscription, Task, WeakEntity};
use serde::{Deserialize, Serialize};
use settings::{
    RegisterSetting, ReviewExportFormat, ReviewExportTargetKind, Settings, SettingsContent,
};
use std::path::Path;
use ui::prelude::*;
use util::{
    ResultExt as _,
    command::{Stdio, new_command},
};
use workspace::{Toast, Workspace, notifications::NotificationId};

const T3_THREAD_SCAN_LIMIT: usize = 25;
const MAX_ERROR_OUTPUT_CHARS: usize = 600;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ReviewExportCommand {
    pub program: String,
    pub args: Vec<String>,
    pub format: ReviewExportFormat,
}

#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub(crate) struct ReviewExportSettings {
    pub target: ReviewExportTargetKind,
    pub command: Option<ReviewExportCommand>,
}

impl Settings for ReviewExportSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let review_export = content.review_export.clone().unwrap_or_default();
        let command = review_export.command.and_then(|command| {
            let program = command
                .program
                .filter(|program| !program.trim().is_empty())?;
            Some(ReviewExportCommand {
                program,
                args: command.args.unwrap_or_default(),
                format: command.format.unwrap_or_default(),
            })
        });
        Self {
            target: review_export.target.unwrap_or_default(),
            command,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ReviewTarget {
    Command(ReviewExportCommand),
    T3(T3Thread),
}

impl ReviewTarget {
    pub(crate) fn label(&self) -> SharedString {
        match self {
            ReviewTarget::Command(command) => Path::new(&command.program)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| command.program.clone())
                .into(),
            ReviewTarget::T3(thread) if thread.title.is_empty() => "T3 Code".into(),
            ReviewTarget::T3(thread) => format!("T3: {}", thread.title).into(),
        }
    }
}

pub(crate) async fn resolve_target(
    settings: &ReviewExportSettings,
    roots: &RepoRoots,
) -> Result<ReviewTarget> {
    match (settings.target, &settings.command) {
        (ReviewExportTargetKind::None, _) => bail!("Review export is disabled in settings"),
        (ReviewExportTargetKind::Command, None) => {
            bail!("No `review_export.command` is configured")
        }
        (ReviewExportTargetKind::Command | ReviewExportTargetKind::Auto, Some(command)) => {
            Ok(ReviewTarget::Command(command.clone()))
        }
        (ReviewExportTargetKind::T3 | ReviewExportTargetKind::Auto, _) => {
            resolve_t3_thread(roots).await.map(ReviewTarget::T3)
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CliThreadSummary {
    thread_id: String,
    #[serde(default)]
    title: String,
}

#[derive(Deserialize)]
struct CliThreadDetail {
    thread: CliThreadDetailThread,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CliThreadDetailThread {
    worktree_path: Option<String>,
}

async fn resolve_t3_thread(roots: &RepoRoots) -> Result<T3Thread> {
    let t3 = which::which("t3").map_err(|_| anyhow!("t3 CLI not found in PATH"))?;

    if let Ok(thread_id) = std::env::var("T3_THREAD_ID") {
        let thread_id = thread_id.trim();
        if !thread_id.is_empty() {
            return Ok(T3Thread {
                thread_id: thread_id.to_string(),
                title: String::new(),
            });
        }
    }

    // The database is only a fast path for showing a thread title; any failure
    // falls through to the CLI, which is the authoritative source.
    if let Some(thread) = t3_threads::lookup_thread(&t3_threads::default_database_path(), roots)
        .log_err()
        .flatten()
    {
        return Ok(thread);
    }

    let mut project_roots = vec![roots.repo_root.as_path()];
    if roots.worktree_root != roots.repo_root {
        project_roots.push(roots.worktree_root.as_path());
    }
    let mut summaries = None;
    let mut last_error = None;
    for project_root in project_roots {
        let project_root = project_root.to_string_lossy();
        match run_t3_json::<Vec<CliThreadSummary>>(
            &t3,
            &["thread", "list", "--project", &*project_root, "--json"],
        )
        .await
        {
            Ok(found) => {
                summaries = Some(found);
                break;
            }
            Err(error) => last_error = Some(error),
        }
    }
    let Some(summaries) = summaries else {
        return Err(last_error.unwrap_or_else(|| anyhow!("Could not list T3 threads")));
    };

    let mut candidates = Vec::new();
    for summary in summaries.into_iter().take(T3_THREAD_SCAN_LIMIT) {
        let detail = run_t3_json::<CliThreadDetail>(
            &t3,
            &[
                "thread",
                "show",
                &summary.thread_id,
                "--json",
                "--messages",
                "0",
            ],
        )
        .await;
        let Some(detail) = detail.log_err() else {
            continue;
        };
        candidates.push((
            T3Thread {
                thread_id: summary.thread_id,
                title: summary.title,
            },
            detail.thread.worktree_path,
        ));
    }
    pick_t3_thread(candidates, roots)
}

/// Chooses the thread for `roots` from `(thread, worktree_path)` pairs ordered
/// newest first.
///
/// A thread assigned to exactly this worktree always wins. In a linked
/// worktree nothing else is acceptable, so a missing assignment is an error
/// instead of silently landing in another thread. A normal checkout may fall
/// back to its newest unassigned thread.
fn pick_t3_thread(
    candidates: Vec<(T3Thread, Option<String>)>,
    roots: &RepoRoots,
) -> Result<T3Thread> {
    let worktree_root = normalize_path(&roots.worktree_root.to_string_lossy());
    let mut fallback = None;
    for (thread, worktree_path) in candidates {
        match worktree_path.as_deref().map(normalize_path) {
            Some(path) if path == worktree_root => return Ok(thread),
            None if fallback.is_none() => fallback = Some(thread),
            _ => {}
        }
    }
    if roots.is_linked_worktree {
        bail!(
            "No T3 thread assigned to worktree {}",
            roots.worktree_root.display()
        );
    }
    fallback.with_context(|| format!("No T3 thread found for {}", roots.repo_root.display()))
}

async fn run_t3_json<T: serde::de::DeserializeOwned>(t3: &Path, args: &[&str]) -> Result<T> {
    let output = run_command(t3, args, &[], None, None).await?;
    serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "Could not parse output of `t3 {}`",
            args.first().copied().unwrap_or_default()
        )
    })
}

pub(crate) struct CommandOutput {
    pub stdout: Vec<u8>,
}

/// Runs `program`, optionally feeding `stdin` and closing it right after, and
/// turns a non-zero exit into an error that includes the program's stderr.
async fn run_command(
    program: &Path,
    args: &[&str],
    envs: &[(&str, &Path)],
    current_dir: Option<&Path>,
    stdin: Option<&str>,
) -> Result<CommandOutput> {
    run_command_inner(program, args, envs, current_dir, stdin, false).await
}

/// Like [`run_command`], but the program is killed when the returned future
/// is dropped, so dropping its task cancels it.
pub(crate) async fn run_cancellable_command(
    program: &Path,
    args: &[&str],
    envs: &[(&str, &Path)],
    current_dir: Option<&Path>,
    stdin: Option<&str>,
) -> Result<CommandOutput> {
    run_command_inner(program, args, envs, current_dir, stdin, true).await
}

async fn run_command_inner(
    program: &Path,
    args: &[&str],
    envs: &[(&str, &Path)],
    current_dir: Option<&Path>,
    stdin: Option<&str>,
    kill_on_drop: bool,
) -> Result<CommandOutput> {
    let mut command = new_command(program);
    command
        .kill_on_drop(kill_on_drop)
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in envs {
        command.env(key, value);
    }
    if let Some(current_dir) = current_dir {
        command.current_dir(current_dir);
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("Failed to start `{}`", program.display()))?;

    if let Some(stdin) = stdin {
        let mut pipe = child.stdin.take().context("Command did not expose stdin")?;
        // A program that exits without reading stdin closes the pipe; its exit
        // status and stderr below explain why, so a write error is secondary.
        if let Err(error) = pipe.write_all(stdin.as_bytes()).await {
            log::warn!("Writing stdin of `{}` failed: {error}", program.display());
        }
        pipe.close().await.log_err();
        drop(pipe);
    }

    let output = child.output().await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        let name = program
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| program.display().to_string());
        if stderr.is_empty() {
            bail!("`{name}` exited with {}", output.status);
        }
        let excerpt = stderr
            .chars()
            .rev()
            .take(MAX_ERROR_OUTPUT_CHARS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<String>();
        bail!("`{name}` exited with {}: {excerpt}", output.status);
    }
    Ok(CommandOutput {
        stdout: output.stdout,
    })
}

#[derive(Serialize)]
struct JsonReview<'a> {
    repo_root: &'a Path,
    worktree_root: &'a Path,
    comments: &'a [ReviewCommentExport],
}

fn format_review(
    format: ReviewExportFormat,
    roots: &RepoRoots,
    comments: &[ReviewCommentExport],
) -> Result<String> {
    match format {
        ReviewExportFormat::Markdown => Ok(review_to_markdown(comments)),
        ReviewExportFormat::Json => {
            let mut json = serde_json::to_string_pretty(&JsonReview {
                repo_root: &roots.repo_root,
                worktree_root: &roots.worktree_root,
                comments,
            })?;
            json.push('\n');
            Ok(json)
        }
    }
}

fn review_to_markdown(comments: &[ReviewCommentExport]) -> String {
    let mut markdown = String::from("Review comments from Epact:\n");
    for comment in comments {
        markdown.push_str(&format!("\n### {}\n", markdown_location(comment)));
        if !comment.code_excerpt.is_empty() {
            let fence = "`".repeat(longest_backtick_run(&comment.code_excerpt).max(2) + 1);
            markdown.push_str(&format!("{fence}\n{}\n{fence}\n", comment.code_excerpt));
        }
        markdown.push_str(&format!("{}\n", comment.comment));
    }
    markdown
}

/// `path:line` or `path:start-end`. Lines on the old side of the diff are
/// numbered as in the file before the change, so they're marked as removed.
/// Comments on the whole file have no lines.
fn markdown_location(comment: &ReviewCommentExport) -> String {
    let path = &comment.file_path;
    let Some(lines) = comment.lines else {
        return format!("{path} (whole file)");
    };
    let (start, end) = (lines.start_line, lines.end_line);
    match (lines.start_side, lines.side) {
        (ReviewCommentSide::New, ReviewCommentSide::New) if start == end => {
            format!("{path}:{start}")
        }
        (ReviewCommentSide::New, ReviewCommentSide::New) => format!("{path}:{start}-{end}"),
        (ReviewCommentSide::Old, ReviewCommentSide::Old) if start == end => {
            format!("{path}:{start} (removed)")
        }
        (ReviewCommentSide::Old, ReviewCommentSide::Old) => {
            format!("{path}:{start}-{end} (removed)")
        }
        (ReviewCommentSide::Old, ReviewCommentSide::New) => {
            format!("{path}: removed line {start} through line {end}")
        }
        (ReviewCommentSide::New, ReviewCommentSide::Old) => {
            format!("{path}: line {start} through removed line {end}")
        }
    }
}

fn longest_backtick_run(text: &str) -> usize {
    let mut longest = 0;
    let mut current = 0;
    for character in text.chars() {
        if character == '`' {
            current += 1;
            longest = longest.max(current);
        } else {
            current = 0;
        }
    }
    longest
}

/// Delivers the review to the target resolved from `settings`, returning the
/// label of the target it reached.
async fn deliver_review(
    settings: ReviewExportSettings,
    roots: RepoRoots,
    comments: Vec<ReviewCommentExport>,
) -> Result<SharedString> {
    let target = resolve_target(&settings, &roots).await?;
    match &target {
        ReviewTarget::Command(command) => {
            let program = which::which(&command.program)
                .with_context(|| format!("`{}` not found in PATH", command.program))?;
            let payload = format_review(command.format, &roots, &comments)?;
            let args = command.args.iter().map(String::as_str).collect::<Vec<_>>();
            run_command(
                &program,
                &args,
                &[
                    ("EPACT_REPO_ROOT", &roots.repo_root),
                    ("EPACT_WORKTREE_ROOT", &roots.worktree_root),
                ],
                Some(&roots.worktree_root),
                Some(&payload),
            )
            .await?;
        }
        ReviewTarget::T3(thread) => {
            let t3 = which::which("t3").map_err(|_| anyhow!("t3 CLI not found in PATH"))?;
            let payload = review_to_markdown(&comments);
            run_command(
                &t3,
                &["thread", "send", &thread.thread_id, "-"],
                &[],
                None,
                Some(&payload),
            )
            .await?;
        }
    }
    Ok(target.label())
}

struct ReviewExportToast;

/// Owns the "Send Review" state of one diff toolbar: which target the
/// current diff would send to, and an in-flight send.
pub(crate) struct ReviewExportController {
    workspace: WeakEntity<Workspace>,
    diff: Option<WeakEntity<DiffMultibuffer>>,
    is_local: bool,
    target: Option<ReviewTarget>,
    is_sending: bool,
    resolve_task: Option<Task<()>>,
    resolving_roots: Option<RepoRoots>,
    send_task: Option<Task<()>>,
    _diff_subscription: Option<Subscription>,
}

impl ReviewExportController {
    pub(crate) fn new(workspace: WeakEntity<Workspace>) -> Self {
        Self {
            workspace,
            diff: None,
            is_local: false,
            target: None,
            is_sending: false,
            resolve_task: None,
            resolving_roots: None,
            send_task: None,
            _diff_subscription: None,
        }
    }

    pub(crate) fn target(&self) -> Option<&ReviewTarget> {
        self.target.as_ref()
    }

    pub(crate) fn is_sending(&self) -> bool {
        self.is_sending
    }

    #[cfg(test)]
    pub(crate) fn clear_resolved_target_for_test(&mut self) {
        self.target = None;
        self.resolving_roots = None;
        self.resolve_task = None;
    }

    pub(crate) fn set_diff(
        &mut self,
        diff: Option<Entity<DiffMultibuffer>>,
        is_local: bool,
        cx: &mut Context<Self>,
    ) {
        // Read by the caller: the toolbar is attached while the workspace is
        // being updated, so the workspace cannot be read from here.
        let same_diff = match (&self.diff, &diff) {
            (Some(current), Some(next)) => current.entity_id() == next.entity_id(),
            (None, None) => true,
            _ => false,
        };
        if same_diff && self.is_local == is_local {
            // Toolbar refreshes call this repeatedly for the active item.
            // Keep the resolved target so Send Review does not blink out.
            if self.target.is_none() {
                self.resolve(cx);
            }
            return;
        }

        self.is_local = is_local;
        self.diff = diff.as_ref().map(Entity::downgrade);
        self.target = None;
        self.resolve_task = None;
        self.resolving_roots = None;
        // A restored diff has no repository until the project finishes
        // scanning, so resolution has to be retried when it arrives.
        self._diff_subscription = diff.map(|diff| {
            let file_list = diff.read(cx).branch_diff().clone();
            cx.subscribe(&file_list, |this, _, _, cx| this.resolve(cx))
        });
        cx.notify();
        self.resolve(cx);
    }

    fn resolve(&mut self, cx: &mut Context<Self>) {
        let Some(diff) = self.diff.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        let Some((roots, settings)) = self.roots_and_settings(&diff, cx) else {
            return;
        };
        if self.resolving_roots.as_ref() == Some(&roots) {
            return;
        }
        self.resolving_roots = Some(roots.clone());
        self.target = None;
        self.resolve_task = Some(cx.spawn(async move |this, cx| {
            let target = cx
                .background_spawn(async move { resolve_target(&settings, &roots).await })
                .await
                .log_err();
            this.update(cx, |this, cx| {
                this.target = target;
                cx.notify();
            })
            .log_err();
        }));
    }

    fn roots_and_settings(
        &self,
        diff: &Entity<DiffMultibuffer>,
        cx: &mut Context<Self>,
    ) -> Option<(RepoRoots, ReviewExportSettings)> {
        if !self.is_local {
            return None;
        }
        let repository = diff.read(cx).repo(cx)?;
        let roots = RepoRoots::from_repository(repository.read(cx));
        Some((roots, ReviewExportSettings::get_global(cx).clone()))
    }

    pub(crate) fn send(&mut self, cx: &mut Context<Self>) {
        if self.is_sending {
            return;
        }
        let Some(diff) = self.diff.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        let comments = diff.read(cx).review_comments_for_export(cx);
        if comments.is_empty() {
            return;
        }
        let Some((roots, settings)) = self.roots_and_settings(&diff, cx) else {
            self.show_toast(
                "Review export is only available for local projects".to_string(),
                false,
                cx,
            );
            return;
        };

        let comment_ids = comments
            .iter()
            .map(|comment| comment.id)
            .collect::<Vec<_>>();
        let comment_count = comments.len();
        self.is_sending = true;
        cx.notify();
        self.send_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(deliver_review(settings, roots, comments))
                .await;
            this.update(cx, |this, cx| {
                this.is_sending = false;
                match result {
                    Ok(label) => {
                        diff.update(cx, |diff, cx| diff.remove_review_comments(&comment_ids, cx));
                        let noun = if comment_count == 1 {
                            "comment"
                        } else {
                            "comments"
                        };
                        this.show_toast(
                            format!("Sent {comment_count} {noun} to {label}"),
                            true,
                            cx,
                        );
                    }
                    Err(error) => {
                        this.show_toast(
                            format!("Could not send review (comments kept): {error:#}"),
                            false,
                            cx,
                        );
                    }
                }
                cx.notify();
            })
            .log_err();
        }));
    }

    fn show_toast(&self, message: String, autohide: bool, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| {
                let mut toast = Toast::new(NotificationId::unique::<ReviewExportToast>(), message);
                if autohide {
                    toast = toast.autohide();
                }
                workspace.show_toast(toast, cx);
            })
            .log_err();
    }
}

pub(crate) fn render_send_review_button(
    review_count: usize,
    target: &ReviewTarget,
    is_sending: bool,
) -> Button {
    let label = if is_sending {
        "Sending…".to_string()
    } else {
        format!("Send Review ({review_count})")
    };
    Button::new("send-review", label)
        .disabled(is_sending)
        .start_icon(
            Icon::new(IconName::Send)
                .size(IconSize::Small)
                .color(Color::Muted),
        )
        .tooltip(ui::Tooltip::text(format!(
            "Send review comments to {}",
            target.label()
        )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use editor::ReviewCommentLines;
    use std::path::PathBuf;

    fn comment(path: &str, start: u32, end: u32, excerpt: &str, text: &str) -> ReviewCommentExport {
        ReviewCommentExport {
            id: 0,
            file_path: path.to_string(),
            lines: Some(ReviewCommentLines {
                start_line: start,
                end_line: end,
                start_side: ReviewCommentSide::New,
                side: ReviewCommentSide::New,
            }),
            comment: text.to_string(),
            code_excerpt: excerpt.to_string(),
            reply_to_thread: None,
        }
    }

    fn roots(worktree: &str, is_linked_worktree: bool) -> RepoRoots {
        RepoRoots {
            repo_root: PathBuf::from("/repo"),
            worktree_root: PathBuf::from(worktree),
            is_linked_worktree,
        }
    }

    fn thread(id: &str) -> T3Thread {
        T3Thread {
            thread_id: id.to_string(),
            title: format!("title {id}"),
        }
    }

    #[test]
    fn test_markdown_includes_location_excerpt_and_comment() {
        let markdown = review_to_markdown(&[
            comment("src/a.rs", 3, 3, "let a = 1;", "Rename this"),
            comment("src/b.rs", 10, 12, "", "Needs a test"),
        ]);
        assert_eq!(
            markdown,
            "Review comments from Epact:\n\
             \n### src/a.rs:3\n```\nlet a = 1;\n```\nRename this\n\
             \n### src/b.rs:10-12\nNeeds a test\n"
        );
    }

    #[test]
    fn test_markdown_marks_removed_lines() {
        let mut removed = comment("src/a.rs", 4, 5, "", "Still used");
        let lines = removed.lines.as_mut().unwrap();
        lines.start_side = ReviewCommentSide::Old;
        lines.side = ReviewCommentSide::Old;
        let mut mixed = comment("src/a.rs", 4, 6, "", "Moved");
        mixed.lines.as_mut().unwrap().start_side = ReviewCommentSide::Old;
        let markdown = review_to_markdown(&[removed, mixed]);
        assert!(markdown.contains("### src/a.rs:4-5 (removed)\n"));
        assert!(markdown.contains("### src/a.rs: removed line 4 through line 6\n"));
    }

    #[test]
    fn test_markdown_fence_outgrows_backticks_in_excerpt() {
        let markdown =
            review_to_markdown(&[comment("a.md", 1, 1, "```rust\nfn main() {}\n```", "hm")]);
        assert!(markdown.contains("````\n```rust\nfn main() {}\n```\n````\n"));
    }

    #[test]
    fn test_json_format_omits_internal_id_and_includes_roots() {
        let mut on_file = comment("b.rs", 1, 1, "", "Split this");
        on_file.lines = None;
        assert!(review_to_markdown(&[on_file.clone()]).contains("### b.rs (whole file)\nSplit"));
        let json = format_review(
            ReviewExportFormat::Json,
            &roots("/repo", false),
            &[comment("a.rs", 1, 2, "x", "y"), on_file],
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["repo_root"], "/repo");
        assert_eq!(value["worktree_root"], "/repo");
        assert_eq!(value["comments"][0]["file_path"], "a.rs");
        assert_eq!(value["comments"][0]["code_excerpt"], "x");
        assert!(value["comments"][0].get("id").is_none());
        assert_eq!(value["comments"][0]["start_line"], 1);
        assert_eq!(value["comments"][0]["side"], "new");
        assert!(value["comments"][1].get("start_line").is_none());
    }

    #[test]
    fn test_exact_worktree_assignment_wins_over_newer_unassigned_thread() {
        let picked = pick_t3_thread(
            vec![
                (thread("unassigned"), None),
                (thread("other"), Some("/elsewhere".to_string())),
                (thread("mine"), Some("/work/tree/".to_string())),
            ],
            &roots("/work/tree", true),
        )
        .unwrap();
        assert_eq!(picked.thread_id, "mine");
    }

    #[test]
    fn test_linked_worktree_without_assignment_is_an_error() {
        let error = pick_t3_thread(
            vec![(thread("unassigned"), None)],
            &roots("/work/tree", true),
        )
        .unwrap_err();
        assert!(error.to_string().contains("No T3 thread assigned"));
    }

    #[test]
    fn test_root_checkout_falls_back_to_newest_unassigned_thread() {
        let picked = pick_t3_thread(
            vec![
                (thread("assigned"), Some("/work/tree".to_string())),
                (thread("newest"), None),
                (thread("older"), None),
            ],
            &roots("/repo", false),
        )
        .unwrap();
        assert_eq!(picked.thread_id, "newest");
    }

    fn resolve(
        target: ReviewExportTargetKind,
        command: Option<ReviewExportCommand>,
    ) -> Result<ReviewTarget> {
        futures::executor::block_on(resolve_target(
            &ReviewExportSettings { target, command },
            &roots("/repo", false),
        ))
    }

    #[test]
    fn test_configured_command_is_used_for_auto_and_command_targets() {
        let command = ReviewExportCommand {
            program: "/usr/local/bin/my-agent".to_string(),
            args: vec!["review".to_string()],
            format: ReviewExportFormat::Json,
        };
        for target in [
            ReviewExportTargetKind::Auto,
            ReviewExportTargetKind::Command,
        ] {
            let resolved = resolve(target, Some(command.clone())).unwrap();
            assert_eq!(resolved, ReviewTarget::Command(command.clone()));
            assert_eq!(resolved.label(), "my-agent");
        }

        let error = resolve(ReviewExportTargetKind::None, Some(command)).unwrap_err();
        assert!(error.to_string().contains("disabled"), "{error}");
        let error = resolve(ReviewExportTargetKind::Command, None).unwrap_err();
        assert!(
            error.to_string().contains("review_export.command"),
            "{error}"
        );
    }

    #[test]
    fn test_settings_ignore_command_with_blank_program() {
        let settings = |program: &str| {
            let content = serde_json::from_value::<SettingsContent>(serde_json::json!({
                "review_export": {
                    "command": { "program": program, "format": "json" }
                }
            }))
            .unwrap();
            ReviewExportSettings::from_settings(&content)
        };
        assert_eq!(settings("  ").command, None);
        assert_eq!(
            settings("my-agent"),
            ReviewExportSettings {
                target: ReviewExportTargetKind::Auto,
                command: Some(ReviewExportCommand {
                    program: "my-agent".to_string(),
                    args: Vec::new(),
                    format: ReviewExportFormat::Json,
                }),
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_command_receives_stdin_and_environment() {
        let directory = tempfile::tempdir().unwrap();
        let output_path = directory.path().join("out.txt");
        let script = format!(
            "cat > '{}'; echo \"$EPACT_REPO_ROOT|$EPACT_WORKTREE_ROOT\" >> '{}'",
            output_path.display(),
            output_path.display()
        );
        futures::executor::block_on(run_command(
            Path::new("/bin/sh"),
            &["-c", &script],
            &[
                ("EPACT_REPO_ROOT", Path::new("/repo")),
                ("EPACT_WORKTREE_ROOT", Path::new("/work")),
            ],
            Some(directory.path()),
            Some("payload\n"),
        ))
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(output_path).unwrap(),
            "payload\n/repo|/work\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_command_failure_surfaces_stderr() {
        let error = futures::executor::block_on(run_command(
            Path::new("/bin/sh"),
            &["-c", "echo boom >&2; exit 3"],
            &[],
            None,
            Some("ignored"),
        ))
        .map(|_| ())
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("boom"), "{message}");
    }
}
