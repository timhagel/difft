use super::*;

pub fn make_suggestion_styles(cx: &App) -> EditPredictionStyles {
    EditPredictionStyles {
        insertion: HighlightStyle {
            color: Some(cx.theme().status().predictive),
            ..HighlightStyle::default()
        },
        whitespace: HighlightStyle {
            background_color: Some(cx.theme().status().created_background),
            ..HighlightStyle::default()
        },
    }
}

pub(super) enum EditDisplayMode {
    TabAccept,
    DiffPopover,
    Inline,
}

pub(super) enum EditPrediction {
    Edit {
        // TODO could be a language::Anchor?
        edits: Vec<(Range<Anchor>, Arc<str>)>,
        /// Predicted cursor position as (anchor, offset_from_anchor).
        /// The anchor is in multibuffer coordinates; after applying edits,
        /// resolve the anchor and add the offset to get the final cursor position.
        cursor_position: Option<(Anchor, usize)>,
        edit_preview: Option<EditPreview>,
        display_mode: EditDisplayMode,
        snapshot: BufferSnapshot,
    },
    /// Move to a specific location in the active editor
    MoveWithin {
        target: Anchor,
        snapshot: BufferSnapshot,
    },
    /// Move to a specific location in a different editor (not the active one)
    MoveOutside {
        target: language::Anchor,
        snapshot: BufferSnapshot,
    },
}

pub(super) struct EditPredictionState {
    pub(super) inlay_ids: Vec<InlayId>,
    pub(super) completion: EditPrediction,
    pub(super) completion_id: Option<SharedString>,
    pub(super) invalidation_range: Option<Range<Anchor>>,
}

pub(super) enum EditPredictionSettings {
    Disabled,
    Enabled {
        show_in_menu: bool,
        preview_requires_modifier: bool,
    },
}

pub(super) enum MenuEditPredictionsPolicy {
    #[cfg(test)]
    Never,
    ByProvider,
}

pub(super) enum EditPredictionPreview {
    /// Modifier is not pressed
    Inactive { released_too_fast: bool },
    /// Modifier pressed
    Active {
        since: Instant,
        previous_scroll_position: Option<SharedScrollAnchor>,
    },
}

#[derive(Copy, Clone, Eq, PartialEq)]
pub(super) enum EditPredictionKeybindSurface {
    Inline,
    CursorPopoverCompact,
    CursorPopoverExpanded,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub(super) enum EditPredictionKeybindAction {
    Accept,
    Preview,
}

pub(super) struct EditPredictionKeybindDisplay {
    #[cfg(test)]
    pub(super) accept_keystroke: Option<gpui::KeybindingKeystroke>,
    #[cfg(test)]
    pub(super) preview_keystroke: Option<gpui::KeybindingKeystroke>,
    pub(super) displayed_keystroke: Option<gpui::KeybindingKeystroke>,
    pub(super) action: EditPredictionKeybindAction,
    pub(super) missing_accept_keystroke: bool,
    pub(super) show_hold_label: bool,
}

impl EditPredictionPreview {
    pub(super) fn released_too_fast(&self) -> bool {
        match self {
            EditPredictionPreview::Inactive { released_too_fast } => *released_too_fast,
            EditPredictionPreview::Active { .. } => false,
        }
    }

