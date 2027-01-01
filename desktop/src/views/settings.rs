use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    AnyElement, Bounds, Context, Div, FontWeight, Hsla, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, Pixels, Window, canvas, div, prelude::*, px,
};

use crate::app::App;
#[cfg(target_os = "linux")]
use crate::app::Dialog;
use crate::components::controls::{ButtonStyle, ButtonVariant, button, toggle};
use crate::components::icon::{IconName, icon};
use crate::controller::AppAction;
use crate::state::{self, LockOrRecover};
use crate::theme::{Theme, ThemeMode};

fn system_notifications_supported() -> bool {
    cfg!(any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos"
    ))
}

impl App {
    pub(crate) fn render_settings(
        &mut self,
        theme: &Theme,
        _window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> impl IntoElement {
        let device_name = state::get_device_name_setting().unwrap_or_else(local_hostname);
        let local_ip = connected_core::client::get_local_ip()
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| "No network".to_string());
        let download_dir = state::get_download_directory_setting().unwrap_or_else(|| {
            dirs::download_dir()
                .unwrap_or_else(|| std::path::PathBuf::from("."))
                .display()
                .to_string()
        });
        let shared_folder = state::get_shared_folder_setting().unwrap_or_else(|| {
            crate::fs_provider::DesktopFilesystemProvider::default_shared_folder()
                .display()
                .to_string()
        });

        let clipboard_sync = state::get_clipboard_sync_enabled();
        let media_enabled = *state::get_media_enabled().lock_or_recover();
        let remote_input = state::get_remote_input_enabled_setting();
        let remote_commands = state::get_remote_commands_enabled_setting();
        let auto_sync_messages = state::get_auto_sync_messages();
        let auto_sync_calls = state::get_auto_sync_calls();
        let auto_sync_contacts = state::get_auto_sync_contacts();
        let notifications = state::get_notifications_enabled_setting();
        let tray = state::get_show_tray_icon_setting();
        let autostart = state::get_autostart_enabled_setting();
        let pairing_mode = *state::get_pairing_mode_state().lock_or_recover();
        let blur_enabled = theme.glass;
        let update = state::get_update_info().lock_or_recover().clone();

        let paired: Vec<(String, String, String)> = self
            .devices
            .iter()
            .filter(|device| device.is_trusted)
            .map(|device| {
                let detail = if device.ip.is_empty() || device.ip == "0.0.0.0" {
                    "Offline".to_string()
                } else {
                    device.device_type.as_str().to_string()
                };
                (device.id.clone(), device.name.clone(), detail)
            })
            .collect();

        let has_update = update.as_ref().map(|info| info.has_update).unwrap_or(false);
        let mut update_items: Vec<AnyElement> = vec![setting_item(
            theme,
            info_row(
                theme,
                "Current Version",
                value_text(theme, env!("CARGO_PKG_VERSION"))
                    .when(has_update, |el| el.text_color(theme.text_tertiary)),
            )
            .into_any_element(),
            None,
        )];
        if let Some(info) = update.as_ref() {
            update_items.push(setting_item(
                theme,
                info_row(
                    theme,
                    "Latest Version",
                    value_text(theme, &info.latest_version)
                        .when(!has_update, |el| el.text_color(theme.text_tertiary)),
                )
                .into_any_element(),
                None,
            ));
            if has_update {
                update_items.push(setting_item(
                    theme,
                    info_row(
                        theme,
                        "Status",
                        div()
                            .text_size(px(theme.text_md))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.accent)
                            .child("Update Available"),
                    )
                    .into_any_element(),
                    None,
                ));
            }
        }
        update_items.push(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(
                    button(
                        theme,
                        "update-check",
                        "Check for Updates",
                        ButtonVariant::Secondary,
                    )
                    .on_click(cx.listener(|_this, _, _, cx| {
                        state::send_action(AppAction::CheckForUpdates);
                        cx.notify();
                    })),
                )
                .when(has_update, |d| {
                    d.child(
                        button(
                            theme,
                            "update-install",
                            "Update Now",
                            ButtonVariant::Primary,
                        )
                        .on_click(cx.listener(|_this, _, _, cx| {
                            state::send_action(AppAction::PerformUpdate);
                            cx.notify();
                        })),
                    )
                })
                .into_any_element(),
        );

