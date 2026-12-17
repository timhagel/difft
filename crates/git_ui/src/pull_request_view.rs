use crate::{
    commit_view::append_diff_file,
    pr_review_agent::{self, AgentComment, AgentCommentSide, PrReviewSettings, ReviewRequest},
};
use anyhow::{Context as _, Result, anyhow};
use askpass::AskPassDelegate;
use collections::HashMap;
use editor::{
    Addon, Editor, EditorEvent, EditorSettings, HiddenDiffHunkRenderer, MultiBuffer,
    ReviewCommentAuthor, ReviewCommentLines, ReviewCommentPlacement, ReviewCommentSide,
    ReviewThread, ReviewThreadMessage, SplittableEditor, hover_markdown_style,
};
use git::{
    GitHostingProviderRegistry,
    repository::{FetchOptions, Remote},
    status::FileStatus,
};
use git_forge::{Forge, PullRequestDetails, forge_for_remote};
use git_ui_core::askpass_modal::AskPassModal;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    Render, ScrollHandle, SharedUri, Task, WeakEntity, Window,
};
use language::Capability;
use markdown::{Markdown, MarkdownElement, MarkdownStyle};
use project::{
    Project, ProjectPath,
    git_store::{CommitDiff, Repository},
};
use settings::Settings;
use std::{
    any::{Any, TypeId},
    sync::Arc,
};
use ui::{Avatar, Disclosure, Tooltip, WithScrollbar, prelude::*};
use util::{rel_path::RelPath, truncate_and_trailoff};
use workspace::{
    Item, ItemNavHistory, OpenOptions, OpenVisible, Workspace,
    item::{ItemEvent, TabTooltipContent},
    notifications::NotifyTaskExt,
    searchable::SearchableItemHandle,
};

/// Remotes checked for a forge, in order. Fork workflows open pull requests
/// against `upstream`, so it wins over `origin`.
const FORGE_REMOTES: [&str; 2] = ["upstream", "origin"];

/// Returns the forge for `repository` and the remote it was found on.
pub(crate) fn forge_for_repository(
    repository: &Entity<Repository>,
    cx: &App,
) -> Option<(Arc<dyn Forge>, Remote)> {
    let snapshot = repository.read(cx).snapshot();
    let provider_registry = GitHostingProviderRegistry::try_global(cx)?;
    let http_client = cx.http_client();
    FORGE_REMOTES.into_iter().find_map(|remote_name| {
        let url = match remote_name {
            "upstream" => snapshot.remote_upstream_url.as_ref(),
            _ => snapshot.remote_origin_url.as_ref(),
        }?;
        let forge = forge_for_remote(provider_registry.clone(), url, http_client.clone())?;
        Some((
            forge,
            Remote {
                name: remote_name.into(),
            },
        ))
    })
}

pub(crate) fn askpass_delegate(
    workspace: WeakEntity<Workspace>,
    operation: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) -> AskPassDelegate {
    let operation = operation.into();
    let window = window.window_handle();
    AskPassDelegate::new_with_cancellation(
        &mut cx.to_async(),
        move |prompt, tx, cancellation, cx| {
            window
                .update(cx, |_, window, cx| {
                    workspace.update(cx, |workspace, cx| {
                        workspace.toggle_modal(window, cx, |window, cx| {
                            AskPassModal::new(
                                operation.clone(),
                                prompt.into(),
                                tx,
                                cancellation,
                                window,
                                cx,
                            )
                        });
                    })
                })
                .ok();
        },
    )
}

/// Local refs a pull request is fetched into. Kept outside `refs/heads` and
/// `refs/remotes` so they never show up as branches or get pruned.
fn pull_request_refs(number: u64) -> (String, String) {
    (
        format!("refs/difft/pull/{number}/base"),
        format!("refs/difft/pull/{number}/head"),
    )
}

