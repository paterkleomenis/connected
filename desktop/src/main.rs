#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Connected desktop application.
//!
//! Native desktop UI for Linux, macOS and Windows. Discovery, pairing,
//! transfers, clipboard, remote files, media, telephony and settings run
//! through the application controller.

mod app;
mod assets;
mod autostart;
mod components;
mod controller;
mod fs_provider;
mod ipc;
#[cfg(target_os = "macos")]
mod macos_media;
mod mode_switch;
mod mpris_server;
#[cfg(target_os = "linux")]
mod portal_clipboard;
mod remote_commands;
mod remote_input;
mod state;
mod stream_server;
mod theme;
mod tray;
mod utils;
mod views;
#[cfg(target_os = "windows")]
mod windows_audio;
#[cfg(target_os = "windows")]
mod windows_firewall;

use std::sync::Arc;
use std::time::Duration;

#[cfg(target_os = "macos")]
use components::input::ShowCharacterPalette;
use components::input::{
    Backspace, Copy, Cut, Delete, Down, End, Home, InsertNewline, Left, Paste, Right, SelectAll,
    SelectDown, SelectLeft, SelectRight, SelectUp, Submit, Up,
};
use gpui::{
    AppContext as _, Bounds, KeyBinding, QuitMode, TitlebarOptions, WindowBackgroundAppearance,
    WindowBounds, WindowDecorations, WindowOptions, actions, px, size,
};
#[cfg(target_os = "macos")]
use gpui::{Menu, MenuItem, SystemMenuType};
use gpui_platform::application;
use tracing_subscriber::EnvFilter;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

actions!(connected_menu, [Quit]);

#[cfg(target_os = "macos")]
fn quit_connected(_: &Quit, _: &mut gpui::App) {
    crate::ipc::quit_application();
}

#[cfg(target_os = "macos")]
fn set_menus(cx: &mut gpui::App) {
    cx.on_action(quit_connected);
    cx.set_menus([Menu::new("Connected").items([
        MenuItem::os_submenu("Services", SystemMenuType::Services),
        MenuItem::separator(),
        MenuItem::action("Quit Connected", Quit),
    ])]);
}

