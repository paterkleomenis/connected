use std::cmp::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, Context, FontWeight, Image, ImageFormat, ImageSource, IntoElement, MouseButton,
    ObjectFit, Stateful, Window, div, img, point, prelude::*, px, uniform_list,
};

use crate::app::{App, FileEntriesKey};
use crate::components::controls::format_bytes;
use crate::components::icon::{IconName, icon};
use crate::controller::AppAction;
use crate::state::{self, LockOrRecover};
use crate::theme::{self, Theme};
use connected_core::filesystem::{FsEntry, FsEntryType};

impl App {
    pub(crate) fn refresh_remote_files(&mut self, cx: &mut Context<'_, Self>) {
        let Some((ip, port)) = self.selected_endpoint() else {
            return;
        };
        let path = state::get_current_remote_path().lock_or_recover().clone();
        state::send_action(AppAction::ListRemoteFiles { ip, port, path });
        cx.notify();
    }

    pub(crate) fn open_remote_path(&mut self, path: String, cx: &mut Context<'_, Self>) {
        let Some((ip, port)) = self.selected_endpoint() else {
            return;
        };
        state::send_action(AppAction::ListRemoteFiles { ip, port, path });
        cx.notify();
    }

    pub(crate) fn render_files(
        &mut self,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> impl IntoElement {
        let path = state::get_current_remote_path().lock_or_recover().clone();
        let query = self.file_search_input.read(cx).content().to_lowercase();
        let cache_scope = format!(
            "{}:{}",
            self.selected_device.as_deref().unwrap_or_default(),
            path
        );
        if self.thumbnail_path != cache_scope {
            self.thumbnail_path = cache_scope;
            self.thumbnail_cache.clear();
            self.thumbnail_requested.clear();
            self.thumbnail_failed.clear();
            self.files_scroll_bar.set_offset(point(px(0.0), px(0.0)));
        }
        let show_hidden = self.show_hidden_files;
        let device_name = self
            .selected_device_info()
            .map(|device| device.name.clone())
            .unwrap_or_else(|| "device".to_string());
        let has_device = self.selected_endpoint().is_some();
        let endpoint = self.selected_endpoint();

        if query != self.file_last_query || show_hidden != self.file_last_search_hidden {
            self.file_last_query = query.clone();
            self.file_last_search_hidden = show_hidden;
            self.file_search_request_id += 1;
            if query.len() >= 2
                && let Some((ip, port)) = endpoint.clone()
            {
                state::send_action(AppAction::SearchRemote {
                    ip,
                    port,
                    path: path.clone(),
                    query: query.clone(),
                    request_id: self.file_search_request_id,
                    include_hidden: show_hidden,
                });
            }
        }

        // Only re-filter and re-sort when an input actually changed. Repaints
        // caused by thumbnails arriving or hover state reuse the cached list.
        let files_update = *state::get_remote_files_update().lock_or_recover();
        let files_present = state::get_current_remote_files()
            .lock_or_recover()
            .is_some();
        let (search_request_id, search_present) = {
            let search = state::get_remote_search().lock_or_recover();
            (search.request_id, search.results.is_some())
        };
        let search_update = *state::get_remote_search_update().lock_or_recover();
        let entries_key = FileEntriesKey {
            device: self.selected_device.clone().unwrap_or_default(),
            path: path.clone(),
            query: query.clone(),
            show_hidden,
            sort: self.file_sort,
            ascending: self.file_sort_asc,
            files_update,
            files_present,
            search_update,
            search_request_id,
            search_present,
            ui_request_id: self.file_search_request_id,
        };
        if self.file_entries_key.as_ref() != Some(&entries_key) {
            let files = state::get_current_remote_files()
                .lock_or_recover()
                .clone()
                .unwrap_or_default();
            let source = if query.is_empty() {
                files
            } else {
                let search = state::get_remote_search().lock_or_recover().clone();
                if search.request_id == self.file_search_request_id {
                    search.results.unwrap_or(files)
                } else {
                    files
                }
            };
            let mut entries: Vec<FsEntry> = source
                .into_iter()
                .filter(|entry| show_hidden || !entry.name.starts_with('.'))
                .filter(|entry| query.is_empty() || entry.name.to_lowercase().contains(&query))
                .collect();
            entries.sort_by(|a, b| compare_entries(a, b, self.file_sort, self.file_sort_asc));
            self.file_entries = Arc::new(entries);
            self.file_entries_key = Some(entries_key);
        }

        let entries = self.file_entries.clone();
        let selected_entries: Vec<FsEntry> = if self.file_selected.is_empty() {
            Vec::new()
        } else {
            entries
                .iter()
                .filter(|entry| self.file_selected.contains(&entry.path))
                .cloned()
                .collect()
        };

        let parent = parent_path(&path);
        let list_entries = entries.clone();
        let list_theme = theme.clone();
        let list_endpoint = endpoint.clone();
        let thumbnail_budget = std::cell::Cell::new(4u32);
        let list: AnyElement = if !has_device {
            empty_state(
                theme,
                IconName::NavFiles,
                "Select a device",
                "Pick a paired device from the Devices tab.",
            )
        } else if !files_present {
            empty_state(
                theme,
                IconName::Folder,
                "Loading folder…",
                "The remote device has not returned a listing yet.",
            )
        } else if entries.is_empty() {
            empty_state(
                theme,
                IconName::Folder,
                if query.is_empty() {
                    "This folder is empty"
                } else {
                    "No matching files"
                },
                "Try a different folder or search term.",
            )
        } else {
            uniform_list(
                "files-list",
                entries.len(),
                cx.processor(
                    move |this: &mut App,
                          range: std::ops::Range<usize>,
                          _window: &mut Window,
                          cx: &mut Context<'_, App>| {
                        let mut rows = Vec::with_capacity(range.len());
                        for index in range {
                            let Some(entry) = list_entries.get(index) else {
                                continue;
                            };
                            request_thumbnail(
                                this,
                                list_endpoint.as_ref(),
                                entry,
                                &thumbnail_budget,
                            );
                            rows.push(file_row(
                                this,
                                &list_theme,
                                list_endpoint.as_ref(),
                                entry,
                                cx,
                            ));
                        }
                        rows
                    },
                ),
            )
            .flex_1()
            .min_h_0()
            .track_scroll(&self.files_scroll)
            .into_any_element()
        };

        div().flex().flex_col().size_full().p(px(20.0)).child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .rounded(px(theme.radius_lg))
                .child(browser_header(theme, &device_name, &path, parent, cx))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .px(px(16.0))
                        .py(px(8.0))
                        .bg(theme.bg_secondary)
                        .border_l_1()
                        .border_r_1()
                        .border_b_1()
                        .border_color(theme.border)
                        .child(icon(IconName::Searching, 14.0, theme.text_tertiary))
                        .child(div().flex_1().child(self.file_search_input.clone()))
                        .child(sort_button(theme, self.file_sort, cx))
                        .child(sort_direction_button(theme, self.file_sort_asc, cx))
                        .child(hidden_toggle(theme, self.show_hidden_files, cx)),
                )
                .when(!selected_entries.is_empty(), |d| {
                    d.child(selection_bar(
                        theme,
                        &selected_entries,
                        endpoint.clone(),
                        cx,
                    ))
                })
                .child(
                    div()
                        .id("files-body")
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .bg(theme.bg_card)
                        .border_l_1()
                        .border_r_1()
                        .border_b_1()
                        .border_color(theme.border)
                        .rounded_bl(px(theme.radius_lg))
                        .rounded_br(px(theme.radius_lg))
                        .on_hover(cx.listener(|this, hovered, _, cx| {
                            if this.files_scroll_hovered != *hovered {
                                this.files_scroll_hovered = *hovered;
                                cx.notify();
                            }
                        }))
                        .child(div().flex().flex_col().flex_1().min_h_0().child(list))
                        .child(
                            div()
                                .flex_none()
                                .w(px(12.0))
                                .h_full()
                                .child(self.render_files_scrollbar(theme, cx)),
                        ),
                ),
        )
    }
}