/// A read-only tab showing a pull request's changes since its merge base.
pub struct PullRequestView {
    forge: Arc<dyn Forge>,
    details: PullRequestDetails,
    repository: Entity<Repository>,
    editor: Entity<SplittableEditor>,
    description: Entity<Markdown>,
    description_expanded: bool,
    description_scroll_handle: ScrollHandle,
    /// Threads whose lines aren't in the diff, such as outdated ones.
    unplaced_threads: Vec<git_forge::ReviewThread>,
    unplaced_threads_expanded: bool,
    threads_error: Option<SharedString>,
    /// Every thread loaded from the forge, so the review agent can be told
    /// not to repeat them.
    review_threads: Vec<git_forge::ReviewThread>,
    workspace: WeakEntity<Workspace>,
    agent_review: AgentReviewState,
    _load_diff_task: Task<Result<()>>,
    _load_threads_task: Task<()>,
}

enum AgentReviewState {
    NotStarted,
    Running {
        agent_name: SharedString,
        _task: Task<()>,
    },
    Failed(SharedString),
    Finished {
        summary: Option<Entity<Markdown>>,
        /// Comments on lines that aren't in the diff.
        unplaced: Vec<AgentComment>,
        /// The T3 thread that ran the review, for follow-up questions.
        #[allow(dead_code)]
        thread_id: Option<String>,
    },
}

/// Where an existing forge thread goes in the diff, or `None` when the lines
/// it was on no longer exist in the pull request.
fn thread_placement(thread: &git_forge::ReviewThread) -> Option<ReviewCommentPlacement> {
    let lines = if thread.is_on_whole_file {
        None
    } else {
        let line = thread.line?;
        let side = match thread.side {
            git_forge::DiffSide::Old => ReviewCommentSide::Old,
            git_forge::DiffSide::New => ReviewCommentSide::New,
        };
        Some(ReviewCommentLines {
            start_line: thread.start_line.unwrap_or(line),
            end_line: line,
            start_side: side,
            side,
        })
    };
    let path = RelPath::from_unix_str(&thread.path).ok()?.into_arc();
    let messages = thread
        .comments
        .iter()
        .map(|comment| ReviewThreadMessage {
            author: match &comment.author {
                Some(author) => ReviewCommentAuthor::Remote {
                    login: author.login.clone().into(),
                    avatar_uri: author
                        .avatar_url
                        .as_ref()
                        .map(|url| SharedUri::from(url.to_string())),
                },
                None => ReviewCommentAuthor::Remote {
                    login: "ghost".into(),
                    avatar_uri: None,
                },
            },
            body: comment.body.clone().into(),
        })
        .collect();
    Some(ReviewCommentPlacement {
        path,
        lines,
        author: ReviewCommentAuthor::User,
        body: String::new(),
        thread: Some(ReviewThread {
            id: thread.id.clone().into(),
            is_resolved: thread.is_resolved,
            is_outdated: thread.is_outdated,
            messages,
        }),
    })
}

fn agent_comment_placement(
    comment: &AgentComment,
    agent_name: SharedString,
) -> Option<ReviewCommentPlacement> {
    if comment.start_line == 0 || comment.end_line == 0 {
        return None;
    }
    let path = RelPath::from_unix_str(comment.path.trim_start_matches("./"))
        .ok()?
        .into_arc();
    let side = match comment.side {
        AgentCommentSide::Old => ReviewCommentSide::Old,
        AgentCommentSide::New => ReviewCommentSide::New,
    };
    Some(ReviewCommentPlacement {
        path,
        lines: Some(ReviewCommentLines {
            start_line: comment.start_line.min(comment.end_line),
            end_line: comment.end_line.max(comment.start_line),
            start_side: side,
            side,
        }),
        author: ReviewCommentAuthor::Agent { name: agent_name },
        body: comment.body.trim().to_string(),
        thread: None,
    })
}

struct PullRequestDiffAddon {
    file_statuses: HashMap<language::BufferId, FileStatus>,
}

impl Addon for PullRequestDiffAddon {
    fn to_any(&self) -> &dyn Any {
        self
    }

    fn override_status_for_buffer_id(
        &self,
        buffer_id: language::BufferId,
        _cx: &App,
    ) -> Option<FileStatus> {
        self.file_statuses.get(&buffer_id).copied()
    }
}