fn main() {
    // Return freed pages to the OS promptly. GPUI and image/font decoding
    // create short-lived large allocations; mimalloc otherwise retains them
    // in its arena even while the app sits idle in the tray/background.
    mimalloc::option_set(mimalloc::sys::mi_option_purge_delay, 0);

    // Single-instance lock/socket namespace.
    let instance_name = std::env::var("CONNECTED_DESKTOP_INSTANCE").unwrap_or_else(|_| {
        if cfg!(target_os = "macos") {
            let mut path =
                dirs::data_local_dir().unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
            path.push("connected-desktop");
            let _ = std::fs::create_dir_all(&path);
            path.push("connected-desktop.lock");
            path.to_string_lossy().into_owned()
        } else {
            "connected-desktop".to_string()
        }
    });

    let _instance = single_instance::SingleInstance::new(&instance_name).ok();
    if let Some(instance) = &_instance
        && !instance.is_single()
    {
        eprintln!("Another Connected instance is already running. Waking it up...");
        ipc::send_wakeup_signal();
        std::process::exit(0);
    }

    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("info,enigo=off,gpui=warn"))
        .init();

    let launched_from_autostart = std::env::args().any(|arg| arg == autostart::AUTOSTART_ARG);

    #[cfg(target_os = "linux")]
    let runtime_mode = connected_core::mode::detect_mode();
    #[cfg(not(target_os = "linux"))]
    let runtime_mode = connected_core::AppMode::Desktop;
    state::set_runtime_mode(runtime_mode);

    #[cfg(target_os = "linux")]
    let node_lock = if runtime_mode == connected_core::AppMode::Desktop {
        match connected_core::NodeLock::acquire(connected_core::AppMode::Desktop) {
            Ok(lock) => Some(lock),
            Err(error) => {
                tracing::warn!("Desktop mode is blocked: {error}");
                state::set_mode_blocked_reason(Some(error.to_string()));
                None
            }
        }
    } else {
        None
    };
    #[cfg(not(target_os = "linux"))]
    let node_lock: Option<connected_core::NodeLock> = None;

    // Keep the lock alive for the entire process lifetime. The `.run()`
    // callback returns after starting the event loop, so a local captured in
    // that closure would release the lock far too early.
    static NODE_LOCK: std::sync::OnceLock<connected_core::NodeLock> = std::sync::OnceLock::new();
    if let Some(lock) = node_lock {
        let _ = NODE_LOCK.set(lock);
    }

    let desktop_active =
        runtime_mode == connected_core::AppMode::Desktop && state::mode_blocked_reason().is_none();
    if launched_from_autostart && !desktop_active {
        tracing::info!("Connected is not in Desktop mode; skipping desktop autostart");
        return;
    }

    if desktop_active {
        if let Err(err) = rustls::crypto::aws_lc_rs::default_provider().install_default() {
            eprintln!("Failed to install rustls aws-lc-rs provider: {err:?}");
        }

        // Firewall rule enumeration can take 1-3 seconds on Windows, so run it
        // off the UI thread.
        #[cfg(target_os = "windows")]
        std::thread::Builder::new()
            .name("firewall-setup".into())
            .spawn(windows_firewall::ensure_rules)
            .ok();
    }

    ipc::initialize_wakeup_state();
    ipc::start_wakeup_listener();

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    state::set_action_tx(tx);

    std::thread::Builder::new()
        .name("controller".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("failed to build controller runtime");
            runtime.block_on(controller::app_controller(rx));
        })
        .expect("failed to spawn controller thread");

    #[cfg(target_os = "linux")]
    if launched_from_autostart && desktop_active {
        // Start core/tray/MPRIS without creating a GPU window or renderer while
        // parked in the tray. GPUI is initialized lazily on the first wakeup.
        ipc::set_window_visible(false);
        app::initialize_runtime();
        loop {
            if ipc::take_quit_request() {
                return;
            }
            let _ = ipc::take_hide_request();
            if ipc::take_wakeup_request() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        let icon = app_icon();
        run_gui_app(icon, false, true, false, desktop_active);
        return;
    }

    let icon = app_icon();
    run_gui_app(
        icon,
        launched_from_autostart,
        !launched_from_autostart,
        true,
        desktop_active,
    );
}

