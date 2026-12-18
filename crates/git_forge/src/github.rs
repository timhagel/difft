use crate::{
    DiffSide, Forge, ForgeUser, NewReviewComment, PullRequestDetails, PullRequestFilter,
    PullRequestSummary, ReviewSubmission, ReviewThread, ReviewThreadComment, ReviewVerdict,
};
use anyhow::{Context as _, Result, anyhow, bail};
use async_trait::async_trait;
use futures::AsyncReadExt as _;
use http_client::{AsyncBody, HttpClient, Method, Request, StatusCode};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use std::sync::Arc;
use time::OffsetDateTime;
use url::Url;
use urlencoding::encode;
use util::ResultExt as _;
use util::command::new_command;

const API_VERSION: &str = "2022-11-28";
const SEARCH_PAGE_SIZE: usize = 50;
/// Each page holds 100 threads, so this covers far more than any PR a person
/// would review by hand while still bounding a misbehaving cursor.
const MAX_THREAD_PAGES: usize = 20;

pub struct GithubForge {
    name: String,
    base_url: Url,
    rest_url: String,
    graphql_url: String,
    owner: String,
    repo: String,
    http_client: Arc<dyn HttpClient>,
    token: Mutex<Option<String>>,
}

impl GithubForge {
    pub fn new(
        name: String,
        base_url: Url,
        owner: String,
        repo: String,
        http_client: Arc<dyn HttpClient>,
    ) -> Self {
        let (rest_url, graphql_url) = if base_url.host_str() == Some("github.com") {
            (
                "https://api.github.com".to_string(),
                "https://api.github.com/graphql".to_string(),
            )
        } else {
            // GitHub Enterprise Server serves its APIs from the web host.
            let base = base_url.as_str().trim_end_matches('/');
            (format!("{base}/api/v3"), format!("{base}/api/graphql"))
        };
        Self {
            name,
            base_url,
            rest_url,
            graphql_url,
            owner,
            repo,
            http_client,
            token: Mutex::new(None),
        }
    }

    #[cfg(test)]
    fn with_token(mut self, token: &str) -> Self {
        self.token = Mutex::new(Some(token.to_string()));
        self
    }

    fn host(&self) -> &str {
        self.base_url.host_str().unwrap_or("github.com")
    }

    fn repo_path(&self) -> String {
        format!("{}/{}", encode(&self.owner), encode(&self.repo))
    }

