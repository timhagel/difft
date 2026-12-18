//! Pull request APIs of git forges, independent of any one forge.
//!
//! A [`Forge`] is bound to a single repository. Use [`forge_for_remote`] to
//! get one for a remote URL; it returns `None` for hosts without a supported
//! API.

mod github;

use anyhow::{Result, bail};
use async_trait::async_trait;
use git::{ForgeKind, GitHostingProviderRegistry, parse_git_remote_url};
use http_client::HttpClient;
use std::sync::Arc;
use time::OffsetDateTime;
use url::Url;

pub use github::GithubForge;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullRequestFilter {
    ReviewRequested,
    Authored,
    Open,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForgeUser {
    pub login: String,
    pub avatar_url: Option<Url>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestSummary {
    pub number: u64,
    pub title: String,
    /// `None` when the author's account was deleted.
    pub author: Option<ForgeUser>,
    pub url: Url,
    pub is_draft: bool,
    pub comment_count: u32,
    pub updated_at: OffsetDateTime,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestDetails {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub author: Option<ForgeUser>,
    pub url: Url,
    pub is_draft: bool,
    pub base_ref: String,
    pub head_ref: String,
    pub head_sha: String,
    /// A ref on the base repository's remote that points at the PR's head,
    /// so PRs from forks can be fetched without adding a remote.
    pub fetch_ref: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffSide {
    /// The base version of the file: deleted and unchanged lines.
    Old,
    /// The PR's version of the file: added and unchanged lines.
    New,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewThread {
    /// Opaque ID used to reply to the thread.
    pub id: String,
    pub path: String,
    pub side: DiffSide,
    /// 1-indexed. `None` when the thread is on a single line.
    pub start_line: Option<u32>,
    /// 1-indexed. `None` when the commented lines no longer exist in the PR.
    /// Meaningless when the thread is on the whole file.
    pub line: Option<u32>,
    pub is_on_whole_file: bool,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub comments: Vec<ReviewThreadComment>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewThreadComment {
    pub id: String,
    pub author: Option<ForgeUser>,
    pub body: String,
    pub created_at: OffsetDateTime,
    pub url: Url,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewVerdict {
    Comment,
    Approve,
    RequestChanges,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewReviewComment {
    pub path: String,
    /// `None` comments on the whole file.
    pub lines: Option<CommentLines>,
    pub body: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommentLines {
    /// Side of the diff `start_line` is on.
    pub start_side: DiffSide,
    /// Side of the diff `end_line` is on.
    pub side: DiffSide,
    /// 1-indexed and inclusive.
    pub start_line: u32,
    /// 1-indexed and inclusive. Equals `start_line` for a single line.
    pub end_line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewSubmission {
    /// The commit the comments' line numbers refer to.
    pub commit_sha: String,
    pub body: String,
    pub verdict: ReviewVerdict,
    pub comments: Vec<NewReviewComment>,
}

impl ReviewSubmission {
    /// Rejects reviews the forge would refuse, so the user sees why before
    /// anything is sent.
    pub fn validate(&self) -> Result<()> {
        let has_body = !self.body.trim().is_empty();
        match self.verdict {
            ReviewVerdict::RequestChanges if !has_body => {
                bail!("Add a summary to request changes.")
            }
            ReviewVerdict::Comment if !has_body && self.comments.is_empty() => {
                bail!("Add a summary or at least one comment.")
            }
            _ => {}
        }
        for comment in &self.comments {
            if let Some(lines) = comment.lines {
                // Lines on different sides are numbered separately, so only
                // a same-side range can be backwards.
                let is_backwards =
                    lines.start_side == lines.side && lines.start_line > lines.end_line;
                if lines.start_line == 0 || lines.end_line == 0 || is_backwards {
                    bail!(
                        "Comment on {} has an invalid line range {}-{}.",
                        comment.path,
                        lines.start_line,
                        lines.end_line
                    );
                }
            }
            if comment.body.trim().is_empty() {
                match comment.lines {
                    Some(lines) => {
                        bail!("Comment on {}:{} is empty.", comment.path, lines.end_line)
                    }
                    None => bail!("Comment on {} is empty.", comment.path),
                }
            }
        }
        Ok(())
    }
}

#[async_trait]
pub trait Forge: Send + Sync {
    /// Display name of the forge, such as "GitHub".
    fn name(&self) -> String;

    fn pull_request_url(&self, number: u64) -> Url;

    /// Reads a pull request number from what a user typed or pasted: a
    /// number, `#123`, or a link to a pull request in this repository.
    fn parse_pull_request_reference(&self, input: &str) -> Option<u64> {
        parse_pull_request_number(input)
    }

    /// Open pull requests matching `filter`, most recently updated first.
    async fn list_pull_requests(
        &self,
        filter: PullRequestFilter,
    ) -> Result<Vec<PullRequestSummary>>;

    async fn pull_request(&self, number: u64) -> Result<PullRequestDetails>;

    async fn review_threads(&self, number: u64) -> Result<Vec<ReviewThread>>;

    /// Posts a review and returns its URL.
    async fn submit_review(&self, number: u64, review: &ReviewSubmission) -> Result<Url>;

    async fn reply_to_thread(&self, thread_id: &str, body: &str) -> Result<()>;
}

/// Parses `123` or `#123`.
pub fn parse_pull_request_number(input: &str) -> Option<u64> {
    let input = input.trim();
    input
        .strip_prefix('#')
        .unwrap_or(input)
        .parse()
        .ok()
        .filter(|number| *number > 0)
}

/// Returns a forge for the repository at `remote_url`, or `None` when its host
/// has no supported pull request API.
pub fn forge_for_remote(
    provider_registry: Arc<GitHostingProviderRegistry>,
    remote_url: &str,
    http_client: Arc<dyn HttpClient>,
) -> Option<Arc<dyn Forge>> {
    let (provider, remote) = parse_git_remote_url(provider_registry, remote_url)?;
    match provider.forge_kind()? {
        ForgeKind::Github => Some(Arc::new(GithubForge::new(
            provider.name(),
            provider.base_url(),
            remote.owner.to_string(),
            remote.repo.to_string(),
            http_client,
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comment(start_line: u32, end_line: u32, body: &str) -> NewReviewComment {
        NewReviewComment {
            path: "src/main.rs".into(),
            lines: Some(CommentLines {
                start_side: DiffSide::New,
                side: DiffSide::New,
                start_line,
                end_line,
            }),
            body: body.into(),
        }
    }

    fn submission(
        verdict: ReviewVerdict,
        body: &str,
        comments: Vec<NewReviewComment>,
    ) -> ReviewSubmission {
        ReviewSubmission {
            commit_sha: "abc".into(),
            body: body.into(),
            verdict,
            comments,
        }
    }

    #[test]
    fn test_parse_pull_request_number() {
        assert_eq!(parse_pull_request_number("42"), Some(42));
        assert_eq!(parse_pull_request_number(" #42 "), Some(42));
        assert_eq!(parse_pull_request_number("0"), None);
        assert_eq!(parse_pull_request_number("pr 42"), None);
    }

    #[test]
    fn test_validate_review_submission() {
        assert!(
            submission(ReviewVerdict::Approve, "", Vec::new())
                .validate()
                .is_ok()
        );
        assert!(
            submission(ReviewVerdict::Comment, " ", Vec::new())
                .validate()
                .is_err()
        );
        assert!(
            submission(ReviewVerdict::Comment, "", vec![comment(1, 1, "hm")])
                .validate()
                .is_ok()
        );
        assert!(
            submission(ReviewVerdict::RequestChanges, "", vec![comment(1, 1, "hm")])
                .validate()
                .is_err()
        );
        assert!(
            submission(ReviewVerdict::Comment, "", vec![comment(3, 2, "hm")])
                .validate()
                .is_err()
        );
        assert!(
            submission(ReviewVerdict::Comment, "", vec![comment(0, 0, "hm")])
                .validate()
                .is_err()
        );
        assert!(
            submission(ReviewVerdict::Comment, "", vec![comment(1, 1, "")])
                .validate()
                .is_err()
        );
    }
}
