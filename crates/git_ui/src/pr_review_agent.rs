//! Runs a review agent on a pull request and parses the comments it returns.
//!
//! The prompt is a user-editable template. Epact appends a fixed contract that
//! says where the code is, how to number lines, and what JSON to return, so
//! editing the template can't break how comments are placed.

use crate::review_export::run_cancellable_command;
use anyhow::{Context as _, Result, anyhow, bail};
use git_forge::{PullRequestDetails, ReviewThread};
use gpui::SharedString;
use serde::Deserialize;
use settings::{PrReviewAgentKind, RegisterSetting, Settings, SettingsContent};
use std::path::{Path, PathBuf};
use util::paths::home_dir;

const PROMPT_FILE_NAME: &str = "pr-review-prompt.md";
const MAX_EXISTING_THREADS_IN_PROMPT: usize = 50;

pub(crate) const DEFAULT_PROMPT: &str = r#"<!--
This prompt is sent to the review agent when you click Start Review.

Variables: {{number}}, {{title}}, {{body}}, {{author}}, {{url}},
{{base_ref}}, {{head_ref}}, {{head_sha}}.

To include one of your skills, write {{skill:name}} on its own line. Epact
replaces it with ~/.agents/skills/name/SKILL.md or ~/.claude/skills/name/SKILL.md.

Comments like this one are not sent.
-->
Review pull request #{{number}}, "{{title}}", by {{author}}.

Description:

{{body}}

Look for bugs, missed edge cases, security problems, and code that will be hard to maintain. Skip style issues that a formatter or linter would catch.

Make each comment specific: say what is wrong, why it matters, and what to change. Only comment where you are confident.
"#;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PrReviewCommand {
    pub program: String,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub(crate) struct PrReviewSettings {
    pub agent: PrReviewAgentKind,
    pub command: Option<PrReviewCommand>,
    pub prompt_file: Option<String>,
}

impl Settings for PrReviewSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let pr_review = content.pr_review.clone().unwrap_or_default();
        let command = pr_review.command.and_then(|command| {
            let program = command
                .program
                .filter(|program| !program.trim().is_empty())?;
            Some(PrReviewCommand {
                program,
                args: command.args.unwrap_or_default(),
            })
        });
        Self {
            agent: pr_review.agent.unwrap_or_default(),
            command,
            prompt_file: pr_review
                .prompt_file
                .filter(|prompt_file| !prompt_file.trim().is_empty()),
        }
    }
}

impl PrReviewSettings {
    pub(crate) fn prompt_path(&self) -> PathBuf {
        match &self.prompt_file {
            Some(prompt_file) => expand_home(prompt_file),
            None => paths::config_dir().join(PROMPT_FILE_NAME),
        }
    }
}

fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => home_dir().join(rest),
        None => PathBuf::from(path),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ReviewAgent {
    T3 { program: PathBuf },
    Command(PrReviewCommand),
}

impl ReviewAgent {
    pub(crate) fn name(&self) -> SharedString {
        match self {
            ReviewAgent::T3 { .. } => "T3 Code".into(),
            ReviewAgent::Command(command) => Path::new(&command.program)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| command.program.clone())
                .into(),
        }
    }
}

pub(crate) fn resolve_agent(settings: &PrReviewSettings) -> Result<ReviewAgent> {
    let t3 = || which::which("t3").ok();
    match settings.agent {
        PrReviewAgentKind::T3 => t3().map(|program| ReviewAgent::T3 { program }).context(
            "The t3 CLI isn't in PATH. Install T3 Code or set `pr_review.agent` to \"command\".",
        ),
        PrReviewAgentKind::Command => settings
            .command
            .clone()
            .map(ReviewAgent::Command)
            .context("No `pr_review.command` is configured. Add one in settings."),
        PrReviewAgentKind::Auto => match t3() {
            Some(program) => Ok(ReviewAgent::T3 { program }),
            None => settings.command.clone().map(ReviewAgent::Command).context(
                "No review agent found. Install T3 Code or set `pr_review.command` in settings.",
            ),
        },
    }
}