/// Ask for a thumbnail only for rows that are actually visible, with a small
/// per-frame budget so scrolling stays responsive.
fn request_thumbnail(
    this: &mut App,
    endpoint: Option<&(String, u16)>,
    entry: &FsEntry,
    budget: &std::cell::Cell<u32>,
) {
    if budget.get() == 0
        || matches!(entry.entry_type, FsEntryType::Directory)
        || !is_image_name(&entry.name)
    {
        return;
    }
    if this.thumbnail_cache.contains_key(&entry.path) || this.thumbnail_failed.contains(&entry.path)
    {
        return;
    }
    let due = this
        .thumbnail_requested
        .get(&entry.path)
        .is_none_or(|requested| requested.elapsed() > Duration::from_secs(30));
    let Some((ip, port)) = endpoint else {
        return;
    };
    if due {
        state::send_action(AppAction::GetThumbnail {
            ip: ip.clone(),
            port: *port,
            path: entry.path.clone(),
        });
        this.thumbnail_requested
            .insert(entry.path.clone(), Instant::now());
        budget.set(budget.get() - 1);
    }
}

/// One row of the virtualised file list. Uniform height (53 px) is required by
/// `uniform_list`, so the height is pinned rather than inferred.
fn file_row(
    this: &mut App,
    theme: &Theme,
    endpoint: Option<&(String, u16)>,
    entry: &FsEntry,
    cx: &mut Context<'_, App>,
) -> AnyElement {
    let is_dir = matches!(entry.entry_type, FsEntryType::Directory);
    let open_path = entry.path.clone();
    let preview_path = entry.path.clone();
    let preview_name = entry.name.clone();
    let preview_endpoint = endpoint.cloned();
    let download_path = entry.path.clone();
    let download_name = entry.name.clone();
    let download_endpoint = endpoint.cloned();
    let thumbnail = if !is_dir && is_image_name(&entry.name) {
        this.thumbnail_for(&entry.path)
    } else {
        None
    };
    let is_selected = this.file_selected.contains(&entry.path);
    let select_path = entry.path.clone();
    // Directory metadata sizes are meaningless (they differ per filesystem and
    // can be a block count), so show a placeholder instead of a bogus byte size.
    let size_label = if is_dir {
        "—".to_string()
    } else {
        format_bytes(entry.size)
    };

    div()
        .id(format!("file-{}", entry.path))
        .flex()
        .w_full()
        .items_center()
        .gap(px(12.0))
        .px(px(16.0))
        .py(px(12.0))
        .h(px(53.0))
        .border_b_1()
        .border_color(theme.border_light)
        .hover(|style| style.bg(theme.accent_light))
        .cursor_pointer()
        .child(
            checkbox(theme, format!("file-select-{}", entry.path), is_selected).on_click(
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    if !this.file_selected.remove(&select_path) {
                        this.file_selected.insert(select_path.clone());
                    }
                    cx.notify();
                }),
            ),
        )
        .child(
            div()
                .flex_none()
                .size(px(24.0))
                .flex()
                .items_center()
                .justify_center()
                .child(if let Some(image) = thumbnail {
                    img(ImageSource::Image(image))
                        .size(px(24.0))
                        .object_fit(ObjectFit::Cover)
                        .rounded(px(4.0))
                        .into_any_element()
                } else {
                    icon(
                        if is_dir {
                            IconName::Folder
                        } else {
                            IconName::File
                        },
                        18.0,
                        theme.text_tertiary,
                    )
                    .into_any_element()
                }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(theme.text_base))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_primary)
                .truncate()
                .child(entry.name.clone()),
        )
        .child(
            div()
                .text_size(px(theme.text_xs))
                .text_color(theme.text_tertiary)
                .child(size_label),
        )
        .when(!is_dir && download_endpoint.is_some(), |d| {
            d.child(
                icon_square(
                    theme,
                    format!("download-{}", entry.path),
                    IconName::Download,
                )
                .on_click(cx.listener(move |_this, _, _, cx| {
                    cx.stop_propagation();
                    let Some((ip, port)) = download_endpoint.clone() else {
                        return;
                    };
                    state::send_action(AppAction::DownloadFile {
                        ip,
                        port,
                        remote_path: download_path.clone(),
                        filename: download_name.clone(),
                    });
                    cx.notify();
                })),
            )
        })
        .on_click(cx.listener(move |this, _, _, cx| {
            if is_dir {
                this.open_remote_path(open_path.clone(), cx);
            } else if let Some((ip, port)) = preview_endpoint.clone() {
                if opens_externally(&preview_name) {
                    state::send_action(AppAction::OpenRemoteFile {
                        ip,
                        port,
                        remote_path: preview_path.clone(),
                        filename: preview_name.clone(),
                    });
                    cx.notify();
                } else {
                    this.open_preview(ip, port, preview_path.clone(), preview_name.clone(), cx);
                }
            }
        }))
        .into_any_element()
}

