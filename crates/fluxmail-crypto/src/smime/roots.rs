//! The certificate authorities the system and the web trust, which a signer's
//! certificate chains to when the person added no authority of their own.
//!
//! They are read once per process: the operating system's store through
//! `rustls-native-certs` and the Mozilla list through `webpki-roots`, the two
//! lists the engine's own connections trust.

use std::sync::OnceLock;

use super::cert::Cert;
use super::chain::Anchor;

/// The system's and the web's authorities.
pub(crate) fn system() -> &'static [Anchor] {
    static ROOTS: OnceLock<Vec<Anchor>> = OnceLock::new();
    ROOTS.get_or_init(load)
}

fn load() -> Vec<Anchor> {
    let native = rustls_native_certs::load_native_certs();
    for error in &native.errors {
        log::warn!("cannot read a system certificate: {error}");
    }
    let mut anchors = Vec::with_capacity(
        native
            .certs
            .len()
            .saturating_add(webpki_roots::TLS_SERVER_ROOTS.len()),
    );
    for der in &native.certs {
        match Cert::from_der(der.as_ref()) {
            Ok(cert) => anchors.push(Anchor::from_cert(cert)),
            Err(error) => log::warn!("a system certificate is unreadable: {error}"),
        }
    }
    for root in webpki_roots::TLS_SERVER_ROOTS {
        match Anchor::from_root(
            root.subject.as_ref(),
            root.subject_public_key_info.as_ref(),
            root.name_constraints.as_ref().map(AsRef::as_ref),
        ) {
            Ok(anchor) => anchors.push(anchor),
            Err(error) => log::warn!("a root certificate is unreadable: {error}"),
        }
    }
    anchors
}