        let mut paired_items: Vec<AnyElement> = Vec::new();
        if paired.is_empty() {
            paired_items.push(hint(theme, "No devices paired yet."));
        } else {
            for (id, name, detail) in paired {
                let unpair_id = id.clone();
                paired_items.push(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .py(px(8.0))
                        .border_b_1()
                        .border_color(theme.border_light)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.0))
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .flex_none()
                                        .size(px(8.0))
                                        .rounded_full()
                                        .bg(theme.text_tertiary),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_size(px(theme.text_sm))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme.text_primary)
                                                .truncate()
                                                .child(name),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(theme.text_xs))
                                                .text_color(theme.text_tertiary)
                                                .child(detail),
                                        ),
                                ),
                        )
                        .child(
                            div().flex_none().child(
                                button(
                                    theme,
                                    format!("unpair-{id}"),
                                    "Unpair",
                                    ButtonStyle::danger_action(theme)
                                        .height(26.0)
                                        .padding_x(10.0)
                                        .no_border()
                                        .hover_opacity(0.85),
                                )
                                .on_click(cx.listener(
                                    move |_this, _, _, cx| {
                                        state::send_action(AppAction::UnpairDevice {
                                            device_id: unpair_id.clone(),
                                        });
                                        cx.notify();
                                    },
                                )),
                            ),
                        )
                        .into_any_element(),
                );
            }
        }

        let cards = div()
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(600.0))
            .gap(px(20.0))
            .child(info_card(theme, IconName::Refresh, "Updates", update_items));

        #[cfg(target_os = "linux")]
        let cards = if crate::mode_switch::supported() {
            cards.child(info_card(
            theme,
            IconName::Desktop,
            "Mode",
            vec![
                setting_item(
                    theme,
                    info_row(
                        theme,
                        "This computer",
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_none()
                                    .h(px(36.0))
                                    .px(px(16.0))
                                    .rounded(px(999.0))
                                    .bg(theme.success)
                                    .flex()
                                    .items_center()
                                    .text_size(px(theme.text_sm))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.text_inverse)
                                    .child("Desktop"),
                            )
                            .child(
                                button(
                                    theme,
                                    "mode-switch-to-server",
                                    "Server & CLI",
                                    ButtonVariant::Secondary,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.dialog = Dialog::SwitchToServer;
                                    cx.notify();
                                })),
                            ),
                    )
                    .into_any_element(),
                    Some(
                        "Desktop runs the graphical app. Server & CLI runs headless with shares, grants, and one-command setup. Switching stops the other mode first; each keeps its own identity and pairings.",
                    ),
                ),
            ],
        ))
        } else {
            cards
        };

        #[cfg(target_os = "windows")]
        let cards = cards.when_some(
            crate::windows_firewall::setup_needed().then(|| {
                let installing = crate::windows_firewall::install_in_progress();
                info_card(
                    theme,
                    IconName::Warning,
                    "Windows Firewall",
                    vec![
                        div()
                            .text_size(px(theme.text_sm))
                            .text_color(theme.text_secondary)
                            .child(
                                "Other devices may not be able to find or connect to this PC \
                                 until its Windows Firewall rules are set up.",
                            )
                            .into_any_element(),
                        div()
                            .text_size(px(theme.text_sm))
                            .text_color(theme.text_tertiary)
                            .child(
                                "Windows will ask for administrator permission (UAC); \
                                 Connected itself keeps running without administrator rights.",
                            )
                            .into_any_element(),
                        div()
                            .flex()
                            .items_center()
                            .child(
                                button(
                                    theme,
                                    "firewall-setup",
                                    if installing {
                                        "Setting up..."
                                    } else {
                                        "Complete Setup"
                                    },
                                    ButtonVariant::Primary,
                                )
                                .on_click(cx.listener(
                                    |_, _, _, cx| {
                                        crate::windows_firewall::install_rules();
                                        cx.notify();
                                    },
                                )),
                            )
                            .into_any_element(),
                    ],
                )
            }),
            |d, card| d.child(card),
        );

        div()
            .id("settings-scroll")
            .flex()
            .flex_col()
            .size_full()
            .overflow_y_scroll()
            .p(px(32.0))
            .child(
                cards
                    .child(info_card(
                        theme,
                        IconName::Desktop,
                        "This Device",
                        vec![
                            setting_item(
                                theme,
                                info_row(
                                    theme,
                                    "Name",
                                    div()
                                        .flex()
                                        .w_full()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(16.0))
                                        .child(value_text(theme, &device_name))
                                        .child(
                                            button(
                                                theme,
                                                "rename-open",
                                                "Rename",
                                                ButtonVariant::Secondary,
                                            )
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.open_rename_dialog(window, cx)
                                            })),
                                        ),
                                )
                                .into_any_element(),
                                None,
                            ),
                            setting_item(
                                theme,
                                info_row(theme, "IP", value_text(theme, &local_ip)).into_any_element(),
                                None,
                            ),
                        ],
                    ))
                    .child(info_card(
                        theme,
                        IconName::Pair,
                        "Paired Devices",
                        paired_items,
                    ))
                    .child(info_card(
                        theme,
                        IconName::NavSettings,
                        "Appearance",
                        {
                            let mut items = vec![
                                setting_item(
                                    theme,
                                    info_row(
                                        theme,
                                        "Theme",
                                        {
                                            let current = self.theme_mode;
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(12.0))
                                                .children(ThemeMode::ALL.into_iter().map(|mode| {
                                                    let active = current == mode;
                                                    button(
                                                        theme,
                                                        ("theme-pill", mode as usize),
                                                        mode.label(),
                                                        ButtonStyle::new(
                                                            theme,
                                                            ButtonVariant::Ghost,
                                                        )
                                                        .height(36.0)
                                                        .padding_x(16.0)
                                                        .radius(999.0)
                                                        .background(if active {
                                                            Hsla::from(theme.success)
                                                        } else {
                                                            gpui::transparent_black()
                                                        })
                                                        .foreground(if active {
                                                            Hsla::from(theme.text_inverse)
                                                        } else {
                                                            Hsla::from(theme.text_primary)
                                                        })
                                                        .border(if active {
                                                            Hsla::from(theme.success)
                                                        } else if theme.dark {
                                                            Hsla::from(gpui::rgba(0xffffff3d))
                                                        } else {
                                                            Hsla::from(gpui::rgba(0x00000029))
                                                        })
                                                        .font_size(theme.text_sm)
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .hover_opacity(0.9)
                                                        .no_active(),
                                                    )
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.set_theme_mode(mode, window, cx);
                                                        },
                                                    ))
                                                    .into_any_element()
                                                }))
                                        },
                                    )
                                    .into_any_element(),
                                    Some(
                                        "System follows your OS preference; Light and Dark are pinned.",
                                    ),
                                ),
                                setting_item(
                                    theme,
                                    setting_toggle(
                                        theme,
                                        "settings-blur",
                                        "Blurred backdrop",
                                        blur_enabled,
                                        cx,
                                        move |this, window, cx| {
                                            let next = !blur_enabled;
                                            state::set_blur_enabled_setting(next);
                                            this.refresh_theme(window, cx);
                                        },
                                    ),
                                    Some(
                                        "Use the compositor's blurred window backdrop behind the app.",
                                    ),
                                ),
                            ];
                            if blur_enabled {
                                let strength = state::get_blur_strength_setting().min(100);
                                items.push(setting_item(
                                    theme,
                                    info_row(
                                        theme,
                                        "Blur Strength",
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(10.0))
                                            .child(blur_strength_slider(theme, strength, cx))
                                            .child(
                                                div()
                                                    .w(px(38.0))
                                                    .text_size(px(theme.text_sm))
                                                    .text_color(theme.text_secondary)
                                                    .child(format!("{strength}%")),
                                            ),
                                    )
                                    .into_any_element(),
                                    None,
                                ));
                            }
                            items
                        },
                    ))
                    .child(info_card(
                        theme,
                        IconName::Download,
                        "Download Location",
                        vec![setting_item(
                            theme,
                            info_row(
                                theme,
                                "Save files to",
                                div()
                                    .flex()
                                    .w_full()
                                    .items_center()
                                    .gap(px(12.0))
                                    .child(path_field(theme, &download_dir))
                                    .child(
                                        button(
                                            theme,
                                            "download-dir",
                                            "Browse",
                                            ButtonVariant::Secondary,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.pick_download_directory(cx)
                                        })),
                                    ),
                            )
                            .into_any_element(),
                            Some("Choose where received files and downloads are saved."),
                        )],
                    ))
                    .child(info_card(
                        theme,
                        IconName::Folder,
                        "Shared Folder",
                        vec![setting_item(
                            theme,
                            info_row(
                                theme,
                                "Peers can browse",
                                div()
                                    .flex()
                                    .w_full()
                                    .items_center()
                                    .gap(px(12.0))
                                    .child(path_field(theme, &shared_folder))
                                    .child(
                                        button(
                                            theme,
                                            "shared-dir",
                                            "Browse",
                                            ButtonVariant::Secondary,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.pick_shared_folder(cx)
                                        })),
                                    ),
                            )
                            .into_any_element(),
                            Some("Choose which folder other devices can browse. By default, peers can access your home directory (Downloads in Flatpak builds)."),
                        )],
                    ))
                    .child(info_card(
                        theme,
                        IconName::Pair,
                        "Security",
                        vec![setting_item(
                            theme,
                            info_row(
                                theme,
                                "Pairing Mode",
                                button(
                                    theme,
                                    "pairing-mode",
                                    if pairing_mode { "Enabled" } else { "Disabled" },
                                    ButtonStyle::new(theme, ButtonVariant::Ghost)
                                        .height(36.0)
                                        .padding_x(16.0)
                                        .radius(999.0)
                                        .background(if pairing_mode {
                                            Hsla::from(theme.success)
                                        } else {
                                            Hsla::from(theme.bg_tertiary)
                                        })
                                        .foreground(if pairing_mode {
                                            Hsla::from(theme.text_inverse)
                                        } else {
                                            Hsla::from(theme.text_secondary)
                                        })
                                        .border(if pairing_mode {
                                            Hsla::from(theme.success)
                                        } else {
                                            theme.border
                                        })
                                        .font_size(theme.text_sm)
                                        .font_weight(FontWeight::MEDIUM)
                                        .hover_opacity(0.9)
                                        .no_active(),
                                )
                                .on_click(cx.listener(move |_this, _, _, cx| {
                                    let next = !*state::get_pairing_mode_state().lock_or_recover();
                                    state::set_pairing_mode_state(next);
                                    state::set_pairing_mode_enabled_setting(next);
                                    state::send_action(AppAction::SetPairingMode(next));
                                    cx.notify();
                                })),
                            )
                            .into_any_element(),
                            Some("Enable to allow new devices to pair with you."),
                        )],
                    ))
                    .child(info_card(
                        theme,
                        IconName::Desktop,
                        "Startup",
                        vec![setting_item(
                            theme,
                            setting_toggle(
                                theme,
                                "settings-autostart",
                                "Launch at login",
                                autostart,
                                cx,
                                |_this, _window, _cx| {
                                    state::send_action(AppAction::SetAutostart(
                                        !state::get_autostart_enabled_setting(),
                                    ));
                                },
                            ),
                            Some("Automatically open Connected when you sign in to your computer."),
                        )],
                    ))
                    .child(info_card(
                        theme,
                        IconName::NavClipboard,
                        "Clipboard Sync",
                        vec![setting_item(
                            theme,
                            setting_toggle(
                                theme,
                                "settings-clipboard-sync",
                                "Auto-sync",
                                clipboard_sync,
                                cx,
                                |_this, _window, _cx| {
                                    let next = !state::get_clipboard_sync_enabled();
                                    state::set_clipboard_sync_enabled(next);
                                    state::send_action(AppAction::SetClipboardSync(next));
                                },
                            ),
                            Some("Automatically sync clipboard with trusted devices."),
                        )],
                    ))
                    .child(info_card(
                        theme,
                        IconName::Music,
                        "Media Sharing",
                        vec![setting_item(
                            theme,
                            setting_toggle(
                                theme,
                                "settings-media",
                                "Share Status",
                                media_enabled,
                                cx,
                                move |_this, _window, _cx| {
                                    let next = !media_enabled;
                                    state::set_media_enabled_setting(next);
                                    state::send_action(AppAction::ToggleMediaControl {
                                        enabled: next,
                                        notify: true,
                                    });
                                },
                            ),
                            Some("Allow other devices to see and control your media."),
                        )],
                    ))
                    .child(info_card(
                        theme,
                        IconName::Power,
                        "Remote Commands",
                        vec![setting_item(
                            theme,
                            setting_toggle(
                                theme,
                                "settings-remote-commands",
                                "Allow remote power/session commands",
                                remote_commands,
                                cx,
                                |_this, _window, _cx| {
                                    let next = !state::get_remote_commands_enabled_setting();
                                    state::set_remote_commands_enabled_setting(next);
                                    *state::get_remote_commands_enabled().lock_or_recover() = next;
                                },
                            ),
                            Some("Let trusted devices shut down, restart, or sign you out of this computer. Off by default for safety."),
                        )],
                    ))
                    .child(info_card(
                        theme,
                        IconName::Desktop,
                        "Remote Input",
                        vec![setting_item(
                            theme,
                            setting_toggle(
                                theme,
                                "settings-remote-input",
                                "Allow keyboard and mouse control",
                                remote_input,
                                cx,
                                |_this, _window, _cx| {
                                    let next = !state::get_remote_input_enabled_setting();
                                    state::set_remote_input_enabled_setting(next);
                                    state::send_action(AppAction::SetRemoteInputEnabled(next));
                                },
                            ),
                            Some("Let trusted phones use this computer's keyboard and pointer. On Wayland, your desktop asks for permission the first time and remembers your choice until you revoke it. Off by default."),
                        )],
                    ))
                    .when(system_notifications_supported(), |d| {
                        #[allow(unused_mut)]
                        let mut notification_items = vec![setting_item(
                            theme,
                            setting_toggle(
                                theme,
                                "settings-notifications",
                                "Enable",
                                notifications,
                                cx,
                                |_this, _window, _cx| {
                                    state::set_notifications_enabled_setting(
                                        !state::get_notifications_enabled_setting(),
                                    );
                                },
                            ),
                            Some("Show notifications on this device."),
                        )];
                        #[cfg(target_os = "macos")]
                        {
                            notification_items.push(hint(
                                theme,
                                "System settings changes require an app restart.",
                            ));
                            notification_items.push(
                                div()
                                    .flex()
                                    .child(
                                        button(
                                            theme,
                                            "open-notification-settings",
                                            "Open System Settings",
                                            ButtonVariant::Secondary,
                                        )
                                        .on_click(cx.listener(|_this, _, _, _cx| {
                                            state::open_macos_notification_settings();
                                        })),
                                    )
                                    .into_any_element(),
                            );
                        }
                        d.child(info_card(
                            theme,
                            IconName::Bell,
                            "Notifications",
                            notification_items,
                        ))
                    })
                    .child(info_card(
                        theme,
                        IconName::NavPhone,
                        "Phone Auto-Sync",
                        vec![
                            setting_toggle_item(
                                theme,
                                "settings-sync-messages",
                                "Messages",
                                auto_sync_messages,
                                cx,
                                |_this, _window, _cx| {
                                    state::set_auto_sync_messages(!state::get_auto_sync_messages());
                                },
                            ),
                            setting_toggle_item(
                                theme,
                                "settings-sync-calls",
                                "Calls",
                                auto_sync_calls,
                                cx,
                                |_this, _window, _cx| {
                                    state::set_auto_sync_calls(!state::get_auto_sync_calls());
                                },
                            ),
                            setting_toggle_item(
                                theme,
                                "settings-sync-contacts",
                                "Contacts",
                                auto_sync_contacts,
                                cx,
                                |_this, _window, _cx| {
                                    state::set_auto_sync_contacts(!state::get_auto_sync_contacts());
                                },
                            ),
                            hint(theme, "Automatically sync phone data when opening a device. Hides manual sync buttons when enabled."),
                        ],
                    ))
                    .child(info_card(
                        theme,
                        IconName::Desktop,
                        "Show in Tray",
                        vec![setting_item(
                            theme,
                            setting_toggle(
                                theme,
                                "settings-tray",
                                "Enable",
                                tray,
                                cx,
                                |this, _window, _cx| {
                                    state::set_show_tray_icon_setting(
                                        !state::get_show_tray_icon_setting(),
                                    );
                                    this.refresh_tray();
                                },
                            ),
                            Some("Run Connected in the background and show in the system tray/menu bar."),
                        )],
                    )),
            )
    }
}

