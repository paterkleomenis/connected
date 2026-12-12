use gpui::{AnyElement, Context, FontWeight, IntoElement, Stateful, div, prelude::*, px};

use crate::app::App;
use crate::components::controls::{progress_bar, round_icon_button};
use crate::components::icon::{IconName, icon};
use crate::controller::AppAction;
use crate::state::{self, FileTransferRequest, LockOrRecover, TransferStatus};
use crate::theme::{self, Theme};

impl App {
    pub(crate) fn render_transfers(
        &mut self,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> impl IntoElement {
        let status = state::get_transfer_status().lock_or_recover().clone();
        let mut requests: Vec<FileTransferRequest> = state::get_file_transfer_requests()
            .lock_or_recover()
            .values()
            .cloned()
            .collect();
        requests.sort_by_key(|request| std::cmp::Reverse(request.timestamp));

        let device = self.selected_device_info().cloned();
        let device_name = device
            .as_ref()
            .map(|device| device.name.clone())
            .unwrap_or_else(|| "this device".to_string());
        let device_id = device.as_ref().map(|device| device.id.clone());
        let download_dir = state::get_download_directory_setting().unwrap_or_else(|| {
            dirs::download_dir()
                .unwrap_or_else(|| std::path::PathBuf::from("."))
                .display()
                .to_string()
        });

        let request_cards: Vec<AnyElement> = requests
            .iter()
            .map(|request| incoming_request_card(theme, request, cx).into_any_element())
            .collect();

        div()
            .id("transfers-scroll")
            .flex()
            .flex_col()
            .size_full()
            .gap(px(16.0))
            .p(px(20.0))
            .overflow_y_scroll()
            .child(transfer_status_card(theme, &status, cx))
            .children(request_cards)
            .child(send_file_card(theme, &device_name, device_id, cx))
            .child(save_location_card(theme, &download_dir))
    }

    pub(crate) fn render_transfer_bar(
        &mut self,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let status = state::get_transfer_status().lock_or_recover().clone();

        match status {
            TransferStatus::Idle
            | TransferStatus::Completed { .. }
            | TransferStatus::Failed { .. }
            | TransferStatus::Cancelled { .. } => div().into_any_element(),
            TransferStatus::Pending {
                transfer_id,
                filename,
                from_device,
            } => {
                let accept_id = transfer_id.clone();
                let reject_id = transfer_id.clone();
                transfer_shell(
                    theme,
                    Some(format!("Incoming: {filename}")),
                    Some(format!("from {from_device}")),
                    0.0,
                    Some(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(primary_button(theme, "bar-accept", "Accept").on_click(
                                cx.listener(move |_this, _, _, cx| {
                                    state::send_action(AppAction::AcceptFileTransfer {
                                        transfer_id: accept_id.clone(),
                                    });
                                    cx.notify();
                                }),
                            ))
                            .child(danger_button(theme, "bar-reject", "Reject").on_click(
                                cx.listener(move |_this, _, _, cx| {
                                    state::send_action(AppAction::RejectFileTransfer {
                                        transfer_id: reject_id.clone(),
                                    });
                                    cx.notify();
                                }),
                            ))
                            .into_any_element(),
                    ),
                )
                .into_any_element()
            }
            TransferStatus::Starting { filename } => transfer_shell(
                theme,
                Some(format!("Starting {filename}")),
                Some("Preparing transfer…".to_string()),
                0.0,
                Some(cancel_button(theme, "bar-cancel", cx)),
            )
            .into_any_element(),
            TransferStatus::InProgress { filename, percent } => transfer_shell(
                theme,
                Some(filename.clone()),
                Some(format!("{percent:.0}%")),
                percent,
                Some(cancel_button(theme, "bar-cancel", cx)),
            )
            .into_any_element(),
        }
    }

    pub(crate) fn render_transfer_requests_modal(
        &mut self,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let mut requests: Vec<FileTransferRequest> = state::get_file_transfer_requests()
            .lock_or_recover()
            .values()
            .cloned()
            .collect();
        if requests.is_empty() {
            return div().into_any_element();
        }
        requests.sort_by_key(|request| request.timestamp);

        let all_accept: Vec<String> = requests.iter().map(|request| request.id.clone()).collect();
        let all_reject = all_accept.clone();
        let count = requests.len();

        let mut rows: Vec<AnyElement> = Vec::new();
        for request in requests {
            let accept = request.id.clone();
            let reject = request.id.clone();
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .px(px(20.0))
                    .py(px(14.0))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex_none()
                            .size(px(36.0))
                            .rounded(px(10.0))
                            .bg(theme.warning.opacity(0.14))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon(IconName::Warning, 18.0, theme.warning)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(theme.text_sm))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text_primary)
                                    .truncate()
                                    .child(request.filename.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(theme.text_xs))
                                    .text_color(theme.text_tertiary)
                                    .truncate()
                                    .child(format!(
                                        "From {} · {}",
                                        request.from_device,
                                        format_bytes(request.size)
                                    )),
                            ),
                    )
                    .child(
                        modal_action(
                            theme,
                            format!("transfer-reject-{}", request.id),
                            "Reject",
                            false,
                        )
                        .on_click(cx.listener(move |_this, _, _, cx| {
                            state::send_action(AppAction::RejectFileTransfer {
                                transfer_id: reject.clone(),
                            });
                            cx.notify();
                        })),
                    )
                    .child(
                        modal_action(
                            theme,
                            format!("transfer-accept-{}", request.id),
                            "Accept",
                            true,
                        )
                        .on_click(cx.listener(move |_this, _, _, cx| {
                            state::send_action(AppAction::AcceptFileTransfer {
                                transfer_id: accept.clone(),
                            });
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
            );
        }

        div()
            .id("transfer-requests-modal")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::hsla(0.0, 0.0, 0.0, 0.6))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(gpui::relative(0.9))
                    .max_w(px(560.0))
                    .flex()
                    .flex_col()
                    .rounded(px(theme.radius_2xl))
                    .bg(theme.bg_card)
                    .border_1()
                    .border_color(theme.border)
                    .overflow_hidden()
                    .shadow(vec![
                        gpui::BoxShadow::new(px(0.0), px(12.0), theme.shadow_strong)
                            .blur_radius(px(40.0)),
                    ])
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .px(px(20.0))
                            .py(px(18.0))
                            .border_b_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .text_size(px(theme.text_xl))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text_primary)
                                    .child("Incoming File Transfer"),
                            )
                            .when(count > 1, |d| {
                                d.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            modal_action(
                                                theme,
                                                "transfer-reject-all".to_string(),
                                                "Reject All",
                                                false,
                                            )
                                            .on_click(
                                                cx.listener(move |_this, _, _, cx| {
                                                    for id in &all_reject {
                                                        state::send_action(
                                                            AppAction::RejectFileTransfer {
                                                                transfer_id: id.clone(),
                                                            },
                                                        );
                                                    }
                                                    cx.notify();
                                                }),
                                            ),
                                        )
                                        .child(
                                            modal_action(
                                                theme,
                                                "transfer-accept-all".to_string(),
                                                "Accept All",
                                                true,
                                            )
                                            .on_click(
                                                cx.listener(move |_this, _, _, cx| {
                                                    for id in &all_accept {
                                                        state::send_action(
                                                            AppAction::AcceptFileTransfer {
                                                                transfer_id: id.clone(),
                                                            },
                                                        );
                                                    }
                                                    cx.notify();
                                                }),
                                            ),
                                        ),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("transfer-requests-list")
                            .flex()
                            .flex_col()
                            .max_h(gpui::relative(0.65))
                            .overflow_y_scroll()
                            .children(rows),
                    ),
            )
            .into_any_element()
    }
}