/// Reads the prompt template at `path`, or the default one when the file
/// doesn't exist yet.
pub(crate) fn load_prompt_template(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(template) => Ok(template),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(DEFAULT_PROMPT.into()),
        Err(error) => Err(error)
            .with_context(|| format!("Could not read the review prompt at {}", path.display())),
    }
}

/// Creates the prompt file with the default template if it's missing, so it
/// can be opened for editing.
pub(crate) fn ensure_prompt_file(path: &Path) -> Result<()> {
    if path.exists() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Could not create {}", parent.display()))?;
    }
    std::fs::write(path, DEFAULT_PROMPT)
        .with_context(|| format!("Could not create {}", path.display()))
}

pub(crate) fn default_skill_dirs() -> Vec<PathBuf> {
    vec![
        home_dir().join(".agents").join("skills"),
        home_dir().join(".claude").join("skills"),
    ]
}

/// Fills in `{{variable}}` and `{{skill:name}}` placeholders. Values are not
/// scanned again, so a pull request body can't pull in skills or variables.
pub(crate) fn render_prompt(
    template: &str,
    details: &PullRequestDetails,
    skill_dirs: &[PathBuf],
) -> Result<String> {
    let template = strip_html_comments(template);
    let mut rendered = String::with_capacity(template.len());
    let mut rest = template.as_str();
    while let Some(start) = rest.find("{{") {
        rendered.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            rendered.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let name = after_open[..end].trim();
        match placeholder_value(name, details, skill_dirs)? {
            Some(value) => rendered.push_str(&value),
            None => rendered.push_str(&rest[start..start + 2 + end + 2]),
        }
        rest = &after_open[end + 2..];
    }
    rendered.push_str(rest);
    Ok(rendered.trim().to_string())
}

fn placeholder_value(
    name: &str,
    details: &PullRequestDetails,
    skill_dirs: &[PathBuf],
) -> Result<Option<String>> {
    if let Some(skill) = name.strip_prefix("skill:") {
        return load_skill(skill.trim(), skill_dirs).map(Some);
    }
    Ok(Some(match name {
        "number" => details.number.to_string(),
        "title" => details.title.clone(),
        "body" if details.body.trim().is_empty() => "(no description)".to_string(),
        "body" => details.body.clone(),
        "author" => details
            .author
            .as_ref()
            .map(|author| author.login.clone())
            .unwrap_or_else(|| "ghost".to_string()),
        "url" => details.url.to_string(),
        "base_ref" => details.base_ref.clone(),
        "head_ref" => details.head_ref.clone(),
        "head_sha" => details.head_sha.clone(),
        _ => return Ok(None),
    }))
}

fn load_skill(name: &str, skill_dirs: &[PathBuf]) -> Result<String> {
    let is_valid_name = !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "-_.".contains(character));
    if !is_valid_name {
        bail!("`{name}` is not a valid skill name in the review prompt.");
    }
    for skill_dir in skill_dirs {
        let path = skill_dir.join(name).join("SKILL.md");
        match std::fs::read_to_string(&path) {
            Ok(contents) => return Ok(strip_frontmatter(&contents).trim().to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("Could not read {}", path.display()));
            }
        }
    }
    let searched = skill_dirs
        .iter()
        .map(|dir| dir.display().to_string())
        .collect::<Vec<_>>()
        .join(" or ");
    bail!("Skill `{name}` not found in {searched}.")
}

fn strip_frontmatter(contents: &str) -> &str {
    let Some(after_open) = contents
        .strip_prefix("---\n")
        .or_else(|| contents.strip_prefix("---\r\n"))
    else {
        return contents;
    };
    let mut offset = 0;
    for line in after_open.split_inclusive('\n') {
        offset += line.len();
        if line.trim_end() == "---" {
            return &after_open[offset..];
        }
    }
    contents
}

fn strip_html_comments(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        result.push_str(&rest[..start]);
        match rest[start..].find("-->") {
            Some(end) => rest = &rest[start + end + 3..],
            None => {
                rest = "";
            }
        }
    }
    result.push_str(rest);
    result
}

pub(crate) const OUTPUT_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["summary", "comments"],
  "properties": {
    "summary": { "type": "string" },
    "comments": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["path", "side", "start_line", "end_line", "body"],
        "properties": {
          "path": { "type": "string" },
          "side": { "type": "string", "enum": ["old", "new"] },
          "start_line": { "type": "integer", "minimum": 1 },
          "end_line": { "type": "integer", "minimum": 1 },
          "body": { "type": "string" }
        }
      }
    }
  }
}"#;

