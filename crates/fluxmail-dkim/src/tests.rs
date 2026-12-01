use super::*;
use fluxmail_engine::RemoteErrorKind;
use ring::signature::{Ed25519KeyPair, KeyPair};
use sha2::Digest;

const NOW: u64 = 1000;
const LOOKUP: &str = "fixed._domainkey.example.test.";
const MESSAGE_HEADERS: &str = concat!(
    "FrOm: \tsender@example.test\t\r\n",
    "List-Unsubscribe:\r\n\t<https://example.test/u>, \r\n",
    " <mailto:list@example.test> \t\r\n",
    "List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n",
);
const FROM_CANON: &str = "from:sender@example.test\r\n";
const LIST_CANON: &str =
    "list-unsubscribe:<https://example.test/u>, <mailto:list@example.test>\r\n";
const POST_CANON: &str = "list-unsubscribe-post:List-Unsubscribe=One-Click\r\n";
const ED_HEADERS: &str = "from:list-unsubscribe:list-unsubscribe-post";

fn fixed_key() -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[23; 32]).unwrap()
}

fn fixed_txt() -> String {
    let public = STANDARD.encode(fixed_key().public_key().as_ref());
    format!("v=DKIM1; k=ed25519; h=sha256; s=email; p={public}")
}

fn ed_signature(h: &str, signed: &[&str], canon_body: &[u8], extra: &str) -> String {
    let body_hash = STANDARD.encode(Sha256::digest(canon_body));
    let value = format!(
        "v=1; a=ed25519-sha256; c=relaxed/relaxed; d=example.test; s=fixed; {extra}h={h}; bh={body_hash}; b="
    );
    let unsigned = format!("{}dkim-signature:{value}", signed.concat());
    let signature = STANDARD.encode(fixed_key().sign(&Sha256::digest(unsigned)).as_ref());
    let (first, rest) = signature.split_at(40);
    format!("DKIM-Signature: {value}{first}\r\n\t{rest}\r\n")
}

fn signed_message(body: &str, canon_body: &[u8], extra: &str) -> String {
    let signature = ed_signature(
        ED_HEADERS,
        &[FROM_CANON, LIST_CANON, POST_CANON],
        canon_body,
        extra,
    );
    format!("{signature}{MESSAGE_HEADERS}\r\n{body}")
}

fn verify_ed(raw: &str) -> bool {
    verify(raw.as_bytes(), NOW, |name| {
        assert_eq!(name, LOOKUP);
        Ok(vec![fixed_txt()])
    })
    .unwrap()
}

#[test]
fn relaxed_ed25519_covers_both_folded_list_headers_and_body() {
    let valid = signed_message(
        "hello \t payload \t\r\n\r\n",
        b"hello payload\r\n",
        "t=900; x=1200; ",
    );
    assert!(verify_ed(&valid));
    assert!(verify_ed(&valid.replace("FrOm: \t", "FROM:   ")));
    assert!(!verify_ed(
        &valid.replace("example.test/u", "example.test/tampered")
    ));
    assert!(!verify_ed(&valid.replace("=One-Click", "=Different")));
    assert!(!verify_ed(&valid.replace("payload", "tampered")));
    assert!(
        !verify(valid.as_bytes(), 1201, |_| panic!(
            "expired signature queried DNS"
        ))
        .unwrap()
    );
}