fn modal_action(
    theme: &Theme,
    id: String,
    label: &'static str,
    primary: bool,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(30.0))
        .px(px(12.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.0))
        .bg(if primary {
            gpui::Hsla::from(theme.accent)
        } else {
            theme.error_light
        })
        .border_1()
        .border_color(if primary {
            theme.accent
        } else {
            theme.error.opacity(0.4)
        })
        .text_size(px(theme.text_xs))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if primary {
            theme.bg_primary
        } else {
            theme.error
        })
        .cursor_pointer()
        .hover(|style| style.opacity(0.85))
        .child(label)
}

fn transfer_status_card(
    theme: &Theme,
    status: &TransferStatus,
    cx: &mut Context<'_, App>,
) -> AnyElement {
    match status {
        TransferStatus::Idle => status_shell(
            theme,
            IconName::Folder,
            theme.text_tertiary,
            "No active transfers",
            None,
        ),
        TransferStatus::Completed { filename } => status_shell(
            theme,
            IconName::Check,
            theme.success,
            &format!("{filename} sent"),
            None,
        ),
        TransferStatus::Failed { error } => {
            status_shell(theme, IconName::Error, theme.error, error, None)
        }
        TransferStatus::Cancelled { filename } => status_shell(
            theme,
            IconName::Close,
            theme.text_tertiary,
            &format!("{filename} cancelled"),
            None,
        ),
        TransferStatus::Pending {
            filename,
            from_device,
            ..
        } => status_shell(
            theme,
            IconName::Searching,
            theme.warning,
            &format!("Pending incoming transfer from {from_device}"),
            Some(filename.clone()),
        ),
        TransferStatus::Starting { filename } => status_shell(
            theme,
            IconName::Sync,
            theme.text_primary,
            &format!("Starting transfer: {filename}"),
            None,
        ),
        TransferStatus::InProgress { filename, percent } => progress_status_card(
            theme,
            filename,
            filename,
            "",
            *percent,
            &format!("{percent:.0}%"),
            cx,
        ),
    }
}