fn blur_strength_slider(theme: &Theme, value: u8, cx: &mut Context<'_, App>) -> impl IntoElement {
    let value = value.min(100);
    let bounds: Rc<RefCell<Option<Bounds<Pixels>>>> = Rc::new(RefCell::new(None));
    let bounds_prepaint = bounds.clone();
    let bounds_down = bounds.clone();
    let bounds_move = bounds.clone();

    let snapped = move |fraction: f32| -> u8 {
        let raw = fraction.clamp(0.0, 1.0) * 100.0;
        ((raw / 5.0).round() * 5.0).clamp(0.0, 100.0) as u8
    };

    let track = div()
        .absolute()
        .left_0()
        .right_0()
        .h(px(4.0))
        .rounded_full()
        .bg(theme.bg_tertiary);

    div()
        .id("blur-strength")
        .relative()
        .flex_none()
        .w(px(180.0))
        .h(px(22.0))
        .flex()
        .items_center()
        .cursor_pointer()
        .child(track)
        .child(
            div()
                .absolute()
                .left_0()
                .h(px(4.0))
                .rounded_full()
                .bg(theme.accent)
                .w(gpui::relative(value as f32 / 100.0)),
        )
        .child(
            div()
                .absolute()
                .left(gpui::relative(value as f32 / 100.0))
                .ml(px(-7.0))
                .size(px(14.0))
                .rounded_full()
                .bg(gpui::white())
                .border_1()
                .border_color(theme.border)
                .shadow(vec![
                    gpui::BoxShadow::new(px(0.0), px(1.0), gpui::hsla(0.0, 0.0, 0.0, 0.3))
                        .blur_radius(px(3.0)),
                ]),
        )
        .child(
            canvas(
                move |bounds, _, _| {
                    *bounds_prepaint.borrow_mut() = Some(bounds);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h_full(),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                if let Some(bounds) = *bounds_down.borrow() {
                    let width = bounds.size.width.max(px(1.0));
                    let fraction = ((event.position.x - bounds.left()) / width).clamp(0.0, 1.0);
                    let next = snapped(fraction);
                    if state::get_blur_strength_setting() != next {
                        state::set_blur_strength_setting(next);
                        this.refresh_theme(window, cx);
                    }
                }
            }),
        )
        .on_mouse_move(
            cx.listener(move |this, event: &MouseMoveEvent, window, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                if let Some(bounds) = *bounds_move.borrow() {
                    let width = bounds.size.width.max(px(1.0));
                    let fraction = ((event.position.x - bounds.left()) / width).clamp(0.0, 1.0);
                    let next = snapped(fraction);
                    if state::get_blur_strength_setting() != next {
                        state::set_blur_strength_setting(next);
                        this.refresh_theme(window, cx);
                    }
                }
            }),
        )
}

