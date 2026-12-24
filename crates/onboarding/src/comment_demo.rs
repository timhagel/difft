use std::ops::RangeInclusive;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, App, ClipboardItem, Context, Hsla, IntoElement,
    KeybindingKeystroke, MouseButton, MouseDownEvent, MouseUpEvent, Render, SharedString, Task,
    Window, ease_out_quint, linear, px,
};
use ui::{DiffStat, Divider, KeyBinding, Tooltip, prelude::*};
use ui_input::{ERASED_EDITOR_FACTORY, ErasedEditor};

const EXAMPLE_FILE_PATH: &str = "src/auth.rs";
const DEMO_COMMENT_TEXT: &str = "Check the scheme is \"Bearer\" and reject empty tokens.";
const DEMO_START_ROW: usize = 3;
const DEMO_END_ROW: usize = 5;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum DemoStage {
    HoverLine,
    SelectLines,
    AddComment,
    SendReview,
}

impl DemoStage {
    const ALL: [Self; 4] = [
        Self::HoverLine,
        Self::SelectLines,
        Self::AddComment,
        Self::SendReview,
    ];

    fn index(self) -> usize {
        match self {
            Self::HoverLine => 0,
            Self::SelectLines => 1,
            Self::AddComment => 2,
            Self::SendReview => 3,
        }
    }

    fn next(self) -> Self {
        match self {
            Self::HoverLine => Self::SelectLines,
            Self::SelectLines => Self::AddComment,
            Self::AddComment => Self::SendReview,
            Self::SendReview => Self::HoverLine,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::HoverLine => "Hover +",
            Self::SelectLines => "Select Lines",
            Self::AddComment => "Add Comment",
            Self::SendReview => "Send Review",
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::HoverLine => "Hover a line to reveal + in the gutter.",
            Self::SelectLines => "Click + or drag across lines to select a range.",
            Self::AddComment => "Write feedback and press Return to save it.",
            Self::SendReview => "Send all comments to your agent with Cmd-Enter.",
        }
    }