fn status_shell(
    theme: &Theme,
    icon_name: IconName,
    color: gpui::Rgba,
    title: &str,
    subtitle: Option<String>,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(16.0))
        .p(px(32.0))
        .rounded(px(theme.radius_xl))
        .bg(theme.bg_card)
        .border_1()
        .border_color(theme.border)
        .child(icon(icon_name, 48.0, color))
        .child(
            div()
                .text_size(px(theme.text_md))
                .text_color(theme.text_secondary)
                .child(title.to_string()),
        )
        .when_some(subtitle, |d, subtitle| {
            d.child(
                div()
                    .text_size(px(theme.text_sm))
                    .text_color(theme.text_tertiary)
                    .child(subtitle),
            )
        })
        .into_any_element()
}

fn progress_status_card(
    theme: &Theme,
    heading: &str,
    filename: &str,
    current_file: &str,
    percent: f32,
    stats: &str,
    cx: &mut Context<'_, App>,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .p(px(28.0))
        .rounded(px(theme.radius_xl))
        .bg(theme.bg_card)
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(12.0))
                .child(icon(IconName::Sync, 28.0, theme.text_primary))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(theme.text_md))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text_primary)
                                .child(heading.to_string()),
                        )
                        .child(
                            div()
                                .text_size(px(theme.text_sm))
                                .text_color(theme.text_tertiary)
                                .truncate()
                                .child(filename.to_string()),
                        ),
                )
                .child(
                    div()
                        .text_size(px(theme.text_sm))
                        .text_color(theme.text_secondary)
                        .child(format!("{percent:.0}%")),
                ),
        )
        .when(!current_file.is_empty(), |d| {
            d.child(
                div()
                    .text_size(px(theme.text_xs))
                    .text_color(theme.text_tertiary)
                    .truncate()
                    .child(current_file.to_string()),
            )
        })
        .child(progress_bar(theme, percent))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(theme.text_xs))
                        .text_color(theme.text_tertiary)
                        .child(stats.to_string()),
                )
                .child(
                    round_icon_button(theme, "status-cancel", IconName::Close).on_click(
                        cx.listener(|_this, _, _, cx| {
                            state::send_action(AppAction::CancelFileTransfer);
                            cx.notify();
                        }),
                    ),
                ),
        )
        .into_any_element()
}

fn send_file_card(
    theme: &Theme,
    device_name: &str,
    device_id: Option<String>,
    cx: &mut Context<'_, App>,
) -> AnyElement {
    let files_id = device_id.clone();
    let folder_id = device_id.clone();

    div()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .p(px(24.0))
        .rounded(px(theme.radius_xl))
        .bg(theme.bg_card)
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .text_size(px(theme.text_lg))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary)
                .child(format!("Send a File or Folder to {device_name}")),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(12.0))
                .when_some(files_id, |d, id| {
                    d.child(
                        send_choice_button(theme, "choose-file", IconName::Upload, "Choose File")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_send_files_dialog(id.clone(), false, cx);
                            })),
                    )
                })
                .when_some(folder_id, |d, id| {
                    d.child(
                        send_choice_button(
                            theme,
                            "choose-folder",
                            IconName::Folder,
                            "Choose Folder",
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_send_files_dialog(id.clone(), true, cx);
                        })),
                    )
                }),
        )
        .into_any_element()
}

fn send_choice_button(
    theme: &Theme,
    id: &'static str,
    icon_name: IconName,
    label: &'static str,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(40.0))
        .px(px(20.0))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .rounded(px(theme.radius_md))
        .bg(theme.accent)
        .text_size(px(theme.text_sm))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.bg_primary)
        .cursor_pointer()
        .hover(|style| style.opacity(0.85))
        .active(|style| style.opacity(0.7))
        .child(icon(icon_name, 16.0, theme.bg_primary))
        .child(label)
}