fn run_gui_app(
    icon: Option<Arc<image::RgbaImage>>,
    launched_from_autostart: bool,
    open_window_now: bool,
    initialize_runtime_now: bool,
    desktop_active: bool,
) {
    build_application(&icon, launched_from_autostart).run(move |cx| {
        theme::init(cx);
        #[cfg(target_os = "macos")]
        set_menus(cx);
        cx.bind_keys([
            KeyBinding::new("backspace", Backspace, Some("TextInput")),
            KeyBinding::new("delete", Delete, Some("TextInput")),
            KeyBinding::new("left", Left, Some("TextInput")),
            KeyBinding::new("right", Right, Some("TextInput")),
            KeyBinding::new("shift-left", SelectLeft, Some("TextInput")),
            KeyBinding::new("shift-right", SelectRight, Some("TextInput")),
            #[cfg(target_os = "macos")]
            KeyBinding::new("cmd-a", SelectAll, Some("TextInput")),
            #[cfg(not(target_os = "macos"))]
            KeyBinding::new("ctrl-a", SelectAll, Some("TextInput")),
            #[cfg(target_os = "macos")]
            KeyBinding::new("cmd-v", Paste, Some("TextInput")),
            #[cfg(not(target_os = "macos"))]
            KeyBinding::new("ctrl-v", Paste, Some("TextInput")),
            #[cfg(target_os = "macos")]
            KeyBinding::new("cmd-c", Copy, Some("TextInput")),
            #[cfg(not(target_os = "macos"))]
            KeyBinding::new("ctrl-c", Copy, Some("TextInput")),
            #[cfg(target_os = "macos")]
            KeyBinding::new("cmd-x", Cut, Some("TextInput")),
            #[cfg(not(target_os = "macos"))]
            KeyBinding::new("ctrl-x", Cut, Some("TextInput")),
            KeyBinding::new("home", Home, Some("TextInput")),
            KeyBinding::new("end", End, Some("TextInput")),
            #[cfg(target_os = "macos")]
            KeyBinding::new("ctrl-cmd-space", ShowCharacterPalette, Some("TextInput")),
            KeyBinding::new("enter", Submit, Some("TextInput")),
        ]);
        cx.bind_keys([
            KeyBinding::new("backspace", Backspace, Some("TextArea")),
            KeyBinding::new("delete", Delete, Some("TextArea")),
            KeyBinding::new("left", Left, Some("TextArea")),
            KeyBinding::new("right", Right, Some("TextArea")),
            KeyBinding::new("up", Up, Some("TextArea")),
            KeyBinding::new("down", Down, Some("TextArea")),
            KeyBinding::new("shift-left", SelectLeft, Some("TextArea")),
            KeyBinding::new("shift-right", SelectRight, Some("TextArea")),
            KeyBinding::new("shift-up", SelectUp, Some("TextArea")),
            KeyBinding::new("shift-down", SelectDown, Some("TextArea")),
            #[cfg(target_os = "macos")]
            KeyBinding::new("cmd-a", SelectAll, Some("TextArea")),
            #[cfg(not(target_os = "macos"))]
            KeyBinding::new("ctrl-a", SelectAll, Some("TextArea")),
            #[cfg(target_os = "macos")]
            KeyBinding::new("cmd-v", Paste, Some("TextArea")),
            #[cfg(not(target_os = "macos"))]
            KeyBinding::new("ctrl-v", Paste, Some("TextArea")),
            #[cfg(target_os = "macos")]
            KeyBinding::new("cmd-c", Copy, Some("TextArea")),
            #[cfg(not(target_os = "macos"))]
            KeyBinding::new("ctrl-c", Copy, Some("TextArea")),
            #[cfg(target_os = "macos")]
            KeyBinding::new("cmd-x", Cut, Some("TextArea")),
            #[cfg(not(target_os = "macos"))]
            KeyBinding::new("ctrl-x", Cut, Some("TextArea")),
            KeyBinding::new("home", Home, Some("TextArea")),
            KeyBinding::new("end", End, Some("TextArea")),
            KeyBinding::new("enter", InsertNewline, Some("TextArea")),
        ]);

        if launched_from_autostart {
            tracing::info!("Launched from autostart; staying hidden in the background");
            ipc::set_window_visible(false);
        }
        if initialize_runtime_now && desktop_active {
            app::initialize_runtime();
        }
        if open_window_now {
            open_main_window(cx, &icon);
        }

        // App-level loop: it must outlive the window, since closing to the
        // tray drops everything spawned from the window view.
        let icon_for_task = icon.clone();
        cx.spawn(async move |cx| {
            let mut last_tray_visible = ipc::window_is_visible();
            let mut last_tray_devices = app::devices_hash(&app::snapshot_devices());
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;

                // Tray events arrive on a global channel, so drain them here.
                crate::tray::poll_events();

                if ipc::take_quit_request() {
                    cx.update(|cx| cx.quit());
                    return;
                }

                let wakeup = ipc::take_wakeup_request();
                let hide = ipc::take_hide_request();
                let windows = cx.update(|cx| cx.windows());

                if wakeup {
                    cx.update(|cx| reveal_main_window(cx, &icon_for_task));
                } else if hide {
                    for handle in &windows {
                        let _ = cx.update_window(*handle, |_, window, _| {
                            window.minimize_window();
                        });
                    }
                    ipc::set_window_visible(false);
                } else if windows.is_empty() {
                    ipc::set_window_visible(false);
                }

                let visible = ipc::window_is_visible();
                let devices = app::devices_hash(&app::snapshot_devices());
                if visible != last_tray_visible || devices != last_tray_devices {
                    last_tray_visible = visible;
                    last_tray_devices = devices;
                    crate::tray::refresh_global();
                }
            }
        })
        .detach();

        if open_window_now {
            cx.activate(true);
        }
    });
}