    fn duration(self) -> Duration {
        match self {
            Self::HoverLine => Duration::from_millis(1800),
            Self::SelectLines => Duration::from_millis(2000),
            Self::AddComment => Duration::from_millis(3200),
            Self::SendReview => Duration::from_millis(2400),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum DemoMode {
    Auto,
    Paused,
    Interactive,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum DiffLineKind {
    Context,
    Removed,
    Added,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum TokenStyle {
    Plain,
    Keyword,
    Function,
    Type,
    String,
    Parameter,
    Operator,
    Punctuation,
}

struct DiffLine {
    new_line: Option<u32>,
    kind: DiffLineKind,
    tokens: &'static [(&'static str, TokenStyle)],
}

const EXAMPLE_DIFF_LINES: [DiffLine; 7] = [
    DiffLine {
        new_line: Some(10),
        kind: DiffLineKind::Context,
        tokens: &[
            ("pub fn ", TokenStyle::Keyword),
            ("parse_bearer", TokenStyle::Function),
            ("(", TokenStyle::Punctuation),
            ("header", TokenStyle::Parameter),
            (": ", TokenStyle::Punctuation),
            ("&str", TokenStyle::Type),
            (") -> ", TokenStyle::Punctuation),
            ("Option", TokenStyle::Type),
            ("<", TokenStyle::Punctuation),
            ("&str", TokenStyle::Type),
            ("> {", TokenStyle::Punctuation),
        ],
    },
    DiffLine {
        new_line: None,
        kind: DiffLineKind::Removed,
        tokens: &[
            ("    ", TokenStyle::Plain),
            ("let ", TokenStyle::Keyword),
            ("token ", TokenStyle::Plain),
            ("= ", TokenStyle::Operator),
            ("header.", TokenStyle::Plain),
            ("strip_prefix", TokenStyle::Function),
            ("(", TokenStyle::Punctuation),
            ("\"Bearer \"", TokenStyle::String),
            (")?;", TokenStyle::Punctuation),
        ],
    },
    DiffLine {
        new_line: None,
        kind: DiffLineKind::Removed,
        tokens: &[
            ("    ", TokenStyle::Plain),
            ("Some", TokenStyle::Type),
            ("(token)", TokenStyle::Punctuation),
        ],
    },
    DiffLine {
        new_line: Some(11),
        kind: DiffLineKind::Added,
        tokens: &[
            ("    ", TokenStyle::Plain),
            ("let ", TokenStyle::Keyword),
            ("(_, token) ", TokenStyle::Plain),
            ("= ", TokenStyle::Operator),
            ("header.", TokenStyle::Plain),
            ("split_once", TokenStyle::Function),
            ("(", TokenStyle::Punctuation),
            ("' '", TokenStyle::String),
            (")?;", TokenStyle::Punctuation),
        ],
    },
    DiffLine {
        new_line: Some(12),
        kind: DiffLineKind::Added,
        tokens: &[
            ("    ", TokenStyle::Plain),
            ("let ", TokenStyle::Keyword),
            ("token ", TokenStyle::Plain),
            ("= ", TokenStyle::Operator),
            ("token.", TokenStyle::Plain),
            ("trim", TokenStyle::Function),
            ("();", TokenStyle::Punctuation),
        ],
    },
    DiffLine {
        new_line: Some(13),
        kind: DiffLineKind::Added,
        tokens: &[
            ("    ", TokenStyle::Plain),
            ("Some", TokenStyle::Type),
            ("(token)", TokenStyle::Punctuation),
        ],
    },
    DiffLine {
        new_line: Some(14),
        kind: DiffLineKind::Context,
        tokens: &[("}", TokenStyle::Punctuation)],
    },
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct DemoComment {
    id: usize,
    start_line: u32,
    end_line: u32,
    text: SharedString,
}

#[derive(Clone, Debug)]
struct DemoToast {
    message: SharedString,
    generation: usize,
}

pub(crate) struct CommentDemo {
    mode: DemoMode,
    stage: DemoStage,
    stage_generation: usize,
    overlay_generation: usize,
    toolbar_generation: usize,
    auto_selection_end_row: usize,
    typed_chars: usize,
    auto_return_highlight: bool,
    hovered_row: Option<usize>,
    drag_start_row: Option<usize>,
    drag_current_row: Option<usize>,
    interactive_range: Option<RangeInclusive<usize>>,
    interactive_editor: Option<Arc<dyn ErasedEditor>>,
    comments: Vec<DemoComment>,
    next_comment_id: usize,
    comments_expanded: bool,
    is_sending: bool,
    toast: Option<DemoToast>,
    toast_generation: usize,
    auto_play_task: Option<Task<()>>,
    send_task: Option<Task<()>>,
    toast_task: Option<Task<()>>,
}

impl CommentDemo {
    pub(crate) fn new(window: Option<&mut Window>, cx: &mut Context<Self>) -> Self {
        let interactive_editor = window.and_then(|window| {
            let factory = ERASED_EDITOR_FACTORY.get()?;
            let editor = factory(window, cx);
            editor.set_placeholder_text("Add a review comment...", window, cx);
            Some(editor)
        });

        let mut demo = Self {
            mode: DemoMode::Auto,
            stage: DemoStage::HoverLine,
            stage_generation: 1,
            overlay_generation: 0,
            toolbar_generation: 0,
            auto_selection_end_row: DEMO_START_ROW,
            typed_chars: 0,
            auto_return_highlight: false,
            hovered_row: None,
            drag_start_row: None,
            drag_current_row: None,
            interactive_range: None,
            interactive_editor,
            comments: Vec::new(),
            next_comment_id: 1,
            comments_expanded: true,
            is_sending: false,
            toast: None,
            toast_generation: 0,
            auto_play_task: None,
            send_task: None,
            toast_task: None,
        };
        demo.start_auto_stage(DemoStage::HoverLine, cx);
        demo
    }

    fn start_auto_stage(&mut self, stage: DemoStage, cx: &mut Context<Self>) {
        self.mode = DemoMode::Auto;
        self.stage = stage;
        self.stage_generation += 1;
        self.drag_start_row = None;
        self.drag_current_row = None;
        self.interactive_range = None;
        self.auto_return_highlight = false;
        self.is_sending = false;
        self.send_task = None;

        match stage {
            DemoStage::HoverLine => {
                self.auto_selection_end_row = DEMO_START_ROW;
                self.typed_chars = 0;
                self.comments.clear();
                self.toast = None;
            }
            DemoStage::SelectLines => {
                self.auto_selection_end_row = DEMO_START_ROW;
                self.typed_chars = 0;
                self.comments.clear();
                self.toast = None;
            }
            DemoStage::AddComment => {
                self.auto_selection_end_row = DEMO_END_ROW;
                self.typed_chars = 0;
                self.comments.clear();
                self.comments_expanded = true;
                self.toast = None;
                self.overlay_generation += 1;
            }
            DemoStage::SendReview => {
                self.auto_selection_end_row = DEMO_END_ROW;
                self.typed_chars = 0;
                self.comments_expanded = true;
                self.toast = None;
                if self.comments.is_empty() {
                    self.push_demo_comment();
                    self.toolbar_generation += 1;
                }
            }
        }

        self.schedule_stage_timeline(stage, cx);
        cx.notify();
    }

    fn schedule_stage_timeline(&mut self, stage: DemoStage, cx: &mut Context<Self>) {
        self.auto_play_task = Some(cx.spawn(async move |this, cx| match stage {
            DemoStage::HoverLine => {
                cx.background_executor().timer(stage.duration()).await;
                let _ = this.update(cx, |demo, cx| {
                    if demo.mode == DemoMode::Auto {
                        demo.start_auto_stage(stage.next(), cx);
                    }
                });
            }
            DemoStage::SelectLines => {
                cx.background_executor()
                    .timer(Duration::from_millis(320))
                    .await;
                let _ = this.update(cx, |demo, cx| {
                    if demo.mode == DemoMode::Auto && demo.stage == DemoStage::SelectLines {
                        demo.auto_selection_end_row = DEMO_START_ROW + 1;
                        cx.notify();
                    }
                });

                cx.background_executor()
                    .timer(Duration::from_millis(280))
                    .await;
                let _ = this.update(cx, |demo, cx| {
                    if demo.mode == DemoMode::Auto && demo.stage == DemoStage::SelectLines {
                        demo.auto_selection_end_row = DEMO_END_ROW;
                        demo.overlay_generation += 1;
                        cx.notify();
                    }
                });

                cx.background_executor()
                    .timer(Duration::from_millis(1400))
                    .await;
                let _ = this.update(cx, |demo, cx| {
                    if demo.mode == DemoMode::Auto {
                        demo.start_auto_stage(stage.next(), cx);
                    }
                });
            }
            DemoStage::AddComment => {
                let total_chars = DEMO_COMMENT_TEXT.chars().count();
                let step = 2;
                let mut current = 0;
                while current < total_chars {
                    cx.background_executor()
                        .timer(Duration::from_millis(48))
                        .await;
                    current = (current + step).min(total_chars);
                    let keep_going = this
                        .update(cx, |demo, cx| {
                            if demo.mode != DemoMode::Auto || demo.stage != DemoStage::AddComment {
                                return false;
                            }
                            demo.typed_chars = current;
                            cx.notify();
                            true
                        })
                        .unwrap_or(false);
                    if !keep_going {
                        return;
                    }
                }

                cx.background_executor()
                    .timer(Duration::from_millis(320))
                    .await;
                let _ = this.update(cx, |demo, cx| {
                    if demo.mode == DemoMode::Auto && demo.stage == DemoStage::AddComment {
                        demo.auto_return_highlight = true;
                        cx.notify();
                    }
                });

                cx.background_executor()
                    .timer(Duration::from_millis(220))
                    .await;
                let _ = this.update(cx, |demo, cx| {
                    if demo.mode == DemoMode::Auto && demo.stage == DemoStage::AddComment {
                        demo.auto_return_highlight = false;
                        demo.typed_chars = 0;
                        demo.push_demo_comment();
                        demo.toolbar_generation += 1;
                        cx.notify();
                    }
                });

                cx.background_executor()
                    .timer(Duration::from_millis(1250))
                    .await;
                let _ = this.update(cx, |demo, cx| {
                    if demo.mode == DemoMode::Auto {
                        demo.start_auto_stage(stage.next(), cx);
                    }
                });
            }
            DemoStage::SendReview => {
                cx.background_executor()
                    .timer(Duration::from_millis(550))
                    .await;
                let _ = this.update(cx, |demo, cx| {
                    if demo.mode == DemoMode::Auto && demo.stage == DemoStage::SendReview {
                        demo.is_sending = true;
                        cx.notify();
                    }
                });

                cx.background_executor()
                    .timer(Duration::from_millis(650))
                    .await;
                let _ = this.update(cx, |demo, cx| {
                    if demo.mode == DemoMode::Auto && demo.stage == DemoStage::SendReview {
                        demo.is_sending = false;
                        let count = demo.comments.len().max(1);
                        demo.comments.clear();
                        demo.show_toast(format_sent_message(count), cx);
                        cx.notify();
                    }
                });

                cx.background_executor()
                    .timer(Duration::from_millis(1200))
                    .await;
                let _ = this.update(cx, |demo, cx| {
                    if demo.mode == DemoMode::Auto {
                        demo.start_auto_stage(stage.next(), cx);
                    }
                });
            }
        }));
    }

    fn push_demo_comment(&mut self) {
        let id = self.next_comment_id;
        self.next_comment_id += 1;
        let start_line = EXAMPLE_DIFF_LINES[DEMO_START_ROW].new_line.unwrap_or(11);
        let end_line = EXAMPLE_DIFF_LINES[DEMO_END_ROW].new_line.unwrap_or(13);
        self.comments.push(DemoComment {
            id,
            start_line,
            end_line,
            text: DEMO_COMMENT_TEXT.into(),
        });
    }

    fn toggle_play_pause(&mut self, cx: &mut Context<Self>) {
        match self.mode {
            DemoMode::Auto => {
                self.mode = DemoMode::Paused;
                self.auto_play_task = None;
                cx.notify();
            }
            DemoMode::Paused => {
                let stage = self.stage;
                self.start_auto_stage(stage, cx);
            }
            DemoMode::Interactive => {
                self.start_auto_stage(DemoStage::HoverLine, cx);
            }
        }
    }

    fn replay(&mut self, cx: &mut Context<Self>) {
        self.start_auto_stage(DemoStage::HoverLine, cx);
    }

    fn jump_to_stage(&mut self, stage: DemoStage, cx: &mut Context<Self>) {
        self.start_auto_stage(stage, cx);
    }

    fn enter_interactive_mode(&mut self) {
        if self.mode != DemoMode::Interactive {
            self.mode = DemoMode::Interactive;
            self.auto_play_task = None;
            self.is_sending = false;
            self.auto_return_highlight = false;
            self.typed_chars = 0;
            self.comments.clear();
            self.toast = None;
        }
    }

    fn begin_line_drag(&mut self, row: usize, cx: &mut Context<Self>) {
        if EXAMPLE_DIFF_LINES
            .get(row)
            .and_then(|line| line.new_line)
            .is_none()
        {
            return;
        }
        self.enter_interactive_mode();
        self.drag_start_row = Some(row);
        self.drag_current_row = Some(row);
        cx.notify();
    }

    fn update_line_drag(&mut self, row: usize, cx: &mut Context<Self>) {
        if self.drag_start_row.is_none() {
            return;
        }
        if EXAMPLE_DIFF_LINES
            .get(row)
            .and_then(|line| line.new_line)
            .is_none()
        {
            return;
        }
        if self.drag_current_row != Some(row) {
            self.drag_current_row = Some(row);
            cx.notify();
        }
    }

    fn finish_line_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(start) = self.drag_start_row.take() else {
            return;
        };
        let end = self.drag_current_row.take().unwrap_or(start);
        let (range_start, range_end) = if start <= end {
            (start, end)
        } else {
            (end, start)
        };
        self.interactive_range = Some(range_start..=range_end);
        self.overlay_generation += 1;
        if let Some(editor) = self.interactive_editor.as_ref() {
            let focus_handle = editor.focus_handle(cx);
            window.focus(&focus_handle, cx);
        }
        cx.notify();
    }

    fn submit_interactive_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode != DemoMode::Interactive {
            return;
        }
        let Some(range) = self.interactive_range.clone() else {
            return;
        };
        let comment_text = self
            .interactive_editor
            .as_ref()
            .map(|editor| editor.text(cx).trim().to_string())
            .unwrap_or_default();
        if comment_text.is_empty() {
            return;
        }

        let start_line = EXAMPLE_DIFF_LINES[*range.start()].new_line.unwrap_or(11);
        let end_line = EXAMPLE_DIFF_LINES[*range.end()]
            .new_line
            .unwrap_or(start_line);
        let was_empty = self.comments.is_empty();
        let id = self.next_comment_id;
        self.next_comment_id += 1;
        self.comments.push(DemoComment {
            id,
            start_line,
            end_line,
            text: comment_text.into(),
        });
        self.comments_expanded = true;
        if was_empty {
            self.toolbar_generation += 1;
        }
        if let Some(editor) = self.interactive_editor.as_ref() {
            editor.clear(window, cx);
        }
        cx.notify();
    }

    fn close_composer(&mut self, cx: &mut Context<Self>) {
        if self.mode == DemoMode::Interactive {
            self.interactive_range = None;
            cx.notify();
        }
    }

    fn remove_comment(&mut self, comment_id: usize, cx: &mut Context<Self>) {
        self.comments.retain(|comment| comment.id != comment_id);
        cx.notify();
    }

    fn copy_comments(&mut self, cx: &mut Context<Self>) {
        if self.comments.is_empty() {
            return;
        }
        let markdown = format_comments_markdown(&self.comments);
        cx.write_to_clipboard(ClipboardItem::new_string(markdown));
        self.show_toast("Copied review as Markdown".into(), cx);
    }

    fn send_interactive_review(&mut self, cx: &mut Context<Self>) {
        if self.comments.is_empty() || self.is_sending {
            return;
        }
        self.enter_interactive_mode();
        self.is_sending = true;
        cx.notify();

        self.send_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(600))
                .await;
            let _ = this.update(cx, |demo, cx| {
                let count = demo.comments.len();
                demo.is_sending = false;
                demo.comments.clear();
                demo.interactive_range = None;
                demo.show_toast(format_sent_message(count), cx);
                cx.notify();
            });
        }));
    }

    fn show_toast(&mut self, message: SharedString, cx: &mut Context<Self>) {
        self.toast_generation += 1;
        let generation = self.toast_generation;
        self.toast = Some(DemoToast {
            message,
            generation,
        });
        cx.notify();

        self.toast_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(2200))
                .await;
            let _ = this.update(cx, |demo, cx| {
                if demo.toast_generation == generation {
                    demo.toast = None;
                    cx.notify();
                }
            });
        }));
    }

    fn active_selection_range(&self) -> Option<RangeInclusive<usize>> {
        if let (Some(start), Some(current)) = (self.drag_start_row, self.drag_current_row) {
            return Some(if start <= current {
                start..=current
            } else {
                current..=start
            });
        }
        match self.mode {
            DemoMode::Interactive => self.interactive_range.clone(),
            DemoMode::Auto | DemoMode::Paused => match self.stage {
                DemoStage::HoverLine => None,
                DemoStage::SelectLines => Some(DEMO_START_ROW..=self.auto_selection_end_row),
                DemoStage::AddComment => Some(DEMO_START_ROW..=DEMO_END_ROW),
                DemoStage::SendReview => {
                    if self.comments.is_empty() {
                        None
                    } else {
                        Some(DEMO_START_ROW..=DEMO_END_ROW)
                    }
                }
            },
        }
    }

    fn overlay_anchor_row(&self) -> Option<usize> {
        match self.mode {
            DemoMode::Interactive => self.interactive_range.as_ref().map(|range| *range.end()),
            DemoMode::Auto | DemoMode::Paused => match self.stage {
                DemoStage::HoverLine => None,
                DemoStage::SelectLines => {
                    if self.auto_selection_end_row == DEMO_END_ROW {
                        Some(DEMO_END_ROW)
                    } else {
                        None
                    }
                }
                DemoStage::AddComment => Some(DEMO_END_ROW),
                DemoStage::SendReview => {
                    if self.comments.is_empty() {
                        None
                    } else {
                        Some(DEMO_END_ROW)
                    }
                }
            },
        }
    }

    fn stage_for_indicator(&self) -> DemoStage {
        if self.mode != DemoMode::Interactive {
            return self.stage;
        }
        if self.is_sending || self.toast.is_some() {
            DemoStage::SendReview
        } else if !self.comments.is_empty() {
            DemoStage::SendReview
        } else if self.interactive_range.is_some() {
            DemoStage::AddComment
        } else if self.drag_start_row.is_some() {
            DemoStage::SelectLines
        } else {
            DemoStage::HoverLine
        }
    }

    fn hint_text(&self) -> &'static str {
        match self.mode {
            DemoMode::Interactive => {
                if self.is_sending {
                    "Sending comments…"
                } else if !self.comments.is_empty() {
                    "Click Send Review or press Cmd-Enter to send your comments."
                } else if self.interactive_range.is_some() {
                    "Type a comment and press Return to save it."
                } else {
                    "Click + on any line or drag across lines to try it."
                }
            }
            DemoMode::Auto | DemoMode::Paused => self.stage.hint(),
        }
    }

    fn render_stage_strip(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.theme().colors();
        let active_stage = self.stage_for_indicator();
        let is_auto = self.mode == DemoMode::Auto;

        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        h_flex()
                            .flex_1()
                            .gap_1p5()
                            .children(DemoStage::ALL.into_iter().map(|stage| {
                                let is_active = stage == active_stage;
                                let is_past = stage.index() < active_stage.index();
                                let stage_number = stage.index() + 1;
                                let stage_duration = stage.duration();
                                let animation_id = (
                                    SharedString::from(format!("stage-progress-{}", stage.index())),
                                    self.stage_generation,
                                );

                                v_flex()
                                    .id(SharedString::from(format!(
                                        "demo-stage-pill-{}",
                                        stage.index()
                                    )))
                                    .flex_1()
                                    .relative()
                                    .overflow_hidden()
                                    .cursor_pointer()
                                    .rounded_md()
                                    .border_1()
                                    .px_2p5()
                                    .py_1p5()
                                    .map(|this| {
                                        if is_active {
                                            this.bg(colors.element_selected.opacity(0.65))
                                                .border_color(colors.border_focused)
                                        } else {
                                            this.bg(colors.surface_background.opacity(0.6))
                                                .border_color(colors.border_variant)
                                                .hover(|style| {
                                                    style
                                                        .bg(colors.element_hover)
                                                        .border_color(colors.border)
                                                })
                                        }
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.jump_to_stage(stage, cx);
                                    }))
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(
                                                h_flex()
                                                    .size(px(16.))
                                                    .flex_none()
                                                    .justify_center()
                                                    .items_center()
                                                    .rounded_full()
                                                    .text_size(px(10.))
                                                    .map(|this| {
                                                        if is_active {
                                                            this.bg(colors.icon_accent).text_color(
                                                                colors.editor_background,
                                                            )
                                                        } else if is_past {
                                                            this.bg(colors
                                                                .icon_accent
                                                                .opacity(0.22))
                                                                .text_color(colors.text_accent)
                                                        } else {
                                                            this.bg(colors.element_background)
                                                                .text_color(colors.text_muted)
                                                        }
                                                    })
                                                    .child(format!("{stage_number}")),
                                            )
                                            .child(
                                                Label::new(stage.label())
                                                    .size(LabelSize::Small)
                                                    .color(if is_active {
                                                        Color::Default
                                                    } else {
                                                        Color::Muted
                                                    })
                                                    .truncate(),
                                            ),
                                    )
                                    .when(is_active && is_auto, |this| {
                                        this.child(
                                            div()
                                                .absolute()
                                                .left_0()
                                                .bottom_0()
                                                .h(px(2.))
                                                .bg(colors.icon_accent)
                                                .with_animation(
                                                    animation_id,
                                                    Animation::new(stage_duration)
                                                        .with_easing(linear),
                                                    |bar, delta| bar.w(relative(delta)),
                                                ),
                                        )
                                    })
                            })),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_1()
                            .child(
                                IconButton::new(
                                    "demo-play-pause",
                                    if is_auto {
                                        IconName::DebugPause
                                    } else {
                                        IconName::PlayFilled
                                    },
                                )
                                .icon_size(IconSize::Small)
                                .icon_color(Color::Muted)
                                .tooltip(Tooltip::text(if is_auto {
                                    "Pause Demo"
                                } else {
                                    "Play Demo"
                                }))
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.toggle_play_pause(cx);
                                    },
                                )),
                            )
                            .child(
                                IconButton::new("demo-replay", IconName::RotateCcw)
                                    .icon_size(IconSize::Small)
                                    .icon_color(Color::Muted)
                                    .tooltip(Tooltip::text("Replay Demo"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.replay(cx);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .px_0p5()
                    .child(
                        Label::new(self.hint_text())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .with_animation(
                        (
                            SharedString::new_static("demo-hint-fade"),
                            self.stage_generation,
                        ),
                        Animation::new(Duration::from_millis(220)).with_easing(ease_out_quint()),
                        |this, delta| {
                            this.opacity(0.35 + delta * 0.65)
                                .mt(px((1.0 - delta) * 3.0))
                        },
                    ),
            )
    }

    fn render_diff_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.theme().colors();
        let comment_count = self.comments.len();
        let send_highlighted = self.mode != DemoMode::Interactive
            && self.stage == DemoStage::SendReview
            && comment_count > 0;

        h_flex()
            .w_full()
            .justify_between()
            .items_center()
            .bg(colors.tab_bar_background)
            .border_b_1()
            .border_color(colors.border_variant)
            .pr_2()
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .px_3()
                    .py_2()
                    .bg(colors.editor_background)
                    .border_r_1()
                    .border_color(colors.border_variant)
                    .child(
                        Icon::new(IconName::GitBranch)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(Label::new("Changes since main").size(LabelSize::Small)),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .when(comment_count > 0, |this| {
                        let send_label = if self.is_sending {
                            "Sending…".to_string()
                        } else {
                            format!("Send Review ({comment_count})")
                        };

                        this.child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    Button::new(
                                        "demo-copy-review",
                                        format!("Copy Review ({comment_count})"),
                                    )
                                    .size(ButtonSize::Compact)
                                    .start_icon(
                                        Icon::new(IconName::Copy)
                                            .size(IconSize::XSmall)
                                            .color(Color::Muted),
                                    )
                                    .tooltip(Tooltip::text("Copy Review Comments"))
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.copy_comments(cx);
                                        },
                                    )),
                                )
                                .child(
                                    Button::new("demo-send-review", send_label)
                                        .size(ButtonSize::Compact)
                                        .style(if send_highlighted {
                                            ButtonStyle::Tinted(ui::TintColor::Accent)
                                        } else {
                                            ButtonStyle::Subtle
                                        })
                                        .disabled(self.is_sending)
                                        .start_icon(
                                            Icon::new(IconName::Send).size(IconSize::XSmall).color(
                                                if send_highlighted {
                                                    Color::Accent
                                                } else {
                                                    Color::Muted
                                                },
                                            ),
                                        )
                                        .tooltip(Tooltip::text("Send Review Comments"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.send_interactive_review(cx);
                                        })),
                                )
                                .child(Divider::vertical())
                                .with_animation(
                                    (
                                        SharedString::new_static("demo-toolbar-actions"),
                                        self.toolbar_generation,
                                    ),
                                    Animation::new(Duration::from_millis(240))
                                        .with_easing(ease_out_quint()),
                                    |group, delta| {
                                        group.opacity(delta).mr(px((1.0 - delta) * -10.0))
                                    },
                                ),
                        )
                    })
                    .child(DiffStat::new("onboarding-demo-diff-stat", 3, 2))
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(colors.element_background)
                            .border_1()
                            .border_color(colors.border_variant)
                            .child(
                                Icon::new(IconName::GitBranch)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(
                                Label::new("main")
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted),
                            ),
                    ),
            )
    }

    fn render_file_header(&self, cx: &App) -> impl IntoElement + use<> {
        let colors = cx.theme().colors();

        h_flex()
            .w_full()
            .gap_1p5()
            .items_center()
            .px_3()
            .py_1()
            .bg(colors.editor_subheader_background)
            .border_b_1()
            .border_color(colors.border_variant)
            .child(
                Icon::new(IconName::FileRust)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(Label::new(EXAMPLE_FILE_PATH).size(LabelSize::Small))
            .child(
                Label::new("parse_bearer")
                    .size(LabelSize::XSmall)
                    .color(Color::Muted),
            )
    }

    fn render_code_line(
        &self,
        row: usize,
        line: &DiffLine,
        selection: Option<&RangeInclusive<usize>>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let colors = theme.colors();
        let commentable = line.new_line.is_some();
        let is_selected = selection.is_some_and(|range| range.contains(&row));
        let is_auto_hovered = self.mode != DemoMode::Interactive
            && match self.stage {
                DemoStage::HoverLine => row == DEMO_START_ROW,
                DemoStage::SelectLines => row == self.auto_selection_end_row,
                DemoStage::AddComment | DemoStage::SendReview => false,
            };
        let is_user_hovered = commentable && self.hovered_row == Some(row);
        let show_plus_button = commentable && (is_user_hovered || is_auto_hovered);
        let pulse_plus = self.mode == DemoMode::Auto
            && self.stage == DemoStage::HoverLine
            && row == DEMO_START_ROW;

        let line_bg = if is_selected {
            colors.icon_accent.opacity(0.14)
        } else {
            match line.kind {
                DiffLineKind::Added => colors.editor_diff_hunk_added_background,
                DiffLineKind::Removed => colors.editor_diff_hunk_deleted_background,
                DiffLineKind::Context => {
                    if is_user_hovered || is_auto_hovered {
                        colors.editor_active_line_background.opacity(0.6)
                    } else {
                        gpui::transparent_black()
                    }
                }
            }
        };

        let gutter_bar_color = if is_selected {
            colors.icon_accent
        } else {
            match line.kind {
                DiffLineKind::Added => colors.version_control_added,
                DiffLineKind::Removed => colors.version_control_deleted,
                DiffLineKind::Context => gpui::transparent_black(),
            }
        };

        let line_number_text = line
            .new_line
            .map(|number| number.to_string())
            .unwrap_or_default();

        let rendered_tokens = line.tokens.iter().map(|(text, style)| {
            let color = syntax_color_for_token(*style, cx);
            div().text_color(color).child(*text)
        });

        h_flex()
            .id(SharedString::from(format!("demo-diff-row-{row}")))
            .w_full()
            .h(px(26.))
            .items_center()
            .bg(line_bg)
            .on_hover(cx.listener(move |this, hovered, _, cx| {
                if *hovered {
                    this.hovered_row = Some(row);
                    this.update_line_drag(row, cx);
                } else if this.hovered_row == Some(row) {
                    this.hovered_row = None;
                }
                cx.notify();
            }))
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                this.update_line_drag(row, cx);
            }))
            .child(div().w(px(3.)).h_full().flex_none().bg(gutter_bar_color))
            .child(
                h_flex()
                    .w(px(34.))
                    .flex_none()
                    .justify_end()
                    .pr_2()
                    .font_buffer(cx)
                    .text_size(px(12.))
                    .text_color(if is_selected || is_user_hovered || is_auto_hovered {
                        colors.editor_active_line_number
                    } else {
                        colors.editor_line_number
                    })
                    .child(line_number_text),
            )
            .child(
                h_flex()
                    .w(px(24.))
                    .h_full()
                    .flex_none()
                    .justify_center()
                    .items_center()
                    .when(show_plus_button, |this| {
                        let plus_bg = if is_auto_hovered {
                            colors.icon_accent.opacity(0.32)
                        } else {
                            colors.text.opacity(0.14)
                        };
                        let plus_border = if is_auto_hovered {
                            colors.icon_accent.opacity(0.6)
                        } else {
                            colors.text.opacity(0.12)
                        };

                        let button = h_flex()
                            .id(SharedString::from(format!("demo-gutter-plus-{row}")))
                            .cursor_pointer()
                            .size(px(20.))
                            .justify_center()
                            .items_center()
                            .rounded_sm()
                            .border_1()
                            .border_color(plus_border)
                            .bg(plus_bg)
                            .hover(|style| {
                                style
                                    .bg(colors.icon_accent.opacity(0.4))
                                    .border_color(colors.icon_accent.opacity(0.6))
                            })
                            .tooltip(Tooltip::text("Add Review (drag to select multiple lines)"))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                    this.begin_line_drag(row, cx);
                                }),
                            )
                            .child(Icon::new(IconName::Plus).size(IconSize::XSmall));

                        if pulse_plus {
                            this.child(
                                button.with_animation(
                                    (
                                        SharedString::new_static("demo-plus-reveal"),
                                        self.stage_generation,
                                    ),
                                    Animation::new(Duration::from_millis(260))
                                        .with_easing(ease_out_quint()),
                                    |element, delta| element.opacity(delta),
                                ),
                            )
                        } else {
                            this.child(button)
                        }
                    }),
            )
            .child(
                div()
                    .w(px(14.))
                    .flex_none()
                    .font_buffer(cx)
                    .text_size(px(12.))
                    .text_color(match line.kind {
                        DiffLineKind::Added => colors.version_control_added,
                        DiffLineKind::Removed => colors.version_control_deleted,
                        DiffLineKind::Context => gpui::transparent_black(),
                    })
                    .child(match line.kind {
                        DiffLineKind::Added => "+",
                        DiffLineKind::Removed => "-",
                        DiffLineKind::Context => " ",
                    }),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .pr_3()
                    .font_buffer(cx)
                    .text_size(px(12.5))
                    .whitespace_nowrap()
                    .children(rendered_tokens),
            )
    }

    fn render_review_overlay(
        &self,
        selection: RangeInclusive<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colors = cx.theme().colors();
        let start_line = EXAMPLE_DIFF_LINES[*selection.start()]
            .new_line
            .unwrap_or(11);
        let end_line = EXAMPLE_DIFF_LINES[*selection.end()]
            .new_line
            .unwrap_or(start_line);
        let range_label =
            (start_line != end_line).then(|| format!("Lines {start_line}-{end_line}"));
        let comment_count = self.comments.len();
        let is_interactive = self.mode == DemoMode::Interactive;
        let is_typing_auto =
            !is_interactive && self.stage == DemoStage::AddComment && self.comments.is_empty();

        let typed_preview: String = DEMO_COMMENT_TEXT.chars().take(self.typed_chars).collect();

        let input_content: AnyElement = if is_interactive {
            if let Some(editor) = self.interactive_editor.as_ref() {
                editor.render(window, cx)
            } else {
                Label::new("Add a review comment...")
                    .size(LabelSize::Small)
                    .color(Color::Placeholder)
                    .into_any_element()
            }
        } else if typed_preview.is_empty() {
            h_flex()
                .items_center()
                .child(
                    Label::new("Add a review comment...")
                        .size(LabelSize::Small)
                        .color(Color::Placeholder),
                )
                .into_any_element()
        } else {
            h_flex()
                .items_center()
                .child(div().text_sm().text_color(colors.text).child(typed_preview))
                .when(is_typing_auto, |this| {
                    this.child(
                        div()
                            .w(px(1.5))
                            .h(px(14.))
                            .ml(px(1.))
                            .bg(colors.icon_accent),
                    )
                })
                .into_any_element()
        };

        v_flex()
            .w_full()
            .bg(colors.editor_background)
            .border_t_1()
            .border_b_1()
            .border_color(colors.border)
            .px_2()
            .py_2()
            .gap_2()
            .when_some(range_label, |this, label| {
                this.child(
                    h_flex()
                        .px_2()
                        .child(Label::new(label).size(LabelSize::Small).color(Color::Muted)),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1p5()
                    .rounded_md()
                    .bg(colors.surface_background)
                    .child(
                        h_flex()
                            .size(px(20.))
                            .flex_none()
                            .justify_center()
                            .items_center()
                            .rounded_full()
                            .child(
                                Icon::new(IconName::Person)
                                    .size(IconSize::Small)
                                    .color(Color::Muted),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .border_1()
                            .border_color(if is_typing_auto || is_interactive {
                                colors.border_focused
                            } else {
                                colors.border
                            })
                            .rounded_md()
                            .bg(colors.editor_background)
                            .px_2()
                            .py_1()
                            .child(input_content),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_1()
                            .child(
                                IconButton::new("demo-review-close", IconName::Close)
                                    .icon_color(Color::Muted)
                                    .icon_size(IconSize::XSmall)
                                    .tooltip(Tooltip::text("Close"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_composer(cx);
                                    })),
                            )
                            .child(
                                IconButton::new("demo-review-submit", IconName::Return)
                                    .style(if self.auto_return_highlight {
                                        ButtonStyle::Tinted(ui::TintColor::Accent)
                                    } else {
                                        ButtonStyle::Subtle
                                    })
                                    .icon_color(if self.auto_return_highlight {
                                        Color::Accent
                                    } else {
                                        Color::Muted
                                    })
                                    .icon_size(IconSize::XSmall)
                                    .tooltip(Tooltip::text("Add Comment"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.submit_interactive_comment(window, cx);
                                    })),
                            ),
                    ),
            )
            .when(comment_count > 0, |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .child(
                            h_flex()
                                .id("demo-comments-toggle")
                                .w_full()
                                .items_center()
                                .gap_1()
                                .px_2()
                                .py_1()
                                .cursor_pointer()
                                .rounded_md()
                                .hover(|style| style.bg(colors.ghost_element_hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.comments_expanded = !this.comments_expanded;
                                    cx.notify();
                                }))
                                .child(
                                    Icon::new(if self.comments_expanded {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .size(IconSize::Small)
                                    .color(Color::Muted),
                                )
                                .child(
                                    Label::new(format!(
                                        "{comment_count} Comment{}",
                                        if comment_count == 1 { "" } else { "s" }
                                    ))
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                                ),
                        )
                        .when(self.comments_expanded, |list| {
                            list.children(self.comments.iter().map(|comment| {
                                let comment_id = comment.id;
                                let line_badge = if comment.start_line == comment.end_line {
                                    format!("L{}", comment.start_line)
                                } else {
                                    format!("L{}-{}", comment.start_line, comment.end_line)
                                };

                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .gap_2()
                                    .px_2()
                                    .py_1p5()
                                    .rounded_md()
                                    .bg(colors.surface_background)
                                    .child(
                                        h_flex()
                                            .size(px(20.))
                                            .flex_none()
                                            .justify_center()
                                            .items_center()
                                            .child(
                                                Icon::new(IconName::Person)
                                                    .size(IconSize::Small)
                                                    .color(Color::Muted),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_sm()
                                            .text_color(colors.text)
                                            .child(comment.text.clone()),
                                    )
                                    .child(
                                        Label::new(line_badge)
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted),
                                    )
                                    .when(is_interactive, |row| {
                                        row.child(
                                            IconButton::new(
                                                SharedString::from(format!(
                                                    "demo-delete-comment-{comment_id}"
                                                )),
                                                IconName::Trash,
                                            )
                                            .icon_size(IconSize::XSmall)
                                            .icon_color(Color::Muted)
                                            .tooltip(Tooltip::text("Delete Comment"))
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    this.remove_comment(comment_id, cx);
                                                }),
                                            ),
                                        )
                                    })
                            }))
                        })
                        .with_animation(
                            (
                                SharedString::new_static("demo-comment-list-reveal"),
                                comment_count,
                            ),
                            Animation::new(Duration::from_millis(220))
                                .with_easing(ease_out_quint()),
                            |section, delta| section.opacity(delta).mt(px((1.0 - delta) * -4.0)),
                        ),
                )
            })
            .with_animation(
                (
                    SharedString::new_static("demo-overlay-reveal"),
                    self.overlay_generation,
                ),
                Animation::new(Duration::from_millis(260)).with_easing(ease_out_quint()),
                |overlay, delta| overlay.opacity(delta).mt(px((1.0 - delta) * -6.0)),
            )
    }

    fn render_shortcut_footer(&self, cx: &App) -> impl IntoElement + use<> {
        let colors = cx.theme().colors();
        let send_shortcut = if cfg!(target_os = "macos") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        };
        let switch_shortcut = if cfg!(target_os = "macos") {
            "cmd-k"
        } else {
            "ctrl-k"
        };

        h_flex()
            .w_full()
            .justify_between()
            .items_center()
            .px_3()
            .py_1p5()
            .bg(colors.status_bar_background.opacity(0.55))
            .border_t_1()
            .border_color(colors.border_variant)
            .child(
                h_flex()
                    .gap_4()
                    .items_center()
                    .child(render_shortcut_item("Add comment", "enter", cx))
                    .child(render_shortcut_item("Send review", send_shortcut, cx))
                    .child(render_shortcut_item("Switch worktree", switch_shortcut, cx)),
            )
            .child(
                Label::new(if self.mode == DemoMode::Interactive {
                    "Interactive"
                } else {
                    "Example"
                })
                .size(LabelSize::XSmall)
                .color(Color::Muted),
            )
    }
}