    async fn token(&self) -> Result<String> {
        if let Some(token) = self.token.lock().clone() {
            return Ok(token);
        }
        let token = discover_token(self.host()).await?;
        *self.token.lock() = Some(token.clone());
        Ok(token)
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        url: &str,
        body: Option<serde_json::Value>,
    ) -> Result<T> {
        let token = self.token().await?;
        let mut builder = Request::builder()
            .method(method)
            .uri(url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", API_VERSION)
            .header("Authorization", format!("Bearer {token}"));
        let body = match body {
            Some(body) => {
                builder = builder.header("Content-Type", "application/json");
                AsyncBody::from(serde_json::to_vec(&body)?)
            }
            None => AsyncBody::default(),
        };
        let mut response = self
            .http_client
            .send(builder.body(body)?)
            .await
            .with_context(|| format!("Could not reach {}", self.name))?;
        let mut bytes = Vec::new();
        response.body_mut().read_to_end(&mut bytes).await?;

        let status = response.status();
        if status == StatusCode::UNAUTHORIZED {
            // The token may have been revoked or rotated; look it up again
            // next time instead of failing until restart.
            *self.token.lock() = None;
            bail!(
                "{} rejected the token. Run `gh auth login --hostname {}` or update GITHUB_TOKEN.",
                self.name,
                self.host()
            );
        }
        if !status.is_success() {
            bail!("{}", error_message(&self.name, status, &bytes));
        }
        serde_json::from_slice(&bytes)
            .with_context(|| format!("Unexpected response from {}", self.name))
    }

    /// Adds file comments to a pending review and submits it. The REST
    /// endpoint that creates reviews only accepts comments on lines.
    async fn finish_pending_review(
        &self,
        review_id: &str,
        file_comments: &[&NewReviewComment],
        event: &str,
        body: &str,
    ) -> Result<()> {
        for comment in file_comments {
            let data: GraphqlAddThreadData = self
                .graphql(
                    ADD_FILE_THREAD_MUTATION,
                    json!({ "reviewId": review_id, "path": comment.path, "body": comment.body }),
                )
                .await
                .with_context(|| format!("Could not comment on {}", comment.path))?;
            // GitHub reports no error for a file outside the pull request; it
            // only leaves the thread out.
            if data
                .add_pull_request_review_thread
                .and_then(|payload| payload.thread)
                .is_none()
            {
                bail!(
                    "Could not comment on {}. The file isn't changed in this pull request.",
                    comment.path
                );
            }
        }
        self.graphql::<serde_json::Value>(
            SUBMIT_REVIEW_MUTATION,
            json!({ "reviewId": review_id, "event": event, "body": body }),
        )
        .await?;
        Ok(())
    }

    async fn graphql<T: DeserializeOwned>(
        &self,
        query: &str,
        variables: serde_json::Value,
    ) -> Result<T> {
        let response: GraphqlResponse<T> = self
            .request(
                Method::POST,
                &self.graphql_url,
                Some(json!({ "query": query, "variables": variables })),
            )
            .await?;
        if !response.errors.is_empty() {
            let messages = response
                .errors
                .into_iter()
                .map(|error| error.message)
                .collect::<Vec<_>>()
                .join(" ");
            bail!("{} returned an error: {messages}", self.name);
        }
        response
            .data
            .ok_or_else(|| anyhow!("{} returned no data", self.name))
    }
}

async fn discover_token(host: &str) -> Result<String> {
    // Same variables and precedence as the `gh` CLI.
    let variables: &[&str] = if host == "github.com" {
        &["GH_TOKEN", "GITHUB_TOKEN"]
    } else {
        &["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"]
    };
    for variable in variables {
        if let Ok(token) = std::env::var(variable) {
            let token = token.trim();
            if !token.is_empty() {
                return Ok(token.to_string());
            }
        }
    }

    let sign_in_hint = format!(
        "Run `gh auth login --hostname {host}`, or set {}.",
        variables[1]
    );
    let gh = which::which("gh").map_err(|_| anyhow!("Not signed in to {host}. {sign_in_hint}"))?;
    let output = new_command(gh)
        .args(["auth", "token", "--hostname", host])
        .output()
        .await
        .context("Could not run `gh auth token`")?;
    let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success() || token.is_empty() {
        bail!("Not signed in to {host}. {sign_in_hint}");
    }
    Ok(token)
}

fn error_message(forge_name: &str, status: StatusCode, body: &[u8]) -> String {
    #[derive(Deserialize)]
    struct ErrorBody {
        message: Option<String>,
        #[serde(default)]
        errors: Vec<serde_json::Value>,
    }

    let mut message = format!("{forge_name} returned {status}");
    let Ok(error) = serde_json::from_slice::<ErrorBody>(body) else {
        return message;
    };
    if let Some(summary) = error.message {
        message.push_str(": ");
        message.push_str(&summary);
    }
    // Validation errors arrive either as plain strings or as objects with a
    // `message`, depending on the endpoint.
    for detail in error.errors {
        let detail = match &detail {
            serde_json::Value::String(text) => Some(text.as_str()),
            other => other.get("message").and_then(|value| value.as_str()),
        };
        if let Some(detail) = detail {
            message.push_str(". ");
            message.push_str(detail);
        }
    }
    message
}

#[derive(Deserialize)]
struct GraphqlResponse<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<GraphqlError>,
}

#[derive(Deserialize)]
struct GraphqlError {
    message: String,
}

#[derive(Deserialize)]
struct RestUser {
    login: String,
    avatar_url: Option<Url>,
}

impl From<RestUser> for ForgeUser {
    fn from(user: RestUser) -> Self {
        ForgeUser {
            login: user.login,
            avatar_url: user.avatar_url,
        }
    }
}

#[derive(Deserialize)]
struct SearchResponse {
    items: Vec<SearchItem>,
}