fn browser_header(
    theme: &Theme,
    device_name: &str,
    path: &str,
    parent: String,
    cx: &mut Context<'_, App>,
) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(16.0))
        .p(px(16.0))
        .rounded_tl(px(theme.radius_lg))
        .rounded_tr(px(theme.radius_lg))
        .bg(theme.bg_secondary)
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .id("files-back")
                .h(px(36.0))
                .px(px(14.0))
                .flex()
                .items_center()
                .gap(px(7.0))
                .rounded(px(8.0))
                .bg(theme.bg_tertiary)
                .border_1()
                .border_color(theme.border)
                .text_size(px(theme.text_sm))
                .text_color(theme.text_primary)
                .cursor_pointer()
                .hover(|style| style.bg(theme.bg_hover))
                .child(icon(IconName::Back, 14.0, theme.text_primary))
                .child("Back")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_remote_path(parent.clone(), cx);
                })),
        )
        .child(
            div()
                .text_size(px(theme.text_md))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary)
                .child(format!("Files on {device_name}")),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h(px(36.0))
                .px(px(12.0))
                .flex()
                .items_center()
                .rounded(px(8.0))
                .bg(theme.bg_tertiary)
                .font_family(theme::mono_font())
                .text_size(px(theme.text_sm))
                .text_color(theme.text_secondary)
                .truncate()
                .child(path.to_string()),
        )
        .child(
            div()
                .id("files-refresh")
                .flex()
                .items_center()
                .justify_center()
                .size(px(36.0))
                .rounded(px(8.0))
                .bg(theme.bg_tertiary)
                .border_1()
                .border_color(theme.border)
                .cursor_pointer()
                .hover(|style| style.bg(theme.bg_hover))
                .child(icon(IconName::Refresh, 14.0, theme.text_secondary))
                .on_click(cx.listener(|this, _, _, cx| this.refresh_remote_files(cx))),
        )
        .into_any_element()
}