impl PullRequestView {
    /// Fetches pull request `number` from the active repository's forge and
    /// opens it, or focuses the tab that already shows it.
    pub fn open(
        number: u64,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let workspace_handle = cx.entity().downgrade();
        let Some(repository) = workspace.project().read(cx).active_repository(cx) else {
            Task::ready(Err::<(), _>(anyhow!("Open a git repository first.")))
                .detach_and_notify_err(workspace_handle, window, cx);
            return;
        };
        let Some((forge, remote)) = forge_for_repository(&repository, cx) else {
            Task::ready(Err::<(), _>(anyhow!(
                "This repository has no GitHub remote named upstream or origin."
            )))
            .detach_and_notify_err(workspace_handle, window, cx);
            return;
        };

        let existing = workspace.items_of_type::<PullRequestView>(cx).find(|view| {
            let view = view.read(cx);
            view.details.number == number && view.repository == repository
        });
        if let Some(existing) = existing {
            workspace.activate_item(&existing, true, true, window, cx);
            return;
        }

        let askpass = askpass_delegate(workspace_handle.clone(), "git fetch", window, cx);
        window
            .spawn(cx, {
                let workspace_handle = workspace_handle.clone();
                async move |cx| {
                    let details = forge.pull_request(number).await?;
                    let (base_ref, head_ref) = pull_request_refs(number);
                    let fetch = repository.update(cx, |repository, cx| {
                        repository.fetch(
                            FetchOptions::Refspecs {
                                remote,
                                refspecs: vec![
                                    format!("+{}:{head_ref}", details.fetch_ref),
                                    format!("+refs/heads/{}:{base_ref}", details.base_ref),
                                ],
                            },
                            Some(askpass),
                            cx,
                        )
                    });
                    fetch
                        .await
                        .context("Fetch was cancelled")?
                        .map_err(|error| {
                            // Notifications only show the outermost message, which would hide
                            // what git said.
                            anyhow!("Could not fetch pull request #{number}: {error:#}")
                        })?;
                    let diff = repository
                        .update(cx, |repository, cx| {
                            repository.load_merge_base_diff(base_ref, head_ref, cx)
                        })
                        .await?;

                    workspace_handle.update_in(cx, |workspace, window, cx| {
                        let project = workspace.project().clone();
                        let workspace_entity = cx.entity();
                        let view = cx.new(|cx| {
                            PullRequestView::new(
                                forge,
                                details,
                                diff,
                                repository,
                                project,
                                workspace_entity,
                                window,
                                cx,
                            )
                        });
                        workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
                    })?;
                    anyhow::Ok(())
                }
            })
            .detach_and_notify_err(workspace_handle, window, cx);
    }

    fn new(
        forge: Arc<dyn Forge>,
        details: PullRequestDetails,
        diff: CommitDiff,
        repository: Entity<Repository>,
        project: Entity<Project>,
        workspace: Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let language_registry = project.read(cx).languages().clone();
        let multibuffer = cx.new(|cx| {
            let mut multibuffer = MultiBuffer::new(Capability::ReadOnly);
            multibuffer.set_all_diff_hunks_expanded(cx);
            multibuffer
        });
        let editor = cx.new(|cx| {
            let editor = SplittableEditor::new(
                EditorSettings::get_global(cx).diff_view_style,
                multibuffer.clone(),
                project.clone(),
                workspace.clone(),
                window,
                cx,
            );
            editor.set_diff_hunk_renderer(Some(Arc::new(HiddenDiffHunkRenderer)), cx);
            editor.rhs_editor().update(cx, |editor, cx| {
                editor.set_show_bookmarks(false, cx);
                editor.set_show_breakpoints(false, cx);
                editor.set_show_diff_review_button(true, cx);
            });
            editor
        });
        let description = cx.new(|cx| {
            Markdown::new(
                details.body.clone().into(),
                Some(language_registry.clone()),
                None,
                cx,
            )
        });

        let load_diff_task = cx.spawn_in(window, {
            let editor = editor.downgrade();
            let repository = repository.clone();
            let project = project.clone();
            let head_sha = details.head_sha.clone();
            async move |this, cx| {
                let mut file_statuses = HashMap::default();
                for file in diff.files {
                    let fold = file.is_binary;
                    let (buffer_id, file_status) = append_diff_file(
                        &editor,
                        file,
                        &repository,
                        &project,
                        &head_sha,
                        &language_registry,
                        fold,
                        cx,
                    )
                    .await?;
                    file_statuses.insert(buffer_id, file_status);
                }
                editor.update(cx, |editor, cx| {
                    editor.rhs_editor().update(cx, |editor, _| {
                        editor.register_addon(PullRequestDiffAddon { file_statuses });
                    });
                })?;
                // Threads are placed on diff lines, so they load once every
                // file is in the editor.
                this.update_in(cx, |this, window, cx| this.load_review_threads(window, cx))?;
                anyhow::Ok(())
            }
        });

        Self {
            forge,
            details,
            repository,
            editor,
            description,
            description_expanded: false,
            description_scroll_handle: ScrollHandle::new(),
            unplaced_threads: Vec::new(),
            unplaced_threads_expanded: false,
            threads_error: None,
            review_threads: Vec::new(),
            workspace: workspace.downgrade(),
            agent_review: AgentReviewState::NotStarted,
            _load_diff_task: load_diff_task,
            _load_threads_task: Task::ready(()),
        }
    }

