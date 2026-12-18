use crate::pull_request_view::{PullRequestView, forge_for_repository};
use editor::Editor;
use git_forge::{Forge, PullRequestFilter, PullRequestSummary};
use gpui::{
    Action, App, AsyncWindowContext, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, Pixels, Render, ScrollHandle, Subscription, Task, WeakEntity, Window, actions, px,
};
use project::{Project, git_store::GitStoreEvent};
use std::sync::Arc;
use time::{OffsetDateTime, UtcOffset};
use time_format::TimestampFormat;
use ui::{Avatar, ListItem, ListItemSpacing, TintColor, Tooltip, WithScrollbar, prelude::*};
use workspace::{
    ModalView, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    notifications::NotifyTaskExt,
};

actions!(
    pull_requests,
    [
        /// Toggles focus on the Pull Requests panel.
        ToggleFocus,
        /// Opens a pull request by number or link.
        OpenPullRequest,
    ]
);

const PANEL_KEY: &str = "PullRequestsPanel";

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
        workspace.toggle_panel_focus::<PullRequestsPanel>(window, cx);
    });
    workspace.register_action(|workspace, _: &OpenPullRequest, window, cx| {
        OpenPullRequestModal::toggle(workspace, window, cx);
    });
}

enum PanelState {
    NotLoaded,
    NoRepository,
    NoForge,
    Loading,
    Loaded(Vec<PullRequestSummary>),
    Failed(SharedString),
}

