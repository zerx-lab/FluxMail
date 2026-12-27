//! Compact person rows and contact details, shared by the address book panes.

use nsh_base::{ButtonElement, theme};
use nsh_core::{
    element::{ImageSrc, set_clipboard_text},
    prelude::*,
};

use super::{
    ButtonSize, Icon, IconSize,
    button::{CopyFeedback, CopyState, copy_button},
    icon, star_color,
    tokens::{ENVELOPE_AVATAR_SIZE, HAIRLINE},
};
use crate::i18n::tr;

pub(crate) fn row(
    name: impl Fn() -> String + Copy + 'static,
    secondary: impl Fn() -> String + Copy + 'static,
    meta: impl Fn() -> String + Copy + 'static,
    picture: impl Fn() -> Option<ImageSrc> + 'static,
    selected: impl Fn() -> bool + Copy + 'static,
    favorite: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    super::list::selectable_row(selected)
        .flex_row()
        .items_center()
        .justify_start()
        .gap_3()
        .px_3()
        .py_2()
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
        .child(super::avatar::contact_avatar(name, picture))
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
                ))
                .child(when(
                    move || !meta().is_empty(),
                    move || {
                        text(meta)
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

/// The activity strip under a contact's header: how many messages were
/// exchanged and the date of the newest. Each figure keeps its own width, so
/// short values sit together instead of spreading across the pane.
pub(crate) fn stats(messages: u32, last: Option<i64>) -> impl IntoElement {
    let cell = move |label: &'static str, value: String| {
        view()
            .gap_1()
            .child(
                text(tr(label))
                    .text_xs()
                    .text_color(move || theme().muted_foreground),
            )
            .child(
                text(value)
                    .text_lg()
                    .tabular_nums()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || theme().foreground),
            )
    };
    view()
        .flex_row()
        .flex_wrap()
        .items_start()
        .gap_x_10()
        .gap_y_3()
        .px_4()
        .py_3()
        .rounded(px(14.0))
        .bg(move || theme().muted.opacity(0.55))
        .child(cell("book.stats.messages", messages.to_string()))
        .child(cell(
            "book.stats.recent",
            last.map(super::full_date)
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "—".to_owned()),
        ))
}

/// A quick copy of a contact's primary address, with the usual feedback.
pub(crate) fn copy_action(address: String, feedback: CopyFeedback<()>) -> impl IntoElement {
    copy_button(ButtonSize::Md, tr("contacts.person.copy"), move || {
        feedback.state(())
    })
    .on_press(move || {
        let done = feedback.begin(());
        let address = address.clone();
        spawn(async move {
            done(CopyState::from_clipboard_write(
                set_clipboard_text(address).await,
            ));
        });
    })
}

/// A contact's card header: a large avatar beside the name, with the
/// primary `address` (tracked; empty hides it) on a quiet chip and `line`
/// (title, organization) after it.
pub(crate) fn identity(
    name: String,
    address: impl Fn() -> String + 'static,
    line: String,
    picture: impl Fn() -> Option<ImageSrc> + 'static,
) -> impl IntoElement {
    let avatar_name = name.clone();
    let avatar = super::avatar::hero_avatar(move || avatar_name.clone(), picture);
    let address = computed(address);
    let chip = move || {
        view()
            .flex_shrink(1.0)
            .min_w(px(0.0))
            .px_2p5()
            .py_0p5()
            .rounded_full()
            .bg(move || theme().muted)
            .child(
                text(move || address.get())
                    .truncate()
                    .selectable(is_desktop())
                    .text_sm()
                    .text_color(move || theme().muted_foreground),
            )
    };
    view()
        .flex_row()
        .items_center()
        .gap_4()
        .child(avatar)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_2()
                .child(
                    text(name)
                        .text_2xl()
                        .role(AccessibilityRole::Header)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().card_foreground),
                )
                .child(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_x_2()
                        .gap_y_1()
                        .child(when(move || !address.with(String::is_empty), chip))
                        .child((!line.is_empty()).then(|| muted(line))),
                ),
        )
}

/// The title of a part of a contact's card, a header for screen readers,
/// with an optional `action` (a small button) at its end.
pub(crate) fn heading(
    title: impl IntoReactive<SharedString>,
    action: Option<AnyElement>,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .min_h(px(28.0))
        .child(
            text(title)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .role(AccessibilityRole::Header)
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
        .child(action)
}

/// What a row of a person's correspondence shows, made by the page.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Exchange {
    pub(crate) subject: SharedString,
    /// Who it came from or went to, then how it starts.
    pub(crate) detail: SharedString,
    /// Its date as the list reads it (`ui::list_date`).
    pub(crate) date: SharedString,
    /// The person received it rather than sent it.
    pub(crate) outgoing: bool,
    pub(crate) attachment: bool,
}

/// One message exchanged with a person: which way it went, its subject
/// over who and how it starts, its date at the end.
pub(crate) fn exchange_row(data: Memo<Exchange>) -> ButtonElement {
    let glyph =
        move |glyph: Icon| icon(glyph, IconSize::Sm).text_color(move || theme().muted_foreground);
    super::list::selectable_row(|| false)
        .flex_row()
        .items_center()
        .justify_start()
        .gap_3()
        .px_2()
        .py_2()
        .when(!is_desktop(), |row| row.py_2p5())
        .accessibility_label(move || {
            data.with(|data| {
                let parts = [&data.subject, &data.detail, &data.date];
                Some(
                    parts
                        .into_iter()
                        .map(SharedString::as_str)
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · ")
                        .into(),
                )
            })
        })
        .child(
            view()
                .size(px(32.0))
                .flex_shrink_0()
                .items_center()
                .justify_center()
                .rounded(move || theme().radius)
                .bg(move || theme().muted.opacity(0.7))
                .child(
                    when(
                        move || data.with(|data| data.outgoing),
                        move || glyph(Icon::Send),
                    )
                    .otherwise(move || glyph(Icon::Inbox)),
                ),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(move || data.with(|data| data.subject.clone()))
                        .truncate()
                        .text_sm()
                        .when(!is_desktop(), |subject| subject.text_base())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(when(
                    move || data.with(|data| !data.detail.is_empty()),
                    move || {
                        text(move || data.with(|data| data.detail.clone()))
                            .truncate()
                            .text_xs()
                            .text_color(move || theme().muted_foreground)
                    },
                )),
        )
        .child(
            view()
                .flex_row()
                .flex_shrink_0()
                .items_center()
                .gap_1p5()
                .child(when(
                    move || data.with(|data| data.attachment),
                    move || glyph(Icon::Paperclip),
                ))
                .child(
                    text(move || data.with(|data| data.date.clone()))
                        .text_xs()
                        .tabular_nums()
                        .text_color(move || theme().muted_foreground),
                ),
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
                        .selectable(is_desktop())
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
