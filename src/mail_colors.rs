//! How a message's HTML shows on the dark theme. Most mail is made for white
//! paper; `mail_colors.js`, part of the reader's injected script, fits its
//! colors to the theme's paper, or leaves them and has the reader lay light
//! paper under the message.

use std::{fmt::Write, io::Cursor};

use nsh_core::{Hsla, Rgba};

use crate::store::MailShade;

/// `mailColors`, as an expression.
pub(crate) const SCRIPT: &str = include_str!("mail_colors.js");

/// The most bytes of an image looked at for the color it needs behind it.
const MOST_BYTES: usize = 4 * 1024 * 1024;
/// Its pixels are sampled on a grid this wide.
const SAMPLE: u32 = 24;

/// What the page is told of the colors to show in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Look {
    /// As sent: the app is light.
    Sent,
    /// On the dark theme.
    Dark {
        /// Which way it shows whatever the message is like; `None` adapts it
        /// unless that reads badly.
        shade: Option<MailShade>,
        paper: Hsla,
        ink: Hsla,
    },
}

impl Look {
    /// The words the page's script reads.
    pub(crate) fn words(self) -> String {
        match self {
            Self::Sent => "off".to_owned(),
            Self::Dark { shade, paper, ink } => {
                let look = match shade {
                    None => "auto",
                    Some(MailShade::Dark) => "dark",
                    Some(MailShade::Light) => "light",
                };
                format!("{look} {} {}", hex(paper), hex(ink))
            }
        }
    }

    /// `document` telling its script the look it opens in, so that it never
    /// shows in another first.
    pub(crate) fn open(self, document: &str) -> String {
        match self {
            Self::Sent => document.to_owned(),
            Self::Dark { .. } => document.replacen(
                "<html>",
                &format!("<html data-colors=\"{}\">", self.words()),
                1,
            ),
        }
    }
}

/// `#rrggbb`, without its opacity.
fn hex(color: Hsla) -> String {
    format!("#{:06x}", u32::from(Rgba::from(color)) >> 8)
}

/// The message that shows the page a few pixels of the image at `url`, whose
/// own it may not read. `None` for an image nothing shows through, or none
/// that decodes here: the page then keeps its color behind it.
pub(crate) fn pixels_message(url: &str, bytes: &[u8]) -> Option<String> {
    if bytes.len() > MOST_BYTES || url.contains(char::is_whitespace) {
        return None;
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    if !image.color().has_alpha() {
        return None;
    }
    let sample = image.thumbnail(SAMPLE, SAMPLE).into_rgba8();
    let mut message = format!("pixels {url} ");
    for byte in sample.as_raw() {
        write!(message, "{byte:02x}").ok()?;
    }
    Some(message)
}

#[cfg(test)]
mod tests {
    use image::{DynamicImage, ImageFormat, Rgba as Pixel, RgbaImage};

    use super::*;
    use crate::{store::Palette, ui::theme::app_theme};

    #[test]
    fn a_dark_document_opens_in_its_look_and_a_light_one_unchanged() {
        const PAGE: &str = "<!doctype html>\n<html>\n<body>&lt;html> <html></body></html>";
        let theme = app_theme(Palette::Neutral);
        let dark = |shade| Look::Dark {
            shade,
            paper: theme.card.dark,
            ink: theme.card_foreground.dark,
        };
        assert_eq!(Look::Sent.open(PAGE), PAGE);
        assert_eq!(Look::Sent.words(), "off");
        let opened = dark(None).open(PAGE);
        assert_eq!(opened.matches("data-colors").count(), 1);
        assert!(opened.contains("<html data-colors=\"auto #"));
        for (shade, look) in [(MailShade::Dark, "dark"), (MailShade::Light, "light")] {
            let words = dark(Some(shade)).words();
            let parts: Vec<_> = words.split(' ').collect();
            assert_eq!(parts.first(), Some(&look));
            assert_eq!(parts.len(), 3);
            assert!(parts.iter().skip(1).all(|color| color.len() == 7));
        }
    }

    #[test]
    fn only_a_see_through_image_shows_the_page_its_pixels() {
        let encode = |image: DynamicImage| {
            let mut bytes = Cursor::new(Vec::new());
            image.write_to(&mut bytes, ImageFormat::Png).unwrap();
            bytes.into_inner()
        };
        let logo = RgbaImage::from_fn(48, 48, |x, _| {
            Pixel(if x < 24 { [0, 0, 0, 0] } else { [9, 9, 9, 255] })
        });
        let logo = encode(DynamicImage::ImageRgba8(logo));
        let message = pixels_message("fluxmail-cid://part/1", &logo).unwrap();
        let hex = message
            .strip_prefix("pixels fluxmail-cid://part/1 ")
            .unwrap();
        assert_eq!(hex.len(), 24 * 24 * 8);
        assert!(hex.starts_with("00000000"));
        assert!(hex.ends_with("090909ff"));

        let photo = encode(DynamicImage::new_rgb8(48, 48));
        assert_eq!(pixels_message("fluxmail-cid://part/2", &photo), None);
        assert_eq!(pixels_message("fluxmail-cid://part/3", b"<svg/>"), None);
        assert_eq!(pixels_message("a b", &logo), None);
    }
}