pub struct PullRequestsPanel {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    focus_handle: FocusHandle,
    position: DockPosition,
    filter: PullRequestFilter,
    state: PanelState,
    is_active: bool,
    scroll_handle: ScrollHandle,
    _load_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl PullRequestsPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> anyhow::Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            let workspace_handle = cx.entity().downgrade();
            let project = workspace.project().clone();
            let git_store = project.read(cx).git_store().clone();
            cx.new(|cx| {
                let subscription = cx.subscribe_in(
                    &git_store,
                    window,
                    |this: &mut Self, _, event, window, cx| {
                        if let GitStoreEvent::ActiveRepositoryChanged(_) = event {
                            this.state = PanelState::NotLoaded;
                            if this.is_active {
                                this.refresh(window, cx);
                            }
                            cx.notify();
                        }
                    },
                );
                Self {
                    workspace: workspace_handle,
                    project,
                    focus_handle: cx.focus_handle(),
                    position: DockPosition::Left,
                    filter: PullRequestFilter::ReviewRequested,
                    state: PanelState::NotLoaded,
                    is_active: false,
                    scroll_handle: ScrollHandle::new(),
                    _load_task: Task::ready(()),
                    _subscriptions: vec![subscription],
                }
            })
        })
    }

    fn forge(&self, cx: &App) -> Result<Arc<dyn Forge>, PanelState> {
        // The dock activates this panel while the workspace is being updated,
        // so the project can't be read through the workspace here.
        let repository = self
            .project
            .read(cx)
            .active_repository(cx)
            .ok_or(PanelState::NoRepository)?;
        forge_for_repository(&repository, cx)
            .map(|(forge, _)| forge)
            .ok_or(PanelState::NoForge)
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let forge = match self.forge(cx) {
            Ok(forge) => forge,
            Err(state) => {
                self.state = state;
                cx.notify();
                return;
            }
        };
        let filter = self.filter;
        // Keep showing the previous list while reloading so rows don't flash.
        if !matches!(self.state, PanelState::Loaded(_)) {
            self.state = PanelState::Loading;
        }
        self._load_task = cx.spawn_in(window, async move |this, cx| {
            let result = forge.list_pull_requests(filter).await;
            this.update(cx, |this, cx| {
                // A newer filter may have been picked while this one loaded.
                if this.filter != filter {
                    return;
                }
                this.state = match result {
                    Ok(pull_requests) => PanelState::Loaded(pull_requests),
                    Err(error) => PanelState::Failed(format!("{error:#}").into()),
                };
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    fn set_filter(
        &mut self,
        filter: PullRequestFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.filter == filter {
            return;
        }
        self.filter = filter;
        self.state = PanelState::Loading;
        self.refresh(window, cx);
    }

    fn open_pull_request(&self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace
            .update(cx, |workspace, cx| {
                PullRequestView::open(number, workspace, window, cx);
            })
            .ok();
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let filter_button = |id: &'static str, label: &'static str, filter: PullRequestFilter| {
            Button::new(id, label)
                .label_size(LabelSize::Small)
                .toggle_state(self.filter == filter)
                .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_filter(filter, window, cx);
                }))
        };
        h_flex()
            .w_full()
            .px_2()
            .py_1()
            .gap_1()
            .justify_between()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                h_flex()
                    .gap_0p5()
                    .child(filter_button(
                        "filter-review-requested",
                        "Review Requested",
                        PullRequestFilter::ReviewRequested,
                    ))
                    .child(filter_button(
                        "filter-authored",
                        "Mine",
                        PullRequestFilter::Authored,
                    ))
                    .child(filter_button("filter-open", "All", PullRequestFilter::Open)),
            )
            .child(
                h_flex()
                    .gap_0p5()
                    .child(
                        IconButton::new("open-pull-request", IconName::Plus)
                            .icon_size(IconSize::Small)
                            .tooltip(|_, cx| {
                                Tooltip::for_action("Open Pull Request…", &OpenPullRequest, cx)
                            })
                            .on_click(|_, window, cx| {
                                window.dispatch_action(OpenPullRequest.boxed_clone(), cx);
                            }),
                    )
                    .child(
                        IconButton::new("refresh-pull-requests", IconName::RotateCw)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("Refresh"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.refresh(window, cx);
                            })),
                    ),
            )
    }

    fn render_message(
        &self,
        message: impl Into<SharedString>,
        retry: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        v_flex()
            .size_full()
            .p_4()
            .gap_2()
            .items_center()
            .justify_center()
            .child(
                Label::new(message)
                    .color(Color::Muted)
                    .size(LabelSize::Small),
            )
            .when(retry, |this| {
                this.child(
                    Button::new("retry", "Retry")
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.refresh(window, cx);
                        })),
                )
            })
            .into_any_element()
    }

    fn empty_message(&self) -> &'static str {
        match self.filter {
            PullRequestFilter::ReviewRequested => "No pull requests are waiting for your review.",
            PullRequestFilter::Authored => "You have no open pull requests.",
            PullRequestFilter::Open => "No open pull requests.",
        }
    }

    fn render_list(
        &self,
        pull_requests: &[PullRequestSummary],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let now = OffsetDateTime::now_utc();
        let local_offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
        div()
            .relative()
            .size_full()
            .child(
                v_flex()
                    .id("pull-request-list")
                    .size_full()
                    .p_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .children(pull_requests.iter().map(|pull_request| {
                        let number = pull_request.number;
                        let author = pull_request.author.as_ref();
                        let updated = time_format::format_localized_timestamp(
                            pull_request.updated_at,
                            now,
                            local_offset,
                            TimestampFormat::Relative,
                        );
                        let mut details = format!(
                            "#{number} · {} · {updated}",
                            author
                                .map(|author| author.login.as_str())
                                .unwrap_or("ghost")
                        );
                        match pull_request.comment_count {
                            0 => {}
                            1 => details.push_str(" · 1 comment"),
                            count => details.push_str(&format!(" · {count} comments")),
                        }
                        ListItem::new(("pull-request", number as usize))
                            .spacing(ListItemSpacing::Sparse)
                            .start_slot::<Avatar>(
                                author
                                    .and_then(|author| author.avatar_url.clone())
                                    .map(|url| Avatar::new(url.to_string()).size(rems(1.25))),
                            )
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .when(pull_request.is_draft, |this| {
                                                this.child(
                                                    Label::new("Draft")
                                                        .size(LabelSize::Small)
                                                        .color(Color::Warning),
                                                )
                                            })
                                            .child(
                                                Label::new(pull_request.title.clone())
                                                    .size(LabelSize::Small)
                                                    .truncate(),
                                            ),
                                    )
                                    .child(
                                        Label::new(details)
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted)
                                            .truncate(),
                                    ),
                            )
                            .tooltip(Tooltip::text(pull_request.title.clone()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_pull_request(number, window, cx);
                            }))
                    })),
            )
            .vertical_scrollbar_for(&self.scroll_handle, window, cx)
            .into_any_element()
    }
}