#[test]
fn simple_rsa_uses_bottom_up_duplicate_selection_and_original_header_case() {
    // Independent RSA-SHA256 vector generated with OpenSSL over the raw
    // signed header sequence. The two Subject values are hashed in reverse.
    let public = "MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDAQf1CI1epRlIJmV2yA1jSFZJ2Tl0AomApaSLdqrB6Q6KiDvwDw9I1uwyhqizpJNVpkQBwM239JkF/lOJMDaqdPZDp+LcDtycap3jaegQuoZi2uSsUNfjvlK1LdkV6HBLRCu+jq33Iok0rXV3xjSKbSX1VSld81ih6MJXSEf9b0wIDAQAB";
    let raw = concat!(
        "DkIm-SiGnAtUrE: v=1; a=rsa-sha256; d=example.test; s=fixed;\r\n",
        " h=from:subject:subject:list-unsubscribe:list-unsubscribe-post;\r\n",
        " bh=jdr0OXr0mlioLzM9/OcEv6bxbhehVc+WxBLc0jAJUzE=; b=",
        "J8JTsw+TCJX+rzp/Re8UhPHq7jbgWkhQoH2TSEie\r\n n92PwYlFn/GgzWCI6KwCYlYefKrix56pOSGwzhE/3wwu5Xh2WqsVrS/fozbAmXzylQm9Gn9+ZSYblTIihs5kfYuJMEwPGxel/p3xiRHmJvVosEFkfxgbxs6GI1zQoCPJ+4w= ; x=2000\r\n",
        "From: sender@example.test\r\n",
        "Subject: first\r\n",
        "Subject: recent\r\n",
        "List-Unsubscribe: <https://example.test/u>,\r\n",
        " <mailto:list@example.test>\r\n",
        "List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n",
        "\r\nnews\r\n\r\n",
    );
    let check = |message: &str| {
        verify(message.as_bytes(), NOW, |name| {
            assert_eq!(name, LOOKUP);
            Ok(vec![format!("v=DKIM1; p={public}")])
        })
        .unwrap()
    };
    assert!(check(raw));
    assert!(!check(&raw.replace("Subject: recent", "subject: recent")));
    assert!(!check(&raw.replace("Subject: first", "Subject: changed")));
}

#[test]
fn one_signature_must_cover_both_list_headers_and_authentication_results_are_ignored() {
    let only_list = ed_signature("from:list-unsubscribe", &[FROM_CANON, LIST_CANON], b"", "");
    let only_post = ed_signature(
        "from:list-unsubscribe-post",
        &[FROM_CANON, POST_CANON],
        b"",
        "",
    );
    let claim = "Authentication-Results: mx.example.test; dkim=pass header.d=example.test\r\n";
    let invalid = format!("{claim}{only_list}{only_post}{MESSAGE_HEADERS}\r\n");
    assert!(
        !verify(invalid.as_bytes(), NOW, |_| panic!(
            "unsigned list requested DNS"
        ))
        .unwrap()
    );
    let valid = signed_message("", b"", "");
    assert!(verify_ed(&format!("{only_list}{only_post}{valid}")));
}

#[test]
fn duplicate_list_headers_cannot_replace_or_enable_the_signed_options() {
    let valid = signed_message("", b"", "");
    for duplicate in [
        "list-unsubscribe: <https://attacker.example.test/u>\r\n",
        "LIST-UNSUBSCRIBE-POST: other=value\r\n",
    ] {
        let bad = format!("{duplicate}{valid}");
        assert!(
            !verify(bad.as_bytes(), NOW, |_| panic!(
                "ambiguous list requested DNS"
            ))
            .unwrap()
        );
    }
}

#[test]
fn key_lookup_failure_cannot_authorize_one_click() {
    let valid = signed_message("", b"", "");
    let unavailable = RemoteError::new(RemoteErrorKind::Unreachable, "DNS timeout");
    assert_eq!(
        verify(valid.as_bytes(), NOW, |_| Err(unavailable.clone())),
        Err(unavailable)
    );
    assert!(!verify(valid.as_bytes(), NOW, |_| Ok(Vec::new())).unwrap());
    assert!(
        !verify(valid.as_bytes(), NOW, |_| Ok(vec![
            "v=DKIM1; k=ed25519; p=".into()
        ]))
        .unwrap()
    );
    assert!(
        !verify(valid.as_bytes(), NOW, |_| {
            let record = fixed_txt();
            Ok(vec![record.clone(), record])
        })
        .unwrap()
    );
}

#[test]
fn signed_length_must_fit_the_canonical_body() {
    let valid = signed_message("payload\r\nmore\r\n", b"pay", "l=3; ");
    assert!(verify_ed(&valid));
    assert!(!verify_ed(&signed_message("", b"pay", "l=3; ")));
}
