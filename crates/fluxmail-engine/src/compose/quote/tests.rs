use fluxmail_proto::{Correspondent, QuoteLabels, QuoteStyle, SignaturePosition};

use super::*;

fn person(name: Option<&str>, address: &str) -> Correspondent {
    Correspondent {
        name: name.map(str::to_owned),
        address: address.to_owned(),
    }
}

fn style() -> QuoteStyle {
    QuoteStyle {
        attribution: "On {date}, {name} <{address}> wrote ({{{subject}}}):".to_owned(),
        forward_banner: "---------- Forwarded ----------".to_owned(),
        labels: QuoteLabels {
            from: "From".to_owned(),
            date: "Date".to_owned(),
            subject: "Subject".to_owned(),
            to: "To".to_owned(),
            cc: "Cc".to_owned(),
        },
        utc_offset_minutes: 480,
    }
}

// 2026-12-03 07:30:00 UTC
const DATE: i64 = 1_796_283_000;

#[test]
fn the_attribution_fills_in_the_message_in_the_clients_offset() {
    let bob = person(Some("Bob"), "bob@example.org");
    let original = Original {
        from: Some(&bob),
        to: &[],
        cc: &[],
        subject: "Plans",
        date: DATE,
    };
    assert_eq!(
        expand(&style().attribution, &original, 480),
        "On 2026-12-03 15:30 +08:00, Bob <bob@example.org> wrote ({Plans}):"
    );
    assert_eq!(
        expand("{date}|{from}|{unknown}|{open", &original, -90),
        "2026-12-03 06:00 -01:30|Bob <bob@example.org>|{unknown}|{open"
    );
    assert_eq!(
        expand(
            "{name}",
            &Original {
                from: None,
                ..original
            },
            0
        ),
        ""
    );
}

#[test]
fn a_subject_gets_its_marker_once() {
    assert_eq!(reply_subject("Plans"), "Re: Plans");
    assert_eq!(reply_subject("Re: Plans"), "Re: Plans");
    assert_eq!(reply_subject("AW: Plans"), "AW: Plans");
    assert_eq!(reply_subject("回复：Plans"), "回复：Plans");
    assert_eq!(reply_subject("Fwd: Plans"), "Re: Fwd: Plans");
    assert_eq!(forward_subject("Plans"), "Fwd: Plans");
    assert_eq!(forward_subject("Fwd: Plans"), "Fwd: Plans");
    assert_eq!(forward_subject("转发：Plans"), "转发：Plans");
    assert_eq!(forward_subject("Re: Plans"), "Fwd: Re: Plans");
}

#[test]
fn text_is_quoted_line_by_line_and_nested_quotes_deepen() {
    assert_eq!(
        quote_text("\r\n\r\nHello\r\n\r\n> earlier\r\n>> older\r\nBye  \r\n\r\n"),
        "> Hello\n>\n>> earlier\n>>> older\n> Bye"
    );
    assert_eq!(quote_text(""), "");
}

#[test]
fn an_inline_forward_lists_the_originals_header_lines() {
    let bob = person(Some("Bob"), "bob@example.org");
    let ada = [person(None, "ada@example.com")];
    let cc = [person(Some("Eve"), "eve@example.net")];
    let original = Original {
        from: Some(&bob),
        to: &ada,
        cc: &cc,
        subject: "Plans",
        date: DATE,
    };
    assert_eq!(
        forward_text(&style(), &original, "\nBody\n"),
        "---------- Forwarded ----------\nFrom: Bob <bob@example.org>\nDate: 2026-12-03 15:30 +08:00\nSubject: Plans\nTo: ada@example.com\nCc: Eve <eve@example.net>\n\nBody"
    );
    let html = forward_html(&style(), &original, "<p>Body</p>");
    assert!(
        html.contains("From: Bob &lt;bob@example.org&gt;<br>"),
        "{html}"
    );
    assert!(html.ends_with("<p>Body</p>"));
}

#[test]
fn the_signature_goes_above_or_below_the_quote() {
    let sig = Some("-- \nAda");
    assert_eq!(
        arrange_text("> q", sig, SignaturePosition::Above),
        "\n\n-- \nAda\n\n> q"
    );
    assert_eq!(
        arrange_text("> q", sig, SignaturePosition::Below),
        "\n\n> q\n\n-- \nAda"
    );
    assert_eq!(
        arrange_text("> q", None, SignaturePosition::Above),
        "\n\n> q"
    );
    assert_eq!(
        arrange_html(
            "<b>q</b>",
            Some("<p>-- <br>Ada</p>"),
            SignaturePosition::Above
        ),
        "<p><br></p><p>-- <br>Ada</p><b>q</b>"
    );
    assert_eq!(
        arrange_html(
            "<b>q</b>",
            Some("<p>-- <br>Ada</p>"),
            SignaturePosition::Below
        ),
        "<p><br></p><b>q</b><p>-- <br>Ada</p>"
    );
}

#[test]
fn an_attached_message_is_named_after_its_subject() {
    assert_eq!(attachment_name("Plans: Q1/Q2?"), "Plans Q1 Q2.eml");
    assert_eq!(attachment_name("  ...  "), "message.eml");
    assert_eq!(attachment_name(""), "message.eml");
}
