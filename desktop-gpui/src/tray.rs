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
                    crate::ipc::request_wakeup();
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

    pub fn poll_events() {}

    pub fn spawn() -> Option<()> {
        if HANDLE.get().is_some() {
            return Some(());
        }
        let handle = ConnectedTray {
            window_visible: true,
        }
        .spawn()
        .ok();
        if let Some(handle) = handle.as_ref() {
            let _ = HANDLE.set(handle.clone());
        }
        AVAILABLE.store(handle.is_some(), std::sync::atomic::Ordering::Release);
        handle.map(|_| ())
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
            crate::ipc::set_window_alive(false);
            window.remove_window();
            false
        } else {
            crate::ipc::quit_application();
            false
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
pub use imp::{close_window, poll_events, refresh_global, spawn};

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod desktop_imp {
    use std::cell::RefCell;

    use gpui::Window;
    use muda::accelerator::Accelerator;
    use muda::{IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };

    use crate::controller::AppAction;
    use crate::state::{self, LockOrRecover};
    use crate::utils;

    thread_local! {
        static TRAY: RefCell<Option<TrayIcon>> = const { RefCell::new(None) };
    }

    pub fn spawn() -> Option<()> {
        TRAY.with(|slot| {
            if slot.borrow().is_some() {
                return Some(());
            }
            let builder = TrayIconBuilder::new()
                .with_tooltip("Connected")
                .with_menu(Box::new(build_menu()))
                .with_menu_on_left_click(false);

            #[cfg(target_os = "macos")]
            let builder = builder.with_icon_templated(tray_template_icon()?);

            #[cfg(not(target_os = "macos"))]
            let builder = builder.with_icon(tray_icon()?);

            let tray = builder.build().ok()?;
            *slot.borrow_mut() = Some(tray);
            Some(())
        })
    }

    pub fn refresh_global() {
        TRAY.with(|slot| {
            if let Some(tray) = slot.borrow().as_ref() {
                tray.set_menu(Some(Box::new(build_menu())));
            }
        });
    }

    pub fn available() -> bool {
        TRAY.with(|slot| slot.borrow().is_some())
    }

    pub fn close_window(window: &mut Window) -> bool {
        if available() {
            crate::ipc::set_window_visible(false);
            crate::ipc::set_window_alive(false);
            window.remove_window();
            // Update the menu label now instead of on the next loop tick.
            refresh_global();
            false
        } else {
            crate::ipc::quit_application();
            false
        }
    }

    pub fn poll_events() {
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            dispatch(&event.id.0);
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                crate::ipc::request_wakeup();
            }
        }
    }

    fn dispatch(id: &str) {
        match id {
            "show" => crate::ipc::toggle_window(),
            "send_files" => {
                crate::ipc::request_wakeup();
                state::send_action(AppAction::PickAndSendFiles);
            }
            "refresh" => state::send_action(AppAction::RefreshDevices),
            "quit" => crate::ipc::quit_application(),
            _ => {
                let Some((action, device_id)) = id.split_once(':') else {
                    return;
                };
                let Some(device) = state::get_devices_store()
                    .lock_or_recover()
                    .get(device_id)
                    .cloned()
                else {
                    return;
                };
                if device.ip.is_empty() || device.ip == "0.0.0.0" {
                    return;
                }
                let ip = device.ip.clone();
                let port = device.port;
                match action {
                    "clipboard" => {
                        let text = utils::get_system_clipboard();
                        state::send_action(AppAction::SendClipboard { ip, port, text });
                    }
                    "volup" => state::send_action(AppAction::SendMediaCommand {
                        ip,
                        port,
                        command: connected_core::MediaCommand::VolumeUp,
                    }),
                    "voldown" => state::send_action(AppAction::SendMediaCommand {
                        ip,
                        port,
                        command: connected_core::MediaCommand::VolumeDown,
                    }),
                    "mute" => state::send_action(AppAction::SendMediaCommand {
                        ip,
                        port,
                        command: connected_core::MediaCommand::Mute,
                    }),
                    "shutdown" => state::send_action(AppAction::SendRemoteCommand {
                        ip,
                        port,
                        command: connected_core::RemoteCommand::Shutdown,
                    }),
                    "restart" => state::send_action(AppAction::SendRemoteCommand {
                        ip,
                        port,
                        command: connected_core::RemoteCommand::Restart,
                    }),
                    "signout" => state::send_action(AppAction::SendRemoteCommand {
                        ip,
                        port,
                        command: connected_core::RemoteCommand::SignOut,
                    }),
                    _ => {}
                }
            }
        }
    }

    fn build_menu() -> Menu {
        let menu = Menu::new();
        let show_label = if crate::ipc::window_is_visible() {
            "Hide"
        } else {
            "Open"
        };
        let show = MenuItem::with_id("show", show_label, true, None::<Accelerator>);
        let send_files =
            MenuItem::with_id("send_files", "Send Files...", true, None::<Accelerator>);
        menu.append_items(&[
            &show as &dyn IsMenuItem,
            &PredefinedMenuItem::separator(),
            &send_files,
        ])
        .ok();

        let active = state::get_active_devices();
        menu.append(&PredefinedMenuItem::separator()).ok();
        if active.len() > 1 {
            for device in &active {
                let items = device_items(device);
                let refs: Vec<&dyn IsMenuItem> = items.iter().map(|item| item.as_ref()).collect();
                if let Ok(submenu) = Submenu::with_id_and_items(
                    format!("device:{}", device.id),
                    device.name.clone(),
                    true,
                    &refs,
                ) {
                    menu.append(&submenu).ok();
                }
            }
        } else if let Some(device) = active.into_iter().next().or_else(state::get_default_device) {
            let items = device_items(&device);
            let refs: Vec<&dyn IsMenuItem> = items.iter().map(|item| item.as_ref()).collect();
            menu.append_items(&refs).ok();
        } else {
            for label in [
                "Send Clipboard",
                "Volume Up",
                "Volume Down",
                "Mute",
                "Refresh Devices",
            ] {
                menu.append(&MenuItem::with_id(
                    format!("disabled:{label}"),
                    label,
                    false,
                    None::<Accelerator>,
                ))
                .ok();
            }
        }

        menu.append(&PredefinedMenuItem::separator()).ok();
        menu.append(&MenuItem::with_id(
            "quit",
            "Quit",
            true,
            None::<Accelerator>,
        ))
        .ok();
        menu
    }

    fn device_items(device: &state::DeviceInfo) -> Vec<Box<dyn IsMenuItem>> {
        let id = &device.id;
        let mut items: Vec<Box<dyn IsMenuItem>> = vec![
            Box::new(MenuItem::with_id(
                format!("clipboard:{id}"),
                "Send Clipboard",
                true,
                None::<Accelerator>,
            )),
            Box::new(PredefinedMenuItem::separator()),
            Box::new(MenuItem::with_id(
                format!("volup:{id}"),
                "Volume Up",
                true,
                None::<Accelerator>,
            )),
            Box::new(MenuItem::with_id(
                format!("voldown:{id}"),
                "Volume Down",
                true,
                None::<Accelerator>,
            )),
            Box::new(MenuItem::with_id(
                format!("mute:{id}"),
                "Mute",
                true,
                None::<Accelerator>,
            )),
            Box::new(PredefinedMenuItem::separator()),
            Box::new(MenuItem::with_id(
                "refresh",
                "Refresh Devices",
                true,
                None::<Accelerator>,
            )),
        ];

        if matches!(
            device.device_type,
            connected_core::DeviceType::Linux
                | connected_core::DeviceType::Windows
                | connected_core::DeviceType::MacOS
        ) {
            items.push(Box::new(PredefinedMenuItem::separator()));
            let remote = [
                Box::new(MenuItem::with_id(
                    format!("shutdown:{id}"),
                    "Shutdown",
                    true,
                    None::<Accelerator>,
                )) as Box<dyn IsMenuItem>,
                Box::new(MenuItem::with_id(
                    format!("restart:{id}"),
                    "Restart",
                    true,
                    None::<Accelerator>,
                )),
                Box::new(MenuItem::with_id(
                    format!("signout:{id}"),
                    "Sign Out",
                    true,
                    None::<Accelerator>,
                )),
            ];
            let refs: Vec<&dyn IsMenuItem> = remote.iter().map(|item| item.as_ref()).collect();
            if let Ok(submenu) =
                Submenu::with_id_and_items(format!("remote:{id}"), "Remote Commands", true, &refs)
            {
                items.push(Box::new(submenu));
            }
        }
        items
    }

    #[cfg(not(target_os = "macos"))]
    fn tray_icon() -> Option<Icon> {
        let bytes = include_bytes!("../assets/logo.png");
        let image = image::load_from_memory(bytes).ok()?.to_rgba8();
        let image = image::imageops::resize(&image, 32, 32, image::imageops::FilterType::Lanczos3);
        Icon::from_rgba(image.into_raw(), 32, 32).ok()
    }

    #[cfg(target_os = "macos")]
    fn tray_template_icon() -> Option<Icon> {
        const SIZE: u32 = 64;
        let rgba = render_connected_macos_tray_icon_rgba(SIZE);
        Icon::from_rgba(rgba, SIZE, SIZE).ok()
    }

    #[cfg(target_os = "macos")]
    fn sdf_to_alpha(distance: f32, aa: f32) -> f32 {
        ((aa - distance) / aa).clamp(0.0, 1.0)
    }

    #[cfg(target_os = "macos")]
    fn render_connected_macos_tray_icon_rgba(size: u32) -> Vec<u8> {
        let mut rgba = vec![0u8; (size * size * 4) as usize];
        let samples = [(0.25f32, 0.25f32), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)];
        let aa = 116.0 / size as f32;
        let center_x = 58.0;
        let center_y = 66.0;

        for y in 0..size {
            for x in 0..size {
                let mut alpha = 0.0f32;

                for (sx, sy) in samples {
                    let ux = ((x as f32 + sx) / size as f32) * 116.0;
                    let uy = ((y as f32 + sy) / size as f32) * 116.0;
                    let dx = ux - center_x;
                    let dy = uy - center_y;
                    let dist = (dx * dx + dy * dy).sqrt();

                    let dot_cov = sdf_to_alpha(dist - 9.0, aa);
                    let angle = dy.atan2(dx);
                    let arc_cov = if angle > 0.608 && angle < 2.533 {
                        0.0
                    } else {
                        sdf_to_alpha((dist - 38.0).abs() - 8.0, aa)
                    };

                    alpha += dot_cov.max(arc_cov);
                }

                let i = ((y * size + x) * 4) as usize;
                rgba[i] = 0;
                rgba[i + 1] = 0;
                rgba[i + 2] = 0;
                rgba[i + 3] = (alpha / samples.len() as f32 * 255.0).round() as u8;
            }
        }

        rgba
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub use desktop_imp::{close_window, poll_events, refresh_global, spawn};

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
pub fn spawn() -> Option<()> {
    None
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
pub fn poll_events() {}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
pub fn refresh_global() {}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
pub fn close_window(_window: &mut gpui::Window) -> bool {
    crate::ipc::quit_application();
    false
}
