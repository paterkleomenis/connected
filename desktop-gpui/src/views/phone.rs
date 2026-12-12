use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use gpui::{
    AnyElement, Context, FontWeight, Image, ImageFormat, ImageSource, IntoElement, ObjectFit,
    Stateful, div, img, prelude::*, px,
};
use once_cell::sync::Lazy;

use crate::app::{App, PhoneTab};
use crate::components::icon::{IconName, icon};
use crate::controller::AppAction;
use crate::state::{self, LockOrRecover};
use crate::theme::Theme;
use connected_core::telephony::{
    CallLogEntry, CallType, Contact, Conversation, MmsAttachment, SmsMessage,
};

impl App {
    pub(crate) fn render_phone(
        &mut self,
        theme: &Theme,
        cx: &mut Context<'_, Self>,
    ) -> impl IntoElement {
        let device = self.selected_device_info().cloned();
        let has_device = device.is_some();
        let tab = self.phone_tab;

        let content: AnyElement = if !has_device {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .child(icon(IconName::NavPhone, 48.0, theme.text_tertiary))
                .child(
                    div()
                        .text_size(px(theme.text_lg))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .child("Select a phone"),
                )
                .child(
                    div()
                        .text_size(px(theme.text_sm))
                        .text_color(theme.text_tertiary)
                        .child("Pair a phone from the Devices tab."),
                )
                .into_any_element()
        } else {
            match tab {
                PhoneTab::Messages => self.render_messages(theme, cx).into_any_element(),
                PhoneTab::Contacts => render_contacts(theme, has_device, cx).into_any_element(),
                PhoneTab::Calls => render_calls(theme, has_device, cx).into_any_element(),
            }
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .gap(px(16.0))
            .p(px(20.0))
            .child(phone_tabs(theme, tab, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .p(px(20.0))
                    .rounded(px(theme.radius_xl))
                    .bg(theme.bg_card)
                    .border_1()
                    .border_color(theme.border)
                    .overflow_hidden()
                    .child(content),
            )
    }

    fn render_messages(&mut self, theme: &Theme, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let conversations = state::get_phone_conversations().lock_or_recover().clone();
        let selected = self.selected_conversation.clone();
        let endpoint = self.selected_endpoint();

        if let Some(thread) = selected {
            let conversation = conversations
                .iter()
                .find(|conversation| conversation.id == thread)
                .cloned();
            let name = conversation
                .as_ref()
                .map(conversation_display_name)
                .unwrap_or_else(|| "Conversation".to_string());
            let address = conversation
                .as_ref()
                .and_then(|conversation| conversation.addresses.first().cloned())
                .unwrap_or_default();
            let messages: Vec<SmsMessage> = state::get_phone_messages()
                .lock_or_recover()
                .get(&thread)
                .cloned()
                .unwrap_or_default();

            let mut bubbles: Vec<AnyElement> = messages
                .iter()
                .map(|message| message_bubble(theme, message).into_any_element())
                .collect();
            if bubbles.is_empty() {
                bubbles.push(
                    div()
                        .flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .text_size(px(theme.text_sm))
                                .text_color(theme.text_tertiary)
                                .child("No messages in this conversation."),
                        )
                        .into_any_element(),
                );
            }

            let target = endpoint.clone();
            let recipient = address.clone();

            return div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .pb(px(12.0))
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .id("thread-back")
                                .h(px(36.0))
                                .px(px(12.0))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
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
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.selected_conversation = None;
                                    this.sms_input
                                        .update(cx, |input, cx| input.set_content("", window, cx));
                                    cx.notify();
                                })),
                        )
                        .child(avatar(theme, &name, 44.0))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(px(theme.text_md))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.text_primary)
                                        .truncate()
                                        .child(name),
                                )
                                .child(
                                    div()
                                        .text_size(px(theme.text_xs))
                                        .text_color(theme.text_tertiary)
                                        .truncate()
                                        .child(address),
                                ),
                        ),
                )
                .child(
                    div()
                        .id("messages-scroll")
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .gap(px(8.0))
                        .p(px(12.0))
                        .rounded(px(theme.radius_md))
                        .bg(theme.bg_primary)
                        .overflow_y_scroll()
                        .children(bubbles),
                )
                .child(
                    div()
                        .flex()
                        .items_end()
                        .gap(px(8.0))
                        .child(div().flex_1().child(self.sms_input.clone()))
                        .child(
                            div()
                                .id("sms-send")
                                .h(px(40.0))
                                .px(px(18.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(10.0))
                                .bg(theme.accent)
                                .text_size(px(theme.text_sm))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.bg_primary)
                                .cursor_pointer()
                                .hover(|style| style.opacity(0.85))
                                .child("Send")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let Some((ip, port)) = target.clone() else {
                                        return;
                                    };
                                    let body = this.sms_input.read(cx).content().trim().to_string();
                                    if body.is_empty() || recipient.is_empty() {
                                        return;
                                    }
                                    state::send_action(AppAction::SendSms {
                                        ip,
                                        port,
                                        to: recipient.clone(),
                                        body,
                                    });
                                    this.sms_input
                                        .update(cx, |input, cx| input.set_content("", window, cx));
                                    cx.notify();
                                })),
                        ),
                );
        }

        let mut rows: Vec<AnyElement> = conversations
            .iter()
            .map(|conversation| conversation_row(theme, conversation, false, cx).into_any_element())
            .collect();
        if rows.is_empty() {
            rows.push(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.0))
                    .p(px(32.0))
                    .child(icon(IconName::Message, 48.0, theme.text_tertiary))
                    .child(
                        div()
                            .text_size(px(theme.text_sm))
                            .text_color(theme.text_tertiary)
                            .child("Messages will sync automatically"),
                    )
                    .when(endpoint.is_some(), |d| {
                        d.child(
                            div()
                                .id("messages-sync")
                                .h(px(32.0))
                                .px(px(14.0))
                                .flex()
                                .items_center()
                                .rounded(px(8.0))
                                .bg(theme.bg_tertiary)
                                .text_size(px(theme.text_sm))
                                .text_color(theme.text_primary)
                                .cursor_pointer()
                                .child("Sync now")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some((ip, port)) = this.selected_endpoint() {
                                        state::send_action(AppAction::RequestConversationsSync {
                                            ip,
                                            port,
                                        });
                                        cx.notify();
                                    }
                                })),
                        )
                    })
                    .into_any_element(),
            );
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pb(px(12.0))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .text_size(px(theme.text_md))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text_primary)
                            .child("Messages"),
                    )
                    .child(
                        sync_icon(theme, "messages-sync-top", IconName::Refresh).on_click(
                            cx.listener(|this, _, _, cx| {
                                if let Some((ip, port)) = this.selected_endpoint() {
                                    state::send_action(AppAction::RequestConversationsSync {
                                        ip,
                                        port,
                                    });
                                    cx.notify();
                                }
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .id("conversations-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap(px(8.0))
                    .overflow_y_scroll()
                    .children(rows),
            )
    }
}

fn phone_tabs(theme: &Theme, current: PhoneTab, cx: &mut Context<'_, App>) -> AnyElement {
    let tabs: Vec<AnyElement> = PhoneTab::ALL
        .into_iter()
        .map(|tab| {
            let active = current == tab;
            div()
                .id(format!("phone-tab-{:?}", tab))
                .flex_1()
                .h(px(44.0))
                .flex()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .rounded(px(8.0))
                .bg(if active {
                    theme.bg_card.into()
                } else {
                    gpui::transparent_black()
                })
                .when(active, |d| d.shadow_sm())
                .text_size(px(theme.text_sm))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if active {
                    theme.text_primary
                } else {
                    theme.text_secondary
                })
                .cursor_pointer()
                .when(!active, |d| d.hover(|style| style.bg(theme.accent_light)))
                .child(icon(tab_icon(tab), 16.0, theme.text_secondary))
                .child(tab.label())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.phone_tab = tab;
                    this.selected_conversation = None;
                    this.auto_sync_phone(cx);
                }))
                .into_any_element()
        })
        .collect();

    div()
        .flex()
        .gap(px(8.0))
        .p(px(8.0))
        .rounded(px(theme.radius_md))
        .bg(if theme.glass {
            gpui::rgba(0xffffff0f)
        } else {
            theme.bg_tertiary
        })
        .border_1()
        .border_color(theme.border_light)
        .children(tabs)
        .into_any_element()
}