    pub(super) fn set_previous_scroll_position(
        &mut self,
        scroll_position: Option<SharedScrollAnchor>,
    ) {
        if let EditPredictionPreview::Active {
            previous_scroll_position,
            ..
        } = self
        {
            *previous_scroll_position = scroll_position;
        }
    }
}

pub(super) struct RegisteredEditPredictionDelegate {
    pub(super) provider: Arc<dyn EditPredictionDelegateHandle>,
    _subscription: Subscription,
}

pub(super) fn edit_prediction_edit_text(
    current_snapshot: &BufferSnapshot,
    edits: &[(Range<Anchor>, impl AsRef<str>)],
    edit_preview: &EditPreview,
    include_deletions: bool,
    multibuffer_snapshot: &MultiBufferSnapshot,
    cx: &App,
) -> HighlightedText {
    let edits = edits
        .iter()
        .filter_map(|(anchor, text)| {
            Some((
                multibuffer_snapshot
                    .anchor_range_to_buffer_anchor_range(anchor.clone())?
                    .1,
                text,
            ))
        })
        .collect::<Vec<_>>();

    edit_preview.highlight_edits(current_snapshot, &edits, include_deletions, cx)
}

impl Editor {
    pub fn set_edit_prediction_provider<T>(
        &mut self,
        provider: Option<Entity<T>>,
        trigger: EditPredictionRequestTrigger,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        T: EditPredictionDelegate,
    {
        self.edit_prediction_provider = provider.map(|provider| RegisteredEditPredictionDelegate {
            _subscription: cx.observe_in(&provider, window, |this, _, window, cx| {
                if this.focus_handle.is_focused(window) {
                    this.update_visible_edit_prediction(window, cx);
                }
            }),
            provider: Arc::new(provider),
        });
        self.update_edit_prediction_settings(cx);
        self.refresh_edit_prediction(false, false, trigger, window, cx);
    }

    pub fn set_edit_predictions_hidden_for_vim_mode(
        &mut self,
        hidden: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if hidden != self.edit_predictions_hidden_for_vim_mode {
            self.edit_predictions_hidden_for_vim_mode = hidden;
            if hidden {
                self.update_visible_edit_prediction(window, cx);
            } else {
                self.refresh_edit_prediction(
                    true,
                    false,
                    EditPredictionRequestTrigger::VimModeChanged,
                    window,
                    cx,
                );
            }
        }
    }

    pub fn toggle_edit_predictions(
        &mut self,
        _: &ToggleEditPrediction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.show_edit_predictions_override.is_some() {
            self.set_show_edit_predictions(None, window, cx);
        } else {
            let show_edit_predictions = !self.edit_predictions_enabled();
            self.set_show_edit_predictions(Some(show_edit_predictions), window, cx);
        }
    }

    pub fn set_show_edit_predictions(
        &mut self,
        show_edit_predictions: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_edit_predictions_override = show_edit_predictions;
        self.update_edit_prediction_settings(cx);

        if let Some(false) = show_edit_predictions {
            self.discard_edit_prediction(EditPredictionDiscardReason::Ignored, cx);
        } else {
            self.refresh_edit_prediction(
                false,
                true,
                EditPredictionRequestTrigger::Explicit,
                window,
                cx,
            );
        }
    }

    pub fn refresh_edit_prediction(
        &mut self,
        _debounce: bool,
        _user_requested: bool,
        _trigger: EditPredictionRequestTrigger,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<()> {
        Some(())
    }

    pub fn edit_predictions_enabled(&self) -> bool {
        match self.edit_prediction_settings {
            EditPredictionSettings::Disabled => false,
            EditPredictionSettings::Enabled { .. } => true,
        }
    }

    pub fn update_edit_prediction_settings(&mut self, cx: &mut Context<Self>) {
        if self.edit_prediction_provider.is_none() {
            self.edit_prediction_settings = EditPredictionSettings::Disabled;
            self.discard_edit_prediction(EditPredictionDiscardReason::Ignored, cx);
        }
    }

    pub fn edit_prediction_preview_is_active(&self) -> bool {
        matches!(
            self.edit_prediction_preview,
            EditPredictionPreview::Active { .. }
        )
    }

    pub fn edit_predictions_enabled_at_cursor(&self, _cx: &App) -> bool {
        false
    }

    pub fn show_edit_prediction(
        &mut self,
        _: &ShowEditPrediction,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    pub fn accept_next_word_edit_prediction(
        &mut self,
        _: &AcceptNextWordEditPrediction,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    pub fn accept_next_line_edit_prediction(
        &mut self,
        _: &AcceptNextLineEditPrediction,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    pub fn accept_edit_prediction(
        &mut self,
        _: &AcceptEditPrediction,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    pub fn has_active_edit_prediction(&self) -> bool {
        self.active_edit_prediction.is_some()
    }

    /// Returns true when we're displaying the edit prediction popover below the cursor
    /// like we are not previewing and the LSP autocomplete menu is visible
    /// or we are in `when_holding_modifier` mode.
    pub fn edit_prediction_visible_in_cursor_popover(&self, has_completion: bool) -> bool {
        if self.edit_prediction_preview_is_active()
            || !self.show_edit_predictions_in_menu()
            || !self.edit_predictions_enabled()
        {
            return false;
        }

        if self.has_visible_completions_menu() {
            return true;
        }

        has_completion && self.edit_prediction_requires_modifier()
    }

    pub fn edit_prediction_provider(&self) -> Option<Arc<dyn EditPredictionDelegateHandle>> {
        Some(self.edit_prediction_provider.as_ref()?.provider.clone())
    }

    pub(super) fn show_edit_predictions_in_menu(&self) -> bool {
        match self.edit_prediction_settings {
            EditPredictionSettings::Disabled => false,
            EditPredictionSettings::Enabled { show_in_menu, .. } => show_in_menu,
        }
    }

    pub(super) fn edit_prediction_requires_modifier(&self) -> bool {
        match self.edit_prediction_settings {
            EditPredictionSettings::Disabled => false,
            EditPredictionSettings::Enabled {
                preview_requires_modifier,
                ..
            } => preview_requires_modifier,
        }
    }

    pub(super) fn discard_edit_prediction(
        &mut self,
        reason: EditPredictionDiscardReason,
        cx: &mut Context<Self>,
    ) -> bool {
        self.take_active_edit_prediction(reason == EditPredictionDiscardReason::Ignored, cx)
    }

    pub(super) fn take_active_edit_prediction(
        &mut self,
        preserve_stale_in_menu: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(active_edit_prediction) = self.active_edit_prediction.take() else {
            if !preserve_stale_in_menu {
                self.stale_edit_prediction_in_menu = None;
            }
            return false;
        };

        self.splice_inlays(&active_edit_prediction.inlay_ids, Default::default(), cx);
        self.clear_highlights(HighlightKey::EditPredictionHighlight, cx);
        self.stale_edit_prediction_in_menu =
            preserve_stale_in_menu.then_some(active_edit_prediction);
        true
    }

    pub(super) fn update_edit_prediction_preview(
        &mut self,
        _modifiers: &Modifiers,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    pub(super) fn update_visible_edit_prediction(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<()> {
        None
    }

    pub(super) fn edit_prediction_cursor_popover_height(&self) -> Pixels {
        px(30.)
    }

    pub(super) fn render_edit_prediction_cursor_popover(
        &self,
        _min_width: Pixels,
        _max_width: Pixels,
        _cursor_point: Point,
        _style: &EditorStyle,
        _window: &mut Window,
        _cx: &mut Context<Editor>,
    ) -> Option<AnyElement> {
        None
    }

    pub(super) fn render_edit_prediction_popover(
        &mut self,
        _text_bounds: &Bounds<Pixels>,
        _content_origin: gpui::Point<Pixels>,
        _right_margin: Pixels,
        _editor_snapshot: &EditorSnapshot,
        _visible_row_range: Range<DisplayRow>,
        _scroll_top: ScrollOffset,
        _scroll_bottom: ScrollOffset,
        _line_layouts: &[LineWithInvisibles],
        _line_height: Pixels,
        _scroll_position: gpui::Point<ScrollOffset>,
        _scroll_pixel_position: gpui::Point<ScrollPixelOffset>,
        _newest_selection_head: Option<DisplayPoint>,
        _editor_width: Pixels,
        _style: &EditorStyle,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<(AnyElement, gpui::Point<Pixels>)> {
        None
    }
}