fn empty_state(theme: &Theme, icon_name: IconName, title: &str, hint: &str) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .child(icon(icon_name, 40.0, theme.text_tertiary))
        .child(
            div()
                .text_size(px(theme.text_lg))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary)
                .child(title.to_string()),
        )
        .child(
            div()
                .text_size(px(theme.text_sm))
                .text_color(theme.text_tertiary)
                .child(hint.to_string()),
        )
        .into_any_element()
}

fn icon_square(theme: &Theme, id: String, icon_name: IconName) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(28.0))
        .rounded(px(8.0))
        .bg(theme.bg_tertiary)
        .border_1()
        .border_color(theme.border)
        .cursor_pointer()
        .hover(|style| style.bg(theme.bg_hover))
        .child(icon(icon_name, 14.0, theme.text_secondary))
}

impl App {
    fn thumbnail_for(&mut self, path: &str) -> Option<Arc<Image>> {
        if let Some(image) = self.thumbnail_cache.get(path) {
            return Some(image.clone());
        }

        let bytes = state::get_thumbnails()
            .lock_or_recover()
            .get(path)
            .cloned()?;
        let format = match image::guess_format(&bytes) {
            Ok(format) => gpui_image_format(format),
            Err(_) => None,
        };
        let Some(format) = format else {
            self.thumbnail_failed.insert(path.to_string());
            return None;
        };

        let id = hash_bytes(&bytes);
        let image = Arc::new(Image { format, bytes, id });
        self.thumbnail_cache.insert(path.to_string(), image.clone());
        Some(image)
    }
}

