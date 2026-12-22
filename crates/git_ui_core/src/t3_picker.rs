//! Optional T3 Code harness adapter for the review worktree switcher.
//!
//! When a T3 userdata database is present, Difft can list T3 projects and
//! threads and open the selected thread's worktree. This is one harness
//! integration; without T3, the generic git worktree picker is used instead.

use crate::t3_threads::{self, T3Project, T3ThreadEntry};
use gpui::{
    AnyElement, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString, Styled, Subscription,
    Task, WeakEntity, Window,
};
use picker::{Picker, PickerDelegate, PickerEditorPosition};
use std::{path::PathBuf, sync::Arc};
use ui::{ListItem, ListItemSpacing, prelude::*};
use util::{ResultExt as _, path_list::PathList};
use workspace::{
    ModalView, MultiWorkspace, OpenMode, Toast, Workspace, notifications::NotificationId,
};

struct T3OpenToast;

pub struct T3WorktreePicker {
    picker: Entity<Picker<T3PickerDelegate>>,
    focus_handle: FocusHandle,
    _load_task: Task<()>,
    _dismiss_subscription: Subscription,
}

impl T3WorktreePicker {
    /// `current_path` is the worktree shown in this window, so its row can be
    /// marked and skipped when chosen.
    pub fn new(
        workspace: WeakEntity<Workspace>,
        current_path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let delegate = T3PickerDelegate {
            workspace,
            current_path,
            entries: Vec::new(),
            matches: Vec::new(),
            selected_index: 0,
            is_loading: true,
        };
        let picker = cx.new(|cx| Picker::uniform_list(delegate, window, cx).show_scrollbar(true));

        let load_task = cx.spawn_in(window, {
            let picker = picker.clone();
            async move |_, cx| {
                let projects = cx
                    .background_spawn(async move {
                        t3_threads::load_projects(&t3_threads::default_database_path())
                    })
                    .await
                    .log_err()
                    .unwrap_or_default();
                picker
                    .update_in(cx, |picker, window, cx| {
                        picker.delegate.is_loading = false;
                        picker.delegate.entries = flatten_projects(projects);
                        picker.refresh(window, cx);
                    })
                    .log_err();
            }
        });

        Self {
            focus_handle: picker.focus_handle(cx),
            _dismiss_subscription: cx
                .subscribe(&picker, |_, _, _: &DismissEvent, cx| cx.emit(DismissEvent)),
            picker,
            _load_task: load_task,
        }
    }
}

impl Focusable for T3WorktreePicker {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for T3WorktreePicker {}

impl ModalView for T3WorktreePicker {}

impl Render for T3WorktreePicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("T3WorktreePicker")
            .w(rems(30.))
            .overflow_hidden()
            .elevation_3(cx)
            .child(self.picker.clone())
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
    }
}

#[derive(Clone)]
enum Entry {
    Project { title: String, path: PathBuf },
    Thread(T3ThreadEntry),
}

impl Entry {
    fn path(&self) -> &PathBuf {
        match self {
            Entry::Project { path, .. } => path,
            Entry::Thread(thread) => &thread.path,
        }
    }
}

fn flatten_projects(projects: Vec<T3Project>) -> Vec<Entry> {
    let mut entries = Vec::new();
    for project in projects {
        entries.push(Entry::Project {
            title: project.title.clone(),
            path: project.workspace_root,
        });
        for thread in project.threads {
            entries.push(Entry::Thread(thread));
        }
    }
    entries
}

/// Keeps a project whose title matches with all of its threads, and otherwise
/// only its matching threads under their project row.
fn filter_entries(entries: &[Entry], query: &str) -> Vec<Entry> {
    let query = query.trim().to_lowercase();
    let mut matches = Vec::new();
    let mut index = 0;
    while index < entries.len() {
        let Entry::Project { title, .. } = &entries[index] else {
            index += 1;
            continue;
        };
        let project_matches = query.is_empty() || title.to_lowercase().contains(&query);
        let thread_start = index + 1;
        let mut thread_end = thread_start;
        while matches!(entries.get(thread_end), Some(Entry::Thread(_))) {
            thread_end += 1;
        }
        let matching_threads = entries[thread_start..thread_end]
            .iter()
            .filter(|entry| {
                let Entry::Thread(thread) = entry else {
                    return false;
                };
                project_matches
                    || thread.title.to_lowercase().contains(&query)
                    || thread
                        .branch
                        .as_ref()
                        .is_some_and(|branch| branch.to_lowercase().contains(&query))
            })
            .cloned()
            .collect::<Vec<_>>();
        if project_matches || !matching_threads.is_empty() {
            matches.push(entries[index].clone());
            matches.extend(matching_threads);
        }
        index = thread_end;
    }
    matches
}

struct T3PickerDelegate {
    workspace: WeakEntity<Workspace>,
    current_path: Option<PathBuf>,
    entries: Vec<Entry>,
    matches: Vec<Entry>,
    selected_index: usize,
    is_loading: bool,
}

impl T3PickerDelegate {
    fn is_current(&self, path: &PathBuf) -> bool {
        self.current_path.as_ref().is_some_and(|current| {
            t3_threads::normalize_path(&current.to_string_lossy())
                == t3_threads::normalize_path(&path.to_string_lossy())
        })
    }

