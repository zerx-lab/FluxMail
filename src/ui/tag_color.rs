//! Tag colors: the 25 named hues the servers use, painted from a data
//! palette, plus the swatch picker and the colored tag glyph.

use std::rc::Rc;

use fluxmail_proto::KeywordHue;
use nsh_base::{radio, radio_group, theme};
use nsh_core::prelude::*;

use super::{
    icon::{Icon, IconSize, icon},
    motion::settle,
    tokens::{DISABLED_OPACITY, RING_WIDTH, small_radius, touch_target},
};

/// Every hue, in the server's preset order.
pub(crate) const TAG_HUES: [KeywordHue; 25] = [
    KeywordHue::Red,
    KeywordHue::Orange,
    KeywordHue::Brown,
    KeywordHue::Yellow,
    KeywordHue::Green,
    KeywordHue::Teal,
    KeywordHue::Olive,
    KeywordHue::Blue,
    KeywordHue::Purple,
    KeywordHue::Cranberry,
    KeywordHue::Steel,
    KeywordHue::DarkSteel,
    KeywordHue::Gray,
    KeywordHue::DarkGray,
    KeywordHue::Black,
    KeywordHue::DarkRed,
    KeywordHue::DarkOrange,
    KeywordHue::DarkBrown,
    KeywordHue::DarkYellow,
    KeywordHue::DarkGreen,
    KeywordHue::DarkTeal,
    KeywordHue::DarkOlive,
    KeywordHue::DarkBlue,
    KeywordHue::DarkPurple,
    KeywordHue::DarkCranberry,
];

/// The light/dark data color of a keyword hue. This is data, like a folder's
/// server color: every other surface still paints with theme tokens.
pub(crate) fn hue_color(hue: KeywordHue) -> AdaptiveColor {
    let (light, dark) = match hue {
        KeywordHue::Red => (0xc5221f, 0xf28b82),
        KeywordHue::Orange => (0xe37400, 0xffb74d),
        KeywordHue::Brown => (0x8d6e63, 0xd7b3a7),
        KeywordHue::Yellow => (0xf9ab00, 0xfdd663),
        KeywordHue::Green => (0x188038, 0x81c995),
        KeywordHue::Teal => (0x00897b, 0x78d9ce),
        KeywordHue::Olive => (0x7a8b1f, 0xbccf6c),
        KeywordHue::Blue => (0x1a73e8, 0x8ab4f8),
        KeywordHue::Purple => (0x9334e6, 0xc58af9),
        KeywordHue::Cranberry => (0xc2185b, 0xf48fb1),
        KeywordHue::Steel => (0x78909c, 0xb0bec5),
        KeywordHue::DarkSteel => (0x546e7a, 0x90a4ae),
        KeywordHue::Gray => (0x80868b, 0xbdc1c6),
        KeywordHue::DarkGray => (0x5f6368, 0x9aa0a6),
        KeywordHue::Black => (0x202124, 0xe8eaed),
        KeywordHue::DarkRed => (0x8c1d18, 0xea7a74),
        KeywordHue::DarkOrange => (0xb35c00, 0xf5a623),
        KeywordHue::DarkBrown => (0x5d4037, 0xb68d81),
        KeywordHue::DarkYellow => (0xc77700, 0xf5c04f),
        KeywordHue::DarkGreen => (0x0d652d, 0x5bb974),
        KeywordHue::DarkTeal => (0x00695c, 0x4db6ac),
        KeywordHue::DarkOlive => (0x5c6b12, 0x9db05a),
        KeywordHue::DarkBlue => (0x185abc, 0x669df6),
        KeywordHue::DarkPurple => (0x7627bb, 0xa97ae0),
        KeywordHue::DarkCranberry => (0x8e0f47, 0xde7fa3),
    };
    AdaptiveColor::rgb(light, dark)
}