impl App {
    fn render_files_scrollbar(&self, theme: &Theme, cx: &mut Context<'_, Self>) -> AnyElement {
        let Some((_track, thumb, top, _max)) = scroll_metrics(&self.files_scroll_bar) else {
            return div().into_any_element();
        };
        let opacity = if self.files_scroll_hovered { 1.0 } else { 0.45 };

        div()
            .id("files-scrollbar")
            .relative()
            .w_full()
            .h_full()
            .child(
                div()
                    .absolute()
                    .top(px(4.0))
                    .bottom(px(4.0))
                    .left(px(4.0))
                    .right(px(4.0))
                    .rounded(px(4.0))
                    .bg(theme.bg_hover.opacity(0.25)),
            )
            .child(
                div()
                    .absolute()
                    .top(px(top + 4.0))
                    .left(px(3.0))
                    .right(px(3.0))
                    .h(px(thumb))
                    .rounded(px(3.0))
                    .bg(theme.text_tertiary.opacity(0.8)),
            )
            .opacity(opacity)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    let Some((track_h, thumb_h, _, max)) = scroll_metrics(&this.files_scroll_bar)
                    else {
                        return;
                    };
                    let bounds = this.files_scroll_bar.bounds();
                    let track_top = f32::from(bounds.top()) + 4.0;
                    let ratio = ((f32::from(event.position.y) - track_top - thumb_h / 2.0)
                        / (track_h - thumb_h).max(1.0))
                    .clamp(0.0, 1.0);
                    this.files_scroll_bar
                        .set_offset(point(px(0.0), px(-(ratio * max))));
                    cx.notify();
                }),
            )
            .on_mouse_move(
                cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                    if event.pressed_button != Some(MouseButton::Left) {
                        return;
                    }
                    cx.stop_propagation();
                    let Some((track_h, thumb_h, _, max)) = scroll_metrics(&this.files_scroll_bar)
                    else {
                        return;
                    };
                    let bounds = this.files_scroll_bar.bounds();
                    let track_top = f32::from(bounds.top()) + 4.0;
                    let ratio = ((f32::from(event.position.y) - track_top - thumb_h / 2.0)
                        / (track_h - thumb_h).max(1.0))
                    .clamp(0.0, 1.0);
                    this.files_scroll_bar
                        .set_offset(point(px(0.0), px(-(ratio * max))));
                    cx.notify();
                }),
            )
            .into_any_element()
    }
}

fn scroll_metrics(handle: &gpui::ScrollHandle) -> Option<(f32, f32, f32, f32)> {
    let max = f32::from(handle.max_offset().y);
    if max <= 0.0 {
        return None;
    }
    let viewport = f32::from(handle.bounds().size.height);
    let track = (viewport - 8.0).max(1.0);
    let content = viewport + max;
    let thumb = (track * viewport / content).clamp(28.0, track);
    let offset = (-f32::from(handle.offset().y)).clamp(0.0, max);
    let top = (track - thumb) * (offset / max);
    Some((track, thumb, top, max))
}

fn compare_entries(a: &FsEntry, b: &FsEntry, key: crate::app::FileSort, asc: bool) -> Ordering {
    let dir_a = matches!(a.entry_type, FsEntryType::Directory);
    let dir_b = matches!(b.entry_type, FsEntryType::Directory);
    if dir_a != dir_b {
        return if dir_a {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    if dir_a && matches!(key, crate::app::FileSort::Size) {
        return a.name.to_lowercase().cmp(&b.name.to_lowercase());
    }
    let ordering = match key {
        crate::app::FileSort::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        crate::app::FileSort::Size => a.size.cmp(&b.size),
        crate::app::FileSort::Date => a.modified.unwrap_or(0).cmp(&b.modified.unwrap_or(0)),
    };
    if asc { ordering } else { ordering.reverse() }
}

fn checkbox(theme: &Theme, id: String, checked: bool) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .size(px(18.0))
        .rounded(px(4.0))
        .border_1()
        .border_color(if checked {
            theme.accent.into()
        } else {
            theme.border
        })
        .bg(if checked {
            theme.accent.into()
        } else {
            gpui::transparent_black()
        })
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .when(checked, |d| {
            d.child(icon(IconName::Check, 11.0, theme.bg_primary))
        })
}

fn sort_button(
    theme: &Theme,
    sort: crate::app::FileSort,
    cx: &mut Context<'_, App>,
) -> Stateful<gpui::Div> {
    div()
        .id("files-sort")
        .h(px(26.0))
        .px(px(9.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(7.0))
        .bg(theme.bg_tertiary)
        .border_1()
        .border_color(theme.border)
        .text_size(px(theme.text_xs))
        .text_color(theme.text_secondary)
        .cursor_pointer()
        .hover(|style| style.bg(theme.bg_hover))
        .child(sort.label())
        .on_click(cx.listener(|this, _, _, cx| {
            this.file_sort = this.file_sort.next();
            cx.notify();
        }))
}

fn sort_direction_button(
    theme: &Theme,
    asc: bool,
    cx: &mut Context<'_, App>,
) -> Stateful<gpui::Div> {
    div()
        .id("files-sort-direction")
        .h(px(26.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(7.0))
        .bg(theme.bg_tertiary)
        .border_1()
        .border_color(theme.border)
        .text_size(px(theme.text_xs))
        .text_color(theme.text_secondary)
        .cursor_pointer()
        .hover(|style| style.bg(theme.bg_hover))
        .child(if asc { "↑" } else { "↓" })
        .on_click(cx.listener(|this, _, _, cx| {
            this.file_sort_asc = !this.file_sort_asc;
            cx.notify();
        }))
}

fn selection_bar(
    theme: &Theme,
    entries: &[FsEntry],
    endpoint: Option<(String, u16)>,
    cx: &mut Context<'_, App>,
) -> impl IntoElement {
    let entries = entries.to_vec();
    let download_entries = entries.clone();
    let count = entries.len();

    div()
        .flex()
        .items_center()
        .gap(px(10.0))
        .px(px(16.0))
        .py(px(8.0))
        .bg(theme.bg_secondary)
        .border_l_1()
        .border_r_1()
        .border_b_1()
        .border_color(theme.border)
        .child(
            div()
                .flex_1()
                .text_size(px(theme.text_xs))
                .text_color(theme.text_secondary)
                .child(format!("{count} selected")),
        )
        .child(
            div()
                .id("files-download-selected")
                .h(px(26.0))
                .px(px(10.0))
                .flex()
                .items_center()
                .rounded(px(7.0))
                .bg(theme.accent)
                .text_size(px(theme.text_xs))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.bg_primary)
                .cursor_pointer()
                .hover(|style| style.opacity(0.85))
                .child("Download")
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some((ip, port)) = endpoint.clone() {
                        state::send_action(AppAction::DownloadEntries {
                            ip,
                            port,
                            entries: download_entries.clone(),
                        });
                        this.file_selected.clear();
                        cx.notify();
                    }
                })),
        )
        .child(
            div()
                .id("files-clear-selection")
                .h(px(26.0))
                .px(px(10.0))
                .flex()
                .items_center()
                .rounded(px(7.0))
                .bg(theme.bg_tertiary)
                .text_size(px(theme.text_xs))
                .text_color(theme.text_secondary)
                .cursor_pointer()
                .hover(|style| style.bg(theme.bg_hover))
                .child("Clear")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.file_selected.clear();
                    cx.notify();
                })),
        )
}

