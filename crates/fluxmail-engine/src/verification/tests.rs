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
fn a_name_with_digits_in_the_line_above_is_not_the_code() {
    for (subject, label) in [
        ("Verify your identity", "Your Auth0 verification code is:"),
        ("Your verification code", "Your Auth0 verification code is:"),
        (
            "Your Auth0 verification code",
            "Your Auth0 verification code is",
        ),
        ("登录提醒", "12306登录验证码："),
        ("12306登录验证码", "12306登录验证码："),
    ] {
        let text = plain(subject, &format!("{label}\n\n482913\n")).map(|found| found.code);
        assert_eq!(text.as_deref(), Some("482913"), "{subject} / {label}");
        let html = rich(subject, &format!("<p>{label}</p><p>482913</p>"));
        assert_eq!(html.as_deref(), Some("482913"), "{subject} / {label}");
    }
    // A code before a colon stays one when no other code follows.
    for next in ["https://example.org/verify", "482913"] {
        let found = plain(
            "Your verification code",
            &format!("Enter 482913 as your verification code here:\n{next}\n"),
        );
        assert_eq!(found.map(|found| found.code).as_deref(), Some("482913"));
    }
}

#[test]
fn a_year_or_a_name_with_a_number_is_a_code_only_where_it_is_called_one() {
    for (subject, text) in [
        (
            "Changes to your account",
            "From May 2025 you will need a passcode to sign in to Acme.",
        ),
        (
            "You need a passcode from May 2025",
            "From May 2025 you will need a passcode to sign in to Acme.",
        ),
        ("Changes to your account", "Use Auth0 to log in to Acme."),
        ("", "从 2025年起登录需要验证码"),
    ] {
        assert_eq!(plain(subject, text), None, "{subject} / {text}");
    }
    for (subject, text, expected) in [
        ("", "Your verification code is 2026", "2026"),
        ("", "Your Acme passcode: 2026", "2026"),
        ("", "2026 is your Acme verification code", "2026"),
        ("", "验证码 2026，十分钟内有效", "2026"),
        ("", "認証コードは2026です", "2026"),
        ("", "Código de verificación: 2026", "2026"),
        ("", "Your verification code: Abcd12", "Abcd12"),
        (
            "Your Acme login code",
            "Enter this to sign in:\n2026",
            "2026",
        ),
        ("Your Acme login code is 2025", "Your code is 2025", "2025"),
        // Beside the code, neither makes it doubtful.
        (
            "You need a passcode from May 2025",
            "From May 2025 you will need a passcode to sign in.\nYour verification code is 482913",
            "482913",
        ),
    ] {
        assert_eq!(
            plain(subject, text).map(|found| found.code).as_deref(),
            Some(expected),
            "{subject} / {text}"
        );
    }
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

fn exposed(subject: &str, preview: &str, text: &str) -> CodeExposure {
    let mut body = parse::empty_body(MessageId::new(1));
    body.text = Some(text.into());
    body.verification_code = recognize(&body, || Ok(subject.into())).map(Box::new);
    exposure(&body, subject, Some(preview))
}

#[test]
fn what_may_be_a_code_is_withheld_where_none_is_offered() {
    for (subject, text) in [
        ("验证码 010196", "请点击链接"),
        ("", "验证码 123456 或 654321"),
        ("", "Verification code: 123456 654321"),
        ("OTP 123456", "OTP 654321"),
        ("G-482913 is your Google verification code", "Welcome"),
        ("Your code is 482913", "Welcome"),
        ("Your code: K7Q-9PL2", "Welcome"),
        ("认证：４８２９１３", "您的验证码在主题中"),
        // Only the text says what the number is.
        (
            "482913",
            "Use it to sign in.\nIt is your one-time password.",
        ),
    ] {
        assert_eq!(plain(subject, text), None, "{subject} {text}");
        assert_eq!(
            exposed(subject, text, text),
            CodeExposure::Possible,
            "{subject} {text}"
        );
    }
    assert_eq!(
        exposed("Sign in", "", "Your verification code is 482913"),
        CodeExposure::Recognized
    );
}

#[test]
fn numbers_without_a_word_of_codes_stay_visible() {
    for (subject, text) in [
        ("Report 2026", "The figures for 2026 are in."),
        ("Order 123456 shipped", "It arrives on 2026-12-24."),
        ("Promo code SAVE2026", "Ends on Friday."),
        ("Verification code", "Open the app to see it, 24/7."),
    ] {
        assert_eq!(
            exposed(subject, text, text),
            CodeExposure::None,
            "{subject} {text}"
        );
    }
}

#[test]
fn a_text_too_long_to_read_withholds_what_may_be_a_code() {
    let mut body = parse::empty_body(MessageId::new(1));
    body.html = Some("a".repeat(MAX_BYTES + 1));
    assert_eq!(exposure(&body, "482913", None), CodeExposure::Possible);
    assert_eq!(exposure(&body, "Hello", None), CodeExposure::None);
    // HTML is read as it shows, not as it is written.
    body.html = Some("<p>Your one-<b>time</b> code</p>".into());
    assert_eq!(exposure(&body, "482913", None), CodeExposure::Possible);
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