#[derive(Deserialize)]
struct SearchItem {
    number: u64,
    title: String,
    html_url: Url,
    user: Option<RestUser>,
    #[serde(default)]
    draft: bool,
    comments: u32,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

#[derive(Deserialize)]
struct RestPullRequest {
    number: u64,
    title: String,
    body: Option<String>,
    html_url: Url,
    user: Option<RestUser>,
    #[serde(default)]
    draft: bool,
    head: RestPullRequestRef,
    base: RestPullRequestRef,
}

#[derive(Deserialize)]
struct RestPullRequestRef {
    #[serde(rename = "ref")]
    name: String,
    sha: String,
}

#[derive(Deserialize)]
struct RestReview {
    node_id: String,
    html_url: Url,
}

#[derive(Serialize)]
struct RestReviewRequest<'a> {
    commit_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<&'a str>,
    /// Without an event, GitHub keeps the review pending.
    #[serde(skip_serializing_if = "Option::is_none")]
    event: Option<&'static str>,
    comments: Vec<RestReviewComment<'a>>,
}

#[derive(Serialize)]
struct RestReviewComment<'a> {
    path: &'a str,
    body: &'a str,
    line: u32,
    side: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_side: Option<&'static str>,
}

fn side_name(side: DiffSide) -> &'static str {
    match side {
        DiffSide::Old => "LEFT",
        DiffSide::New => "RIGHT",
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadsData {
    repository: Option<ThreadsRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadsRepository {
    pull_request: Option<ThreadsPullRequest>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadsPullRequest {
    review_threads: ThreadConnection,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadConnection {
    page_info: PageInfo,
    nodes: Vec<GraphqlThread>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphqlThread {
    id: String,
    path: String,
    diff_side: GraphqlSide,
    start_line: Option<u32>,
    line: Option<u32>,
    subject_type: GraphqlSubjectType,
    is_resolved: bool,
    is_outdated: bool,
    comments: GraphqlCommentConnection,
}

#[derive(Deserialize)]
enum GraphqlSide {
    #[serde(rename = "LEFT")]
    Left,
    #[serde(rename = "RIGHT")]
    Right,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum GraphqlSubjectType {
    File,
    Line,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphqlAddThreadData {
    add_pull_request_review_thread: Option<GraphqlAddThreadPayload>,
}

#[derive(Deserialize)]
struct GraphqlAddThreadPayload {
    thread: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct GraphqlCommentConnection {
    nodes: Vec<GraphqlComment>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphqlComment {
    id: String,
    body: String,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    url: Url,
    author: Option<GraphqlUser>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphqlUser {
    login: String,
    avatar_url: Option<Url>,
}

impl From<GraphqlThread> for ReviewThread {
    fn from(thread: GraphqlThread) -> Self {
        ReviewThread {
            id: thread.id,
            path: thread.path,
            side: match thread.diff_side {
                GraphqlSide::Left => DiffSide::Old,
                GraphqlSide::Right => DiffSide::New,
            },
            start_line: thread.start_line,
            line: thread.line,
            is_on_whole_file: thread.subject_type == GraphqlSubjectType::File,
            is_resolved: thread.is_resolved,
            is_outdated: thread.is_outdated,
            comments: thread
                .comments
                .nodes
                .into_iter()
                .map(|comment| ReviewThreadComment {
                    id: comment.id,
                    author: comment.author.map(|author| ForgeUser {
                        login: author.login,
                        avatar_url: author.avatar_url,
                    }),
                    body: comment.body,
                    created_at: comment.created_at,
                    url: comment.url,
                })
                .collect(),
        }
    }
}

const REVIEW_THREADS_QUERY: &str = "
query($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      reviewThreads(first: 100, after: $after) {
        pageInfo { hasNextPage endCursor }
        nodes {
          id path diffSide startLine line subjectType isResolved isOutdated
          comments(first: 100) {
            nodes { id body createdAt url author { login avatarUrl } }
          }
        }
      }
    }
  }
}";

const ADD_FILE_THREAD_MUTATION: &str = "
mutation($reviewId: ID!, $path: String!, $body: String!) {
  addPullRequestReviewThread(
    input: { pullRequestReviewId: $reviewId, path: $path, body: $body, subjectType: FILE }
  ) {
    thread { id }
  }
}";

const SUBMIT_REVIEW_MUTATION: &str = "
mutation($reviewId: ID!, $event: PullRequestReviewEvent!, $body: String) {
  submitPullRequestReview(input: { pullRequestReviewId: $reviewId, event: $event, body: $body }) {
    pullRequestReview { url }
  }
}";

const DELETE_REVIEW_MUTATION: &str = "
mutation($reviewId: ID!) {
  deletePullRequestReview(input: { pullRequestReviewId: $reviewId }) {
    pullRequestReview { id }
  }
}";

const REPLY_TO_THREAD_MUTATION: &str = "
mutation($threadId: ID!, $body: String!) {
  addPullRequestReviewThreadReply(input: { pullRequestReviewThreadId: $threadId, body: $body }) {
    comment { id }
  }
}";

#[async_trait]
impl Forge for GithubForge {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn pull_request_url(&self, number: u64) -> Url {
        let mut url = self.base_url.clone();
        url.set_path(&format!("/{}/{}/pull/{number}", self.owner, self.repo));
        url
    }

    fn parse_pull_request_reference(&self, input: &str) -> Option<u64> {
        if let Some(number) = crate::parse_pull_request_number(input) {
            return Some(number);
        }
        let url = Url::parse(input.trim()).ok()?;
        if url.host_str()? != self.base_url.host_str()? {
            return None;
        }
        let mut segments = url.path_segments()?;
        let owner = segments.next()?;
        let repo = segments.next()?;
        let kind = segments.next()?;
        let number = segments.next()?;
        let is_this_repo =
            owner.eq_ignore_ascii_case(&self.owner) && repo.eq_ignore_ascii_case(&self.repo);
        if !is_this_repo || kind != "pull" {
            return None;
        }
        crate::parse_pull_request_number(number)
    }

    async fn list_pull_requests(
        &self,
        filter: PullRequestFilter,
    ) -> Result<Vec<PullRequestSummary>> {
        let mut query = format!("repo:{}/{} is:pr is:open", self.owner, self.repo);
        match filter {
            PullRequestFilter::ReviewRequested => query.push_str(" review-requested:@me"),
            PullRequestFilter::Authored => query.push_str(" author:@me"),
            PullRequestFilter::Open => {}
        }
        let url = format!(
            "{}/search/issues?q={}&sort=updated&order=desc&per_page={SEARCH_PAGE_SIZE}",
            self.rest_url,
            encode(&query)
        );
        let response: SearchResponse = self.request(Method::GET, &url, None).await?;
        Ok(response
            .items
            .into_iter()
            .map(|item| PullRequestSummary {
                number: item.number,
                title: item.title,
                author: item.user.map(Into::into),
                url: item.html_url,
                is_draft: item.draft,
                comment_count: item.comments,
                updated_at: item.updated_at,
            })
            .collect())
    }

    async fn pull_request(&self, number: u64) -> Result<PullRequestDetails> {
        let url = format!(
            "{}/repos/{}/pulls/{number}",
            self.rest_url,
            self.repo_path()
        );
        let pull_request: RestPullRequest = self.request(Method::GET, &url, None).await?;
        Ok(PullRequestDetails {
            number: pull_request.number,
            title: pull_request.title,
            body: pull_request.body.unwrap_or_default(),
            author: pull_request.user.map(Into::into),
            url: pull_request.html_url,
            is_draft: pull_request.draft,
            base_ref: pull_request.base.name,
            head_ref: pull_request.head.name,
            head_sha: pull_request.head.sha,
            fetch_ref: format!("refs/pull/{number}/head"),
        })
    }

    async fn review_threads(&self, number: u64) -> Result<Vec<ReviewThread>> {
        let mut threads = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..MAX_THREAD_PAGES {
            let data: ThreadsData = self
                .graphql(
                    REVIEW_THREADS_QUERY,
                    json!({
                        "owner": self.owner,
                        "name": self.repo,
                        "number": number,
                        "after": after,
                    }),
                )
                .await?;
            let connection = data
                .repository
                .and_then(|repository| repository.pull_request)
                .ok_or_else(|| anyhow!("Pull request #{number} was not found"))?
                .review_threads;
            threads.extend(connection.nodes.into_iter().map(ReviewThread::from));
            match connection.page_info {
                PageInfo {
                    has_next_page: true,
                    end_cursor: Some(cursor),
                } => after = Some(cursor),
                _ => return Ok(threads),
            }
        }
        log::warn!("Stopped loading review threads for #{number} after {MAX_THREAD_PAGES} pages");
        Ok(threads)
    }

    async fn submit_review(&self, number: u64, review: &ReviewSubmission) -> Result<Url> {
        review.validate()?;
        let event = match review.verdict {
            ReviewVerdict::Comment => "COMMENT",
            ReviewVerdict::Approve => "APPROVE",
            ReviewVerdict::RequestChanges => "REQUEST_CHANGES",
        };
        let file_comments = review
            .comments
            .iter()
            .filter(|comment| comment.lines.is_none())
            .collect::<Vec<_>>();
        let is_pending = !file_comments.is_empty();
        let request = RestReviewRequest {
            commit_id: &review.commit_sha,
            // A pending review gets its body when it's submitted.
            body: (!is_pending).then_some(review.body.as_str()),
            event: (!is_pending).then_some(event),
            comments: review
                .comments
                .iter()
                .filter_map(|comment| {
                    let lines = comment.lines?;
                    // The two sides number lines separately, so a range that
                    // crosses sides is multi-line even when the numbers match.
                    let is_multiline =
                        lines.start_line != lines.end_line || lines.start_side != lines.side;
                    Some(RestReviewComment {
                        path: &comment.path,
                        body: &comment.body,
                        line: lines.end_line,
                        side: side_name(lines.side),
                        start_line: is_multiline.then_some(lines.start_line),
                        start_side: is_multiline.then_some(side_name(lines.start_side)),
                    })
                })
                .collect(),
        };
        let url = format!(
            "{}/repos/{}/pulls/{number}/reviews",
            self.rest_url,
            self.repo_path()
        );
        let created: RestReview = self
            .request(Method::POST, &url, Some(serde_json::to_value(&request)?))
            .await?;
        if !is_pending {
            return Ok(created.html_url);
        }

        let result = self
            .finish_pending_review(&created.node_id, &file_comments, event, &review.body)
            .await;
        if result.is_err() {
            // GitHub allows one pending review per user, so leaving this one
            // behind would make every retry fail.
            self.graphql::<serde_json::Value>(
                DELETE_REVIEW_MUTATION,
                json!({ "reviewId": created.node_id }),
            )
            .await
            .context("Could not delete the unfinished review")
            .log_err();
        }
        result?;
        Ok(created.html_url)
    }

    async fn reply_to_thread(&self, thread_id: &str, body: &str) -> Result<()> {
        if body.trim().is_empty() {
            bail!("Reply is empty.");
        }
        self.graphql::<serde_json::Value>(
            REPLY_TO_THREAD_MUTATION,
            json!({ "threadId": thread_id, "body": body }),
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CommentLines;
    use futures::executor::block_on;
    use http_client::{FakeHttpClient, Response};
    use pretty_assertions::assert_eq;

    struct RecordedRequest {
        method: String,
        uri: String,
        authorization: String,
        body: Option<serde_json::Value>,
    }

    /// A forge whose HTTP client records each request and answers every one
    /// with `status` and `response`.
    fn forge_with_response(
        base_url: &str,
        status: u16,
        response: serde_json::Value,
    ) -> (GithubForge, Arc<Mutex<Vec<RecordedRequest>>>) {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let client = FakeHttpClient::create({
            let recorded = recorded.clone();
            move |mut request| {
                let recorded = recorded.clone();
                let response = response.clone();
                async move {
                    let mut body = Vec::new();
                    request.body_mut().read_to_end(&mut body).await?;
                    recorded.lock().push(RecordedRequest {
                        method: request.method().to_string(),
                        uri: request.uri().to_string(),
                        authorization: request
                            .headers()
                            .get("Authorization")
                            .and_then(|value| value.to_str().ok())
                            .unwrap_or_default()
                            .to_string(),
                        body: serde_json::from_slice(&body).ok(),
                    });
                    Ok(Response::builder()
                        .status(status)
                        .body(AsyncBody::from(response.to_string()))?)
                }
            }
        });
        let forge = GithubForge::new(
            "GitHub".into(),
            Url::parse(base_url).expect("valid test URL"),
            "octo".into(),
            "repo".into(),
            client,
        )
        .with_token("secret");
        (forge, recorded)
    }

    #[test]
    fn test_enterprise_hosts_use_api_paths_on_web_host() {
        let (forge, _) = forge_with_response("https://git.example.com", 200, json!({}));
        assert_eq!(forge.rest_url, "https://git.example.com/api/v3");
        assert_eq!(forge.graphql_url, "https://git.example.com/api/graphql");
        assert_eq!(
            forge.pull_request_url(7).as_str(),
            "https://git.example.com/octo/repo/pull/7"
        );
    }

    #[test]
    fn test_parse_pull_request_reference() {
        let (forge, _) = forge_with_response("https://github.com", 200, json!({}));
        assert_eq!(forge.parse_pull_request_reference("#7"), Some(7));
        assert_eq!(
            forge.parse_pull_request_reference("https://github.com/Octo/Repo/pull/7/files"),
            Some(7)
        );
        assert_eq!(
            forge.parse_pull_request_reference("https://github.com/other/repo/pull/7"),
            None
        );
        assert_eq!(
            forge.parse_pull_request_reference("https://github.com/octo/repo/issues/7"),
            None
        );
        assert_eq!(
            forge.parse_pull_request_reference("https://gitlab.com/octo/repo/pull/7"),
            None
        );
    }

    #[test]
    fn test_list_review_requested_pull_requests() {
        let (forge, recorded) = forge_with_response(
            "https://github.com",
            200,
            json!({ "items": [{
                "number": 12,
                "title": "Fix crash",
                "html_url": "https://github.com/octo/repo/pull/12",
                "user": { "login": "ada", "avatar_url": "https://avatars.example/ada" },
                "draft": true,
                "comments": 3,
                "updated_at": "2026-12-01T10:00:00Z"
            }, {
                "number": 13,
                "title": "Ghost author",
                "html_url": "https://github.com/octo/repo/pull/13",
                "user": null,
                "comments": 0,
                "updated_at": "2026-12-02T10:00:00Z"
            }]}),
        );
        let pull_requests =
            block_on(forge.list_pull_requests(PullRequestFilter::ReviewRequested)).unwrap();

        assert_eq!(pull_requests.len(), 2);
        assert_eq!(pull_requests[0].number, 12);
        assert!(pull_requests[0].is_draft);
        assert_eq!(pull_requests[0].comment_count, 3);
        assert_eq!(
            pull_requests[0]
                .author
                .as_ref()
                .map(|author| author.login.as_str()),
            Some("ada")
        );
        assert_eq!(pull_requests[1].author, None);
        assert!(!pull_requests[1].is_draft);

        let recorded = recorded.lock();
        assert_eq!(recorded[0].method, "GET");
        assert_eq!(recorded[0].authorization, "Bearer secret");
        assert!(
            recorded[0]
                .uri
                .starts_with("https://api.github.com/search/issues?q=")
        );
        assert!(recorded[0].uri.contains(&*encode(
            "repo:octo/repo is:pr is:open review-requested:@me"
        )));
    }

    #[test]
    fn test_pull_request_details() {
        let (forge, _) = forge_with_response(
            "https://github.com",
            200,
            json!({
                "number": 12,
                "title": "Fix crash",
                "body": null,
                "html_url": "https://github.com/octo/repo/pull/12",
                "user": { "login": "ada", "avatar_url": null },
                "draft": false,
                "head": { "ref": "fix-crash", "sha": "abc123" },
                "base": { "ref": "main", "sha": "def456" }
            }),
        );
        let details = block_on(forge.pull_request(12)).unwrap();
        assert_eq!(details.body, "");
        assert_eq!(details.base_ref, "main");
        assert_eq!(details.head_ref, "fix-crash");
        assert_eq!(details.head_sha, "abc123");
        assert_eq!(details.fetch_ref, "refs/pull/12/head");
    }

    #[test]
    fn test_review_threads() {
        let (forge, recorded) = forge_with_response(
            "https://github.com",
            200,
            json!({ "data": { "repository": { "pullRequest": { "reviewThreads": {
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": [{
                    "id": "T_1",
                    "path": "src/lib.rs",
                    "diffSide": "LEFT",
                    "startLine": 3,
                    "line": 5,
                    "subjectType": "LINE",
                    "isResolved": true,
                    "isOutdated": false,
                    "comments": { "nodes": [{
                        "id": "C_1",
                        "body": "Why was this removed?",
                        "createdAt": "2026-12-01T10:00:00Z",
                        "url": "https://github.com/octo/repo/pull/12#discussion_r1",
                        "author": null
                    }]}
                }]
            }}}}}),
        );
        let threads = block_on(forge.review_threads(12)).unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].side, DiffSide::Old);
        assert_eq!(threads[0].start_line, Some(3));
        assert_eq!(threads[0].line, Some(5));
        assert!(!threads[0].is_on_whole_file);
        assert!(threads[0].is_resolved);
        assert_eq!(threads[0].comments[0].author, None);

        let recorded = recorded.lock();
        assert_eq!(recorded[0].uri, "https://api.github.com/graphql");
        let variables = &recorded[0].body.as_ref().unwrap()["variables"];
        assert_eq!(variables["number"], 12);
        assert_eq!(variables["after"], serde_json::Value::Null);
    }

    #[test]
    fn test_graphql_errors_are_reported() {
        let (forge, _) = forge_with_response(
            "https://github.com",
            200,
            json!({ "data": null, "errors": [{ "message": "Could not resolve to a node" }] }),
        );
        let error = block_on(forge.reply_to_thread("T_1", "Thanks")).unwrap_err();
        assert!(error.to_string().contains("Could not resolve to a node"));
    }

    #[test]
    fn test_submit_review_sends_sides_and_ranges() {
        let (forge, recorded) = forge_with_response(
            "https://github.com",
            200,
            json!({
                "node_id": "R_1",
                "html_url": "https://github.com/octo/repo/pull/12#pullrequestreview-1"
            }),
        );
        let review = ReviewSubmission {
            commit_sha: "abc123".into(),
            body: "Looks close".into(),
            verdict: ReviewVerdict::RequestChanges,
            comments: vec![
                NewReviewComment {
                    path: "src/lib.rs".into(),
                    lines: Some(CommentLines {
                        start_side: DiffSide::New,
                        side: DiffSide::New,
                        start_line: 4,
                        end_line: 4,
                    }),
                    body: "Handle the error".into(),
                },
                NewReviewComment {
                    path: "src/old.rs".into(),
                    lines: Some(CommentLines {
                        start_side: DiffSide::Old,
                        side: DiffSide::Old,
                        start_line: 10,
                        end_line: 12,
                    }),
                    body: "This was still used".into(),
                },
            ],
        };
        let url = block_on(forge.submit_review(12, &review)).unwrap();
        assert_eq!(
            url.as_str(),
            "https://github.com/octo/repo/pull/12#pullrequestreview-1"
        );

        let recorded = recorded.lock();
        assert_eq!(recorded[0].method, "POST");
        assert_eq!(
            recorded[0].uri,
            "https://api.github.com/repos/octo/repo/pulls/12/reviews"
        );
        assert_eq!(
            recorded[0].body,
            Some(json!({
                "commit_id": "abc123",
                "body": "Looks close",
                "event": "REQUEST_CHANGES",
                "comments": [
                    { "path": "src/lib.rs", "body": "Handle the error", "line": 4, "side": "RIGHT" },
                    {
                        "path": "src/old.rs",
                        "body": "This was still used",
                        "line": 12,
                        "side": "LEFT",
                        "start_line": 10,
                        "start_side": "LEFT"
                    }
                ]
            }))
        );
    }

    fn review_with_file_comment() -> ReviewSubmission {
        ReviewSubmission {
            commit_sha: "abc123".into(),
            body: "Summary".into(),
            verdict: ReviewVerdict::Comment,
            comments: vec![NewReviewComment {
                path: "src/lib.rs".into(),
                lines: None,
                body: "Split this file".into(),
            }],
        }
    }

    #[test]
    fn test_submit_review_with_file_comment() {
        let (forge, recorded) = forge_with_response(
            "https://github.com",
            200,
            json!({
                "node_id": "R_1",
                "html_url": "https://github.com/octo/repo/pull/12#pullrequestreview-1",
                "data": { "addPullRequestReviewThread": { "thread": { "id": "T_1" } } }
            }),
        );
        block_on(forge.submit_review(12, &review_with_file_comment())).unwrap();

        let recorded = recorded.lock();
        let bodies = recorded
            .iter()
            .map(|request| request.body.clone().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(bodies.len(), 3);
        assert_eq!(bodies[0], json!({ "commit_id": "abc123", "comments": [] }));
        assert!(
            bodies[1]["query"]
                .as_str()
                .unwrap()
                .contains("subjectType: FILE")
        );
        assert_eq!(
            bodies[1]["variables"],
            json!({ "reviewId": "R_1", "path": "src/lib.rs", "body": "Split this file" })
        );
        assert_eq!(
            bodies[2]["variables"],
            json!({ "reviewId": "R_1", "event": "COMMENT", "body": "Summary" })
        );
    }

    #[test]
    fn test_failed_file_comment_deletes_pending_review() {
        let (forge, recorded) = forge_with_response(
            "https://github.com",
            200,
            json!({
                "node_id": "R_1",
                "html_url": "https://github.com/octo/repo/pull/12#pullrequestreview-1",
                "errors": [{ "message": "Path is not in the diff" }]
            }),
        );
        let error = block_on(forge.submit_review(12, &review_with_file_comment())).unwrap_err();
        assert!(format!("{error:#}").contains("Path is not in the diff"));

        let recorded = recorded.lock();
        let last = recorded.last().unwrap().body.as_ref().unwrap();
        assert_eq!(recorded.len(), 3);
        assert!(
            last["query"]
                .as_str()
                .unwrap()
                .contains("deletePullRequestReview")
        );
        assert_eq!(last["variables"], json!({ "reviewId": "R_1" }));
    }

    #[test]
    fn test_file_comment_outside_pull_request_fails() {
        let (forge, recorded) = forge_with_response(
            "https://github.com",
            200,
            json!({
                "node_id": "R_1",
                "html_url": "https://github.com/octo/repo/pull/12#pullrequestreview-1",
                "data": { "addPullRequestReviewThread": { "thread": null } }
            }),
        );
        let error = block_on(forge.submit_review(12, &review_with_file_comment())).unwrap_err();
        assert!(error.to_string().contains("src/lib.rs"));

        let recorded = recorded.lock();
        assert_eq!(recorded.len(), 3);
        let last = recorded.last().unwrap().body.as_ref().unwrap();
        assert!(
            last["query"]
                .as_str()
                .unwrap()
                .contains("deletePullRequestReview")
        );
    }

    #[test]
    fn test_validation_errors_include_details() {
        let (forge, _) = forge_with_response(
            "https://github.com",
            422,
            json!({
                "message": "Unprocessable Entity",
                "errors": ["Line could not be resolved"]
            }),
        );
        let review = ReviewSubmission {
            commit_sha: "abc123".into(),
            body: "Summary".into(),
            verdict: ReviewVerdict::Comment,
            comments: Vec::new(),
        };
        let error = block_on(forge.submit_review(12, &review)).unwrap_err();
        assert_eq!(
            error.to_string(),
            "GitHub returned 422 Unprocessable Entity: Unprocessable Entity. Line could not be resolved"
        );
    }

    #[test]
    fn test_unauthorized_clears_cached_token() {
        let (forge, _) = forge_with_response(
            "https://github.com",
            401,
            json!({ "message": "Bad credentials" }),
        );
        assert!(block_on(forge.pull_request(12)).is_err());
        assert_eq!(*forge.token.lock(), None);
    }
}
