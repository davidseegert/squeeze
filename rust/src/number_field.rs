//! A compact numeric-only text field for GPUI.
//!
//! GPUI is a low-level framework without a built-in text input. Squeeze only
//! needs numeric fields (percent, width, height), so this focuses on doing
//! those well: click to focus (the value highlights), type digits to replace,
//! backspace, paste, Enter/Escape to leave. All editing is validated in the
//! parent via `NumberFieldEvent::Changed`.

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton, SharedString,
    Subscription, Window, div, prelude::*, px,
};

use crate::theme::{ACCENT, ACCENT_DEEP, BAD, INK, LINE_STRONG, MONO, MUTED, PAPER, SURFACE, c};

#[derive(Clone, Debug)]
pub enum NumberFieldEvent {
    /// The text changed while typing or pasting.
    Changed,
    /// Focus left the field (Enter, Escape, Tab, or a click elsewhere); normalize now.
    Finished,
}

pub struct NumberField {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    allow_decimal: bool,
    max_len: usize,
    compact: bool,
    select_all: bool,
    invalid: bool,
    root_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<NumberFieldEvent> for NumberField {}

impl NumberField {
    pub fn new(
        placeholder: &'static str,
        allow_decimal: bool,
        max_len: usize,
        root_focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let focus_sub = cx.on_focus(&focus_handle, window, |this, _window, cx| {
            this.select_all = true;
            cx.notify();
        });
        let blur_sub = cx.on_blur(&focus_handle, window, |this, _window, cx| {
            this.select_all = false;
            cx.emit(NumberFieldEvent::Finished);
            cx.notify();
        });
        Self {
            focus_handle,
            content: "".into(),
            placeholder: placeholder.into(),
            allow_decimal,
            max_len,
            compact: false,
            select_all: false,
            invalid: false,
            root_focus,
            _subscriptions: vec![focus_sub, blur_sub],
        }
    }

    pub fn value(&self) -> &str {
        self.content.as_ref()
    }

    /// Compact styling for inline controls such as the linked quality inputs.
    pub fn set_compact(&mut self, compact: bool, cx: &mut Context<Self>) {
        if self.compact != compact {
            self.compact = compact;
            cx.notify();
        }
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window)
    }

    /// Programmatically replace the text without emitting Changed.
    pub fn set_value(&mut self, value: impl Into<SharedString>, cx: &mut Context<Self>) {
        let v: SharedString = value.into();
        if self.content != v {
            self.content = v;
            self.select_all = false;
            cx.notify();
        }
    }

    pub fn set_invalid(&mut self, invalid: bool, cx: &mut Context<Self>) {
        if self.invalid != invalid {
            self.invalid = invalid;
            cx.notify();
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    fn sanitize(&self, raw: &str) -> String {
        let mut out = String::new();
        let mut seen_dot = false;
        for ch in raw.chars() {
            if ch.is_ascii_digit() && out.len() < self.max_len {
                out.push(ch);
            } else if ch == '.' && self.allow_decimal && !seen_dot && !out.is_empty() && out.len() < self.max_len {
                seen_dot = true;
                out.push('.');
            } else if ch == '.' && self.allow_decimal && !seen_dot && out.is_empty() && out.len() < self.max_len {
                seen_dot = true;
                out.push('.');
            }
        }
        out
    }

    fn commit(&mut self, new_value: String, cx: &mut Context<Self>) {
        if self.content.as_ref() != new_value {
            self.content = new_value.into();
            cx.emit(NumberFieldEvent::Changed);
            cx.notify();
        }
    }

    fn on_mouse_down(&mut self, _: &gpui::MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        self.select_all = true;
        cx.stop_propagation();
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &event.keystroke;
        let cmd = ks.modifiers.platform || ks.modifiers.control;

        if ks.key == "escape" || ks.key == "enter" || ks.key == "return" {
            // Emit before leaving so parents can normalise the committed value (e.g. clamp out-of-range input).
            self.select_all = false;
            cx.emit(NumberFieldEvent::Finished);
            let root = self.root_focus.clone();
            window.focus(&root, cx);
            cx.stop_propagation();
            return;
        }
        if cmd && ks.key.eq_ignore_ascii_case("v") {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                let cleaned = self.sanitize(text.trim());
                self.select_all = false;
                self.commit(cleaned, cx);
            }
            cx.stop_propagation();
            return;
        }
        if cmd && ks.key.eq_ignore_ascii_case("a") {
            self.select_all = true;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if ks.key == "backspace" {
            if self.select_all {
                self.select_all = false;
                self.commit(String::new(), cx);
            } else {
                let mut next = self.content.to_string();
                next.pop();
                self.commit(next, cx);
            }
            cx.stop_propagation();
            return;
        }
        if ks.key == "delete" {
            if self.select_all {
                self.select_all = false;
                self.commit(String::new(), cx);
            }
            cx.stop_propagation();
            return;
        }
        if cmd || ks.modifiers.alt {
            return;
        }
        if let Some(ch) = ks.key_char.as_ref().and_then(|s| s.chars().next()) {
            if ch.is_ascii_digit() || (ch == '.' && self.allow_decimal) {
                let base = if self.select_all { String::new() } else { self.content.to_string() };
                let candidate = format!("{base}{ch}");
                let cleaned = self.sanitize(&candidate);
                self.select_all = false;
                self.commit(cleaned, cx);
                cx.stop_propagation();
            }
        }
    }
}

impl Focusable for NumberField {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for NumberField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus_handle.is_focused(window);
        let empty = self.content.is_empty();
        let highlighted = focused && self.select_all && !empty;

        let border = if self.invalid {
            c(BAD)
        } else if focused {
            c(INK)
        } else {
            c(LINE_STRONG)
        };
        let bg = if focused { c(PAPER) } else { c(SURFACE) };

        let mut text_el = div()
            .font_family(MONO)
            .text_size(px(12.5))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .line_height(px(18.));
        if empty {
            text_el = text_el.text_color(c(MUTED)).font_weight(gpui::FontWeight::NORMAL).child(self.placeholder.clone());
        } else if highlighted {
            text_el = text_el
                .text_color(c(INK))
                .child(div().bg(c(ACCENT)).rounded(px(4.)).px(px(3.)).text_color(c(0xffffff)).child(self.content.clone()));
        } else {
            text_el = text_el.text_color(c(INK)).child(self.content.clone());
        }

        let height = if self.compact { 27. } else { 38. };
        let pad_x = if self.compact { 4. } else { 10. };
        let radius = if self.compact { 8. } else { 10. };
        div()
            .flex()
            .items_center()
            .when(self.compact, |this| this.justify_center())
            .h(px(height))
            .flex_1()
            .min_w(px(0.))
            .px(px(pad_x))
            .rounded(px(radius))
            .bg(bg)
            .border_1()
            .border_color(border)
            .cursor_text()
            .track_focus(&self.focus_handle)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_key_down(cx.listener(Self::on_key_down))
            .child(text_el)
            .when(highlighted, |this| this.border_color(c(ACCENT_DEEP)))
    }
}
