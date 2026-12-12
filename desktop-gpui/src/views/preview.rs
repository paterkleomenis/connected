use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    AnyElement, Context, FontWeight, Image, ImageFormat, ImageSource, IntoElement, MouseButton,
    ObjectFit, div, img, prelude::*, px,
};

use crate::app::App;
use crate::components::controls::{ButtonVariant, button, format_bytes};
use crate::components::icon::{IconName, icon};
use crate::state::{self, LockOrRecover, PreviewData};
use crate::theme::{self, Theme};
use connected_core::filesystem::FsEntry;

impl App {
    pub(crate) fn render_preview(
        &mut self,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let preview = state::get_preview_data().lock_or_recover().clone();
        let Some(preview) = preview else {
            return div().into_any_element();
        };

        let is_image = preview.mime_type.starts_with("image/");
        let is_text = preview.mime_type.starts_with("text/")
            || preview.mime_type.contains("json")
            || preview.mime_type.contains("xml");
        let is_audio = preview.mime_type.starts_with("audio/");
        let is_video = preview.mime_type.starts_with("video/");

        let images = image_entries();
        let index = images
            .iter()
            .position(|entry| entry.path == preview.remote_path);
        let prev = index
            .and_then(|index| index.checked_sub(1))
            .map(|index| images[index].clone());
        let next = index.and_then(|index| images.get(index + 1)).cloned();

        let content: AnyElement = if is_image {
            self.image_content(theme, &preview)
        } else if is_text {
            let text = String::from_utf8_lossy(&preview.data).to_string();
            div()
                .id("preview-text")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_scroll()
                .p(px(20.0))
                .rounded(px(theme.radius_lg))
                .bg(theme.bg_tertiary)
                .border_1()
                .border_color(theme.border)
                .font_family(theme::mono_font())
                .text_size(px(theme.text_sm))
                .line_height(px(20.0))
                .text_color(theme.text_primary)
                .child(text)
                .into_any_element()
        } else if is_audio || is_video {
            let (icon_name, label) = if is_audio {
                (IconName::Music, "Audio file")
            } else {
                (IconName::Play, "Video file")
            };
            media_placeholder(theme, icon_name, label, &preview)
        } else {
            unsupported(theme, &preview)
        };

        let save_target = preview.clone();
        let open_target = preview.clone();

        let zoom_controls: Option<AnyElement> = is_image.then(|| {
            let zoom = self.preview_zoom;
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    small_button(theme, "preview-zoom-out", "−").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.preview_zoom = (this.preview_zoom / 1.25).clamp(0.25, 4.0);
                            cx.notify();
                        },
                    )),
                )
                .child(
                    div()
                        .w(px(46.0))
                        .text_size(px(theme.text_xs))
                        .text_color(theme.text_secondary)
                        .text_align(gpui::TextAlign::Center)
                        .child(format!("{}%", (zoom * 100.0).round() as u32)),
                )
                .child(
                    small_button(theme, "preview-zoom-in", "+").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.preview_zoom = (this.preview_zoom * 1.25).clamp(0.25, 4.0);
                            cx.notify();
                        },
                    )),
                )
                .child(
                    small_button(theme, "preview-zoom-fit", "Fit").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.preview_zoom = 1.0;
                            cx.notify();
                        },
                    )),
                )
                .into_any_element()
        });

        let nav = index.filter(|_| images.len() > 1).map(|index| {
            let endpoint = self.selected_endpoint();
            let prev = prev.clone();
            let next = next.clone();
            let prev_endpoint = endpoint.clone();
            let next_endpoint = endpoint.clone();
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(px(theme.text_xs))
                .text_color(theme.text_tertiary)
                .child(format!("{} / {}", index + 1, images.len()))
                .children(prev.and_then(|entry| {
                    let (ip, port) = prev_endpoint?;
                    Some(
                        small_button(theme, "preview-prev", "‹").on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.open_preview(
                                    ip.clone(),
                                    port,
                                    entry.path.clone(),
                                    entry.name.clone(),
                                    cx,
                                );
                            },
                        )),
                    )
                }))
                .children(next.and_then(|entry| {
                    let (ip, port) = next_endpoint?;
                    Some(
                        small_button(theme, "preview-next", "›").on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.open_preview(
                                    ip.clone(),
                                    port,
                                    entry.path.clone(),
                                    entry.name.clone(),
                                    cx,
                                );
                            },
                        )),
                    )
                }))
                .into_any_element()
        });

        div()
            .id("preview-modal")
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::hsla(0.0, 0.0, 0.0, 0.72))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close_preview(cx);
                }),
            )
            .child(
                div()
                    .w(gpui::relative(0.92))
                    .max_w(px(1100.0))
                    .h(gpui::relative(0.9))
                    .flex()
                    .flex_col()
                    .rounded(px(theme.radius_2xl))
                    .bg(theme.bg_secondary)
                    .border_1()
                    .border_color(theme.border)
                    .overflow_hidden()
                    .shadow(vec![
                        gpui::BoxShadow::new(px(0.0), px(18.0), theme.shadow_strong)
                            .blur_radius(px(52.0)),
                    ])
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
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
                                    .size(px(38.0))
                                    .rounded(px(11.0))
                                    .bg(theme.bg_tertiary)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon(
                                        if is_image {
                                            IconName::Star
                                        } else if is_audio {
                                            IconName::Music
                                        } else if is_video {
                                            IconName::Play
                                        } else {
                                            IconName::File
                                        },
                                        18.0,
                                        theme.text_secondary,
                                    )),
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
                                            .text_size(px(theme.text_base))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.text_primary)
                                            .truncate()
                                            .child(preview.filename.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(theme.text_xs))
                                            .text_color(theme.text_tertiary)
                                            .child(format!(
                                                "{} · {}",
                                                preview.mime_type,
                                                format_bytes(preview.data.len() as u64)
                                            )),
                                    ),
                            )
                            .children(zoom_controls)
                            .children(nav)
                            .child(
                                button(theme, "preview-open", "Open", ButtonVariant::Secondary)
                                    .on_click(cx.listener(move |_this, _, _, cx| {
                                        open_externally(&open_target);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                button(theme, "preview-save", "Save", ButtonVariant::Primary)
                                    .on_click(cx.listener(move |_this, _, _, cx| {
                                        save_preview(&save_target);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("preview-close")
                                    .flex_none()
                                    .size(px(32.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .bg(theme.bg_tertiary)
                                    .cursor_pointer()
                                    .hover(|style| style.bg(theme.error))
                                    .child(icon(IconName::Close, 16.0, theme.text_secondary))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_preview(cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .p(px(16.0))
                            .bg(gpui::hsla(0.0, 0.0, 0.0, 0.28))
                            .child(content),
                    ),
            )
            .into_any_element()
    }

    fn image_content(&mut self, theme: &Theme, preview: &PreviewData) -> AnyElement {
        let update = *state::get_preview_update().lock_or_recover();
        let cached = self
            .preview_image
            .as_ref()
            .filter(|(timestamp, _)| *timestamp == update)
            .map(|(_, image)| image.clone());

        let image = cached.or_else(|| {
            let format = ImageFormat::from_mime_type(&preview.mime_type)?;
            let image = Arc::new(Image {
                format,
                bytes: preview.data.as_ref().clone(),
                id: hash_bytes(&preview.data),
            });
            self.preview_image = Some((update, image.clone()));
            Some(image)
        });

        let Some(image) = image else {
            return unsupported(theme, preview);
        };

        let zoom = self.preview_zoom;
        div()
            .id("preview-image-scroll")
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_scroll()
            .items_center()
            .justify_center()
            .child(
                img(ImageSource::Image(image))
                    .object_fit(ObjectFit::Contain)
                    .max_w(px(820.0 * zoom))
                    .max_h(px(620.0 * zoom))
                    .rounded(px(theme.radius_md)),
            )
            .into_any_element()
    }
}

fn image_entries() -> Vec<FsEntry> {
    let mut entries: Vec<FsEntry> = state::get_current_remote_files()
        .lock_or_recover()
        .clone()
        .unwrap_or_default()
        .into_iter()
        .filter(|entry| {
            mime_guess::from_path(&entry.name)
                .first_raw()
                .is_some_and(|mime| mime.starts_with("image/"))
        })
        .collect();
    entries.sort_by_key(|entry| entry.name.to_lowercase());
    entries
}

fn media_placeholder(
    theme: &Theme,
    icon_name: IconName,
    label: &'static str,
    preview: &PreviewData,
) -> AnyElement {
    div()
        .flex()
        .flex_1()
        .items_center()
        .justify_center()
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.0))
                .p(px(40.0))
                .rounded(px(theme.radius_xl))
                .bg(theme.bg_card)
                .border_1()
                .border_color(theme.border)
                .child(icon(icon_name, 44.0, theme.text_tertiary))
                .child(
                    div()
                        .text_size(px(theme.text_lg))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .child(label),
                )
                .child(
                    div()
                        .text_size(px(theme.text_sm))
                        .text_color(theme.text_secondary)
                        .child("Inline playback isn't available in the GPUI alpha yet."),
                )
                .child(
                    div()
                        .text_size(px(theme.text_xs))
                        .text_color(theme.text_tertiary)
                        .child(format!(
                            "{} · use Open to play it in your default app",
                            format_bytes(preview.data.len() as u64)
                        )),
                ),
        )
        .into_any_element()
}

fn unsupported(theme: &Theme, preview: &PreviewData) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .p(px(40.0))
        .child(icon(IconName::File, 44.0, theme.text_tertiary))
        .child(
            div()
                .text_size(px(theme.text_sm))
                .text_color(theme.text_secondary)
                .child(format!("No inline preview for {}", preview.mime_type)),
        )
        .child(
            div()
                .text_size(px(theme.text_xs))
                .text_color(theme.text_tertiary)
                .child(format!(
                    "{} · use Open to launch it in your default app",
                    format_bytes(preview.data.len() as u64)
                )),
        )
        .into_any_element()
}

fn small_button(theme: &Theme, id: &'static str, label: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .h(px(28.0))
        .px(px(10.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(theme.radius_sm))
        .bg(theme.bg_tertiary)
        .border_1()
        .border_color(theme.border)
        .text_size(px(theme.text_xs))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.text_secondary)
        .cursor_pointer()
        .hover(|style| style.bg(theme.bg_hover).text_color(theme.text_primary))
        .child(label)
}

fn save_preview(preview: &PreviewData) {
    let Some(path) = write_preview_copy(preview, download_dir()) else {
        state::add_notification("Save failed", "Could not write the previewed file", "");
        return;
    };
    state::add_notification(
        "Saved",
        &format!("{} saved to {}", preview.filename, path.display()),
        "",
    );
}

fn open_externally(preview: &PreviewData) {
    let dir = dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("connected-preview");
    let Some(path) = write_preview_copy(preview, dir) else {
        state::add_notification("Open failed", "Could not write the previewed file", "");
        return;
    };

    #[cfg(target_os = "linux")]
    let command = ("xdg-open", vec![path.clone()]);
    #[cfg(target_os = "macos")]
    let command = ("open", vec![path.clone()]);
    #[cfg(target_os = "windows")]
    let command = (
        "cmd",
        vec![
            "/C".to_string(),
            "start".to_string(),
            String::new(),
            path.display().to_string(),
        ],
    );

    if let Err(error) = std::process::Command::new(command.0)
        .args(command.1)
        .spawn()
    {
        state::add_notification("Open failed", &error.to_string(), "");
    }
}

fn download_dir() -> PathBuf {
    state::get_download_directory_setting()
        .map(PathBuf::from)
        .or_else(dirs::download_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn write_preview_copy(preview: &PreviewData, dir: PathBuf) -> Option<PathBuf> {
    std::fs::create_dir_all(&dir).ok()?;
    let filename = Path::new(&preview.filename)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "preview".to_string());
    let path = unique_path(&dir, &filename);
    std::fs::write(&path, preview.data.as_slice()).ok()?;
    Some(path)
}

fn unique_path(dir: &Path, filename: &str) -> PathBuf {
    let candidate = dir.join(filename);
    if !candidate.exists() {
        return candidate;
    }

    let path = Path::new(filename);
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| "preview".to_string());
    let extension = path
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();

    for index in 1..10_000 {
        let candidate = dir.join(format!("{stem} ({index}){extension}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(filename)
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}
