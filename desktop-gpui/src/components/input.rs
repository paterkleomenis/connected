//! Text input widget: single-line fields and multi-line text areas.
//!
//! One implementation backs both shapes. Single-line fields flatten line
//! breaks and shape without wrapping; multi-line fields
//! ([`TextInput::with_multiline`]) keep hard line breaks, soft-wrap to their
//! width and scroll vertically.
//!
//! Supports selection, clipboard, IME/marked text and keyboard navigation.
//! Views read `content` when their Save/Send button is clicked, and receive
//! [`TextInputEvent::Submit`] when Enter is pressed in single-line mode.

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, InspectorElementId,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    ScrollDelta, ScrollEvent, ShapedLine, SharedString, Style, TextAlign, TextRun, TextStyle,
    UTF16Selection, UnderlineStyle, Window, WrappedLine, actions, div, fill, point, prelude::*, px,
    relative, size,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::theme;

/// Multi-line row height, as a multiple of the font size.
const MULTILINE_LINE_HEIGHT_FACTOR: f32 = 1.5;

/// Single-line mode cannot display line breaks, so every write goes through here.
fn flatten_line_breaks(text: &str) -> String {
    if !text.contains('\r') && !text.contains('\n') {
        return text.to_owned();
    }

    let mut flattened = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                flattened.push(' ');
            }
            '\n' => flattened.push(' '),
            _ => flattened.push(ch),
        }
    }
    flattened
}

fn normalize_line_endings(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_owned();
    }
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn normalize_text(text: &str, multiline: bool) -> String {
    if multiline {
        normalize_line_endings(text)
    } else {
        flatten_line_breaks(text)
    }
}

fn line_starts(content: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (index, byte) in content.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(index + 1);
        }
    }
    starts
}

fn line_index_for_offset(starts: &[usize], offset: usize) -> usize {
    starts
        .partition_point(|start| *start <= offset)
        .saturating_sub(1)
}

actions!(
    text_input_actions,
    [
        Backspace,
        Delete,
        Left,
        Right,
        Up,
        Down,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        SelectAll,
        Home,
        End,
        ShowCharacterPalette,
        Paste,
        Cut,
        Copy,
        Submit,
        InsertNewline,
    ]
);