    fn open(&self, path: PathBuf, window: &mut Window, cx: &mut App) {
        let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() else {
            return;
        };
        let workspace = self.workspace.clone();
        window
            .spawn(cx, async move |cx| {
                let Ok(open_task) = multi_workspace.update_in(cx, |multi_workspace, window, cx| {
                    multi_workspace.find_or_create_local_workspace(
                        PathList::new(std::slice::from_ref(&path)),
                        None,
                        None,
                        OpenMode::Add,
                        None,
                        window,
                        cx,
                    )
                }) else {
                    return;
                };
                match open_task.await {
                    Ok(opened) => {
                        multi_workspace
                            .update_in(cx, |multi_workspace, window, cx| {
                                multi_workspace.activate(opened, None, window, cx);
                            })
                            .log_err();
                    }
                    Err(error) => {
                        workspace
                            .update(cx, |workspace, cx| {
                                workspace.show_toast(
                                    Toast::new(
                                        NotificationId::unique::<T3OpenToast>(),
                                        format!("Could not open {}: {error:#}", path.display()),
                                    ),
                                    cx,
                                );
                            })
                            .log_err();
                    }
                }
            })
            .detach();
    }
}

impl PickerDelegate for T3PickerDelegate {
    type ListItem = AnyElement;

    fn name() -> &'static str {
        "t3 worktree picker"
    }

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        "Switch to a T3 thread…".into()
    }

    fn editor_position(&self) -> PickerEditorPosition {
        PickerEditorPosition::Start
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(&mut self, ix: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {
        self.selected_index = ix;
    }

    fn no_matches_text(&self, _window: &mut Window, _cx: &mut App) -> Option<SharedString> {
        Some(
            if self.is_loading {
                "Loading T3 threads…"
            } else {
                "No T3 threads found"
            }
            .into(),
        )
    }

    fn update_matches(
        &mut self,
        query: String,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let matches = filter_entries(&self.entries, &query);
        self.selected_index = matches
            .iter()
            .position(|entry| matches!(entry, Entry::Thread(_)) && self.is_current(entry.path()))
            .unwrap_or(0);
        self.matches = matches;
        Task::ready(())
    }

    fn confirm(&mut self, _secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(entry) = self.matches.get(self.selected_index) else {
            return;
        };
        let path = entry.path().clone();
        if !self.is_current(&path) {
            self.open(path, window, cx);
        }
        cx.emit(DismissEvent);
    }

    fn dismissed(&mut self, _window: &mut Window, _cx: &mut Context<Picker<Self>>) {}

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let entry = self.matches.get(ix)?;
        let is_current = self.is_current(entry.path());
        let item = ListItem::new(SharedString::from(format!("t3-entry-{ix}")))
            .inset(true)
            .spacing(ListItemSpacing::Sparse)
            .toggle_state(selected);

        Some(match entry {
            Entry::Project { title, path } => item
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .gap_2()
                        .child(
                            Icon::new(IconName::Folder)
                                .color(Color::Muted)
                                .size(IconSize::Small),
                        )
                        .child(
                            Label::new(title.clone())
                                .weight(gpui::FontWeight::SEMIBOLD)
                                .single_line(),
                        )
                        .child(
                            div().flex_1().min_w_0().overflow_hidden().child(
                                Label::new(path.to_string_lossy().into_owned())
                                    .color(Color::Muted)
                                    .size(LabelSize::Small)
                                    .truncate_start(),
                            ),
                        ),
                )
                .into_any_element(),
            Entry::Thread(thread) => item
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .pl_4()
                        .gap_2()
                        .child(
                            Icon::new(if is_current {
                                IconName::Check
                            } else if thread.has_worktree {
                                IconName::GitWorktree
                            } else {
                                IconName::GitBranch
                            })
                            .color(Color::Muted)
                            .size(IconSize::Small),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .child(Label::new(thread.title.clone()).truncate()),
                        )
                        .when_some(thread.branch.clone(), |this, branch| {
                            this.child(
                                div().max_w(rems(9.)).min_w_0().overflow_hidden().child(
                                    Label::new(branch)
                                        .color(Color::Muted)
                                        .size(LabelSize::Small)
                                        .truncate(),
                                ),
                            )
                        }),
                )
                .into_any_element(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(title: &str, branch: Option<&str>) -> T3ThreadEntry {
        T3ThreadEntry {
            thread_id: title.to_string(),
            title: title.to_string(),
            path: PathBuf::from("/work").join(title),
            branch: branch.map(str::to_string),
            has_worktree: true,
        }
    }

    fn filtered_titles(query: &str) -> Vec<String> {
        let entries = flatten_projects(vec![
            T3Project {
                title: "Difft".to_string(),
                workspace_root: PathBuf::from("/difft"),
                threads: vec![
                    thread("Fix tests", Some("feature/stabilize")),
                    thread("Review mode", None),
                ],
            },
            T3Project {
                title: "Empty".to_string(),
                workspace_root: PathBuf::from("/empty"),
                threads: Vec::new(),
            },
            T3Project {
                title: "Website".to_string(),
                workspace_root: PathBuf::from("/website"),
                threads: vec![thread("Fix header", Some("main"))],
            },
        ]);
        filter_entries(&entries, query)
            .into_iter()
            .map(|entry| match entry {
                Entry::Project { title, .. } => title,
                Entry::Thread(thread) => format!("- {}", thread.title),
            })
            .collect()
    }

    #[test]
    fn test_filter_keeps_threads_under_their_project() {
        assert_eq!(
            filtered_titles(" "),
            [
                "Difft",
                "- Fix tests",
                "- Review mode",
                "Empty",
                "Website",
                "- Fix header"
            ]
        );
        assert_eq!(
            filtered_titles("fix"),
            ["Difft", "- Fix tests", "Website", "- Fix header"]
        );
        assert_eq!(
            filtered_titles("DIFFT"),
            ["Difft", "- Fix tests", "- Review mode"]
        );
        assert_eq!(filtered_titles("stabilize"), ["Difft", "- Fix tests"]);
        assert_eq!(filtered_titles("empty"), ["Empty"]);
        assert!(filtered_titles("missing").is_empty());
    }
}