fn tab_icon(tab: PhoneTab) -> IconName {
    match tab {
        PhoneTab::Messages => IconName::Message,
        PhoneTab::Contacts => IconName::Contact,
        PhoneTab::Calls => IconName::Call,
    }
}

fn sync_icon(theme: &Theme, id: &'static str, name: IconName) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(32.0))
        .rounded(px(8.0))
        .bg(theme.bg_tertiary)
        .border_1()
        .border_color(theme.border)
        .cursor_pointer()
        .hover(|style| style.bg(theme.bg_hover))
        .child(icon(name, 14.0, theme.text_secondary))
}

fn conversation_row(
    theme: &Theme,
    conversation: &Conversation,
    active: bool,
    cx: &mut Context<'_, App>,
) -> impl IntoElement {
    let id = conversation.id.clone();
    let name = conversation_display_name(conversation);
    let preview = conversation
        .last_message
        .clone()
        .or_else(|| conversation.addresses.first().cloned())
        .unwrap_or_default();
    let unread = conversation.unread_count > 0;

    div()
        .id(format!("conversation-{}", conversation.id))
        .flex()
        .items_center()
        .gap(px(12.0))
        .p(px(16.0))
        .rounded(px(theme.radius_lg))
        .bg(if theme.glass {
            theme.bg_secondary
        } else {
            theme.bg_primary
        })
        .border_1()
        .border_color(if unread {
            theme.accent.into()
        } else {
            theme.border
        })
        .when(unread && !theme.glass, |d| d.bg(gpui::rgba(0x007aff0f)))
        .when(active, |d| d.border_color(theme.accent))
        .cursor_pointer()
        .hover(|style| style.bg(theme.accent_light).border_color(theme.accent))
        .child(avatar(theme, &name, 44.0))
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
                        .truncate()
                        .child(name),
                )
                .child(
                    div()
                        .text_size(px(theme.text_sm))
                        .text_color(theme.text_secondary)
                        .truncate()
                        .child(preview),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .items_end()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(theme.text_xs))
                        .text_color(theme.text_tertiary)
                        .child(crate::components::controls::format_timestamp_ms(
                            conversation.last_timestamp,
                        )),
                )
                .when(unread, |d| {
                    d.child(
                        div()
                            .min_w(px(14.0))
                            .h(px(14.0))
                            .rounded(px(999.0))
                            .bg(theme.accent)
                            .child(""),
                    )
                }),
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            this.select_conversation(id.clone(), cx);
        }))
}