/// Build the desktop application and wire up the Dock reopen handler on macOS.
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
fn build_application(
    icon: &Option<Arc<image::RgbaImage>>,
    launched_from_autostart: bool,
) -> gpui::Application {
    let app = application()
        .with_assets(assets::Assets)
        .with_quit_mode(QuitMode::Explicit);

    // On macOS an accessory policy must be set before the app finishes
    // launching, otherwise the Dock icon appears briefly at login.
    #[cfg(target_os = "macos")]
    let app = if launched_from_autostart {
        app.with_windowing(gpui::WindowingRequest::Headless)
    } else {
        app
    };

    #[cfg(target_os = "macos")]
    {
        let icon_for_reopen = icon.clone();
        app.on_reopen(move |cx| {
            tracing::info!("Dock reopen requested");
            reveal_main_window(cx, &icon_for_reopen);
        });
    }

    app
}

/// Bring the main window to the front, recreating it if the close-to-tray path
/// removed it.
fn reveal_main_window(cx: &mut gpui::App, icon: &Option<Arc<image::RgbaImage>>) {
    #[cfg(target_os = "macos")]
    cx.set_activation_policy(gpui::ActivationPolicy::Regular);

    let windows = cx.windows();
    if windows.is_empty() {
        open_main_window(cx, icon);
        return;
    }

    cx.activate(true);
    for handle in &windows {
        let _ = cx.update_window(*handle, |_, window, _| {
            window.activate_window();
        });
    }
    ipc::set_window_visible(true);
}

fn open_main_window(cx: &mut gpui::App, icon: &Option<Arc<image::RgbaImage>>) {
    tracing::info!("Opening main window");
    ipc::set_window_visible(true);
    let bounds = Bounds::centered(None, size(px(1100.0), px(700.0)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(900.0), px(600.0))),
        window_decorations: Some(WindowDecorations::Client),
        window_background: background_appearance(),
        titlebar: Some(TitlebarOptions {
            title: Some("Connected".into()),
            appears_transparent: cfg!(any(target_os = "windows", target_os = "macos")),
            traffic_light_position: None,
        }),
        #[cfg(target_os = "linux")]
        app_id: Some(utils::app_id().to_string()),
        show: true,
        icon: icon.clone(),
        ..Default::default()
    };

    let open = cx.open_window(options, |window, cx| cx.new(|cx| app::App::new(window, cx)));

    // Showing a window doesn't always focus it; `App::activate` is a no-op on
    // Windows, so ask the window itself to come forward too.
    cx.spawn(async move |cx| match open.await {
        Ok(handle) => {
            cx.update(|cx| cx.activate(true));
            let _ = cx.update_window(gpui::AnyWindowHandle::from(handle), |_, window, _| {
                window.activate_window();
            });
        }
        Err(error) => tracing::error!("failed to open main window: {error:?}"),
    })
    .detach();
}

fn background_appearance() -> WindowBackgroundAppearance {
    WindowBackgroundAppearance::Blurred
}

fn app_icon() -> Option<Arc<image::RgbaImage>> {
    let bytes = include_bytes!("../assets/logo.png");
    image::load_from_memory(bytes)
        .ok()
        .map(|image| Arc::new(image.to_rgba8()))
}
