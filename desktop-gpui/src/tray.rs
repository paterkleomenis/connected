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

    pub struct ConnectedTray;

    static AVAILABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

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
            "io.github.paterkleomenis.Connected".to_string()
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

        fn activate(&mut self, _x: i32, _y: i32) {
            crate::ipc::request_wakeup();
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            let mut menu = vec![
                StandardItem {
                    label: "Open Connected".to_string(),
                    activate: Box::new(|_: &mut Self| crate::ipc::request_wakeup()),
                    ..Default::default()
                }
                .into(),
                MenuItem::Separator,
                StandardItem {
                    label: "Send clipboard".to_string(),
                    activate: Box::new(|_: &mut Self| {
                        let Some(device) = state::get_default_device() else {
                            return;
                        };
                        if device.ip.is_empty() || device.ip == "0.0.0.0" {
                            return;
                        }
                        let text = utils::get_system_clipboard();
                        if text.is_empty() {
                            return;
                        }
                        state::send_action(AppAction::SendClipboard {
                            ip: device.ip,
                            port: device.port,
                            text,
                        });
                    }),
                    ..Default::default()
                }
                .into(),
            ];

            menu.push(MenuItem::Separator);
            menu.push(
                StandardItem {
                    label: "Quit Connected".to_string(),
                    activate: Box::new(|_: &mut Self| crate::ipc::quit_application()),
                    ..Default::default()
                }
                .into(),
            );
            menu
        }
    }

    pub fn spawn() -> Option<TrayHandle> {
        let handle = ConnectedTray.spawn().ok().map(TrayHandle);
        AVAILABLE.store(handle.is_some(), std::sync::atomic::Ordering::Release);
        handle
    }

    pub fn available() -> bool {
        AVAILABLE.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn close_window(window: &mut Window) -> bool {
        if available() && state::get_show_tray_icon_setting() {
            window.minimize_window();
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
                for size in [16u32, 22, 32, 48, 64] {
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
pub fn available() -> bool {
    false
}

#[cfg(not(target_os = "linux"))]
pub fn close_window(window: &mut gpui::Window) -> bool {
    let _ = window;
    crate::ipc::quit_application()
}