    /// Loads the pull request's existing review threads and shows them in
    /// the diff, replacing any shown before.
    fn load_review_threads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let forge = self.forge.clone();
        let number = self.details.number;
        self.threads_error = None;
        self._load_threads_task =
            cx.spawn_in(window, async move |this, cx| {
                let result = forge.review_threads(number).await;
                this.update_in(cx, |this, window, cx| {
                    let threads = match result {
                        Ok(threads) => threads,
                        Err(error) => {
                            this.threads_error =
                                Some(format!("Could not load review comments: {error:#}").into());
                            cx.notify();
                            return;
                        }
                    };
                    this.review_threads = threads.clone();
                    let mut placements = Vec::new();
                    let mut unplaced = Vec::new();
                    let mut placed_threads = HashMap::default();
                    for thread in threads {
                        match thread_placement(&thread) {
                            Some(placement) => {
                                placements.push(placement);
                                placed_threads.insert(thread.id.clone(), thread);
                            }
                            None => unplaced.push(thread),
                        }
                    }

                    let rejected = this.editor.update(cx, |editor, cx| {
                        editor.rhs_editor().update(cx, |editor, cx| {
                            editor.clear_review_threads(cx);
                            editor.place_review_comments(placements, window, cx)
                        })
                    });
                    unplaced.extend(rejected.into_iter().filter_map(|placement| {
                        placed_threads.remove(placement.thread?.id.as_ref())
                    }));
                    this.unplaced_threads = unplaced;
                    cx.notify();
                })
                .ok();
            });
        cx.notify();
    }

    fn start_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = PrReviewSettings::get_global(cx).clone();
        let agent = match pr_review_agent::resolve_agent(&settings) {
            Ok(agent) => agent,
            Err(error) => {
                self.agent_review = AgentReviewState::Failed(format!("{error:#}").into());
                cx.notify();
                return;
            }
        };
        let agent_name = agent.name();
        let details = self.details.clone();
        let contract = pr_review_agent::review_contract(
            &details,
            &self.forge.name(),
            &self.review_threads,
            &agent,
        );
        let repository_root = self
            .repository
            .read(cx)
            .snapshot()
            .work_directory_abs_path
            .to_path_buf();
        let prompt_path = settings.prompt_path();

        let task = cx.spawn_in(window, {
            let agent_name = agent_name.clone();
            async move |this, cx| {
                let result = cx
                    .background_spawn(async move {
                        let template = pr_review_agent::load_prompt_template(&prompt_path)?;
                        let prompt = pr_review_agent::render_prompt(
                            &template,
                            &details,
                            &pr_review_agent::default_skill_dirs(),
                        )? + &contract;
                        pr_review_agent::run_review(ReviewRequest {
                            agent,
                            prompt,
                            details,
                            repository_root,
                        })
                        .await
                    })
                    .await;
                this.update_in(cx, |this, window, cx| match result {
                    Ok(run) => this.show_agent_review(run, agent_name, window, cx),
                    Err(error) => {
                        this.agent_review =
                            AgentReviewState::Failed(format!("Review failed: {error:#}").into());
                        cx.notify();
                    }
                })
                .ok();
            }
        });
        self.agent_review = AgentReviewState::Running {
            agent_name,
            _task: task,
        };
        cx.notify();
    }

    fn show_agent_review(
        &mut self,
        run: pr_review_agent::AgentRun,
        agent_name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut unplaced = Vec::new();
        let mut placed = Vec::new();
        for comment in run.review.comments {
            let body = comment.body.trim();
            if body.is_empty() {
                continue;
            }
            match agent_comment_placement(&comment, agent_name.clone()) {
                Some(placement) => placed.push((placement, comment)),
                None => unplaced.push(comment),
            }
        }
        let placements = placed
            .iter()
            .map(|(placement, _)| placement.clone())
            .collect::<Vec<_>>();
        let rejected = self.editor.update(cx, |editor, cx| {
            editor.rhs_editor().update(cx, |editor, cx| {
                editor.clear_agent_review_comments(cx);
                editor.place_review_comments(placements, window, cx)
            })
        });
        unplaced.extend(
            placed.into_iter().filter_map(|(placement, comment)| {
                rejected.contains(&placement).then_some(comment)
            }),
        );

        let summary = run.review.summary.trim();
        let summary = (!summary.is_empty())
            .then(|| cx.new(|cx| Markdown::new(summary.to_string().into(), None, None, cx)));
        self.agent_review = AgentReviewState::Finished {
            summary,
            unplaced,
            thread_id: run.thread_id,
        };
        cx.notify();
    }

    fn edit_review_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt_path = PrReviewSettings::get_global(cx).prompt_path();
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            cx.background_spawn({
                let prompt_path = prompt_path.clone();
                async move { pr_review_agent::ensure_prompt_file(&prompt_path) }
            })
            .await?;
            workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.open_abs_path(
                        prompt_path,
                        OpenOptions {
                            visible: Some(OpenVisible::None),
                            ..Default::default()
                        },
                        window,
                        cx,
                    )
                })?
                .await?;
            anyhow::Ok(())
        })
        .detach_and_notify_err(self.workspace.clone(), window, cx);
    }

    fn render_review_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let edit_prompt = IconButton::new("edit-review-prompt", IconName::Pencil)
            .icon_size(IconSize::Small)
            .tooltip(Tooltip::text("Edit Review Prompt"))
            .on_click(cx.listener(|this, _, window, cx| this.edit_review_prompt(window, cx)));
        h_flex()
            .gap_1()
            .child(edit_prompt)
            .map(|this| match &self.agent_review {
                AgentReviewState::Running { agent_name, .. } => this
                    .child(
                        Label::new(format!("Reviewing with {agent_name}…"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Button::new("cancel-review", "Cancel")
                            .tooltip(Tooltip::text("A T3 thread keeps running in T3 Code."))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.agent_review = AgentReviewState::NotStarted;
                                cx.notify();
                            })),
                    ),
                AgentReviewState::Finished { .. } => this.child(
                    Button::new("start-review", "Review Again")
                        .start_icon(Icon::new(IconName::Sparkle).size(IconSize::Small))
                        .tooltip(Tooltip::text("Replaces the agent's comments."))
                        .on_click(cx.listener(|this, _, window, cx| this.start_review(window, cx))),
                ),
                AgentReviewState::NotStarted | AgentReviewState::Failed(_) => this.child(
                    Button::new("start-review", "Start Review")
                        .start_icon(Icon::new(IconName::Sparkle).size(IconSize::Small))
                        .on_click(cx.listener(|this, _, window, cx| this.start_review(window, cx))),
                ),
            })
    }

    fn render_agent_review_status(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match &self.agent_review {
            AgentReviewState::NotStarted | AgentReviewState::Running { .. } => None,
            AgentReviewState::Failed(error) => Some(
                Label::new(error.clone())
                    .size(LabelSize::Small)
                    .color(Color::Error)
                    .into_any_element(),
            ),
            AgentReviewState::Finished {
                summary, unplaced, ..
            } => {
                if summary.is_none() && unplaced.is_empty() {
                    return None;
                }
                Some(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .when_some(summary.clone(), |this, summary| {
                            this.child(div().text_sm().child(MarkdownElement::new(
                                summary,
                                hover_markdown_style(window, cx),
                            )))
                        })
                        .when(!unplaced.is_empty(), |this| {
                            this.child(
                                Label::new(if unplaced.len() == 1 {
                                    "1 agent comment is on lines outside this diff:".to_string()
                                } else {
                                    format!(
                                        "{} agent comments are on lines outside this diff:",
                                        unplaced.len()
                                    )
                                })
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                            )
                            .children(unplaced.iter().map(|comment| {
                                let side = match comment.side {
                                    AgentCommentSide::Old => " (removed)",
                                    AgentCommentSide::New => "",
                                };
                                h_flex()
                                    .pl_2()
                                    .gap_1p5()
                                    .child(
                                        Label::new(format!(
                                            "{}:{}{side}",
                                            comment.path, comment.start_line
                                        ))
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                    )
                                    .child(
                                        Label::new(truncate_and_trailoff(
                                            comment.body.lines().next().unwrap_or_default(),
                                            120,
                                        ))
                                        .size(LabelSize::Small),
                                    )
                            }))
                        })
                        .into_any_element(),
                )
            }
        }
    }

    fn render_threads_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(error) = &self.threads_error {
            return Some(
                h_flex()
                    .gap_2()
                    .child(
                        Label::new(error.clone())
                            .size(LabelSize::Small)
                            .color(Color::Error),
                    )
                    .child(
                        Button::new("retry-review-threads", "Retry")
                            .label_size(LabelSize::Small)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.load_review_threads(window, cx);
                            })),
                    )
                    .into_any_element(),
            );
        }
        if self.unplaced_threads.is_empty() {
            return None;
        }

        let count = self.unplaced_threads.len();
        let is_expanded = self.unplaced_threads_expanded;
        Some(
            v_flex()
                .w_full()
                .gap_1()
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            Disclosure::new("toggle-unplaced-threads", is_expanded).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.unplaced_threads_expanded =
                                        !this.unplaced_threads_expanded;
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            Label::new(if count == 1 {
                                "1 thread on lines no longer in this diff".to_string()
                            } else {
                                format!("{count} threads on lines no longer in this diff")
                            })
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                        ),
                )
                .when(is_expanded, |this| {
                    this.children(self.unplaced_threads.iter().enumerate().map(
                        |(index, thread)| {
                            let first_comment = thread.comments.first();
                            let author = first_comment
                                .and_then(|comment| comment.author.as_ref())
                                .map(|author| author.login.clone())
                                .unwrap_or_else(|| "ghost".to_string());
                            let summary = first_comment
                                .and_then(|comment| comment.body.lines().next())
                                .unwrap_or_default();
                            let url = first_comment.map(|comment| comment.url.clone());
                            h_flex()
                                .id(("unplaced-thread", index))
                                .pl_5()
                                .gap_1p5()
                                .cursor_pointer()
                                .child(
                                    Label::new(thread.path.clone())
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                )
                                .child(Label::new(author).size(LabelSize::Small))
                                .child(
                                    Label::new(truncate_and_trailoff(summary, 80))
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                )
                                .when(thread.is_resolved, |this| {
                                    this.child(
                                        Label::new("Resolved")
                                            .size(LabelSize::Small)
                                            .color(Color::Muted),
                                    )
                                })
                                .when_some(url, |this, url| {
                                    this.tooltip(Tooltip::text("Open in Browser"))
                                        .on_click(move |_, _, cx| cx.open_url(url.as_str()))
                                })
                        },
                    ))
                })
                .into_any_element(),
        )
    }

    fn render_header(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let details = &self.details;
        let url = details.url.clone();
        let author = details.author.as_ref();

        v_flex()
            .w_full()
            .p_3()
            .gap_1p5()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .justify_between()
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_1p5()
                            .child(Label::new(details.title.clone()).size(LabelSize::Large))
                            .child(
                                Label::new(format!("#{}", details.number))
                                    .size(LabelSize::Large)
                                    .color(Color::Muted),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(self.render_review_controls(cx))
                            .child(
                                Button::new(
                                    "open-pull-request",
                                    format!("Open on {}", self.forge.name()),
                                )
                                .start_icon(Icon::new(IconName::ArrowUpRight).size(IconSize::Small))
                                .on_click(move |_, _, cx| cx.open_url(url.as_str())),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .when_some(
                        author.and_then(|author| author.avatar_url.clone()),
                        |this, avatar_url| {
                            this.child(Avatar::new(avatar_url.to_string()).size(rems(1.)))
                        },
                    )
                    .child(
                        Label::new(
                            author
                                .map(|author| author.login.clone())
                                .unwrap_or_else(|| "ghost".to_string()),
                        )
                        .size(LabelSize::Small),
                    )
                    .child(
                        Label::new(format!(
                            "wants to merge {} into {}",
                            details.head_ref, details.base_ref
                        ))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    )
                    .when(details.is_draft, |this| {
                        this.child(
                            Label::new("Draft")
                                .size(LabelSize::Small)
                                .color(Color::Warning),
                        )
                    }),
            )
            .when_some(self.render_description(window, cx), |this, description| {
                this.child(description)
            })
            .when_some(self.render_threads_status(cx), |this, status| {
                this.child(status)
            })
            .when_some(
                self.render_agent_review_status(window, cx),
                |this, status| this.child(status),
            )
    }

    fn render_description(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let body = self.details.body.trim();
        if body.is_empty() {
            return None;
        }
        let markdown_style = MarkdownStyle {
            soft_break_as_hard_break: true,
            ..hover_markdown_style(window, cx)
        };
        let is_expanded = self.description_expanded;
        let collapsed_height = window.line_height() * 2.;
        let max_expanded_height = window.line_height() * 16.;

        Some(
            h_flex()
                .w_full()
                .items_start()
                .gap_1()
                .child(
                    Disclosure::new("toggle-description", is_expanded)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.description_expanded = !this.description_expanded;
                            cx.notify();
                        }))
                        .tooltip(Tooltip::text(if is_expanded {
                            "Collapse Description"
                        } else {
                            "Expand Description"
                        })),
                )
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .id("pull-request-description")
                                .size_full()
                                .text_sm()
                                .when(!is_expanded, |this| {
                                    this.h(collapsed_height).overflow_hidden()
                                })
                                .when(is_expanded, |this| {
                                    this.max_h(max_expanded_height)
                                        .overflow_y_scroll()
                                        .track_scroll(&self.description_scroll_handle)
                                })
                                .child(MarkdownElement::new(
                                    self.description.clone(),
                                    markdown_style,
                                )),
                        )
                        .vertical_scrollbar_for(&self.description_scroll_handle, window, cx),
                )
                .into_any_element(),
        )
    }
}