#[derive(Clone, Debug)]
pub enum TextInputEvent {
    Submit(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputSurface {
    Secondary,
    Tertiary,
}

/// Shaped lines plus the geometry needed to map between byte offsets and points.
struct Layout {
    lines: Vec<WrappedLine>,
    heights: Vec<Pixels>,
    starts: Vec<usize>,
    line_height: Pixels,
}

impl Layout {
    fn top(&self, index: usize) -> Pixels {
        self.heights[..index.min(self.heights.len())]
            .iter()
            .fold(px(0.), |top, height| top + *height)
    }

    fn height(&self) -> Pixels {
        self.heights
            .iter()
            .fold(px(0.), |height, line| height + *line)
    }

    /// Point for a byte offset, relative to the top-left of the content.
    fn point_for_offset(&self, offset: usize, line_height: Pixels) -> Option<Point<Pixels>> {
        if self.lines.is_empty() {
            // Empty content still needs a caret position.
            return Some(point(px(0.), px(0.)));
        }

        let index = line_index_for_offset(&self.starts, offset).min(self.lines.len() - 1);
        let line = &self.lines[index];
        let local = offset.saturating_sub(self.starts[index]).min(line.len());
        let position = line.position_for_index(local, line_height)?;
        Some(point(position.x, self.top(index) + position.y))
    }

    /// Closest byte offset to a point relative to the top-left of the content.
    fn offset_for_point(&self, position: Point<Pixels>, line_height: Pixels) -> usize {
        if self.lines.is_empty() {
            return 0;
        }

        let mut top = px(0.);
        for (index, line) in self.lines.iter().enumerate() {
            let height = self.heights[index];
            if position.y < top + height || index + 1 == self.lines.len() {
                let local_y = (position.y - top)
                    .max(px(0.))
                    .min((height - px(0.5)).max(px(0.)));
                let local = match line
                    .closest_index_for_position(point(position.x.max(px(0.)), local_y), line_height)
                {
                    Ok(local) | Err(local) => local,
                };
                return self.starts[index] + local.min(line.len());
            }
            top += height;
        }

        self.starts.last().copied().unwrap_or(0)
    }

    /// Selection rectangles for a byte range, one per wrapped row.
    fn selection_rects(
        &self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        scroll: Pixels,
        line_height: Pixels,
    ) -> Vec<Bounds<Pixels>> {
        let mut rects = Vec::new();
        if range.is_empty() {
            return rects;
        }

        for (index, line) in self.lines.iter().enumerate() {
            let line_start = self.starts[index];
            let line_end = line_start + line.len();
            let start = range.start.max(line_start);
            let end = range.end.min(line_end);
            if start >= end {
                continue;
            }

            let mut row_starts = vec![0];
            row_starts.extend(
                line.wrap_boundaries()
                    .iter()
                    .map(|boundary| line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix].index),
            );
            row_starts.push(line.len());

            let top = bounds.top() + self.top(index) - scroll;
            for row in 0..row_starts.len().saturating_sub(1) {
                let (row_start, row_end) = (row_starts[row], row_starts[row + 1]);
                let row_selection_start =
                    start.saturating_sub(line_start).clamp(row_start, row_end);
                let row_selection_end = end.saturating_sub(line_start).clamp(row_start, row_end);
                if row_selection_start >= row_selection_end {
                    continue;
                }

                let (Some(from), Some(to)) = (
                    line.position_for_index(row_selection_start, line_height),
                    line.position_for_index(row_selection_end, line_height),
                ) else {
                    continue;
                };

                rects.push(Bounds::new(
                    point(bounds.left() + from.x, top + from.y),
                    size((to.x - from.x).max(px(1.)), line_height),
                ));
            }
        }

        rects
    }
}

pub struct TextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    is_selecting: bool,
    font_size: f32,
    fill_height: bool,
    multiline: bool,
    surface: InputSurface,
    text_style: TextStyle,
    wrap_width: Pixels,
    scroll: Pixels,
    viewport_height: Pixels,
    last_bounds: Option<Bounds<Pixels>>,
}

impl EventEmitter<TextInputEvent> for TextInput {}

impl TextInput {
    pub fn new(placeholder: impl Into<SharedString>, cx: &mut Context<'_, Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content: "".into(),
            placeholder: placeholder.into(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            is_selecting: false,
            font_size: 14.0,
            fill_height: false,
            multiline: false,
            surface: InputSurface::Secondary,
            text_style: TextStyle::default(),
            wrap_width: px(600.),
            scroll: px(0.),
            viewport_height: px(0.),
            last_bounds: None,
        }
    }

    /// Turns the field into a multi-line text area: hard line breaks are kept,
    /// long lines soft-wrap and content scrolls vertically.
    pub fn with_multiline(mut self) -> Self {
        self.multiline = true;
        self
    }

    pub fn with_fill_height(mut self) -> Self {
        self.fill_height = true;
        self
    }

    pub fn with_surface(mut self, surface: InputSurface) -> Self {
        self.surface = surface;
        self
    }

    pub fn with_font_size(mut self, font_size: f32) -> Self {
        self.font_size = font_size;
        self
    }

    pub fn content(&self) -> &str {
        &self.content
    }

    pub fn is_empty(&self) -> bool {
        self.content.is_empty()
    }

