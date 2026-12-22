//! A certificate as a person judges it: whom it names, who vouches for it,
//! how long it holds and its fingerprint; and the way from a refused
//! connection to that.

use fluxmail_proto::{CertificateInfo, DiscoveredCertificate};
use nsh_base::theme;
use nsh_core::prelude::*;

use super::{
    accounts::property,
    button::{ButtonSize, Variant, sized_icon_label_button},
    date::full_date,
    icon::{Icon, IconSize, icon},
};
use crate::{
    i18n::tr,
    store::{Message, Store},
};

/// The common name in a distinguished name (`CN=mail.example.com, O=…`), or
/// all of it where there is none.
pub(crate) fn common_name(name: &str) -> &str {
    name.split(',')
        .find_map(|part| part.trim().strip_prefix("CN="))
        .unwrap_or(name)
}

/// A SHA-256 in pairs, as other programs print it, so it can be compared
/// by eye and wraps between pairs. Selectable, to paste elsewhere.
pub(crate) fn fingerprint(sha256: &str) -> Text {
    text(pairs(sha256))
        .font_family("monospace")
        .text_xs()
        .selectable(true)
        .text_color(move || theme().foreground)
}

fn pairs(sha256: &str) -> String {
    let mut spaced = String::with_capacity(sha256.len() * 3 / 2);
    for (at, digit) in sha256.chars().enumerate() {
        if at > 0 && at % 2 == 0 {
            spaced.push(' ');
        }
        spaced.push(digit);
    }
    spaced
}

/// What `certificate` says of itself, a row each, its fingerprint last.
pub(crate) fn certificate_facts(certificate: &CertificateInfo) -> impl IntoElement + use<> {
    facts(
        &certificate.subject,
        Some(&certificate.issuer),
        certificate.not_before,
        Some(certificate.not_after),
        &certificate.sha256,
    )
}

/// What a certificate found in a directory says of itself, and whether the
/// answer could have been changed on its way.
pub(crate) fn discovered_certificate(
    certificate: &DiscoveredCertificate,
) -> impl IntoElement + use<> {
    view()
        .gap_2()
        .child(facts(
            &certificate.subject,
            None,
            certificate.not_before,
            certificate.not_after,
            &certificate.fingerprint,
        ))
        .child(if certificate.encrypted {
            super::note(tr("security.certificate.compare")).into_element()
        } else {
            caution(tr("security.certificate.unencrypted")).into_element()
        })
}

fn facts(
    subject: &str,
    issuer: Option<&str>,
    from: i64,
    until: Option<i64>,
    sha256: &str,
) -> impl IntoElement + use<> {
    let value = |shown: String| {
        text(shown)
            .text_sm()
            .selectable(true)
            .text_color(move || theme().foreground)
    };
    view()
        .child(property(
            "network.certificate.subject",
            value(common_name(subject).to_owned()),
        ))
        .child(issuer.map(|issuer| {
            property(
                "network.certificate.issuer",
                value(common_name(issuer).to_owned()),
            )
        }))
        .child(until.map(|until| {
            property(
                "network.certificate.validity",
                text(move || {
                    nsh_core::t!(
                        "network.certificate.valid_range",
                        from = full_date(from),
                        until = full_date(until)
                    )
                })
                .text_sm()
                .text_color(move || theme().foreground),
            )
        }))
        .child(property(
            "network.certificate.fingerprint",
            fingerprint(sha256),
        ))
}

/// What can go wrong if the person goes on: a shield and a sentence over a
/// faint warning tint.
pub(crate) fn caution(message: impl IntoReactive<SharedString>) -> impl IntoElement {
    view()
        .flex_row()
        .items_start()
        .gap_2()
        .p_3()
        .rounded(move || theme().radius)
        .bg(move || theme().destructive.opacity(0.06))
        .child(icon(Icon::ShieldAlert, IconSize::Md).text_color(move || theme().destructive))
        .child(
            text(message)
                .flex_1()
                .min_w(px(0.0))
                .text_sm()
                .text_color(move || theme().foreground),
        )
}

/// Leads from a refused certificate to looking at it; nothing for any other
/// message.
pub(crate) fn certificate_button(store: Store, message: &Message) -> Option<AnyElement> {
    let Message::Certificate(check) = message else {
        return None;
    };
    let check = check.clone();
    Some(
        sized_icon_label_button(
            Variant::Outline,
            ButtonSize::Sm,
            Icon::ShieldAlert,
            tr("network.check.action"),
        )
        .self_start()
        .on_press(move || store.check_certificate((*check).clone()))
        .into_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_distinguished_name_reads_as_its_common_name() {
        assert_eq!(
            common_name("O=Example, CN=mail.example.com"),
            "mail.example.com"
        );
        assert_eq!(common_name("O=Example"), "O=Example");
    }

    #[test]
    fn a_fingerprint_reads_in_pairs() {
        assert_eq!(pairs("ABCDEF"), "AB CD EF");
        assert_eq!(pairs(""), "");
    }
}