fn hidden_toggle(theme: &Theme, on: bool, cx: &mut Context<'_, App>) -> impl IntoElement {
    div()
        .id("files-hidden-toggle")
        .flex()
        .items_center()
        .gap(px(6.0))
        .cursor_pointer()
        .child(
            div()
                .size(px(16.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(if on {
                    theme.accent.into()
                } else {
                    theme.border
                })
                .bg(if on {
                    theme.accent.into()
                } else {
                    gpui::transparent_black()
                })
                .flex()
                .items_center()
                .justify_center()
                .when(on, |d| {
                    d.child(icon(IconName::Check, 10.0, theme.bg_primary))
                }),
        )
        .child(
            div()
                .text_size(px(theme.text_xs))
                .text_color(theme.text_secondary)
                .child("Hidden"),
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.show_hidden_files = !this.show_hidden_files;
            cx.notify();
        }))
}

fn is_image_name(name: &str) -> bool {
    mime_guess::from_path(name)
        .first_or_octet_stream()
        .type_()
        .as_str()
        == "image"
}

fn gpui_image_format(format: image::ImageFormat) -> Option<ImageFormat> {
    use image::ImageFormat as Source;
    Some(match format {
        Source::Png => ImageFormat::Png,
        Source::Jpeg => ImageFormat::Jpeg,
        Source::WebP => ImageFormat::Webp,
        Source::Gif => ImageFormat::Gif,
        Source::Bmp => ImageFormat::Bmp,
        Source::Tiff => ImageFormat::Tiff,
        Source::Ico => ImageFormat::Ico,
        _ => return None,
    })
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Images, video, audio, PDFs, archives, office documents and anything else
/// that is not text are handed to the platform's default application. Text
/// files keep the in-app preview.
fn opens_externally(name: &str) -> bool {
    let mime = mime_guess::from_path(name).first_or_octet_stream();
    let essence = mime.essence_str();
    !(essence.starts_with("text/") || essence.contains("json") || essence.contains("xml"))
}

fn parent_path(path: &str) -> String {
    if path == "/" || path.is_empty() {
        return "/".to_string();
    }
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(index) => trimmed[..index].to_string(),
    }
}
