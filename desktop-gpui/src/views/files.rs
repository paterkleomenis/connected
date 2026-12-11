use gpui::{AnyElement, Context, FontWeight, IntoElement, div, prelude::*, px};

use crate::app::App;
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
        let files = state::get_current_remote_files().lock_or_recover().clone();
        let query = self.file_search_input.read(cx).content().to_lowercase();
        let device_name = self
            .selected_device_info()
            .map(|device| device.name.clone())
            .unwrap_or_else(|| "device".to_string());
        let has_device = self.selected_endpoint().is_some();
        let endpoint = self.selected_endpoint();

        let mut entries: Vec<FsEntry> = files
            .clone()
            .unwrap_or_default()
            .into_iter()
            .filter(|entry| query.is_empty() || entry.name.to_lowercase().contains(&query))
            .collect();
        entries.sort_by_key(|entry| {
            (
                !matches!(entry.entry_type, FsEntryType::Directory),
                entry.name.to_lowercase(),
            )
        });

        let parent = parent_path(&path);
        let mut rows: Vec<AnyElement> = Vec::new();
        for entry in entries {
            let is_dir = matches!(entry.entry_type, FsEntryType::Directory);
            let open_path = entry.path.clone();
            let preview_path = entry.path.clone();
            let preview_name = entry.name.clone();
            let preview_endpoint = endpoint.clone();
            let download_path = entry.path.clone();
            let download_name = entry.name.clone();
            let download_endpoint = endpoint.clone();

            rows.push(
                div()
                    .id(format!("file-{}", entry.path))
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .px(px(16.0))
                    .py(px(12.0))
                    .border_b_1()
                    .border_color(theme.border_light)
                    .hover(|style| style.bg(theme.accent_light))
                    .cursor_pointer()
                    .child(icon(
                        if is_dir {
                            IconName::Folder
                        } else {
                            IconName::File
                        },
                        18.0,
                        theme.text_tertiary,
                    ))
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
                            .child(format_bytes(entry.size)),
                    )
                    .when(!is_dir && download_endpoint.is_some(), |d| {
                        d.child(
                            icon_square(
                                theme,
                                format!("download-{}", entry.path),
                                IconName::Download,
                            )
                            .on_click(cx.listener(
                                move |_this, _, _, cx| {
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
                                },
                            )),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if is_dir {
                            this.open_remote_path(open_path.clone(), cx);
                        } else if let Some((ip, port)) = preview_endpoint.clone() {
                            state::send_action(AppAction::PreviewFile {
                                ip,
                                port,
                                remote_path: preview_path.clone(),
                                filename: preview_name.clone(),
                            });
                            cx.notify();
                        }
                    }))
                    .into_any_element(),
            );
        }

        let list: AnyElement = if !has_device {
            empty_state(
                theme,
                IconName::NavFiles,
                "Select a device",
                "Pick a paired device from the Devices tab.",
            )
        } else if files.is_none() {
            empty_state(
                theme,
                IconName::Folder,
                "Loading folder…",
                "The remote device has not returned a listing yet.",
            )
        } else if rows.is_empty() {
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
            div()
                .id("files-scroll")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .children(rows)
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
                        .child(div().flex_1().child(self.file_search_input.clone())),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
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
                        .child(list),
                ),
        )
    }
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