fn message_bubble(theme: &Theme, message: &SmsMessage) -> impl IntoElement {
    let outgoing = message.is_outgoing;
    div()
        .flex()
        .w_full()
        .when(outgoing, |d| d.justify_end())
        .child(
            div()
                .max_w(gpui::relative(0.75))
                .px(px(16.0))
                .py(px(10.0))
                .rounded(px(theme.radius_xl))
                .bg(if outgoing {
                    theme.accent
                } else {
                    theme.bg_tertiary
                })
                .text_size(px(theme.text_base))
                .line_height(px(21.0))
                .text_color(if outgoing {
                    theme.bg_primary
                } else {
                    theme.text_primary
                })
                .child(message.body.clone())
                .when_some(
                    message
                        .attachments
                        .iter()
                        .find(|attachment| {
                            attachment.content_type.starts_with("image/")
                                && attachment.data.is_some()
                        })
                        .and_then(mms_image),
                    |d, attachment_image| {
                        d.child(
                            div().mt(px(6.0)).child(
                                img(ImageSource::Image(attachment_image))
                                    .max_w(px(240.0))
                                    .max_h(px(200.0))
                                    .rounded(px(8.0))
                                    .object_fit(ObjectFit::Contain),
                            ),
                        )
                    },
                )
                .when(!message.attachments.is_empty(), |d| {
                    d.child(div().mt(px(3.0)).text_size(px(10.0)).child(format!(
                        "{} attachment{}",
                        message.attachments.len(),
                        if message.attachments.len() == 1 {
                            ""
                        } else {
                            "s"
                        }
                    )))
                })
                .child(
                    div()
                        .mt(px(4.0))
                        .text_size(px(10.0))
                        .text_color(if outgoing {
                            theme.bg_primary.opacity(0.65)
                        } else {
                            theme.text_muted
                        })
                        .child(crate::components::controls::format_timestamp_ms(
                            message.timestamp,
                        )),
                ),
        )
}

