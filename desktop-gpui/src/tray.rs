//! Linux StatusNotifierItem tray (ksni). Windows/macOS tray support is a
//! follow-up; the settings toggle is a no-op there for now.

#[cfg(target_os = "linux")]
mod imp {
    use std::sync::OnceLock;

    use gpui::Window;
    use ksni::blocking::{Handle, TrayMethods};
    use ksni::menu::*;

    use crate::controller::AppAction;
    use crate::state;
    use crate::utils;

    pub struct ConnectedTray {
        pub window_visible: bool,
    }

    static AVAILABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static HANDLE: OnceLock<Handle<ConnectedTray>> = OnceLock::new();

    pub struct TrayHandle(pub Handle<ConnectedTray>);

    impl TrayHandle {
        pub fn refresh(&self) {
            let _ = self.0.update(|_| {});
        }

        pub fn shutdown(&self) {
            self.0.shutdown().wait();
        }
    }

    impl ksni::Tray for ConnectedTray {
        fn id(&self) -> String {
            "connected-desktop".to_string()
        }

        fn title(&self) -> String {
            "Connected".to_string()
        }

        fn icon_name(&self) -> String {
            "connected-desktop".to_string()
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            tray_icons()
        }

        fn status(&self) -> ksni::Status {
            if state::get_show_tray_icon_setting() {
                ksni::Status::Active
            } else {
                ksni::Status::Passive
            }
        }

        fn menu_about_to_show(&mut self) {
            self.window_visible = crate::ipc::window_is_visible();
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            crate::ipc::request_wakeup();
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            let mut menu = vec![
                StandardItem {
                    label: if self.window_visible {
                        "Hide".to_string()
                    } else {
                        "Open".to_string()
                    },
                    activate: Box::new(|_: &mut Self| crate::ipc::toggle_window()),
                    ..Default::default()
                }
                .into(),
                MenuItem::Separator,
            ];

            let active = state::get_active_devices();
            if active.len() > 1 {
                for device in &active {
                    menu.push(
                        SubMenu {
                            label: device.name.clone(),
                            submenu: device_action_items(device),
                            ..Default::default()
                        }
                        .into(),
                    );
                }
            } else {
                let target = active.into_iter().next().or_else(state::get_default_device);
                if let Some(device) = target {
                    menu.extend(device_action_items(&device));
                } else {
                    menu.extend(disabled_device_action_items());
                }
            }

            menu.push(MenuItem::Separator);
            menu.push(
                StandardItem {
                    label: "Quit".to_string(),
                    activate: Box::new(|_: &mut Self| crate::ipc::quit_application()),
                    ..Default::default()
                }
                .into(),
            );
            menu
        }
    }

