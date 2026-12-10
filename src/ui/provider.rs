//! Dynamic email provider detection and brand logo badges.
//!
//! Known providers render their official multi-color brand SVG from
//! `assets/providers/`; custom domains fall back to a rounded initial badge
//! using the deterministic semantic avatar palette.

use nsh_base::theme;
use nsh_core::{element::ImageSrc, prelude::*};

use super::avatar::avatar_color;

/// Known email providers recognized from an account's domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EmailProvider {
    Gmail,
    Qq,
    Foxmail,
    Netease,
    Outlook,
    Icloud,
    Yahoo,
    Proton,
    Fastmail,
    Aliyun,
    Sina,
    Sohu,
    Other,
}

impl EmailProvider {
    /// Detects the provider from an email address (case-insensitive domain).
    pub(crate) fn from_address(address: &str) -> Self {
        let Some((_, raw_domain)) = address.rsplit_once('@') else {
            return Self::Other;
        };
        let domain = raw_domain.trim().to_ascii_lowercase();
        match domain.as_str() {
            "gmail.com" | "googlemail.com" => Self::Gmail,
            "qq.com" | "vip.qq.com" => Self::Qq,
            "foxmail.com" => Self::Foxmail,
            "163.com" | "126.com" | "yeah.net" | "vip.163.com" | "vip.126.com" | "188.com" => {
                Self::Netease
            }
            "outlook.com" | "hotmail.com" | "live.com" | "msn.com" => Self::Outlook,
            "icloud.com" | "me.com" | "mac.com" => Self::Icloud,
            "yahoo.com" | "ymail.com" | "rocketmail.com" => Self::Yahoo,
            "proton.me" | "protonmail.com" | "protonmail.ch" | "pm.me" => Self::Proton,
            "fastmail.com" | "fastmail.fm" | "fastmail.cn" => Self::Fastmail,
            "aliyun.com" | "alibaba-inc.com" | "dingtalk.com" => Self::Aliyun,
            "sina.com" | "sina.cn" | "vip.sina.com" => Self::Sina,
            "sohu.com" | "vip.sohu.com" => Self::Sohu,
            _ if domain.starts_with("outlook.")
                || domain.starts_with("hotmail.")
                || domain.starts_with("live.") =>
            {
                Self::Outlook
            }
            _ if domain.starts_with("yahoo.") => Self::Yahoo,
            _ => Self::Other,
        }
    }

    /// Official multi-color brand SVG markup for known providers.
    fn brand_svg(self) -> Option<&'static str> {
        Some(match self {
            Self::Gmail => include_str!("../../assets/providers/gmail.svg"),
            Self::Qq => include_str!("../../assets/providers/qq.svg"),
            Self::Foxmail => include_str!("../../assets/providers/foxmail.svg"),
            Self::Netease => include_str!("../../assets/providers/netease.svg"),
            Self::Outlook => include_str!("../../assets/providers/outlook.svg"),
            Self::Icloud => include_str!("../../assets/providers/icloud.svg"),
            Self::Yahoo => include_str!("../../assets/providers/yahoo.svg"),
            Self::Proton => include_str!("../../assets/providers/proton.svg"),
            Self::Fastmail => include_str!("../../assets/providers/fastmail.svg"),
            Self::Aliyun => include_str!("../../assets/providers/aliyun.svg"),
            Self::Sina => include_str!("../../assets/providers/sina.svg"),
            Self::Sohu => include_str!("../../assets/providers/sohu.svg"),
            Self::Other => return None,
        })
    }
}

fn badge_foreground() -> AdaptiveColor {
    theme()
        .color("avatar-foreground")
        .unwrap_or(theme().primary_foreground)
}

fn fallback_initial(address: &str) -> SharedString {
    let source = address
        .rsplit_once('@')
        .map(|(_, domain)| domain)
        .unwrap_or(address);
    let ch = source
        .chars()
        .find(|ch| ch.is_alphanumeric())
        .map(|ch| ch.to_uppercase().to_string())
        .unwrap_or_else(|| "@".to_owned());
    SharedString::from(ch)
}