impl Render for CommentDemo {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let selection = self.active_selection_range();
        let overlay_anchor = self.overlay_anchor_row();

        let stage_strip = self.render_stage_strip(cx);
        let diff_toolbar = self.render_diff_toolbar(cx);
        let mut code_rows: Vec<AnyElement> = Vec::with_capacity(EXAMPLE_DIFF_LINES.len() + 1);
        for (row, line) in EXAMPLE_DIFF_LINES.iter().enumerate() {
            code_rows.push(
                self.render_code_line(row, line, selection.as_ref(), cx)
                    .into_any_element(),
            );
            if overlay_anchor == Some(row) {
                if let Some(active_selection) = selection.clone() {
                    code_rows.push(
                        self.render_review_overlay(active_selection, window, cx)
                            .into_any_element(),
                    );
                }
            }
        }
        let file_header = self.render_file_header(cx);
        let shortcut_footer = self.render_shortcut_footer(cx);
        let border_color = cx.theme().colors().border;
        let editor_background = cx.theme().colors().editor_background;
        let elevated_surface_background = cx.theme().colors().elevated_surface_background;

        v_flex()
            .id("onboarding-comment-demo")
            .w_full()
            .gap_3()
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                this.submit_interactive_comment(window, cx);
            }))
            .on_action(cx.listener(|this, _: &menu::SecondaryConfirm, _, cx| {
                this.send_interactive_review(cx);
            }))
            .on_action(cx.listener(|this, _: &menu::Cancel, _, cx| {
                this.close_composer(cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, window, cx| {
                    this.finish_line_drag(window, cx);
                }),
            )
            .child(stage_strip)
            .child(
                v_flex()
                    .relative()
                    .w_full()
                    .rounded_lg()
                    .overflow_hidden()
                    .border_1()
                    .border_color(border_color)
                    .bg(editor_background)
                    .shadow_md()
                    .child(diff_toolbar)
                    .child(file_header)
                    .child(v_flex().w_full().py_1().children(code_rows))
                    .child(shortcut_footer)
                    .when_some(self.toast.clone(), |this, toast| {
                        this.child(
                            h_flex()
                                .absolute()
                                .right_3()
                                .bottom(px(36.))
                                .gap_1p5()
                                .items_center()
                                .px_2p5()
                                .py_1p5()
                                .rounded_md()
                                .bg(elevated_surface_background)
                                .border_1()
                                .border_color(border_color)
                                .shadow_md()
                                .child(
                                    Icon::new(IconName::Check)
                                        .size(IconSize::Small)
                                        .color(Color::Success),
                                )
                                .child(Label::new(toast.message).size(LabelSize::Small))
                                .with_animation(
                                    (
                                        SharedString::new_static("demo-toast-reveal"),
                                        toast.generation,
                                    ),
                                    Animation::new(Duration::from_millis(220))
                                        .with_easing(ease_out_quint()),
                                    |toast_el, delta| {
                                        toast_el.opacity(delta).bottom(px(28.0 + delta * 8.0))
                                    },
                                ),
                        )
                    }),
            )
    }
}