    fn device_action_items(device: &state::DeviceInfo) -> Vec<MenuItem<ConnectedTray>> {
        let port = device.port;
        let ip_clipboard = device.ip.clone();
        let ip_volup = device.ip.clone();
        let ip_voldown = device.ip.clone();
        let ip_mute = device.ip.clone();
        let ip_shutdown = device.ip.clone();
        let ip_restart = device.ip.clone();
        let ip_signout = device.ip.clone();
        let is_desktop = matches!(
            device.device_type,
            connected_core::DeviceType::Linux
                | connected_core::DeviceType::Windows
                | connected_core::DeviceType::MacOS
        );

        let mut items: Vec<MenuItem<ConnectedTray>> = vec![
            StandardItem {
                label: "Send Files...".to_string(),
                activate: Box::new(|_: &mut ConnectedTray| {
                    state::send_action(AppAction::PickAndSendFiles);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Send Clipboard".to_string(),
                activate: Box::new(move |_: &mut ConnectedTray| {
                    if ip_clipboard.is_empty() || ip_clipboard == "0.0.0.0" {
                        return;
                    }
                    let text = utils::get_system_clipboard();
                    state::send_action(AppAction::SendClipboard {
                        ip: ip_clipboard.clone(),
                        port,
                        text,
                    });
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Volume Up".to_string(),
                activate: Box::new(move |_: &mut ConnectedTray| {
                    state::send_action(AppAction::SendMediaCommand {
                        ip: ip_volup.clone(),
                        port,
                        command: connected_core::MediaCommand::VolumeUp,
                    });
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Volume Down".to_string(),
                activate: Box::new(move |_: &mut ConnectedTray| {
                    state::send_action(AppAction::SendMediaCommand {
                        ip: ip_voldown.clone(),
                        port,
                        command: connected_core::MediaCommand::VolumeDown,
                    });
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Mute".to_string(),
                activate: Box::new(move |_: &mut ConnectedTray| {
                    state::send_action(AppAction::SendMediaCommand {
                        ip: ip_mute.clone(),
                        port,
                        command: connected_core::MediaCommand::Mute,
                    });
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Refresh Devices".to_string(),
                activate: Box::new(|_: &mut ConnectedTray| {
                    state::send_action(AppAction::RefreshDevices);
                }),
                ..Default::default()
            }
            .into(),
        ];

        if is_desktop {
            items.push(MenuItem::Separator);
            items.push(
                SubMenu {
                    label: "Remote Commands".to_string(),
                    submenu: vec![
                        StandardItem {
                            label: "Shutdown".to_string(),
                            activate: Box::new(move |_: &mut ConnectedTray| {
                                state::send_action(AppAction::SendRemoteCommand {
                                    ip: ip_shutdown.clone(),
                                    port,
                                    command: connected_core::RemoteCommand::Shutdown,
                                });
                            }),
                            ..Default::default()
                        }
                        .into(),
                        StandardItem {
                            label: "Restart".to_string(),
                            activate: Box::new(move |_: &mut ConnectedTray| {
                                state::send_action(AppAction::SendRemoteCommand {
                                    ip: ip_restart.clone(),
                                    port,
                                    command: connected_core::RemoteCommand::Restart,
                                });
                            }),
                            ..Default::default()
                        }
                        .into(),
                        StandardItem {
                            label: "Sign Out".to_string(),
                            activate: Box::new(move |_: &mut ConnectedTray| {
                                state::send_action(AppAction::SendRemoteCommand {
                                    ip: ip_signout.clone(),
                                    port,
                                    command: connected_core::RemoteCommand::SignOut,
                                });
                            }),
                            ..Default::default()
                        }
                        .into(),
                    ],
                    ..Default::default()
                }
                .into(),
            );
        }

        items
    }

    fn disabled_device_action_items() -> Vec<MenuItem<ConnectedTray>> {
        [
            "Send Files...",
            "Send Clipboard",
            "Volume Up",
            "Volume Down",
            "Mute",
            "Refresh Devices",
        ]
        .into_iter()
        .map(|label| {
            StandardItem {
                label: label.to_string(),
                enabled: false,
                ..Default::default()
            }
            .into()
        })
        .collect()
    }

    pub fn spawn() -> Option<TrayHandle> {
        if let Some(handle) = HANDLE.get() {
            return Some(TrayHandle(handle.clone()));
        }
        let raw = ConnectedTray {
            window_visible: true,
        }
        .spawn()
        .ok();
        if let Some(handle) = raw.as_ref() {
            let _ = HANDLE.set(handle.clone());
        }
        let handle = raw.map(TrayHandle);
        AVAILABLE.store(handle.is_some(), std::sync::atomic::Ordering::Release);
        handle
    }

    /// Rebuild the tray menu/status on the live handle. Used when the close
    /// path enables the tray icon so the user can restore the window.
    pub fn refresh_global() {
        if let Some(handle) = HANDLE.get() {
            let _ = handle.update(|_| {});
        }
    }

    pub fn available() -> bool {
        AVAILABLE.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn close_window(window: &mut Window) -> bool {
        if available() {
            // Closing the window always parks the app in the tray. If the tray
            // icon was hidden, re-enable it so the window can be restored.
            if !state::get_show_tray_icon_setting() {
                state::set_show_tray_icon_setting(true);
                refresh_global();
            }
            crate::ipc::set_window_visible(false);
            window.remove_window();
            false
        } else {
            crate::ipc::quit_application()
        }
    }

    fn tray_icons() -> Vec<ksni::Icon> {
        static ICONS: OnceLock<Vec<ksni::Icon>> = OnceLock::new();
        ICONS
            .get_or_init(|| {
                let bytes = include_bytes!("../assets/logo.png");
                let Ok(image) = image::load_from_memory(bytes) else {
                    return Vec::new();
                };
                let mut icons = Vec::new();
                for size in [16u32, 22, 24, 32, 48, 64] {
                    let resized = image
                        .resize_exact(size, size, image::imageops::FilterType::Lanczos3)
                        .to_rgba8();
                    let mut argb = Vec::with_capacity((size * size * 4) as usize);
                    for pixel in resized.pixels() {
                        let [r, g, b, a] = pixel.0;
                        argb.extend_from_slice(&[a, r, g, b]);
                    }
                    icons.push(ksni::Icon {
                        width: size as i32,
                        height: size as i32,
                        data: argb,
                    });
                }
                icons
            })
            .clone()
    }
}

#[cfg(target_os = "linux")]
pub use imp::{TrayHandle, close_window, spawn};

#[cfg(not(target_os = "linux"))]
pub fn spawn() {}

#[cfg(not(target_os = "linux"))]
pub fn close_window(_window: &mut gpui::Window) -> bool {
    crate::ipc::quit_application()
}