fn save_location_card(theme: &Theme, path: &str) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(16.0))
        .p(px(24.0))
        .rounded(px(theme.radius_xl))
        .bg(theme.bg_card)
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .text_size(px(theme.text_sm))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_secondary)
                .child("Save to:"),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h(px(32.0))
                .px(px(12.0))
                .flex()
                .items_center()
                .rounded(px(8.0))
                .bg(theme.bg_tertiary)
                .font_family(theme::mono_font())
                .text_size(px(theme.text_xs))
                .text_color(theme.text_tertiary)
                .truncate()
                .child(path.to_string()),
        )
        .into_any_element()
}

fn incoming_request_card(
    theme: &Theme,
    request: &FileTransferRequest,
    cx: &mut Context<'_, App>,
) -> AnyElement {
    let accept_id = request.id.clone();
    let reject_id = request.id.clone();

    div()
        .flex()
        .items_center()
        .gap(px(14.0))
        .p(px(18.0))
        .rounded(px(theme.radius_xl))
        .bg(theme.bg_card)
        .border_1()
        .border_color(theme.warning.opacity(0.4))
        .child(
            div()
                .flex_none()
                .size(px(40.0))
                .rounded(px(12.0))
                .bg(theme.warning.opacity(0.14))
                .flex()
                .items_center()
                .justify_center()
                .child(icon(IconName::Warning, 20.0, theme.warning)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(theme.text_sm))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .truncate()
                        .child(request.filename.clone()),
                )
                .child(
                    div()
                        .text_size(px(theme.text_xs))
                        .text_color(theme.text_tertiary)
                        .child(format!(
                            "{} · from {}",
                            format_bytes(request.size),
                            request.from_device
                        )),
                ),
        )
        .child(
            danger_button(theme, "request-reject", "Reject").on_click(cx.listener(
                move |_this, _, _, cx| {
                    state::send_action(AppAction::RejectFileTransfer {
                        transfer_id: reject_id.clone(),
                    });
                    cx.notify();
                },
            )),
        )
        .child(
            primary_button(theme, "request-accept", "Accept").on_click(cx.listener(
                move |_this, _, _, cx| {
                    state::send_action(AppAction::AcceptFileTransfer {
                        transfer_id: accept_id.clone(),
                    });
                    cx.notify();
                },
            )),
        )
        .into_any_element()
}

fn transfer_shell(
    theme: &Theme,
    title: Option<String>,
    subtitle: Option<String>,
    percent: f32,
    action: Option<AnyElement>,
) -> AnyElement {
    let Some(title) = title else {
        return div().into_any_element();
    };

    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(14.0))
        .mx(px(16.0))
        .mb(px(8.0))
        .px(px(16.0))
        .py(px(12.0))
        .rounded(px(theme.radius_lg))
        .border_1()
        .border_color(theme.border)
        .bg(theme.bg_card)
        .child(icon(IconName::NavTransfers, 18.0, theme.info))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(5.0))
                .child(
                    div()
                        .text_size(px(theme.text_sm))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_primary)
                        .truncate()
                        .child(title),
                )
                .when_some(subtitle, |d, subtitle| {
                    d.child(
                        div()
                            .text_size(px(theme.text_xs))
                            .text_color(theme.text_tertiary)
                            .truncate()
                            .child(subtitle),
                    )
                })
                .child(progress_bar(theme, percent)),
        )
        .when_some(action, |d, action| d.child(action))
        .into_any_element()
}

fn cancel_button(theme: &Theme, id: &'static str, cx: &mut Context<'_, App>) -> AnyElement {
    danger_button(theme, id, "Cancel")
        .on_click(cx.listener(|_this, _, _, cx| {
            state::send_action(AppAction::CancelFileTransfer);
            cx.notify();
        }))
        .into_any_element()
}

fn primary_button(theme: &Theme, id: &'static str, label: &'static str) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(30.0))
        .px(px(14.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.0))
        .bg(theme.accent)
        .text_size(px(theme.text_xs))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.bg_primary)
        .cursor_pointer()
        .hover(|style| style.opacity(0.85))
        .child(label)
}

fn danger_button(theme: &Theme, id: &'static str, label: &'static str) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(30.0))
        .px(px(14.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(8.0))
        .bg(theme.error_light)
        .border_1()
        .border_color(theme.error.opacity(0.4))
        .text_size(px(theme.text_xs))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.error)
        .cursor_pointer()
        .hover(|style| style.bg(theme.error.opacity(0.28)))
        .child(label)
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", value as u64, UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}