fn render_shortcut_item(
    label: &'static str,
    keystroke: &'static str,
    cx: &App,
) -> impl IntoElement + use<> {
    let vim_mode = KeyBinding::is_vim_mode(cx);
    h_flex()
        .gap_1p5()
        .items_center()
        .child(
            Label::new(label)
                .size(LabelSize::XSmall)
                .color(Color::Muted),
        )
        .when_some(gpui::Keystroke::parse(keystroke).ok(), |this, parsed| {
            let keystrokes = Rc::from([KeybindingKeystroke::from_keystroke(parsed)]);
            this.child(KeyBinding::from_keystrokes(keystrokes, vim_mode).size(rems_from_px(10_f32)))
        })
}

fn syntax_color_for_token(style: TokenStyle, cx: &App) -> Hsla {
    let theme = cx.theme();
    let syntax = theme.syntax();
    let fallback = theme.colors().editor_foreground;

    let style_name = match style {
        TokenStyle::Plain => return fallback,
        TokenStyle::Keyword => "keyword",
        TokenStyle::Function => "function",
        TokenStyle::Type => "type",
        TokenStyle::String => "string",
        TokenStyle::Parameter => "variable.parameter",
        TokenStyle::Operator => "operator",
        TokenStyle::Punctuation => "punctuation",
    };

    syntax
        .style_for_name(style_name)
        .and_then(|highlight| highlight.color)
        .unwrap_or(fallback)
}