impl EventEmitter<EditorEvent> for PullRequestView {}

impl Focusable for PullRequestView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Item for PullRequestView {
    type Event = EditorEvent;

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::PullRequest).color(Color::Muted))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        format!(
            "#{} {}",
            self.details.number,
            truncate_and_trailoff(&self.details.title, 24)
        )
        .into()
    }

    fn tab_tooltip_content(&self, _: &App) -> Option<TabTooltipContent> {
        Some(TabTooltipContent::Text(
            format!("#{} {}", self.details.number, self.details.title).into(),
        ))
    }

    fn to_item_events(event: &EditorEvent, f: &mut dyn FnMut(ItemEvent)) {
        Editor::to_item_events(event, f)
    }

    fn telemetry_event_text(&self) -> Option<&'static str> {
        Some("Pull Request View Opened")
    }

    fn deactivated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.deactivated(window, cx));
    }

    fn act_as_type<'a>(
        &'a self,
        type_id: TypeId,
        self_handle: &'a Entity<Self>,
        cx: &'a App,
    ) -> Option<gpui::AnyEntity> {
        if type_id == TypeId::of::<Self>() {
            Some(self_handle.clone().into())
        } else if type_id == TypeId::of::<SplittableEditor>() {
            Some(self.editor.clone().into())
        } else if type_id == TypeId::of::<Editor>() {
            Some(self.editor.read(cx).rhs_editor().clone().into())
        } else {
            None
        }
    }

    fn as_searchable(&self, _: &Entity<Self>, _: &App) -> Option<Box<dyn SearchableItemHandle>> {
        Some(Box::new(self.editor.clone()))
    }

    fn for_each_project_item(
        &self,
        cx: &App,
        f: &mut dyn FnMut(gpui::EntityId, &dyn project::ProjectItem),
    ) {
        self.editor.read(cx).for_each_project_item(cx, f)
    }

    fn active_project_path(&self, cx: &App) -> Option<ProjectPath> {
        self.editor.read(cx).active_project_path(cx)
    }

    fn set_nav_history(
        &mut self,
        nav_history: ItemNavHistory,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            editor.rhs_editor().update(cx, |editor, _| {
                editor.set_nav_history(Some(nav_history));
            });
        });
    }

    fn navigate(
        &mut self,
        data: Arc<dyn Any + Send>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.editor
            .update(cx, |editor, cx| editor.navigate(data, window, cx))
    }

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            editor.added_to_workspace(workspace, window, cx)
        });
    }
}