impl EventEmitter<PanelEvent> for PullRequestsPanel {}

impl Focusable for PullRequestsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PullRequestsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.state {
            PanelState::NotLoaded | PanelState::Loading => {
                self.render_message("Loading…", false, cx)
            }
            PanelState::NoRepository => {
                self.render_message("Open a git repository to see its pull requests.", false, cx)
            }
            PanelState::NoForge => self.render_message(
                "Pull requests need a GitHub remote named upstream or origin.",
                true,
                cx,
            ),
            PanelState::Failed(error) => self.render_message(error.clone(), true, cx),
            PanelState::Loaded(pull_requests) if pull_requests.is_empty() => {
                self.render_message(self.empty_message(), false, cx)
            }
            PanelState::Loaded(pull_requests) => {
                let pull_requests = pull_requests.clone();
                self.render_list(&pull_requests, window, cx)
            }
        };
        v_flex()
            .key_context("PullRequestsPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(self.render_toolbar(cx))
            .child(div().flex_1().min_h_0().child(content))
    }
}

impl Panel for PullRequestsPanel {
    fn persistent_name() -> &'static str {
        PANEL_KEY
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        self.position
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        self.position = position;
        cx.notify();
    }

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(320.)
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::PullRequest)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Pull Requests")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        4
    }

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.is_active = active;
        if active && matches!(self.state, PanelState::NotLoaded | PanelState::NoForge) {
            self.refresh(window, cx);
        }
    }
}

/// Prompts for a pull request number or link and opens it.
struct OpenPullRequestModal {
    workspace: WeakEntity<Workspace>,
    forge: Arc<dyn Forge>,
    editor: Entity<Editor>,
    error: Option<SharedString>,
}

impl OpenPullRequestModal {
    fn toggle(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
        let forge = workspace
            .project()
            .read(cx)
            .active_repository(cx)
            .and_then(|repository| forge_for_repository(&repository, cx));
        let workspace_handle = cx.entity().downgrade();
        let Some((forge, _)) = forge else {
            Task::ready(Err::<(), _>(anyhow::anyhow!(
                "This repository has no GitHub remote named upstream or origin."
            )))
            .detach_and_notify_err(workspace_handle, window, cx);
            return;
        };
        workspace.toggle_modal(window, cx, |window, cx| {
            let editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Number or link", window, cx);
                editor
            });
            Self {
                workspace: workspace_handle,
                forge,
                editor,
                error: None,
            }
        });
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.editor.read(cx).text(cx);
        let Some(number) = self.forge.parse_pull_request_reference(&input) else {
            self.error =
                Some("Enter a pull request number or a link to one in this repository.".into());
            cx.notify();
            return;
        };
        self.workspace
            .update(cx, |workspace, cx| {
                PullRequestView::open(number, workspace, window, cx);
            })
            .ok();
        cx.emit(DismissEvent);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for OpenPullRequestModal {}
impl ModalView for OpenPullRequestModal {}

impl Focusable for OpenPullRequestModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for OpenPullRequestModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("OpenPullRequestModal")
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .w(rems(28.))
            .elevation_3(cx)
            .p_2()
            .gap_1()
            .child(
                Label::new("Open Pull Request")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(self.editor.clone())
            .when_some(self.error.clone(), |this, error| {
                this.child(Label::new(error).size(LabelSize::Small).color(Color::Error))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::{TestAppContext, VisualTestContext};
    use settings::SettingsStore;
    use workspace::MultiWorkspace;

    #[gpui::test]
    async fn test_opening_panel_loads_it(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
        let project = Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let window =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let cx = &mut VisualTestContext::from_window(window.into(), cx);

        let panel = cx
            .update(|window, cx| {
                let workspace = workspace.downgrade();
                window.spawn(cx, async move |cx| {
                    PullRequestsPanel::load(workspace, cx.clone()).await
                })
            })
            .await
            .unwrap();
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.add_panel(panel.clone(), window, cx);
            workspace.toggle_panel_focus::<PullRequestsPanel>(window, cx);
        });
        cx.run_until_parked();

        panel.read_with(cx, |panel, _| {
            assert!(panel.is_active);
            assert!(matches!(panel.state, PanelState::NoRepository));
        });
    }
}