fn render_contacts(theme: &Theme, has_device: bool, cx: &mut Context<'_, App>) -> impl IntoElement {
    let contacts = state::get_phone_contacts().lock_or_recover().clone();
    let mut rows: Vec<AnyElement> = contacts
        .iter()
        .map(|contact| contact_row(theme, contact, cx).into_any_element())
        .collect();

    if rows.is_empty() {
        rows.push(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.0))
                .p(px(32.0))
                .child(icon(IconName::Contact, 48.0, theme.text_tertiary))
                .child(
                    div()
                        .text_size(px(theme.text_sm))
                        .text_color(theme.text_tertiary)
                        .child("No contacts synced yet."),
                )
                .when(has_device, |d| {
                    d.child(
                        div()
                            .id("contacts-sync")
                            .h(px(32.0))
                            .px(px(14.0))
                            .flex()
                            .items_center()
                            .rounded(px(8.0))
                            .bg(theme.bg_tertiary)
                            .text_size(px(theme.text_sm))
                            .text_color(theme.text_primary)
                            .cursor_pointer()
                            .child("Sync contacts")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some((ip, port)) = this.selected_endpoint() {
                                    state::send_action(AppAction::RequestContactsSync { ip, port });
                                    cx.notify();
                                }
                            })),
                    )
                })
                .into_any_element(),
        );
    }

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .pb(px(12.0))
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .text_size(px(theme.text_md))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .child("Contacts"),
                )
                .child(
                    sync_icon(theme, "contacts-sync-top", IconName::Refresh).on_click(cx.listener(
                        |this, _, _, cx| {
                            if let Some((ip, port)) = this.selected_endpoint() {
                                state::send_action(AppAction::RequestContactsSync { ip, port });
                                cx.notify();
                            }
                        },
                    )),
                ),
        )
        .child(
            div()
                .id("contacts-scroll")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap(px(8.0))
                .overflow_y_scroll()
                .children(rows),
        )
}

fn contact_row(theme: &Theme, contact: &Contact, cx: &mut Context<'_, App>) -> impl IntoElement {
    let number = contact
        .phone_numbers
        .first()
        .map(|number| number.number.clone())
        .unwrap_or_default();
    let call_number = number.clone();

    div()
        .flex()
        .items_center()
        .gap(px(12.0))
        .p(px(16.0))
        .rounded(px(theme.radius_lg))
        .bg(if theme.glass {
            theme.bg_secondary
        } else {
            theme.bg_primary
        })
        .border_1()
        .border_color(theme.border)
        .hover(|style| style.bg(theme.accent_light).border_color(theme.accent))
        .child(avatar(theme, &contact.name, 44.0))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(theme.text_md))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_primary)
                        .truncate()
                        .child(contact.name.clone()),
                )
                .when(!number.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(px(theme.text_sm))
                            .text_color(theme.text_tertiary)
                            .child(number),
                    )
                }),
        )
        .when(!call_number.is_empty(), |d| {
            d.child(
                div()
                    .id(format!("call-{}", contact.id))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(36.0))
                    .rounded(px(999.0))
                    .bg(theme.bg_tertiary)
                    .border_1()
                    .border_color(theme.border)
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.bg_hover))
                    .child(icon(IconName::Call, 16.0, theme.text_primary))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some((ip, port)) = this.selected_endpoint() {
                            state::send_action(AppAction::InitiateCall {
                                ip,
                                port,
                                number: call_number.clone(),
                            });
                            cx.notify();
                        }
                    })),
            )
        })
}

fn render_calls(theme: &Theme, has_device: bool, cx: &mut Context<'_, App>) -> impl IntoElement {
    let calls = state::get_phone_call_log().lock_or_recover().clone();
    let mut rows: Vec<AnyElement> = calls
        .iter()
        .map(|call| call_row(theme, call, cx).into_any_element())
        .collect();

    if rows.is_empty() {
        rows.push(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(10.0))
                .p(px(32.0))
                .child(icon(IconName::Call, 48.0, theme.text_tertiary))
                .child(
                    div()
                        .text_size(px(theme.text_sm))
                        .text_color(theme.text_tertiary)
                        .child("No call history synced yet."),
                )
                .when(has_device, |d| {
                    d.child(
                        div()
                            .id("calls-sync")
                            .h(px(32.0))
                            .px(px(14.0))
                            .flex()
                            .items_center()
                            .rounded(px(8.0))
                            .bg(theme.bg_tertiary)
                            .text_size(px(theme.text_sm))
                            .text_color(theme.text_primary)
                            .cursor_pointer()
                            .child("Sync calls")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some((ip, port)) = this.selected_endpoint() {
                                    state::send_action(AppAction::RequestCallLog {
                                        ip,
                                        port,
                                        limit: 200,
                                    });
                                    cx.notify();
                                }
                            })),
                    )
                })
                .into_any_element(),
        );
    }

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .pb(px(12.0))
                .border_b_1()
                .border_color(theme.border)
                .child(
                    div()
                        .text_size(px(theme.text_md))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary)
                        .child("Calls"),
                )
                .child(
                    sync_icon(theme, "calls-sync-top", IconName::Refresh).on_click(cx.listener(
                        |this, _, _, cx| {
                            if let Some((ip, port)) = this.selected_endpoint() {
                                state::send_action(AppAction::RequestCallLog {
                                    ip,
                                    port,
                                    limit: 200,
                                });
                                cx.notify();
                            }
                        },
                    )),
                ),
        )
        .child(
            div()
                .id("calls-scroll")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap(px(8.0))
                .overflow_y_scroll()
                .children(rows),
        )
}