    pub fn set_content(
        &mut self,
        text: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.content = normalize_text(&text.into(), self.multiline).into();
        self.selected_range = self.content.len()..self.content.len();
        self.selection_reversed = false;
        self.marked_range = None;
        self.scroll = px(0.);
        self.ensure_cursor_visible(window);
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn line_height(&self, window: &Window) -> Pixels {
        if self.multiline {
            px(self.font_size * MULTILINE_LINE_HEIGHT_FACTOR)
        } else {
            window.line_height()
        }
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn text_runs(&self, style: &TextStyle) -> Vec<TextRun> {
        let run = TextRun {
            len: self.content.len(),
            font: style.font(),
            color: style.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };

        match self.marked_range.clone() {
            Some(range) if range.start < range.end && range.end <= self.content.len() => {
                let mut runs = Vec::with_capacity(3);
                if range.start > 0 {
                    runs.push(TextRun {
                        len: range.start,
                        ..run.clone()
                    });
                }
                runs.push(TextRun {
                    len: range.end - range.start,
                    underline: Some(UnderlineStyle {
                        color: Some(style.color),
                        thickness: px(1.),
                        wavy: false,
                    }),
                    ..run.clone()
                });
                if range.end < self.content.len() {
                    runs.push(TextRun {
                        len: self.content.len() - range.end,
                        ..run
                    });
                }
                runs
            }
            _ => vec![run],
        }
    }

    fn layout(&self, window: &Window) -> Layout {
        let line_height = self.line_height(window);
        let runs = self.text_runs(&self.text_style);
        let wrap_width = self.multiline.then_some(self.wrap_width.max(px(1.)));
        let lines = window
            .text_system()
            .shape_text(
                self.content.clone(),
                px(self.font_size),
                &runs,
                wrap_width,
                None,
            )
            .map(|lines| lines.into_iter().collect::<Vec<_>>())
            .unwrap_or_default();

        Layout {
            heights: lines
                .iter()
                .map(|line| line.size(line_height).height)
                .collect(),
            starts: line_starts(&self.content),
            lines,
            line_height,
        }
    }

    fn ensure_cursor_visible(&mut self, window: &Window) {
        if !self.multiline {
            return;
        }

        let line_height = self.line_height(window);
        let layout = self.layout(window);
        let viewport = self.viewport_height.max(line_height);

        if let Some(cursor) = layout.point_for_offset(self.cursor_offset(), line_height) {
            if cursor.y < self.scroll {
                self.scroll = cursor.y;
            } else if cursor.y + line_height > self.scroll + viewport {
                self.scroll = cursor.y + line_height - viewport;
            }
        }

        self.clamp_scroll(layout.height(), viewport);
    }

    fn clamp_scroll(&mut self, content_height: Pixels, viewport: Pixels) {
        self.scroll = self
            .scroll
            .clamp(px(0.), (content_height - viewport).max(px(0.)));
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(index, _)| (index < offset).then_some(index))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(index, _)| (index > offset).then_some(index))
            .unwrap_or(self.content.len())
    }

    fn move_to(&mut self, offset: usize, window: &Window, cx: &mut Context<'_, Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        self.ensure_cursor_visible(window);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify()
    }