/// Instructions appended to every prompt. They aren't part of the editable
/// template because placing comments depends on them.
pub(crate) fn review_contract(
    details: &PullRequestDetails,
    forge_name: &str,
    existing_threads: &[ReviewThread],
    agent: &ReviewAgent,
) -> String {
    let number = details.number;
    let base = format!("refs/epact/pull/{number}/base");
    let head = format!("refs/epact/pull/{number}/head");
    let mut contract = format!(
        "\n\n---\n\nEpact instructions:\n\n\
         - Don't post comments, reviews, or anything else to {forge_name}, and don't push or change any branch. Epact shows your review to the user, who decides what to send.\n\
         - The pull request's base is `{base}` and its head is `{head}` ({head_sha}). See its changes with `git diff {base}...{head}`.\n",
        head_sha = details.head_sha,
    );
    match agent {
        ReviewAgent::T3 { .. } => contract.push_str(
            "- Your working directory is checked out at the pull request's head.\n",
        ),
        ReviewAgent::Command(_) => contract.push_str(&format!(
            "- Your working directory is the repository, which may be on another branch. Read files at the head with `git show {head}:<path>`.\n"
        )),
    }
    contract.push_str(
        "- Only comment on lines in that diff. `path` is relative to the repository root. For added or unchanged lines use side \"new\" and line numbers in the head version. For removed lines use side \"old\" and line numbers in the base version. `start_line` and `end_line` are inclusive; use the same number for one line.\n\
         - `body` and `summary` are Markdown. `summary` is your overall verdict in a few sentences.\n",
    );

    let open_threads = existing_threads
        .iter()
        .filter(|thread| !thread.is_resolved && !thread.is_outdated)
        .filter_map(|thread| {
            let location = if thread.is_on_whole_file {
                format!("{} (whole file)", thread.path)
            } else {
                format!("{}:{}", thread.path, thread.line?)
            };
            let first = thread.comments.first()?;
            let excerpt = first.body.lines().next().unwrap_or_default();
            Some(format!(
                "  - {location}: {}\n",
                util::truncate_and_trailoff(excerpt, 120)
            ))
        })
        .take(MAX_EXISTING_THREADS_IN_PROMPT)
        .collect::<String>();
    if !open_threads.is_empty() {
        contract.push_str("- Reviewers already raised these points. Don't repeat them:\n");
        contract.push_str(&open_threads);
    }

    match agent {
        ReviewAgent::T3 { .. } => {
            contract.push_str("- Return your review as JSON matching the output schema.\n");
        }
        ReviewAgent::Command(_) => {
            contract.push_str(
                "- Write your review as JSON to the file named by the `EPACT_REVIEW_OUTPUT` environment variable. If you can't write files, print the JSON as your final message instead. It must match this schema:\n\n```json\n",
            );
            contract.push_str(OUTPUT_SCHEMA);
            contract.push_str("\n```\n");
        }
    }
    contract
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum AgentCommentSide {
    Old,
    New,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct AgentComment {
    pub path: String,
    pub side: AgentCommentSide,
    pub start_line: u32,
    pub end_line: u32,
    pub body: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(crate) struct AgentReview {
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub comments: Vec<AgentComment>,
}

#[derive(Debug)]
pub(crate) struct AgentRun {
    pub review: AgentReview,
    pub thread_id: Option<String>,
}

/// Parses a review from text that is either the JSON itself, or prose that
/// ends with it, possibly in a fenced block.
pub(crate) fn parse_review_output(text: &str) -> Result<AgentReview> {
    let text = text.trim();
    if let Ok(review) = serde_json::from_str::<AgentReview>(text) {
        return Ok(review);
    }
    if let Some(review) =
        last_fenced_json(text).and_then(|block| serde_json::from_str::<AgentReview>(block).ok())
    {
        return Ok(review);
    }
    if let (Some(start), Some(end)) = (text.find('{'), text.rfind('}'))
        && start < end
        && let Ok(review) = serde_json::from_str::<AgentReview>(&text[start..=end])
    {
        return Ok(review);
    }
    bail!("The agent's output didn't contain a review in the expected JSON format.")
}

fn last_fenced_json(text: &str) -> Option<&str> {
    let start = text.rfind("```json")?;
    let after_open = &text[start + "```json".len()..];
    let end = after_open.find("```")?;
    Some(after_open[..end].trim())
}

/// Finds the thread ID and structured output in `t3 thread start --json`
/// output. Field names are matched loosely so a CLI update that nests or
/// renames them still works.
fn parse_t3_output(stdout: &[u8]) -> Result<AgentRun> {
    let value: serde_json::Value = serde_json::from_slice(stdout)
        .context("Could not parse the output of `t3 thread start`")?;
    let thread_id = ["/threadId", "/id", "/thread/threadId", "/thread/id"]
        .into_iter()
        .find_map(|pointer| value.pointer(pointer)?.as_str())
        .map(str::to_string);
    let output = value
        .get("output")
        .context("T3 finished without returning a review.")?;
    let review = match output {
        serde_json::Value::String(text) => parse_review_output(text)?,
        output => serde_json::from_value(output.clone())
            .context("T3 returned a review in an unexpected format")?,
    };
    Ok(AgentRun { review, thread_id })
}

/// T3 only starts threads in folders it knows as projects, so a repository
/// that was never opened in T3 Code is added on its first review.
async fn ensure_t3_project(program: &Path, repository_root: &str) -> Result<()> {
    let lookup = run_cancellable_command(
        program,
        &["thread", "list", "--project", repository_root, "--json"],
        &[],
        None,
        None,
    )
    .await;
    match lookup {
        Ok(_) => Ok(()),
        // The CLI has no exit code or JSON error for a missing project, so
        // its message is the only signal.
        Err(error) if format!("{error:#}").contains("No T3 Code project matches") => {
            run_cancellable_command(
                program,
                &["project", "add", repository_root],
                &[],
                None,
                None,
            )
            .await
            .context("Could not add the repository to T3 Code")?;
            Ok(())
        }
        Err(error) => Err(error),
    }
}

pub(crate) struct ReviewRequest {
    pub agent: ReviewAgent,
    pub prompt: String,
    pub details: PullRequestDetails,
    pub repository_root: PathBuf,
}

/// Runs the agent to completion. Dropping the future stops the agent's
/// process; a T3 thread keeps running in T3 Code.
pub(crate) async fn run_review(request: ReviewRequest) -> Result<AgentRun> {
    let scratch = tempfile::tempdir().context("Could not create a temporary directory")?;
    let schema_path = scratch.path().join("review-schema.json");
    std::fs::write(&schema_path, OUTPUT_SCHEMA)
        .context("Could not write the review output schema")?;
    let repository_root = request.repository_root.to_string_lossy().into_owned();

    match &request.agent {
        ReviewAgent::T3 { program } => {
            let worktree_ref = request.details.head_sha.clone();
            let title = format!(
                "Review #{} {}",
                request.details.number,
                util::truncate_and_trailoff(&request.details.title, 60)
            );
            let schema_path = schema_path.to_string_lossy().into_owned();
            ensure_t3_project(program, &repository_root).await?;
            let output = run_cancellable_command(
                program,
                &[
                    "thread",
                    "start",
                    "--title",
                    &title,
                    "--worktree",
                    &worktree_ref,
                    "--output-schema",
                    &schema_path,
                    "--wait",
                    "--json",
                    &repository_root,
                    "-",
                ],
                &[],
                None,
                Some(&request.prompt),
            )
            .await?;
            parse_t3_output(&output.stdout)
        }
        ReviewAgent::Command(command) => {
            let output_path = scratch.path().join("review.json");
            let args = command.args.iter().map(String::as_str).collect::<Vec<_>>();
            let output = run_cancellable_command(
                Path::new(&command.program),
                &args,
                &[
                    ("EPACT_REVIEW_OUTPUT", output_path.as_path()),
                    ("EPACT_REVIEW_SCHEMA", schema_path.as_path()),
                ],
                Some(Path::new(&repository_root)),
                Some(&request.prompt),
            )
            .await?;
            let written = match std::fs::read_to_string(&output_path) {
                Ok(written) => Some(written),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(anyhow!(error).context("Could not read the agent's review file"));
                }
            };
            let review = match written.filter(|written| !written.trim().is_empty()) {
                Some(written) => parse_review_output(&written)?,
                None => parse_review_output(&String::from_utf8_lossy(&output.stdout))?,
            };
            Ok(AgentRun {
                review,
                thread_id: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use git_forge::{DiffSide, ForgeUser, ReviewThreadComment};
    use pretty_assertions::assert_eq;
    use time::OffsetDateTime;

    fn details() -> PullRequestDetails {
        PullRequestDetails {
            number: 42,
            title: "Fix {{number}} parsing".into(),
            body: "Uses {{skill:secret}} literally".into(),
            author: Some(ForgeUser {
                login: "ada".into(),
                avatar_url: None,
            }),
            url: "https://github.com/octo/repo/pull/42".parse().unwrap(),
            is_draft: false,
            base_ref: "main".into(),
            head_ref: "fix-parsing".into(),
            head_sha: "abc123".into(),
            fetch_ref: "refs/pull/42/head".into(),
        }
    }

    #[test]
    fn test_render_prompt_fills_variables_without_rescanning_values() {
        let rendered = render_prompt(
            "<!-- help {{skill:missing}} -->\n#{{number}} {{ title }} by {{author}}\n{{body}}\n{{unknown}}",
            &details(),
            &[],
        )
        .unwrap();
        assert_eq!(
            rendered,
            "#42 Fix {{number}} parsing by ada\nUses {{skill:secret}} literally\n{{unknown}}"
        );
    }

    #[test]
    fn test_render_prompt_inlines_skills() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(second.path().join("pr-review")).unwrap();
        std::fs::write(
            second.path().join("pr-review").join("SKILL.md"),
            "---\nname: pr-review\ndescription: Reviews\n---\n\n# Review carefully\n",
        )
        .unwrap();
        let skill_dirs = vec![first.path().to_path_buf(), second.path().to_path_buf()];

        let rendered =
            render_prompt("Start\n{{skill:pr-review}}\nEnd", &details(), &skill_dirs).unwrap();
        assert_eq!(rendered, "Start\n# Review carefully\nEnd");

        let error = render_prompt("{{skill:nope}}", &details(), &skill_dirs).unwrap_err();
        assert!(
            error.to_string().starts_with("Skill `nope` not found"),
            "{error}"
        );

        let error = render_prompt("{{skill:../etc}}", &details(), &skill_dirs).unwrap_err();
        assert!(
            error.to_string().contains("not a valid skill name"),
            "{error}"
        );
    }

    #[test]
    fn test_strip_frontmatter() {
        assert_eq!(strip_frontmatter("---\na: b\n---\nBody"), "Body");
        assert_eq!(strip_frontmatter("No frontmatter"), "No frontmatter");
        assert_eq!(strip_frontmatter("---\nunterminated"), "---\nunterminated");
    }

    #[test]
    fn test_parse_review_output() {
        let expected = AgentReview {
            summary: "Looks good".into(),
            comments: vec![AgentComment {
                path: "src/lib.rs".into(),
                side: AgentCommentSide::Old,
                start_line: 3,
                end_line: 4,
                body: "Why remove this?".into(),
            }],
        };
        let json = r#"{"summary":"Looks good","comments":[{"path":"src/lib.rs","side":"old","start_line":3,"end_line":4,"body":"Why remove this?"}]}"#;
        assert_eq!(parse_review_output(json).unwrap(), expected);
        assert_eq!(
            parse_review_output(&format!("Done.\n\n```json\n{json}\n```\n")).unwrap(),
            expected
        );
        assert_eq!(
            parse_review_output(&format!("Here it is: {json}")).unwrap(),
            expected
        );
        assert!(parse_review_output("No review").is_err());
    }

    #[test]
    fn test_parse_t3_output() {
        let run = parse_t3_output(
            br#"{"thread":{"id":"t-1"},"output":{"summary":"Fine","comments":[]}}"#,
        )
        .unwrap();
        assert_eq!(run.thread_id.as_deref(), Some("t-1"));
        assert_eq!(run.review.summary, "Fine");

        let run = parse_t3_output(
            br#"{"threadId":"t-2","output":"```json\n{\"summary\":\"Ok\",\"comments\":[]}\n```"}"#,
        )
        .unwrap();
        assert_eq!(run.thread_id.as_deref(), Some("t-2"));
        assert_eq!(run.review.summary, "Ok");

        assert!(parse_t3_output(br#"{"threadId":"t-3"}"#).is_err());
    }

    #[test]
    fn test_review_contract_lists_open_threads() {
        let thread = |line, is_resolved| ReviewThread {
            id: "T".into(),
            path: "src/lib.rs".into(),
            side: DiffSide::New,
            start_line: None,
            line,
            is_on_whole_file: false,
            is_resolved,
            is_outdated: false,
            comments: vec![ReviewThreadComment {
                id: "C".into(),
                author: None,
                body: format!("Point on {line:?}\nmore"),
                created_at: OffsetDateTime::UNIX_EPOCH,
                url: "https://github.com/octo/repo/pull/42#r1".parse().unwrap(),
            }],
        };
        let contract = review_contract(
            &details(),
            "GitHub",
            &[
                thread(Some(5), false),
                thread(Some(9), true),
                thread(None, false),
            ],
            &ReviewAgent::Command(PrReviewCommand {
                program: "agent".into(),
                args: Vec::new(),
            }),
        );
        assert!(contract.contains("git diff refs/epact/pull/42/base...refs/epact/pull/42/head"));
        assert!(contract.contains("  - src/lib.rs:5: Point on Some(5)\n"));
        assert!(!contract.contains("Some(9)"));
        assert!(contract.contains("EPACT_REVIEW_OUTPUT"));
    }

    #[cfg(unix)]
    #[test]
    fn test_run_review_with_command() {
        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join("agent.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             prompt=$(cat)\n\
             case \"$prompt\" in *'#42'*) ;; *) exit 3 ;; esac\n\
             test -f \"$EPACT_REVIEW_SCHEMA\" || exit 4\n\
             printf '{\"summary\":\"%s\",\"comments\":[]}' \"$(basename \"$PWD\")\" > \"$EPACT_REVIEW_OUTPUT\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let repository_root = directory.path().join("repo");
        std::fs::create_dir(&repository_root).unwrap();

        let run = futures::executor::block_on(run_review(ReviewRequest {
            agent: ReviewAgent::Command(PrReviewCommand {
                program: script.to_string_lossy().into_owned(),
                args: Vec::new(),
            }),
            prompt: "Review #42".into(),
            details: details(),
            repository_root,
        }))
        .unwrap();
        assert_eq!(run.review.summary, "repo");
        assert_eq!(run.thread_id, None);
    }

    #[cfg(unix)]
    #[test]
    fn test_run_review_with_t3_adds_missing_project() {
        let directory = tempfile::tempdir().unwrap();
        let script = directory.path().join("t3");
        let log = directory.path().join("log");
        let marker = directory.path().join("project-added");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 echo \"$1 $2\" >> '{log}'\n\
                 case \"$1 $2\" in\n\
                 'thread list') test -f '{marker}' && echo '[]' && exit 0\n\
                   echo \"No T3 Code project matches '$4'. Pass a project id or a path inside a project.\" >&2; exit 1 ;;\n\
                 'project add') touch '{marker}' ;;\n\
                 'thread start') cat > /dev/null\n\
                   echo '{{\"threadId\":\"t-9\",\"output\":{{\"summary\":\"Done\",\"comments\":[]}}}}' ;;\n\
                 esac\n",
                log = log.display(),
                marker = marker.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();

        let request = || ReviewRequest {
            agent: ReviewAgent::T3 {
                program: script.clone(),
            },
            prompt: "Review".into(),
            details: details(),
            repository_root: directory.path().to_path_buf(),
        };
        let run = futures::executor::block_on(run_review(request())).unwrap();
        assert_eq!(run.thread_id.as_deref(), Some("t-9"));
        assert_eq!(run.review.summary, "Done");
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "thread list\nproject add\nthread start\n"
        );

        std::fs::remove_file(&log).unwrap();
        futures::executor::block_on(run_review(request())).unwrap();
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "thread list\nthread start\n"
        );
    }
}