fn format_sent_message(count: usize) -> SharedString {
    if count == 1 {
        "Sent 1 comment".into()
    } else {
        format!("Sent {count} comments").into()
    }
}

fn format_comments_markdown(comments: &[DemoComment]) -> String {
    let mut output = String::from("Review comments from Epact:\n");
    for comment in comments {
        if comment.start_line == comment.end_line {
            output.push_str(&format!(
                "\n### {EXAMPLE_FILE_PATH}:{}\n",
                comment.start_line
            ));
        } else {
            output.push_str(&format!(
                "\n### {EXAMPLE_FILE_PATH}:{}-{}\n",
                comment.start_line, comment.end_line
            ));
        }
        output.push_str(&comment.text);
        output.push('\n');
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[test]
    fn test_format_sent_message_pluralization() {
        assert_eq!(format_sent_message(1), "Sent 1 comment");
        assert_eq!(format_sent_message(2), "Sent 2 comments");
    }

    #[test]
    fn test_format_comments_markdown_single_and_range() {
        let markdown = format_comments_markdown(&[
            DemoComment {
                id: 1,
                start_line: 11,
                end_line: 13,
                text: DEMO_COMMENT_TEXT.into(),
            },
            DemoComment {
                id: 2,
                start_line: 14,
                end_line: 14,
                text: "Add unit test".into(),
            },
        ]);
        assert_eq!(
            markdown,
            "Review comments from Epact:\n\
             \n### src/auth.rs:11-13\n\
             Check the scheme is \"Bearer\" and reject empty tokens.\n\
             \n### src/auth.rs:14\n\
             Add unit test\n"
        );
    }

    #[gpui::test]
    async fn test_auto_demo_advances_through_all_stages(cx: &mut TestAppContext) {
        let demo = cx.new(|cx| CommentDemo::new(None, cx));

        demo.read_with(cx, |demo, _| {
            assert_eq!(demo.mode, DemoMode::Auto);
            assert_eq!(demo.stage, DemoStage::HoverLine);
            assert!(demo.comments.is_empty());
        });

        cx.executor().advance_clock(Duration::from_millis(1900));
        cx.run_until_parked();
        demo.read_with(cx, |demo, _| {
            assert_eq!(demo.stage, DemoStage::SelectLines);
        });

        cx.executor().advance_clock(Duration::from_millis(2100));
        cx.run_until_parked();
        demo.read_with(cx, |demo, _| {
            assert_eq!(demo.stage, DemoStage::AddComment);
        });

        // Advance through typing + return press + pause to reach SendReview
        for _ in 0..32 {
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
            let in_send_review = demo.read_with(cx, |demo, _| demo.stage == DemoStage::SendReview);
            if in_send_review {
                break;
            }
        }
        demo.read_with(cx, |demo, _| {
            assert_eq!(demo.stage, DemoStage::SendReview);
            assert_eq!(demo.comments.len(), 1);
        });

        // Advance through Sending… to Sent confirmation
        for _ in 0..13 {
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
        }
        demo.read_with(cx, |demo, _| {
            assert_eq!(demo.stage, DemoStage::SendReview);
            assert!(demo.comments.is_empty());
            assert_eq!(
                demo.toast.as_ref().map(|toast| toast.message.as_ref()),
                Some("Sent 1 comment")
            );
        });

        // Pause halts auto-play; replay returns to HoverLine
        demo.update(cx, |demo, cx| demo.toggle_play_pause(cx));
        demo.read_with(cx, |demo, _| {
            assert_eq!(demo.mode, DemoMode::Paused);
        });

        demo.update(cx, |demo, cx| demo.replay(cx));
        demo.read_with(cx, |demo, _| {
            assert_eq!(demo.mode, DemoMode::Auto);
            assert_eq!(demo.stage, DemoStage::HoverLine);
            assert!(demo.comments.is_empty());
        });
    }

    #[gpui::test]
    async fn test_interactive_drag_selection_and_ignore_deleted_lines(cx: &mut TestAppContext) {
        let demo = cx.new(|cx| CommentDemo::new(None, cx));

        // Row 1 is a deleted line (new_line == None) and should not start a drag
        demo.update(cx, |demo, cx| demo.begin_line_drag(1, cx));
        demo.read_with(cx, |demo, _| {
            assert_eq!(demo.mode, DemoMode::Auto);
            assert!(demo.drag_start_row.is_none());
        });

        // Dragging upwards from row 5 to row 3 normalizes to 3..=5
        demo.update(cx, |demo, cx| {
            demo.begin_line_drag(5, cx);
            demo.update_line_drag(3, cx);
        });
        demo.read_with(cx, |demo, _| {
            assert_eq!(demo.mode, DemoMode::Interactive);
            assert_eq!(demo.active_selection_range(), Some(3..=5));
        });
    }
}