fn call_row(theme: &Theme, call: &CallLogEntry, cx: &mut Context<'_, App>) -> impl IntoElement {
    let (icon_name, color, label) = match call.call_type {
        CallType::Incoming => (IconName::Call, theme.success, "Incoming"),
        CallType::Outgoing => (IconName::Call, theme.info, "Outgoing"),
        CallType::Missed => (IconName::Call, theme.error, "Missed"),
        CallType::Rejected => (IconName::Call, theme.warning, "Rejected"),
        CallType::Blocked => (IconName::Call, theme.error, "Blocked"),
        CallType::Voicemail => (IconName::Message, theme.info, "Voicemail"),
    };
    let name = call
        .contact_name
        .clone()
        .unwrap_or_else(|| call.number.clone());
    let number = call.number.clone();

    div()
        .flex()
        .items_center()
        .gap(px(12.0))
        .p(px(16.0))
        .rounded(px(theme.radius_lg))
        .bg(if theme.glass {
            theme.bg_secondary
        } else {
            theme.bg_primary
        })
        .border_1()
        .border_color(theme.border)
        .hover(|style| style.bg(theme.accent_light).border_color(theme.accent))
        .child(
            div()
                .flex_none()
                .size(px(44.0))
                .rounded(px(999.0))
                .bg(theme.bg_tertiary)
                .flex()
                .items_center()
                .justify_center()
                .child(icon(icon_name, 18.0, color)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(theme.text_md))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_primary)
                        .truncate()
                        .child(name),
                )
                .child(
                    div()
                        .text_size(px(theme.text_sm))
                        .text_color(theme.text_tertiary)
                        .child(format!(
                            "{label} · {}{}",
                            crate::components::controls::format_timestamp_ms(call.timestamp),
                            if call.duration > 0 {
                                format!(" · {}:{:02}", call.duration / 60, call.duration % 60)
                            } else {
                                String::new()
                            }
                        )),
                ),
        )
        .child(
            div()
                .id(format!("call-back-{}", call.id))
                .flex()
                .items_center()
                .justify_center()
                .size(px(36.0))
                .rounded(px(999.0))
                .bg(theme.bg_tertiary)
                .border_1()
                .border_color(theme.border)
                .cursor_pointer()
                .hover(|style| style.bg(theme.bg_hover))
                .child(icon(IconName::Call, 16.0, theme.text_primary))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some((ip, port)) = this.selected_endpoint() {
                        state::send_action(AppAction::InitiateCall {
                            ip,
                            port,
                            number: number.clone(),
                        });
                        cx.notify();
                    }
                })),
        )
}

fn avatar(theme: &Theme, name: &str, size: f32) -> impl IntoElement {
    let initial = name
        .chars()
        .next()
        .unwrap_or('?')
        .to_uppercase()
        .to_string();
    div()
        .flex_none()
        .size(px(size))
        .rounded(px(999.0))
        .bg(theme.accent_gradient())
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(size * 0.4))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.bg_primary)
        .child(initial)
}

impl PhoneTab {
    pub const ALL: [PhoneTab; 3] = [PhoneTab::Messages, PhoneTab::Contacts, PhoneTab::Calls];

    pub fn label(self) -> &'static str {
        match self {
            PhoneTab::Messages => "Messages",
            PhoneTab::Contacts => "Contacts",
            PhoneTab::Calls => "Calls",
        }
    }
}

fn conversation_display_name(conversation: &Conversation) -> String {
    conversation
        .contact_names
        .first()
        .cloned()
        .or_else(|| conversation.addresses.first().cloned())
        .unwrap_or_else(|| "Unknown".to_string())
}

static MMS_IMAGES: Lazy<Mutex<HashMap<String, Arc<Image>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

fn mms_image(attachment: &MmsAttachment) -> Option<Arc<Image>> {
    let encoded = attachment.data.as_ref()?;
    let key = attachment.id.clone();
    {
        let cache = MMS_IMAGES.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(image) = cache.get(&key) {
            return Some(image.clone());
        }
    }

    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    let format = gpui_image_format(image::guess_format(&bytes).ok()?)?;
    let image = Arc::new(Image {
        format,
        id: hash_bytes(&bytes),
        bytes,
    });

    let mut cache = MMS_IMAGES.lock().unwrap_or_else(|error| error.into_inner());
    if cache.len() > 128 {
        cache.clear();
    }
    cache.insert(key, image.clone());
    Some(image)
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