    fn select_to(&mut self, offset: usize, window: &Window, cx: &mut Context<'_, Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        self.ensure_cursor_visible(window);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify()
    }

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<'_, Self>) {
        let offset = if self.selected_range.is_empty() {
            self.previous_boundary(self.cursor_offset())
        } else {
            self.selected_range.start
        };
        self.move_to(offset, window, cx);
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<'_, Self>) {
        let offset = if self.selected_range.is_empty() {
            self.next_boundary(self.selected_range.end)
        } else {
            self.selected_range.end
        };
        self.move_to(offset, window, cx);
    }

    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<'_, Self>) {
        let offset = self.previous_boundary(self.cursor_offset());
        self.select_to(offset, window, cx);
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<'_, Self>) {
        let offset = self.next_boundary(self.cursor_offset());
        self.select_to(offset, window, cx);
    }

    fn move_vertically(
        &mut self,
        rows: f32,
        select: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.multiline {
            return;
        }

        let line_height = self.line_height(window);
        let layout = self.layout(window);
        let Some(cursor) = layout.point_for_offset(self.cursor_offset(), line_height) else {
            return;
        };
        let target = layout.offset_for_point(
            point(cursor.x, (cursor.y + line_height * rows).max(px(0.))),
            line_height,
        );
        if select {
            self.select_to(target, window, cx);
        } else {
            self.move_to(target, window, cx);
        }
    }

    fn up(&mut self, _: &Up, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.move_vertically(-1., false, window, cx);
    }

    fn down(&mut self, _: &Down, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.move_vertically(1., false, window, cx);
    }

    fn select_up(&mut self, _: &SelectUp, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.move_vertically(-1., true, window, cx);
    }

    fn select_down(&mut self, _: &SelectDown, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.move_vertically(1., true, window, cx);
    }

    fn visual_line_edge(&self, end: bool, window: &Window) -> usize {
        let line_height = self.line_height(window);
        let layout = self.layout(window);
        let Some(cursor) = layout.point_for_offset(self.cursor_offset(), line_height) else {
            return self.cursor_offset();
        };
        let x = if end { px(100_000.) } else { px(0.) };
        layout.offset_for_point(point(x, cursor.y), line_height)
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<'_, Self>) {
        let offset = if self.multiline {
            self.visual_line_edge(false, window)
        } else {
            0
        };
        self.move_to(offset, window, cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<'_, Self>) {
        let offset = if self.multiline {
            self.visual_line_edge(true, window)
        } else {
            self.content.len()
        };
        self.move_to(offset, window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.move_to(0, window, cx);
        self.select_to(self.content.len(), window, cx)
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.selected_range.is_empty() {
            let previous = self.previous_boundary(self.cursor_offset());
            if previous == self.cursor_offset() {
                window.play_system_bell();
                return;
            }
            self.select_to(previous, window, cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.selected_range.is_empty() {
            let next = self.next_boundary(self.cursor_offset());
            if next == self.cursor_offset() {
                window.play_system_bell();
                return;
            }
            self.select_to(next, window, cx)
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn insert_newline(
        &mut self,
        _: &InsertNewline,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.multiline {
            self.replace_text_in_range(None, "\n", window, cx);
        }
    }

    fn show_character_palette(
        &mut self,
        _: &ShowCharacterPalette,
        window: &mut Window,
        _: &mut Context<'_, Self>,
    ) {
        window.show_character_palette();
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<'_, Self>) {
        let text = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .filter(|text| !text.is_empty())
            .or_else(|| {
                let fallback = crate::utils::get_system_clipboard();
                (!fallback.is_empty()).then_some(fallback)
            });
        if let Some(text) = text {
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx)
        }
    }

    fn submit(&mut self, _: &Submit, window: &mut Window, cx: &mut Context<'_, Self>) {
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(TextInputEvent::Submit(self.content.to_string()));
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.focus_handle.focus(window, cx);
        self.is_selecting = true;
        window.request_virtual_keyboard();

        let offset = self.offset_for_mouse_position(event.position, window);
        if event.modifiers.shift {
            self.select_to(offset, window, cx);
        } else {
            self.move_to(offset, window, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _: &mut Context<'_, Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.is_selecting {
            let offset = self.offset_for_mouse_position(event.position, window);
            self.select_to(offset, window, cx);
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.multiline {
            return;
        }

        let line_height = self.line_height(window);
        let delta = match event.delta {
            ScrollDelta::Pixels(delta) => delta.y,
            ScrollDelta::Lines(delta) => line_height * delta.y,
        };
        let layout = self.layout(window);
        let viewport = self.viewport_height.max(line_height);
        let content_height = layout.height();
        self.scroll = (self.scroll - delta).max(px(0.));
        self.clamp_scroll(content_height, viewport);
        cx.notify();
    }

    fn offset_for_mouse_position(&self, position: Point<Pixels>, window: &Window) -> usize {
        let Some(bounds) = self.last_bounds else {
            return self.cursor_offset();
        };
        let line_height = self.line_height(window);
        let layout = self.layout(window);
        layout.offset_for_point(
            point(
                position.x - bounds.left(),
                position.y - bounds.top() + self.scroll,
            ),
            line_height,
        )
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;

        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }

        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;

        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }

        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }
}

impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<'_, Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<'_, Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.selected_range = self.range_from_utf16(&range_utf16);
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<'_, Self>,
    ) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<'_, Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        let range = range.start.min(self.content.len())..range.end.min(self.content.len());

        let new_text = normalize_text(new_text, self.multiline);
        self.content =
            (self.content[0..range.start].to_owned() + &new_text + &self.content[range.end..])
                .into();
        let cursor = range.start + new_text.len();
        self.selected_range = cursor..cursor;
        self.selection_reversed = false;
        self.marked_range = None;
        self.ensure_cursor_visible(window);
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());
        let range = range.start.min(self.content.len())..range.end.min(self.content.len());

        let new_text = normalize_text(new_text, self.multiline);
        self.content =
            (self.content[0..range.start].to_owned() + &new_text + &self.content[range.end..])
                .into();
        if !new_text.is_empty() {
            self.marked_range = Some(range.start..range.start + new_text.len());
        } else {
            self.marked_range = None;
        }
        let insertion_start_utf16 = self.offset_to_utf16(range.start);
        let inserted_length_utf16 = new_text.encode_utf16().count();
        self.selected_range = new_selected_range_utf16
            .map(|selected| {
                self.range_from_utf16(
                    &(insertion_start_utf16 + selected.start.min(inserted_length_utf16)
                        ..insertion_start_utf16 + selected.end.min(inserted_length_utf16)),
                )
            })
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
        self.selection_reversed = false;

        self.ensure_cursor_visible(window);
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        window: &mut Window,
        _cx: &mut Context<'_, Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.range_from_utf16(&range_utf16);
        let layout = self.layout(window);
        let start = layout.point_for_offset(range.start, layout.line_height)?;
        let end = layout.point_for_offset(range.end, layout.line_height)?;

        Some(Bounds::from_corners(
            point(
                element_bounds.left() + start.x,
                element_bounds.top() + start.y - self.scroll,
            ),
            point(
                element_bounds.left() + end.x,
                element_bounds.top() + end.y + layout.line_height - self.scroll,
            ),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range_utf16, bounds, window, cx)
            .into_iter()
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        _cx: &mut Context<'_, Self>,
    ) -> Option<usize> {
        let bounds = self.last_bounds?;
        let local: Point<Pixels> = bounds.localize(&position)?;
        let layout = self.layout(window);
        let offset =
            layout.offset_for_point(point(local.x, local.y + self.scroll), layout.line_height);
        Some(self.offset_to_utf16(offset))
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    layout: Layout,
    scroll: Pixels,
    selection: Vec<Bounds<Pixels>>,
    cursor: Option<Bounds<Pixels>>,
    placeholder: Option<ShapedLine>,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let multiline = self.input.read(cx).multiline;
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = if multiline {
            relative(1.).into()
        } else {
            window.line_height().into()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let style = window.text_style();
        let (font_size, content_is_empty, placeholder_text, cursor_offset, selected_range, scroll) = {
            let input = self.input.read(cx);
            (
                input.font_size,
                input.content.is_empty(),
                input.placeholder.clone(),
                input.cursor_offset(),
                input.selected_range.clone(),
                input.scroll,
            )
        };
        let multiline = self.input.read(cx).multiline;
        self.input.update(cx, |input, _| {
            input.text_style = style.clone();
            input.wrap_width = bounds.size.width.max(px(1.));
            input.viewport_height = bounds.size.height;
            input.last_bounds = Some(bounds);
        });

        let theme = theme::get(cx);
        let placeholder = if content_is_empty {
            let run = TextRun {
                len: placeholder_text.len(),
                font: style.font(),
                color: theme.text_tertiary.into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            Some(
                window
                    .text_system()
                    .shape_line(placeholder_text, px(font_size), &[run], None),
            )
        } else {
            None
        };

        let layout = self.input.read(cx).layout(window);
        let line_height = layout.line_height;
        let viewport = bounds.size.height.max(line_height);
        // Clamp to the content but do not chase the caret here: wheel scrolling
        // must be able to move the viewport away from the cursor. Caret
        // visibility is maintained by move_to/select_to and text insertion.
        let scroll = if multiline { scroll } else { px(0.) };
        let scroll = scroll.clamp(px(0.), (layout.height() - viewport).max(px(0.)));
        self.input.update(cx, |input, _| input.scroll = scroll);

        let selection = layout.selection_rects(selected_range, bounds, scroll, line_height);
        let cursor = layout
            .point_for_offset(cursor_offset, line_height)
            .filter(|cursor| cursor.y >= scroll && cursor.y < scroll + viewport)
            .map(|cursor| {
                Bounds::new(
                    point(bounds.left() + cursor.x, bounds.top() + cursor.y - scroll),
                    size(px(2.), line_height),
                )
            });

        PrepaintState {
            layout,
            scroll,
            selection,
            cursor,
            placeholder,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );

        let selection_color = theme::get(cx).info.opacity(0.25);
        let cursor_color = theme::get(cx).accent;
        let line_height = prepaint.layout.line_height;

        for rect in &prepaint.selection {
            window.paint_quad(fill(*rect, selection_color));
        }

        for (index, line) in prepaint.layout.lines.iter().enumerate() {
            let top = bounds.top() + prepaint.layout.top(index) - prepaint.scroll;
            if top >= bounds.bottom() || top + prepaint.layout.heights[index] <= bounds.top() {
                continue;
            }
            if let Err(error) = line.paint(
                point(bounds.left(), top),
                line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            ) {
                tracing::warn!("failed to paint text input: {error:#}");
            }
        }

        if let Some(placeholder) = prepaint.placeholder.as_ref()
            && let Err(error) = placeholder.paint(
                bounds.origin,
                line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            )
        {
            tracing::warn!("failed to paint text input placeholder: {error:#}");
        }

        if focus_handle.is_focused(window)
            && let Some(cursor) = prepaint.cursor
        {
            window.paint_quad(fill(cursor, cursor_color));
        }
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = theme::get(cx).clone();
        let focused = self.focus_handle.is_focused(window);
        // Multi-line geometry uses the layout line height; single-line keeps the
        // historical row height derived from the font size.
        let line_height = if self.multiline {
            self.line_height(window)
        } else {
            px(self.font_size * if self.fill_height { 1.6 } else { 1.4 })
        };
        let (pad_x, pad_y, radius) = if self.fill_height || self.multiline {
            (px(16.0), px(16.0), 16.0)
        } else {
            (px(10.0), px(6.0), 8.0)
        };
        let surface_bg = match self.surface {
            InputSurface::Secondary => theme.bg_secondary,
            InputSurface::Tertiary => {
                if focused {
                    theme.bg_secondary
                } else {
                    theme.bg_tertiary
                }
            }
        };
        let container = div()
            .flex()
            .w_full()
            .when(!self.multiline, |d| d.items_start())
            .when(self.fill_height || self.multiline, |d| d.h_full())
            .when(self.multiline, |d| d.flex_col().min_h_0().overflow_hidden())
            .key_context(if self.multiline {
                "TextArea"
            } else {
                "TextInput"
            })
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::show_character_palette))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::insert_newline))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll(cx.listener(Self::on_scroll))
            .text_size(px(self.font_size))
            .text_color(theme.text_primary)
            .line_height(line_height)
            .px(pad_x)
            .py(pad_y)
            .rounded(px(radius))
            .bg(surface_bg)
            .border_1()
            .when(self.surface == InputSurface::Tertiary, |d| d.border_2())
            .border_color(match (focused, self.surface) {
                (true, _) => theme.accent.into(),
                (false, InputSurface::Tertiary) => gpui::transparent_black(),
                (false, InputSurface::Secondary) => theme.border,
            });

        let text = TextElement { input: cx.entity() };
        if self.multiline {
            container.child(text)
        } else {
            container.child(div().flex_none().h(line_height).w_full().child(text))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_line_flattens_line_breaks() {
        assert_eq!(normalize_text("a\r\nb\rc\nd", false), "a b c d");
        assert_eq!(normalize_text("plain", false), "plain");
    }

    #[test]
    fn multiline_normalizes_line_endings() {
        assert_eq!(normalize_text("a\r\nb\rc\nd", true), "a\nb\nc\nd");
        assert_eq!(normalize_text("plain", true), "plain");
    }

    #[test]
    fn line_starts_maps_offsets_to_lines() {
        let starts = line_starts("ab\ncd\n");
        assert_eq!(starts, vec![0, 3, 6]);
        assert_eq!(line_index_for_offset(&starts, 0), 0);
        assert_eq!(line_index_for_offset(&starts, 2), 0);
        assert_eq!(line_index_for_offset(&starts, 3), 1);
        assert_eq!(line_index_for_offset(&starts, 5), 1);
        assert_eq!(line_index_for_offset(&starts, 6), 2);
    }
}