/// The locale key naming a hue for screen readers and tooltips.
pub(crate) fn hue_label(hue: KeywordHue) -> &'static str {
    match hue {
        KeywordHue::Red => "mail.tag.color.red",
        KeywordHue::Orange => "mail.tag.color.orange",
        KeywordHue::Brown => "mail.tag.color.brown",
        KeywordHue::Yellow => "mail.tag.color.yellow",
        KeywordHue::Green => "mail.tag.color.green",
        KeywordHue::Teal => "mail.tag.color.teal",
        KeywordHue::Olive => "mail.tag.color.olive",
        KeywordHue::Blue => "mail.tag.color.blue",
        KeywordHue::Purple => "mail.tag.color.purple",
        KeywordHue::Cranberry => "mail.tag.color.cranberry",
        KeywordHue::Steel => "mail.tag.color.steel",
        KeywordHue::DarkSteel => "mail.tag.color.dark_steel",
        KeywordHue::Gray => "mail.tag.color.gray",
        KeywordHue::DarkGray => "mail.tag.color.dark_gray",
        KeywordHue::Black => "mail.tag.color.black",
        KeywordHue::DarkRed => "mail.tag.color.dark_red",
        KeywordHue::DarkOrange => "mail.tag.color.dark_orange",
        KeywordHue::DarkBrown => "mail.tag.color.dark_brown",
        KeywordHue::DarkYellow => "mail.tag.color.dark_yellow",
        KeywordHue::DarkGreen => "mail.tag.color.dark_green",
        KeywordHue::DarkTeal => "mail.tag.color.dark_teal",
        KeywordHue::DarkOlive => "mail.tag.color.dark_olive",
        KeywordHue::DarkBlue => "mail.tag.color.dark_blue",
        KeywordHue::DarkPurple => "mail.tag.color.dark_purple",
        KeywordHue::DarkCranberry => "mail.tag.color.dark_cranberry",
    }
}

/// A colored tag glyph for a sidebar row.
pub(crate) fn tag_glyph(color: impl Fn() -> AdaptiveColor + 'static) -> impl IntoElement {
    icon(Icon::Tag, IconSize::Md).text_color(color)
}

/// A chip a message row shows for one tag.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TagChip {
    pub(crate) name: SharedString,
    pub(crate) color: AdaptiveColor,
}

/// A compact picker of hue swatches: one radio group, arrows move and pick,
/// each swatch named by its color for screen readers.
pub(crate) fn hue_swatches(
    label: &'static str,
    selected: impl Fn() -> KeywordHue + 'static,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_select: impl Fn(KeywordHue) + 'static,
) -> impl IntoElement {
    let selected = Rc::new(selected);
    let on_select = Rc::new(on_select);
    let reduced = reduce_motion();
    let target = if is_desktop() {
        px(30.0)
    } else {
        touch_target()
    };
    let items = TAG_HUES.into_iter().map(move |hue| {
        let picked = {
            let selected = Rc::clone(&selected);
            move || selected() == hue
        };
        let on_select = Rc::clone(&on_select);
        let swatch = radio()
            .checked(picked.clone())
            .disabled(disabled)
            .disabled_style(|s| s.opacity(DISABLED_OPACITY))
            .on_change(move |_: &bool| on_select(hue))
            .accessibility_label(move || Some(SharedString::from(nsh_core::t!(hue_label(hue)))))
            .flex_row()
            .items_center()
            .justify_center()
            .w(target)
            .h(target)
            .rounded(small_radius())
            .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
            .child(
                view()
                    .w(px(20.0))
                    .h(px(20.0))
                    .rounded_full()
                    .bg(hue_color(hue))
                    .border(px(2.0))
                    .border_color(move || {
                        if picked() {
                            theme().foreground
                        } else {
                            AdaptiveColor::TRANSPARENT
                        }
                    }),
            );
        settle(swatch, reduced).into_element()
    });
    radio_group()
        .accessibility_label(move || Some(SharedString::from(nsh_core::t!(label))))
        .flex_row()
        .flex_wrap()
        .gap_1()
        .children(items.collect::<Vec<_>>())
}