fn info_card(
    theme: &Theme,
    icon_name: IconName,
    title: &'static str,
    items: Vec<AnyElement>,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .p(px(32.0))
        .rounded(px(theme.radius_xl))
        .bg(theme.bg_card)
        .border_1()
        .border_color(theme.border)
        .hover(|style| style.border_color(theme.border_strong))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(icon(icon_name, 20.0, theme.text_secondary))
                .child(
                    div()
                        .text_size(px(theme.text_lg))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .child(title),
                ),
        )
        .children(items)
        .into_any_element()
}

fn info_row(theme: &Theme, label: &'static str, control: impl IntoElement) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(20.0))
        .child(
            div()
                .w(px(160.0))
                .flex_none()
                .text_size(px(theme.text_md))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_secondary)
                .child(label),
        )
        .child(
            div()
                .flex()
                .items_center()
                .flex_1()
                .min_w_0()
                .child(control),
        )
}

fn setting_item(theme: &Theme, row: AnyElement, hint_text: Option<&'static str>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(row)
        .when_some(hint_text, |d, hint_text| d.child(hint(theme, hint_text)))
        .into_any_element()
}

fn setting_toggle(
    theme: &Theme,
    id: &'static str,
    label: &'static str,
    on: bool,
    cx: &mut Context<'_, App>,
    action: impl Fn(&mut App, &mut Window, &mut Context<'_, App>) + 'static,
) -> AnyElement {
    info_row(
        theme,
        label,
        toggle(theme, id, on).on_click(cx.listener(move |this, _, window, cx| {
            action(this, window, cx);
            cx.notify();
        })),
    )
    .into_any_element()
}

fn setting_toggle_item(
    theme: &Theme,
    id: &'static str,
    label: &'static str,
    on: bool,
    cx: &mut Context<'_, App>,
    action: impl Fn(&mut App, &mut Window, &mut Context<'_, App>) + 'static,
) -> AnyElement {
    setting_item(
        theme,
        setting_toggle(theme, id, label, on, cx, action),
        None,
    )
}

fn hint(theme: &Theme, text: &'static str) -> AnyElement {
    div()
        .pl(px(8.0))
        .text_size(px(theme.text_sm))
        .line_height(px(18.0))
        .text_color(theme.text_tertiary)
        .child(text)
        .into_any_element()
}

fn value_text(theme: &Theme, value: &str) -> Div {
    div()
        .text_size(px(theme.text_md))
        .text_color(theme.text_primary)
        .truncate()
        .child(value.to_string())
}

fn path_field(theme: &Theme, path: &str) -> impl IntoElement {
    div()
        .flex_1()
        .min_w_0()
        .h(px(32.0))
        .px(px(10.0))
        .flex()
        .items_center()
        .rounded(px(8.0))
        .bg(theme.bg_tertiary)
        .font_family(crate::theme::mono_font())
        .text_size(px(theme.text_xs))
        .text_color(theme.text_tertiary)
        .truncate()
        .child(path.to_string())
}

fn local_hostname() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| "This Device".to_string())
}
