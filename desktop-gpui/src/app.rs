//! Root application view: window shell, navigation state and view routing.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::Duration;

use gpui::{
    Context, Decorations, Div, Entity, Focusable, IntoElement, MouseButton, ResizeEdge,
    Subscription, Task, Window, WindowBackgroundAppearance, div, prelude::*, px,
};

use crate::components::icon::IconName;
use crate::components::input::{TextInput, TextInputEvent};
use crate::controller::AppAction;
use crate::ipc;
use crate::state::{self, DeviceInfo, LockOrRecover, PairingRequest};
use crate::theme::{self, Theme, ThemeMode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    Devices,
    Clipboard,
    Transfers,
    Files,
    Media,
    Phone,
    Settings,
}

impl View {
    pub fn label(self) -> &'static str {
        match self {
            View::Devices => "Devices",
            View::Clipboard => "Clipboard",
            View::Transfers => "Transfers",
            View::Files => "Files",
            View::Media => "Media",
            View::Phone => "Phone",
            View::Settings => "Settings",
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            View::Devices => IconName::NavDevices,
            View::Clipboard => IconName::NavClipboard,
            View::Transfers => IconName::NavTransfers,
            View::Files => IconName::NavFiles,
            View::Media => IconName::NavMedia,
            View::Phone => IconName::NavPhone,
            View::Settings => IconName::NavSettings,
        }
    }

    pub fn is_device_tab(self) -> bool {
        !matches!(self, View::Devices | View::Settings)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dialog {
    None,
    RenameDevice,
    SendFiles { device_id: String },
    SendClipboard { device_id: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileSort {
    Name,
    Size,
    Date,
}

impl FileSort {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Size => "Size",
            Self::Date => "Date",
        }
    }

    pub(crate) fn next(self) -> Self {
        match self {
            Self::Name => Self::Size,
            Self::Size => Self::Date,
            Self::Date => Self::Name,
        }
    }
}

/// Inputs that determine the visible file list. The rendered list is cached so
/// unrelated repaints (hover, thumbnails arriving) do not re-filter and re-sort
/// every entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileEntriesKey {
    pub(crate) device: String,
    pub(crate) path: String,
    pub(crate) query: String,
    pub(crate) show_hidden: bool,
    pub(crate) sort: FileSort,
    pub(crate) ascending: bool,
    pub(crate) files_update: std::time::Instant,
    pub(crate) files_present: bool,
    pub(crate) search_update: std::time::Instant,
    pub(crate) search_request_id: u64,
    pub(crate) search_present: bool,
    pub(crate) ui_request_id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhoneTab {
    Messages,
    Contacts,
    Calls,
}

pub struct App {
    pub(crate) view: View,
    pub(crate) device_tab: View,
    pub(crate) selected_device: Option<String>,
    pub(crate) hovered_device: Option<String>,
    pub(crate) devices: Vec<DeviceInfo>,
    pub(crate) pairing_requests: Vec<PairingRequest>,
    pub(crate) pairing_mode: bool,
    pub(crate) discovery_active: bool,
    pub(crate) theme_mode: ThemeMode,
    pub(crate) dialog: Dialog,
    pub(crate) phone_tab: PhoneTab,
    pub(crate) selected_conversation: Option<String>,
    pub(crate) rename_input: Entity<TextInput>,
    pub(crate) clipboard_input: Entity<TextInput>,
    pub(crate) clipboard_area_input: Entity<TextInput>,
    pub(crate) sms_input: Entity<TextInput>,
    pub(crate) file_search_input: Entity<TextInput>,
    pub(crate) send_dialog_paths: Vec<String>,
    pub(crate) send_dialog_folder: bool,
    pub(crate) preview_zoom: f32,
    pub(crate) preview_image: Option<(std::time::Instant, std::sync::Arc<gpui::Image>)>,
    pub(crate) show_hidden_files: bool,
    pub(crate) thumbnail_cache: std::collections::HashMap<String, std::sync::Arc<gpui::Image>>,
    pub(crate) thumbnail_requested: std::collections::HashMap<String, std::time::Instant>,
    pub(crate) thumbnail_failed: std::collections::HashSet<String>,
    pub(crate) thumbnail_path: String,
    pub(crate) files_scroll: gpui::UniformListScrollHandle,
    pub(crate) files_scroll_bar: gpui::ScrollHandle,
    pub(crate) files_scroll_hovered: bool,
    pub(crate) file_entries: std::sync::Arc<Vec<connected_core::filesystem::FsEntry>>,
    pub(crate) file_entries_key: Option<FileEntriesKey>,
    pub(crate) file_sort: FileSort,
    pub(crate) file_sort_asc: bool,
    pub(crate) file_selected: std::collections::HashSet<String>,
    pub(crate) file_search_request_id: u64,
    pub(crate) file_last_query: String,
    pub(crate) file_last_search_hidden: bool,
    last_devices_hash: u64,
    last_pairings_hash: u64,
    _poll_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    _tasks: Vec<Task<()>>,
}

impl App {
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let theme_mode: ThemeMode = state::get_theme_mode_setting().into();
        theme::set(cx, theme::resolve_ui(theme_mode, window, blur_active()));

        let devices = snapshot_devices();
        let last_devices_hash = devices_hash(&devices);

        // Developer smoke-test hook: open a local file in the preview modal.
        if let Ok(path) = std::env::var("CONNECTED_GPUI_PREVIEW")
            && let Ok(data) = std::fs::read(&path)
        {
            let filename = std::path::Path::new(&path)
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| "preview".to_string());
            let mime_type = mime_guess::from_path(&path)
                .first_or_octet_stream()
                .to_string();
            *state::get_preview_data().lock_or_recover() = Some(state::PreviewData {
                filename,
                remote_path: path,
                mime_type,
                data: std::sync::Arc::new(data),
            });
            *state::get_preview_update().lock_or_recover() = std::time::Instant::now();
        }

        // Developer smoke-test hook: render a specific screen on launch.
        let start_view = match std::env::var("CONNECTED_GPUI_VIEW").as_deref() {
            Ok("transfers") => View::Transfers,
            Ok("clipboard") => View::Clipboard,
            Ok("files") => View::Files,
            Ok("media") => View::Media,
            Ok("phone") => View::Phone,
            Ok("settings") => View::Settings,
            _ => View::Devices,
        };
        let start_device = if start_view.is_device_tab() {
            devices
                .iter()
                .find(|device| !device.ip.is_empty() && device.ip != "0.0.0.0")
                .map(|device| device.id.clone())
        } else {
            None
        };
        let pairing_requests = state::get_pairing_requests().lock_or_recover().clone();
        let last_pairings_hash = pairings_hash(&pairing_requests);
        let pairing_mode = *state::get_pairing_mode_state().lock_or_recover();
        let discovery_active = state::is_discovery_active();

        state::send_action(AppAction::Init);
        if state::get_media_enabled_setting() {
            state::send_action(AppAction::ToggleMediaControl {
                enabled: true,
                notify: false,
            });
        }

        let rename_input = cx.new(|cx| TextInput::new("Device name", cx));
        let clipboard_input = cx.new(|cx| TextInput::new("Text to send", cx));
        let clipboard_area_input = cx.new(|cx| {
            TextInput::new("Enter text to send...", cx)
                .with_fill_height()
                .with_surface(crate::components::input::InputSurface::Tertiary)
        });
        let sms_input = cx.new(|cx| TextInput::new("Message", cx));
        let file_search_input = cx.new(|cx| TextInput::new("Search files", cx));

        ipc::set_window_alive(true);
        crate::tray::spawn();

        #[cfg(target_os = "linux")]
        {
            let (mpris_tx, mpris_rx) = std::sync::mpsc::channel();
            if crate::mpris_server::init_mpris(mpris_tx) {
                std::thread::Builder::new()
                    .name("mpris-bridge".into())
                    .spawn(move || {
                        while let Ok(command) = mpris_rx.recv() {
                            state::send_action(AppAction::ControlRemoteMedia(command));
                        }
                    })
                    .ok();
            }
        }

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe(&rename_input, |this, _, event, cx| {
            if matches!(event, TextInputEvent::Submit(_)) {
                this.commit_rename(cx);
            }
        }));
        subscriptions.push(cx.subscribe(&sms_input, |this, _, event, cx| {
            if matches!(event, TextInputEvent::Submit(_)) {
                this.send_sms_from_input(cx);
            }
        }));

        let files_scroll = gpui::UniformListScrollHandle::new();
        let files_scroll_bar = files_scroll.0.borrow().base_handle.clone();

        let mut app = Self {
            view: if start_device.is_some() {
                start_view
            } else {
                View::Devices
            },
            device_tab: start_view,
            selected_device: start_device,
            hovered_device: None,
            devices,
            pairing_requests,
            pairing_mode,
            discovery_active,
            theme_mode,
            dialog: Dialog::None,
            phone_tab: PhoneTab::Messages,
            selected_conversation: None,
            rename_input,
            clipboard_input,
            clipboard_area_input,
            sms_input,
            file_search_input,
            send_dialog_paths: Vec::new(),
            send_dialog_folder: false,
            preview_zoom: 1.0,
            preview_image: None,
            show_hidden_files: false,
            thumbnail_cache: std::collections::HashMap::new(),
            thumbnail_requested: std::collections::HashMap::new(),
            thumbnail_failed: std::collections::HashSet::new(),
            thumbnail_path: String::new(),
            files_scroll,
            files_scroll_bar,
            files_scroll_hovered: false,
            file_entries: std::sync::Arc::new(Vec::new()),
            file_entries_key: None,
            file_sort: FileSort::Name,
            file_sort_asc: true,
            file_selected: std::collections::HashSet::new(),
            file_search_request_id: 0,
            file_last_query: String::new(),
            file_last_search_hidden: false,
            last_devices_hash,
            last_pairings_hash,
            _poll_task: None,
            _subscriptions: subscriptions,
            _tasks: Vec::new(),
        };

        cx.observe_window_appearance(window, |this, window, cx| {
            if this.theme_mode == ThemeMode::System {
                this.refresh_theme(window, cx);
            }
        })
        .detach();

        window.set_background_appearance(window_background(theme::get(cx).dark, blur_active()));

        window.on_window_should_close(cx, |window, _| crate::tray::close_window(window));

        // Developer smoke-test hook: exercise close-to-tray on launch (once).
        static AUTO_CLOSE_DONE: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(false);
        if std::env::var("CONNECTED_GPUI_AUTOCLOSE").is_ok()
            && !AUTO_CLOSE_DONE.swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            let task = cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                this.update_in(cx, |_this, window, _cx| {
                    crate::tray::close_window(window);
                })
                .ok();
            });
            app._tasks.push(task);
        }

        app._poll_task = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                if this
                    .update_in(cx, |this, window, cx| this.poll_state(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        }));

        app
    }

    fn poll_state(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if ipc::take_quit_request() {
            cx.quit();
            return;
        }

        crate::tray::poll_events();
        if ipc::take_quit_request() {
            cx.quit();
            return;
        }

        let wakeup = ipc::take_wakeup_request();
        let hide = ipc::take_hide_request();
        if wakeup {
            ipc::set_window_visible(true);
            window.activate_window();
        } else if hide {
            ipc::set_window_visible(false);
            window.minimize_window();
        }

        let devices = snapshot_devices();
        let devices_hash = devices_hash(&devices);
        if devices_hash != self.last_devices_hash {
            self.last_devices_hash = devices_hash;
            self.devices = devices;
            if let Some(selected) = &self.selected_device
                && !self.devices.iter().any(|device| &device.id == selected)
            {
                self.selected_device = None;
                if self.view.is_device_tab() {
                    self.view = View::Devices;
                }
            }
            self.refresh_tray();
            cx.notify();
        }

        let requests = state::get_pairing_requests().lock_or_recover().clone();
        let pairings_hash = pairings_hash(&requests);
        if pairings_hash != self.last_pairings_hash {
            self.last_pairings_hash = pairings_hash;
            self.pairing_requests = requests;
            cx.notify();
        }

        let pairing_mode = *state::get_pairing_mode_state().lock_or_recover();
        if pairing_mode != self.pairing_mode {
            self.pairing_mode = pairing_mode;
            cx.notify();
        }

        let discovery_active = state::is_discovery_active();
        if discovery_active != self.discovery_active {
            self.discovery_active = discovery_active;
        }

        // Transfer progress, media state, SMS data and file listings are all
        // global and change independently; a light 300 ms tick keeps them live.
        cx.notify();
    }

    pub(crate) fn selected_device_info(&self) -> Option<&DeviceInfo> {
        self.selected_device
            .as_ref()
            .and_then(|id| self.devices.iter().find(|device| &device.id == id))
    }

    pub(crate) fn set_view(&mut self, view: View, cx: &mut Context<'_, Self>) {
        if view == View::Devices {
            self.selected_device = None;
        }
        if self.view != view {
            self.view = view;
            if view.is_device_tab() {
                self.device_tab = view;
            }
            if view == View::Files {
                self.refresh_remote_files(cx);
            }
            if view == View::Phone {
                self.auto_sync_phone(cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn select_device(&mut self, id: String, cx: &mut Context<'_, Self>) {
        self.hovered_device = None;
        if self.selected_device.as_deref() != Some(id.as_str()) {
            *state::get_current_remote_path().lock_or_recover() = "/".to_string();
        }
        self.selected_device = Some(id);
        self.device_tab = View::Clipboard;
        self.view = View::Clipboard;
        self.phone_tab = if self
            .selected_device_info()
            .is_some_and(|device| device.device_type == connected_core::DeviceType::IOS)
        {
            PhoneTab::Contacts
        } else {
            PhoneTab::Messages
        };
        self.selected_conversation = None;
        if self.view == View::Files {
            self.refresh_remote_files(cx);
        }
        cx.notify();
    }

    pub(crate) fn selected_endpoint(&self) -> Option<(String, u16)> {
        self.selected_device_info()
            .filter(|device| device.is_trusted && !device.ip.is_empty() && device.ip != "0.0.0.0")
            .map(|device| (device.ip.clone(), device.port))
    }

    pub(crate) fn open_rename_dialog(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let name = state::get_device_name_setting().unwrap_or_else(crate::utils::get_hostname);
        self.rename_input
            .update(cx, |input, cx| input.set_content(name, window, cx));
        self.rename_input
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
        self.dialog = Dialog::RenameDevice;
        cx.notify();
    }

    pub(crate) fn commit_rename(&mut self, cx: &mut Context<'_, Self>) {
        let name = self.rename_input.read(cx).content().trim().to_string();
        self.dialog = Dialog::None;
        if !name.is_empty() {
            state::set_device_name_setting(name.clone());
            state::send_action(AppAction::RenameDevice { new_name: name });
        }
        cx.notify();
    }

    pub(crate) fn open_preview(
        &mut self,
        ip: String,
        port: u16,
        remote_path: String,
        filename: String,
        cx: &mut Context<'_, Self>,
    ) {
        self.preview_zoom = 1.0;
        self.preview_image = None;
        state::send_action(AppAction::PreviewFile {
            ip,
            port,
            remote_path,
            filename,
        });
        cx.notify();
    }

    pub(crate) fn close_preview(&mut self, cx: &mut Context<'_, Self>) {
        state::send_action(AppAction::ClosePreview);
        *state::get_preview_data().lock_or_recover() = None;
        self.preview_zoom = 1.0;
        self.preview_image = None;
        cx.notify();
    }

    pub(crate) fn open_send_files_dialog(
        &mut self,
        device_id: String,
        folder: bool,
        cx: &mut Context<'_, Self>,
    ) {
        self.send_dialog_paths.clear();
        self.send_dialog_folder = folder;
        self.dialog = Dialog::SendFiles { device_id };
        cx.notify();
    }

    pub(crate) fn browse_send_files(&mut self, folder: bool, cx: &mut Context<'_, Self>) {
        self.send_dialog_folder = folder;
        let task = cx.spawn(async move |this, cx| {
            let paths: Vec<String> = if folder {
                rfd::AsyncFileDialog::new()
                    .pick_folder()
                    .await
                    .map(|handle| vec![handle.path().display().to_string()])
                    .unwrap_or_default()
            } else {
                rfd::AsyncFileDialog::new()
                    .pick_files()
                    .await
                    .map(|handles| {
                        handles
                            .iter()
                            .map(|handle| handle.path().display().to_string())
                            .collect()
                    })
                    .unwrap_or_default()
            };

            if paths.is_empty() {
                return;
            }

            this.update(cx, |this, cx| {
                this.send_dialog_paths = paths;
                cx.notify();
            })
            .ok();
        });
        self._tasks.push(task);
    }

    pub(crate) fn confirm_send_files(&mut self, device_id: String, cx: &mut Context<'_, Self>) {
        let paths: Vec<String> = std::mem::take(&mut self.send_dialog_paths);
        if paths.is_empty() {
            return;
        }
        self.dialog = Dialog::None;
        self.send_paths(&device_id, paths, cx);
        cx.notify();
    }

    pub(crate) fn open_send_clipboard_dialog(
        &mut self,
        device_id: String,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let current = crate::utils::get_system_clipboard();
        self.clipboard_input
            .update(cx, |input, cx| input.set_content(current, window, cx));
        self.clipboard_input
            .read(cx)
            .focus_handle(cx)
            .focus(window, cx);
        self.dialog = Dialog::SendClipboard { device_id };
        cx.notify();
    }

    pub(crate) fn close_dialog(&mut self, cx: &mut Context<'_, Self>) {
        self.dialog = Dialog::None;
        self.send_dialog_paths.clear();
        cx.notify();
    }

    pub(crate) fn send_paths(
        &mut self,
        device_id: &str,
        paths: Vec<String>,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(device) = self.devices.iter().find(|device| device.id == device_id) else {
            return;
        };
        if device.ip.is_empty() || device.ip == "0.0.0.0" {
            return;
        }
        state::send_action(AppAction::SendFile {
            ip: device.ip.clone(),
            port: device.port,
            paths,
        });
        self.set_view(View::Transfers, cx);
    }

    pub(crate) fn send_clipboard_text(
        &mut self,
        device_id: &str,
        text: String,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(device) = self.devices.iter().find(|device| device.id == device_id) else {
            return;
        };
        if device.ip.is_empty() || device.ip == "0.0.0.0" {
            return;
        }
        state::send_action(AppAction::SendClipboard {
            ip: device.ip.clone(),
            port: device.port,
            text,
        });
        cx.notify();
    }

    pub(crate) fn pick_download_directory(&mut self, cx: &mut Context<'_, Self>) {
        let task = cx.spawn(async move |this, cx| {
            if let Some(handle) = rfd::AsyncFileDialog::new().pick_folder().await {
                let path = handle.path().display().to_string();
                this.update(cx, |_this, cx| {
                    state::send_action(AppAction::SetDownloadDirectory { path });
                    cx.notify();
                })
                .ok();
            }
        });
        self._tasks.push(task);
    }

    pub(crate) fn pick_shared_folder(&mut self, cx: &mut Context<'_, Self>) {
        let task = cx.spawn(async move |this, cx| {
            if let Some(handle) = rfd::AsyncFileDialog::new().pick_folder().await {
                let path = handle.path().display().to_string();
                this.update(cx, |_this, cx| {
                    state::send_action(AppAction::SetSharedFolder { path });
                    cx.notify();
                })
                .ok();
            }
        });
        self._tasks.push(task);
    }

    pub(crate) fn send_sms_from_input(&mut self, cx: &mut Context<'_, Self>) {
        let Some((ip, port)) = self.selected_endpoint() else {
            return;
        };
        let Some(conversation) = self.selected_conversation.clone() else {
            return;
        };
        let Some(address) = state::get_phone_conversations()
            .lock_or_recover()
            .iter()
            .find(|conversation_info| conversation_info.id == conversation)
            .and_then(|conversation_info| conversation_info.addresses.first().cloned())
        else {
            return;
        };
        let body = self.sms_input.read(cx).content().trim().to_string();
        if body.is_empty() {
            return;
        }
        state::send_action(AppAction::SendSms {
            ip,
            port,
            to: address,
            body,
        });
        cx.notify();
    }

    pub(crate) fn select_conversation(&mut self, id: String, cx: &mut Context<'_, Self>) {
        self.selected_conversation = Some(id.clone());
        if let Some((ip, port)) = self.selected_endpoint() {
            state::send_action(AppAction::RequestMessages {
                ip,
                port,
                thread_id: id,
                limit: 100,
            });
        }
        cx.notify();
    }

    pub(crate) fn auto_sync_phone(&mut self, cx: &mut Context<'_, Self>) {
        let Some((ip, port)) = self.selected_endpoint() else {
            return;
        };
        match self.phone_tab {
            PhoneTab::Messages => {
                if state::get_auto_sync_messages()
                    && state::get_phone_conversations()
                        .lock_or_recover()
                        .is_empty()
                {
                    state::send_action(AppAction::RequestConversationsSync { ip, port });
                }
            }
            PhoneTab::Calls => {
                if state::get_auto_sync_calls()
                    && state::get_phone_call_log().lock_or_recover().is_empty()
                {
                    state::send_action(AppAction::RequestCallLog {
                        ip,
                        port,
                        limit: 200,
                    });
                }
            }
            PhoneTab::Contacts => {
                if state::get_auto_sync_contacts()
                    && state::get_phone_contacts().lock_or_recover().is_empty()
                {
                    state::send_action(AppAction::RequestContactsSync { ip, port });
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn refresh_devices(&mut self, cx: &mut Context<'_, Self>) {
        state::send_action(AppAction::RefreshDevices);
        state::send_action(AppAction::RefreshDiscovery);
        cx.notify();
    }

    pub(crate) fn toggle_pairing_mode(&mut self, cx: &mut Context<'_, Self>) {
        let next = !self.pairing_mode;
        self.pairing_mode = next;
        state::send_action(AppAction::SetPairingMode(next));
        cx.notify();
    }

    pub(crate) fn pair_device(&mut self, id: &str, cx: &mut Context<'_, Self>) {
        let Some(device) = self.devices.iter().find(|device| device.id == id) else {
            return;
        };
        state::send_action(AppAction::PairWithDevice {
            ip: device.ip.clone(),
            port: device.port,
        });
        cx.notify();
    }

    pub(crate) fn accept_pairing(&mut self, request: &PairingRequest, cx: &mut Context<'_, Self>) {
        state::send_action(AppAction::TrustDevice {
            fingerprint: request.fingerprint.clone(),
            name: request.device_name.clone(),
            device_id: request.device_id.clone(),
        });
        state::get_pairing_requests()
            .lock_or_recover()
            .retain(|pending| pending.fingerprint != request.fingerprint);
        self.pairing_requests
            .retain(|pending| pending.fingerprint != request.fingerprint);
        cx.notify();
    }

    pub(crate) fn reject_pairing(&mut self, request: &PairingRequest, cx: &mut Context<'_, Self>) {
        state::send_action(AppAction::RejectDevice {
            fingerprint: request.fingerprint.clone(),
        });
        state::get_pairing_requests()
            .lock_or_recover()
            .retain(|pending| pending.fingerprint != request.fingerprint);
        self.pairing_requests
            .retain(|pending| pending.fingerprint != request.fingerprint);
        cx.notify();
    }

    pub(crate) fn refresh_tray(&self) {
        crate::tray::refresh_global();
    }

    pub(crate) fn set_theme_mode(
        &mut self,
        mode: ThemeMode,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.theme_mode = mode;
        state::set_theme_mode_setting(mode.into());
        self.refresh_theme(window, cx);
    }

    pub(crate) fn refresh_theme(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let blur = blur_active();
        let theme = theme::resolve_ui(self.theme_mode, window, blur);
        window.set_background_appearance(window_background(theme.dark, blur));
        theme::set(cx, theme);
        cx.notify();
    }

    fn render_frame(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Div {
        let titlebar = self.render_titlebar(theme, window).into_any_element();
        let body = match self.view {
            View::Devices => self.render_devices(theme, window, cx).into_any_element(),
            View::Transfers => self.render_transfers(theme, cx).into_any_element(),
            View::Clipboard => self.render_clipboard(theme, cx).into_any_element(),
            View::Media => self.render_media(theme, cx).into_any_element(),
            View::Files => self.render_files(theme, cx).into_any_element(),
            View::Phone => self.render_phone(theme, cx).into_any_element(),
            View::Settings => self.render_settings(theme, window, cx).into_any_element(),
        };
        let sidebar = self.render_sidebar(theme, cx).into_any_element();
        let content = if self.view.is_device_tab() && self.selected_device_info().is_some() {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(self.render_transfer_bar(theme, cx))
                .child(self.render_device_header(theme, cx).into_any_element())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .min_h_0()
                        .child(body),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(self.render_transfer_bar(theme, cx))
                .child(body)
                .into_any_element()
        };

        let dialog = self.dialog.clone();
        let dialog_element = (dialog != Dialog::None).then(|| {
            self.render_dialog(&dialog, theme, window, cx)
                .into_any_element()
        });
        let preview_element = self.render_preview(theme, cx).into_any_element();
        let notification_element = self.render_notifications(theme).into_any_element();
        let pairing_element = (!self.pairing_requests.is_empty())
            .then(|| self.render_pairing_modal(theme, cx).into_any_element());
        let transfer_modal_element = self.render_transfer_requests_modal(theme, cx);

        let mut frame = div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.app_bg)
            .font_family(theme::ui_font())
            .text_color(theme.text_primary)
            .child(titlebar)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(sidebar)
                    .child(content),
            );

        if self.dialog == Dialog::None {
            frame = frame.child(preview_element).child(notification_element);
        }

        if let Some(pairing_element) = pairing_element {
            frame = frame.child(pairing_element);
        }
        frame = frame.child(transfer_modal_element);

        if let Some(dialog_element) = dialog_element {
            frame = frame.child(dialog_element);
        }

        #[cfg(target_os = "windows")]
        if crate::windows_firewall::prompt_pending() {
            frame = frame.child(self.render_firewall_prompt(theme, cx));
        }

        frame
    }
}

impl Render for App {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = theme::get(cx).clone();
        let decorations = window.window_decorations();
        let frame = self.render_frame(&theme, window, cx);

        match decorations {
            Decorations::Server => frame.into_any_element(),
            Decorations::Client { .. } => {
                let thickness = px(6.0);
                div()
                    .relative()
                    .size_full()
                    .child(frame)
                    .child(
                        resize_strip(ResizeEdge::Top, thickness)
                            .top(px(0.0))
                            .left(px(0.0))
                            .w_full(),
                    )
                    .child(
                        resize_strip(ResizeEdge::Bottom, thickness)
                            .bottom(px(0.0))
                            .left(px(0.0))
                            .w_full(),
                    )
                    .child(
                        resize_strip(ResizeEdge::Left, thickness)
                            .left(px(0.0))
                            .top(px(0.0))
                            .h_full(),
                    )
                    .child(
                        resize_strip(ResizeEdge::Right, thickness)
                            .right(px(0.0))
                            .top(px(0.0))
                            .h_full(),
                    )
                    .child(
                        resize_strip(ResizeEdge::TopLeft, thickness)
                            .top(px(0.0))
                            .left(px(0.0)),
                    )
                    .child(
                        resize_strip(ResizeEdge::TopRight, thickness)
                            .top(px(0.0))
                            .right(px(0.0)),
                    )
                    .child(
                        resize_strip(ResizeEdge::BottomLeft, thickness)
                            .bottom(px(0.0))
                            .left(px(0.0)),
                    )
                    .child(
                        resize_strip(ResizeEdge::BottomRight, thickness)
                            .bottom(px(0.0))
                            .right(px(0.0)),
                    )
                    .into_any_element()
            }
        }
    }
}

fn snapshot_devices() -> Vec<DeviceInfo> {
    let pending = state::get_pending_pairings().lock_or_recover().clone();
    let mut devices: Vec<DeviceInfo> = state::get_devices_store()
        .lock_or_recover()
        .values()
        .cloned()
        .collect();

    for device in &mut devices {
        device.is_pending = pending.contains(&device.id);
    }

    devices.sort_by(|a, b| {
        let rank = |device: &DeviceInfo| {
            if device.is_trusted && !device.ip.is_empty() && device.ip != "0.0.0.0" {
                0
            } else if device.is_pending {
                1
            } else if device.is_trusted {
                3
            } else {
                2
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    devices
}

fn devices_hash(devices: &[DeviceInfo]) -> u64 {
    let mut hasher = DefaultHasher::new();
    devices.len().hash(&mut hasher);
    for device in devices {
        device.id.hash(&mut hasher);
        device.name.hash(&mut hasher);
        device.ip.hash(&mut hasher);
        device.port.hash(&mut hasher);
        device.device_type.hash(&mut hasher);
        device.is_trusted.hash(&mut hasher);
        device.is_pending.hash(&mut hasher);
    }
    hasher.finish()
}

fn pairings_hash(requests: &[PairingRequest]) -> u64 {
    let mut hasher = DefaultHasher::new();
    requests.len().hash(&mut hasher);
    for request in requests {
        request.fingerprint.hash(&mut hasher);
        request.device_name.hash(&mut hasher);
        request.device_id.hash(&mut hasher);
    }
    hasher.finish()
}

/// Glass is active whenever the user has blur enabled. Strength 0 is the most
/// opaque glass, not "off".
pub(crate) fn blur_active() -> bool {
    state::get_blur_enabled_setting()
}

pub(crate) fn window_background(_dark: bool, blur: bool) -> WindowBackgroundAppearance {
    if blur {
        WindowBackgroundAppearance::Blurred
    } else {
        WindowBackgroundAppearance::Opaque
    }
}

fn resize_strip(edge: ResizeEdge, thickness: gpui::Pixels) -> gpui::Stateful<Div> {
    let cursor = match edge {
        ResizeEdge::Top | ResizeEdge::Bottom => gpui::CursorStyle::ResizeUpDown,
        ResizeEdge::Left | ResizeEdge::Right => gpui::CursorStyle::ResizeLeftRight,
        ResizeEdge::TopLeft | ResizeEdge::BottomRight => gpui::CursorStyle::ResizeUpLeftDownRight,
        ResizeEdge::TopRight | ResizeEdge::BottomLeft => gpui::CursorStyle::ResizeUpRightDownLeft,
    };

    div()
        .id(gpui::ElementId::named_usize("resize-strip", edge as usize))
        .absolute()
        .w(thickness)
        .h(thickness)
        .cursor(cursor)
        .on_mouse_down(MouseButton::Left, move |_, window, _| {
            window.start_window_resize(edge);
        })
}