/// `provider`'s own mark at `size`, where it has one.
pub(crate) fn provider_mark(provider: EmailProvider, size: Points) -> Option<AnyElement> {
    provider.brand_svg().map(|markup| {
        svg(ImageSrc::svg_markup(markup))
            .size(size)
            .flex_shrink(0.0)
            .accessibility_elements_hidden(true)
            .into_element()
    })
}

/// Renders the official provider brand logo for `address` at `size`, falling
/// back to a rounded initial badge for custom domains.
pub(crate) fn provider_badge(
    address: impl Fn() -> String + Copy + 'static,
    size: Points,
) -> impl IntoElement {
    let radius = px((size.0 * 0.28).round());
    view()
        .size(size)
        .flex_shrink(0.0)
        .items_center()
        .justify_center()
        .accessibility_elements_hidden(true)
        .child(dynamic(move || {
            let addr = address();
            let provider = EmailProvider::from_address(&addr);
            if let Some(markup) = provider.brand_svg() {
                svg(ImageSrc::svg_markup(markup)).size(size).into_element()
            } else {
                view()
                    .size(size)
                    .rounded(radius)
                    .items_center()
                    .justify_center()
                    .bg(avatar_color(&addr))
                    .child(
                        text(fallback_initial(&addr))
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(badge_foreground),
                    )
                    .into_element()
            }
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_known_email_providers_case_insensitively() {
        assert_eq!(
            EmailProvider::from_address("user@Gmail.COM"),
            EmailProvider::Gmail
        );
        assert_eq!(
            EmailProvider::from_address("1603852@qq.com"),
            EmailProvider::Qq
        );
        assert_eq!(
            EmailProvider::from_address("me@foxmail.com"),
            EmailProvider::Foxmail
        );
        assert_eq!(
            EmailProvider::from_address("me@163.com"),
            EmailProvider::Netease
        );
        assert_eq!(
            EmailProvider::from_address("me@yeah.net"),
            EmailProvider::Netease
        );
        assert_eq!(
            EmailProvider::from_address("me@outlook.jp"),
            EmailProvider::Outlook
        );
        assert_eq!(
            EmailProvider::from_address("me@icloud.com"),
            EmailProvider::Icloud
        );
        assert_eq!(
            EmailProvider::from_address("me@proton.me"),
            EmailProvider::Proton
        );
        assert_eq!(
            EmailProvider::from_address("me@fastmail.com"),
            EmailProvider::Fastmail
        );
        assert_eq!(
            EmailProvider::from_address("me@aliyun.com"),
            EmailProvider::Aliyun
        );
        assert_eq!(
            EmailProvider::from_address("grace@example.org"),
            EmailProvider::Other
        );
    }

    #[test]
    fn all_known_provider_svgs_parse_cleanly() {
        let known = [
            EmailProvider::Gmail,
            EmailProvider::Qq,
            EmailProvider::Foxmail,
            EmailProvider::Netease,
            EmailProvider::Outlook,
            EmailProvider::Icloud,
            EmailProvider::Yahoo,
            EmailProvider::Proton,
            EmailProvider::Fastmail,
            EmailProvider::Aliyun,
            EmailProvider::Sina,
            EmailProvider::Sohu,
        ];
        for provider in known {
            let markup = provider
                .brand_svg()
                .expect("known provider must ship a brand SVG");
            assert!(markup.contains("<svg"), "{provider:?} missing <svg root");
            #[cfg(not(target_arch = "wasm32"))]
            if let Err(err) = nsh_core::svg::drawing(markup) {
                panic!("{provider:?} SVG failed to parse: {err}");
            }
        }
        assert!(EmailProvider::Other.brand_svg().is_none());
    }
}
