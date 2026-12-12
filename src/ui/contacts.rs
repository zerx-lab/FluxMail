//! Compact person rows and contact details, shared by the address book panes.

use nsh_base::{ButtonElement, button, theme};
use nsh_core::{element::set_clipboard_text, prelude::*};

use super::{
    ButtonSize, Icon, IconSize,
    avatar::sender_avatar,
    button::{CopyFeedback, CopyState, copy_button},
    icon,
    motion::settle,
    person_avatar, star_color,
    tokens::{HAIRLINE, RING_WIDTH},
};
use crate::i18n::tr;

pub(crate) fn row(
    name: impl Fn() -> String + Copy + 'static,
    secondary: impl Fn() -> String + Copy + 'static,
    selected: impl Fn() -> bool + Copy + 'static,
    favorite: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    let row = button()
        .flex_row()
        .items_center()
        .justify_start()
        .gap_3()
        .px_3()
        .py_2p5()
        .rounded(move || theme().radius)
        .selected(selected)
        .accessibility_label(move || {
            let detail = secondary();
            Some(
                if detail.is_empty() {
                    name()
                } else {
                    format!("{} {detail}", name())
                }
                .into(),
            )
        })
        .style_when(selected, |s| s.bg(move || theme().primary.opacity(0.10)))
        .hover(move |s| {
            s.bg(move || {
                if selected() {
                    theme().primary.opacity(0.14)
                } else {
                    theme().muted.opacity(0.65)
                }
            })
        })
        .active(|s| s.bg(move || theme().primary.opacity(0.18)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
    settle(row, reduce_motion())
        .child(person_avatar(name))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(name)
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().card_foreground),
                )
                .child(when(
                    move || !secondary().is_empty(),
                    move || {
                        text(secondary)
                            .truncate()
                            .text_xs()
                            .text_color(move || theme().muted_foreground)
                    },
                )),
        )
        .child(when(favorite, || {
            icon(Icon::StarFilled, IconSize::Sm).text_color(star_color)
        }))
}

pub(crate) fn identity(
    name: String,
    line: String,
    photo: Option<&fluxmail_proto::ContactPhoto>,
) -> impl IntoElement {
    let avatar = name.clone();
    view()
        .flex_row()
        .items_center()
        .gap_3()
        .child(
            photo
                .and_then(contact_photo)
                .unwrap_or_else(|| sender_avatar(move || avatar.clone()).into_element()),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_1()
                .child(
                    text(name)
                        .text_xl()
                        .role(AccessibilityRole::Header)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child((!line.is_empty()).then(|| muted(line))),
        )
}

/// Only embedded raster images. No URL loads, even when the source is a remote card.
pub(crate) fn contact_photo(photo: &fluxmail_proto::ContactPhoto) -> Option<AnyElement> {
    use base64::Engine as _;
    use nsh_core::element::{ImageSrc, image};
    let bytes = &photo.data.0;
    let media = photo_type(bytes)?;
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    Some(
        image(ImageSrc::from(format!("data:{media};base64,{data}")))
            .size(super::tokens::ENVELOPE_AVATAR_SIZE)
            .rounded_full()
            .overflow_hidden()
            .flex_shrink_0()
            .accessibility_elements_hidden(true)
            .into_element(),
    )
}

pub(crate) fn photo_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() > 5 * 1024 * 1024 {
        return None;
    }
    let (w, h) = crate::attachment_preview::check_image_dimensions(bytes).ok()??;
    if w > 4096 || h > 4096 {
        return None;
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else {
        None
    }
}

pub(crate) fn muted(value: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(value)
        .text_sm()
        .text_color(move || theme().muted_foreground)
}

pub(crate) fn block(content: impl IntoElement) -> impl IntoElement {
    view()
        .gap_3()
        .pt_4()
        .border_t(HAIRLINE)
        .border_color(move || theme().border)
        .child(content)
}

pub(crate) fn field(
    label: impl IntoReactive<SharedString>,
    value: String,
    actions: impl IntoElement,
) -> impl IntoElement {
    let feedback = CopyFeedback::new();
    let copy = copy_button(ButtonSize::Sm, tr("book.copy"), move || feedback.state(())).on_press({
        let value = value.clone();
        move || {
            let done = feedback.begin(());
            let value = value.clone();
            spawn(async move {
                done(CopyState::from_clipboard_write(
                    set_clipboard_text(value).await,
                ));
            });
        }
    });
    view()
        .gap_1()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_1()
                .child(
                    text(label)
                        .flex_1()
                        .truncate()
                        .text_xs()
                        .text_color(move || theme().muted_foreground),
                )
                .child(actions)
                .child(copy),
        )
        .child(
            text(value)
                .text_sm()
                .text_color(move || theme().card_foreground),
        )
}
