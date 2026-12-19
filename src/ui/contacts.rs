//! Compact person rows and contact details, shared by the address book panes.

use nsh_base::{ButtonElement, theme};
use nsh_core::{element::set_clipboard_text, prelude::*};

use super::{
    ButtonSize, Icon, IconSize,
    button::{CopyFeedback, CopyState, copy_button},
    icon, person_avatar, star_color,
    tokens::{ENVELOPE_AVATAR_SIZE, HAIRLINE},
};
use crate::i18n::tr;

pub(crate) fn row(
    name: impl Fn() -> String + Copy + 'static,
    secondary: impl Fn() -> String + Copy + 'static,
    selected: impl Fn() -> bool + Copy + 'static,
    favorite: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    super::list::selectable_row(selected)
        .flex_row()
        .items_center()
        .justify_start()
        .gap_3()
        .px_2p5()
        .py_2p5()
        .rounded(px(12.0))
        .when(!is_desktop(), |row| row.py_3())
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
                        .when(!is_desktop(), |name| name.text_base())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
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
    let avatar = photo.and_then(contact_photo).unwrap_or_else(|| {
        let initials = name.clone();
        super::avatar::hero_avatar(move || initials.clone()).into_element()
    });
    view()
        .flex_auto()
        .basis(move || px(208.0 * font_scale()))
        .flex_row()
        .items_start()
        .gap_3()
        .child(avatar)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(56.0))
                .justify_center()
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
    use nsh_core::element::image;
    Some(
        image(photo_src(photo)?)
            .size(px(56.0))
            .rounded(px(ENVELOPE_AVATAR_SIZE.0 * 0.25))
            .overflow_hidden()
            .flex_shrink_0()
            .accessibility_elements_hidden(true)
            .into_element(),
    )
}

/// The photo as an image source: an embedded PNG or JPEG that passes
/// [`photo_type`], never a URL.
pub(crate) fn photo_src(
    photo: &fluxmail_proto::ContactPhoto,
) -> Option<nsh_core::element::ImageSrc> {
    use base64::Engine as _;
    use nsh_core::element::ImageSrc;
    let bytes = &photo.data.0;
    let media = photo_type(bytes)?;
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    Some(ImageSrc::from(format!("data:{media};base64,{data}")))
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
        .text_xs()
        .when(!is_desktop(), |value| value.text_sm())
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
    actions: View,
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
    // Wrap the value and then its actions independently as the pane narrows.
    view()
        .flex_row()
        .flex_wrap()
        .items_baseline()
        .gap_x_4()
        .gap_y_1()
        .child(
            text(label)
                .w(px(96.0))
                .text_xs()
                .text_color(move || theme().muted_foreground),
        )
        .child(
            view()
                .flex_auto()
                .basis(move || px(216.0 * font_scale()))
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_x_2()
                .gap_y_1()
                .child(
                    text(value)
                        .flex_auto()
                        .basis(move || px(160.0 * font_scale()))
                        .text_sm()
                        .when(!is_desktop(), |value| value.text_base())
                        .text_color(move || theme().card_foreground),
                )
                .child(
                    actions
                        .flex_row()
                        .flex_wrap()
                        .flex_shrink(1.0)
                        .items_center()
                        .gap_1()
                        .child(copy),
                ),
        )
}
