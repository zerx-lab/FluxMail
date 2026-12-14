use fluxmail_proto::{MessageId, ProtectedHeaders};

use super::*;
use crate::parse;

fn plain(subject: &str, text: &str) -> Option<VerificationCode> {
    let mut body = parse::empty_body(MessageId::new(1));
    body.text = Some(text.into());
    recognize(&body, || Ok(subject.into()))
}

fn rich(subject: &str, html: &str) -> Option<String> {
    let mut body = parse::empty_body(MessageId::new(1));
    body.html = Some(html.into());
    body.text = Some("Your verification code is 999999".into());
    recognize(&body, || Ok(subject.into())).map(|v| v.code)
}

#[test]
fn multilingual_codes() {
    for (text, expected) in [
        ("Your Link verification code: 010 196", "010196"),
        ("验证码：０１０１９６，十分钟内有效", "010196"),
        ("認証コードは123-456です。", "123456"),
        ("인증번호: 1 2 3 4 5 6", "123456"),
        ("Votre code de vérification : a7K9B2", "a7K9B2"),
        ("Bestätigungscode:\n0000", "0000"),
        ("Código de verificación: 01234567", "01234567"),
        ("Код подтверждения: 123\u{202f}456", "123456"),
        ("رمز التحقق: ٠١٢٣٤٥", "012345"),
        ("OTP: ०१२३४५", "012345"),
        (
            "Use 432109 to sign in. Your verification code expires in 10 minutes.",
            "432109",
        ),
        ("登录验证码 123456，设备编号 654321", "123456"),
        ("验证码 123456，原验证码 654321 已失效", "123456"),
        (
            "Your previous verification code was 654321. Your new verification code is 123456.",
            "123456",
        ),
        ("Verification code: 010 196, valid for 10 minutes", "010196"),
    ] {
        assert_eq!(
            plain("", text).map(|v| v.code).as_deref(),
            Some(expected),
            "{text}"
        );
    }
}

#[test]
fn independent_structure_and_visible_html_only() {
    assert_eq!(rich("Þinn lykill 010 196", "<h2><span>0</span><span>1</span><span>0</span><span>1</span><span>9</span><span>6</span></h2>").as_deref(), Some("010196"));
    assert_eq!(
        rich(
            "Verification code",
            "<div style='display:none'>654321</div><p>010196</p>"
        )
        .as_deref(),
        Some("010196")
    );
    for html in [
        "<a href='https://example.org/?token=123456'>login</a>",
        "<blockquote>OTP 123456</blockquote>",
        "<span hidden>123456</span>",
        "<script>123456</script><style>.a{color:#123456}</style>",
    ] {
        assert_eq!(rich("Verification code 123456", html), None, "{html}");
    }
    assert_eq!(rich("Order 010 196", "<h1>010196</h1>"), None);
}

#[test]
fn rejects_ambiguous_history_and_unrelated_numbers() {
    for (subject, text) in [
        ("验证码 010196", "请点击链接"),
        ("", "您的订单 123456 已发货"),
        ("", "付款金额 123456 元"),
        ("", "优惠码 SAVE20"),
        ("OTP", "Your order number is 123456"),
        ("Login code", "Phone: +1 800 123 4567"),
        ("OTP", "https://example.org/?token=123456"),
        ("", "验证码 123456 或 654321"),
        ("", "Verification code: 123456\nVerification code: 654321"),
        ("Re: OTP", "Thanks!\n> OTP 123456"),
        ("", "Thanks!\nOn Mon, Ada wrote:\nOTP 123456"),
        ("", "-- \nOTP 123456"),
        ("", "OTP: 123456789"),
        ("", "OTP: 123"),
        ("", "OTP: 2026-12-14"),
        ("", "OTP: 20261214"),
        ("", "OTP: 123.456"),
        ("OTP 123456", "OTP 654321"),
    ] {
        assert_eq!(plain(subject, text), None, "{subject} {text}");
    }
}

#[test]
fn deadline_requires_an_explicit_instant() {
    assert_eq!(
        plain("", "OTP 123456, expires at 2030-01-01T00:00:00Z")
            .unwrap()
            .expires_at,
        Some(1_893_456_000)
    );
    for hint in [
        "valid for 5 minutes",
        "有效至 2030-01-01 00:00:00",
        "expires at 2030-01-01T00:00:00Z\nexpires at 2030-01-02T00:00:00Z",
    ] {
        assert_eq!(
            plain("", &format!("OTP 123456\n{hint}"))
                .unwrap()
                .expires_at,
            None
        );
    }
}

#[test]
fn protected_subject_wins_and_limits_fail_closed() {
    let mut body = parse::empty_body(MessageId::new(2));
    body.text = Some("123456".into());
    body.protected_headers = Some(Box::new(ProtectedHeaders {
        subject: Some("OTP".into()),
        ..Default::default()
    }));
    assert_eq!(
        recognize(&body, || Ok("Order".into())).unwrap().code,
        "123456"
    );
    assert_eq!(plain("OTP", &"1".repeat(MAX_BYTES + 1)), None);
    let numbers: String = (100000..100033).map(|n| format!("{n}\n")).collect();
    assert_eq!(plain("OTP 100000", &numbers), None);
}