impl Render for PullRequestView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_empty = self.editor.read(cx).rhs_editor().read(cx).is_empty(cx);
        v_flex()
            .key_context("PullRequestDiff")
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .child(self.render_header(window, cx))
            .when(!is_empty, |this| {
                this.child(div().flex_grow(1.).child(self.editor.clone()))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use git_forge::{DiffSide, ForgeUser, ReviewThreadComment};
    use time::OffsetDateTime;

    fn forge_thread(line: Option<u32>, start_line: Option<u32>) -> git_forge::ReviewThread {
        git_forge::ReviewThread {
            id: "T_1".into(),
            path: "src/lib.rs".into(),
            side: DiffSide::Old,
            start_line,
            line,
            is_on_whole_file: false,
            is_resolved: true,
            is_outdated: false,
            comments: vec![
                ReviewThreadComment {
                    id: "C_1".into(),
                    author: Some(ForgeUser {
                        login: "ada".into(),
                        avatar_url: None,
                    }),
                    body: "Why?".into(),
                    created_at: OffsetDateTime::UNIX_EPOCH,
                    url: "https://github.com/octo/repo/pull/1#discussion_r1"
                        .parse()
                        .unwrap(),
                },
                ReviewThreadComment {
                    id: "C_2".into(),
                    author: None,
                    body: "Because.".into(),
                    created_at: OffsetDateTime::UNIX_EPOCH,
                    url: "https://github.com/octo/repo/pull/1#discussion_r2"
                        .parse()
                        .unwrap(),
                },
            ],
        }
    }

    #[test]
    fn test_thread_placement() {
        assert_eq!(thread_placement(&forge_thread(None, None)), None);

        let placement = thread_placement(&forge_thread(Some(7), None)).unwrap();
        assert_eq!(placement.path.as_unix_str(), "src/lib.rs");
        let lines = placement.lines.unwrap();
        assert_eq!(lines.side, ReviewCommentSide::Old);
        assert_eq!((lines.start_line, lines.end_line), (7, 7));
        assert_eq!(placement.body, "");
        let thread = placement.thread.unwrap();
        assert_eq!(thread.id.as_ref(), "T_1");
        assert!(thread.is_resolved);
        assert_eq!(thread.messages.len(), 2);
        assert_eq!(
            thread.messages[1].author,
            ReviewCommentAuthor::Remote {
                login: "ghost".into(),
                avatar_uri: None,
            }
        );

        let placement = thread_placement(&forge_thread(Some(9), Some(5))).unwrap();
        let lines = placement.lines.unwrap();
        assert_eq!((lines.start_line, lines.end_line), (5, 9));

        let mut file_thread = forge_thread(None, None);
        file_thread.is_on_whole_file = true;
        assert_eq!(thread_placement(&file_thread).unwrap().lines, None);
    }
}
