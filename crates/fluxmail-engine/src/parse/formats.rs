//! Messages in the formats readers meet beyond plain MIME: `format=flowed`
//! text, TNEF containers from Outlook, and delivery and read reports.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_proto::{DeliveryAction, ReceiptKind, ReportKind, ReportRecipient};

use super::tnef::build::outlook;
use super::*;

fn id() -> MessageId {
    MessageId::new(1)
}

/// `text` with CRLF line breaks, as it comes over the wire.
fn crlf(text: &str) -> String {
    text.replace('\n', "\r\n")
}

/// A message: a few header lines, then `content`, which starts with its own
/// `Content-Type`.
fn message(content: &str) -> Vec<u8> {
    crlf(&format!(
        "From: Zoe <zoe@example.org>\nTo: Ada <ada@example.com>\nSubject: Test\n\
         Date: Mon, 2 Dec 2024 10:00:00 +0000\nMessage-ID: <wire-1@example.org>\n\
         MIME-Version: 1.0\n{content}"
    ))
    .into_bytes()
}

/// A message of one `text/plain` part with `parameters` and `body`.
fn plain(parameters: &str, body: &str) -> Vec<u8> {
    message(&format!("Content-Type: text/plain; {parameters}\n\n{body}"))
}

fn lines_of(text: Option<String>) -> String {
    text.unwrap().replace("\r\n", "\n")
}

fn base64_lines(data: &[u8]) -> String {
    STANDARD
        .encode(data)
        .as_bytes()
        .chunks(76)
        .map(|line| std::str::from_utf8(line).unwrap())
        .collect::<Vec<_>>()
        .join("\r\n")
}

mod flowed {
    use super::*;

    /// `lines` with LF line breaks, the last one included.
    fn wire(lines: &[&str]) -> String {
        lines.iter().map(|line| format!("{line}\n")).collect()
    }

    #[test]
    fn a_flowed_text_is_joined_stuffing_removed_and_quotes_kept() {
        let raw = plain(
            "charset=utf-8; format=flowed",
            &wire(&[
                "Hi Ada,",
                "",
                "the plan is to meet at the station before noon and ",
                "go on from there by bus, ",
                "unless it rains.",
                "> You wrote that the meeting ",
                "> is at nine.",
                "I think it is at ten, ",
                "not at nine.",
                " From the start I knew.",
                " --",
                "-- ",
                "Zoe",
            ]),
        );
        assert_eq!(
            lines_of(body(id(), &raw).text),
            wire(&[
                "Hi Ada,",
                "",
                "the plan is to meet at the station before noon and go on from there by bus, unless it rains.",
                "> You wrote that the meeting is at nine.",
                "I think it is at ten, not at nine.",
                "From the start I knew.",
                "--",
                "-- ",
                "Zoe",
            ])
        );
    }

    #[test]
    fn delsp_takes_the_space_of_a_soft_break_away() {
        let raw = plain(
            "charset=utf-8; format=flowed; delsp=yes",
            "The quick brown fox runs to f \nar away.\nA second line.\n",
        );
        assert_eq!(
            lines_of(body(id(), &raw).text),
            "The quick brown fox runs to far away.\nA second line.\n"
        );
    }

    #[test]
    fn text_without_the_flowed_parameter_keeps_its_trailing_spaces() {
        let raw = plain("charset=utf-8", "kept \nas written\n");
        assert_eq!(lines_of(body(id(), &raw).text), "kept \nas written\n");
        let format_other = plain("charset=utf-8; format=fixed", "kept \nas written\n");
        assert_eq!(
            lines_of(body(id(), &format_other).text),
            "kept \nas written\n"
        );
    }

    #[test]
    fn flowed_text_survives_quoted_printable_and_a_non_ascii_charset() {
        // Trailing spaces are `=20` in quoted-printable, which is how most
        // servers carry flowed text.
        let raw = message(
            "Content-Type: text/plain; charset=iso-8859-1; format=flowed\n\
             Content-Transfer-Encoding: quoted-printable\n\n\
             Voici le caf=E9 que je t'ai promis=20\n\
             hier soir, avec du lait.\n",
        );
        assert_eq!(
            lines_of(body(id(), &raw).text),
            "Voici le café que je t'ai promis hier soir, avec du lait.\n"
        );
    }

    #[test]
    fn only_the_text_alternative_is_joined_and_the_html_is_left_alone() {
        let raw = message(
            "Content-Type: multipart/alternative; boundary=\"b1\"\n\n\
             --b1\n\
             Content-Type: text/plain; charset=utf-8; format=flowed\n\n\
             one two \nthree\n\
             --b1\n\
             Content-Type: text/html; charset=utf-8\n\n\
             <p>one two \nthree</p>\n\
             --b1--\n",
        );
        let body = body(id(), &raw);
        assert_eq!(lines_of(body.text), "one two three");
        assert_eq!(body.html.as_deref(), Some("<p>one two \r\nthree</p>"));
    }
}

mod tnef {
    use super::*;

    fn pdf() -> Vec<u8> {
        b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n".to_vec()
    }

    fn png() -> Vec<u8> {
        (0..=255).collect()
    }

    /// The part Outlook adds to a message sent as Rich Text.
    fn winmail(stream: &[u8]) -> String {
        format!(
            "Content-Type: application/ms-tnef; name=\"winmail.dat\"\n\
             Content-Transfer-Encoding: base64\n\
             Content-Disposition: attachment; filename=\"winmail.dat\"\n\n{}\n",
            base64_lines(stream).replace("\r\n", "\n")
        )
    }

    fn mixed(parts: &[String]) -> Vec<u8> {
        let mut content = String::from("Content-Type: multipart/mixed; boundary=\"b1\"\n\n");
        for part in parts {
            content.push_str(&format!("--b1\n{part}"));
        }
        content.push_str("--b1--\n");
        message(&content)
    }

    fn listed(raw: &[u8]) -> Vec<(String, Option<String>, String, u64, bool)> {
        body(id(), raw)
            .attachments
            .into_iter()
            .map(|attachment| {
                (
                    attachment.part.0,
                    attachment.name,
                    attachment.mime_type,
                    attachment.size,
                    attachment.inline,
                )
            })
            .collect()
    }

    #[test]
    fn an_outlook_container_lists_its_files_after_itself_and_serves_them() {
        let stream = outlook(
            None,
            None,
            &[
                ("Quarterly report.pdf", &pdf(), None),
                ("logo.png", &png(), Some("<logo@example.com>")),
            ],
        );
        let raw = mixed(&[
            "Content-Type: text/plain; charset=us-ascii\n\nPlease see the attached report.\n"
                .to_owned(),
            winmail(&stream),
        ]);
        let found = body(id(), &raw);
        assert_eq!(
            found.text.as_deref().map(str::trim),
            Some("Please see the attached report.")
        );
        assert_eq!(
            listed(&raw),
            [
                (
                    "2".to_owned(),
                    Some("winmail.dat".to_owned()),
                    "application/ms-tnef".to_owned(),
                    stream.len() as u64,
                    false
                ),
                (
                    "2.1".to_owned(),
                    Some("Quarterly report.pdf".to_owned()),
                    "application/pdf".to_owned(),
                    pdf().len() as u64,
                    false
                ),
                (
                    "2.2".to_owned(),
                    Some("logo.png".to_owned()),
                    "image/png".to_owned(),
                    png().len() as u64,
                    false
                ),
            ]
        );
        assert_eq!(
            found.attachments[2].content_id.as_deref(),
            Some("logo@example.com")
        );
        // The container stays what it was, its files come out whole.
        assert_eq!(part(&raw, &PartId("2".to_owned())), Some(stream));
        assert_eq!(part(&raw, &PartId("2.1".to_owned())), Some(pdf()));
        assert_eq!(part(&raw, &PartId("2.2".to_owned())), Some(png()));
        // The files have no parts of their own, and the stream has two files.
        assert_eq!(part(&raw, &PartId("2.3".to_owned())), None);
        assert_eq!(part(&raw, &PartId("2.1.1".to_owned())), None);
        assert_eq!(part(&raw, &PartId("1.1".to_owned())), None);
    }

    #[test]
    fn a_message_that_is_only_a_container_shows_the_html_body_it_carries() {
        let html = "<p>Hello <b>Bob</b></p><img src=\"cid:logo@example.com\">";
        let stream = outlook(
            Some("Hello Bob"),
            Some(html),
            &[("logo.png", &png(), Some("logo@example.com"))],
        );
        let raw = message(&winmail(&stream));
        let found = body(id(), &raw);
        assert_eq!(found.html.as_deref(), Some(html));
        assert_eq!(found.text.as_deref(), Some("Hello Bob"));
        let files = listed(&raw);
        assert_eq!(files.len(), 2, "{files:?}");
        assert_eq!(files[0].0, "1");
        // The HTML refers to the image by its content id: it is shown inline.
        assert_eq!(files[1].0, "1.1");
        assert!(files[1].4);
        assert_eq!(part(&raw, &PartId("1.1".to_owned())), Some(png()));
    }

    #[test]
    fn a_container_body_without_html_gives_the_text_and_text_wins_over_a_container() {
        let stream = outlook(Some("Rich text replacement"), None, &[]);
        let only = message(&winmail(&stream));
        let found = body(id(), &only);
        assert_eq!(found.text.as_deref(), Some("Rich text replacement"));
        assert_eq!(found.html, None);
        assert_eq!(listed(&only).len(), 1);

        let with_text = mixed(&[
            "Content-Type: text/plain\n\nWhat the sender typed.\n".to_owned(),
            winmail(&stream),
        ]);
        assert_eq!(
            body(id(), &with_text).text.as_deref().map(str::trim),
            Some("What the sender typed.")
        );
    }

    #[test]
    fn a_container_served_as_octet_stream_is_read_by_its_name() {
        let stream = outlook(None, None, &[("notes.txt", b"inside", None)]);
        let raw = mixed(&[
            "Content-Type: text/plain\n\nSee the file.\n".to_owned(),
            format!(
                "Content-Type: application/octet-stream; name=\"WINMAIL.DAT\"\n\
                 Content-Transfer-Encoding: base64\n\n{}\n",
                base64_lines(&stream).replace("\r\n", "\n")
            ),
        ]);
        let files = listed(&raw);
        assert_eq!(files.len(), 2, "{files:?}");
        assert_eq!(files[1].1.as_deref(), Some("notes.txt"));
        assert_eq!(files[1].2, "text/plain");
        assert_eq!(
            part(&raw, &PartId("2.1".to_owned())),
            Some(b"inside".to_vec())
        );
    }

    #[test]
    fn a_damaged_container_stays_one_attachment() {
        let raw = mixed(&[
            "Content-Type: text/plain\n\nHello\n".to_owned(),
            winmail(b"this is not a TNEF stream at all"),
        ]);
        let files = listed(&raw);
        assert_eq!(files.len(), 1, "{files:?}");
        assert_eq!(files[0].0, "2");
        assert_eq!(part(&raw, &PartId("2.1".to_owned())), None);
    }
}

mod reports {
    use super::*;

    fn dsn_message() -> Vec<u8> {
        // A bounce as Postfix writes it.
        crlf(
            "Return-Path: <>\n\
             From: MAILER-DAEMON@mail.example.org (Mail Delivery System)\n\
             To: ada@example.com\n\
             Subject: Undelivered Mail Returned to Sender\n\
             Date: Sun,  1 Dec 2024 10:11:13 +0000 (UTC)\n\
             Message-Id: <20241201101113.5C2A81B0A@mail.example.org>\n\
             MIME-Version: 1.0\n\
             Content-Type: multipart/report; report-type=delivery-status;\n\
             \tboundary=\"5C2A81B0A.1733047873/mail.example.org\"\n\
             Content-Transfer-Encoding: 8bit\n\
             \n\
             This is a MIME-encapsulated message.\n\
             \n\
             --5C2A81B0A.1733047873/mail.example.org\n\
             Content-Description: Notification\n\
             Content-Type: text/plain; charset=utf-8\n\
             Content-Transfer-Encoding: 8bit\n\
             \n\
             This is the mail system at host mail.example.org.\n\
             \n\
             I'm sorry to have to inform you that your message could not\n\
             be delivered to one or more recipients. It's attached below.\n\
             \n\
             <bob@example.net>: host mx.example.net[192.0.2.25] said: 550 5.1.1\n\
             \x20   <bob@example.net>: Recipient address rejected: User unknown in virtual\n\
             \x20   mailbox table (in reply to RCPT TO command)\n\
             \n\
             --5C2A81B0A.1733047873/mail.example.org\n\
             Content-Description: Delivery report\n\
             Content-Type: message/delivery-status\n\
             \n\
             Reporting-MTA: dns; mail.example.org\n\
             X-Postfix-Queue-ID: 5C2A81B0A\n\
             X-Postfix-Sender: rfc822; ada@example.com\n\
             Arrival-Date: Sun,  1 Dec 2024 10:11:12 +0000 (UTC)\n\
             \n\
             Final-Recipient: rfc822; bob@example.net\n\
             Original-Recipient: rfc822;bob@example.net\n\
             Action: failed\n\
             Status: 5.1.1\n\
             Remote-MTA: dns; mx.example.net\n\
             Diagnostic-Code: smtp; 550 5.1.1 <bob@example.net>: Recipient address rejected:\n\
             \x20   User unknown in virtual mailbox table\n\
             \n\
             --5C2A81B0A.1733047873/mail.example.org\n\
             Content-Description: Undelivered Message Headers\n\
             Content-Type: text/rfc822-headers\n\
             Content-Transfer-Encoding: 8bit\n\
             \n\
             Return-Path: <ada@example.com>\n\
             Received: from [192.0.2.7] (unknown [192.0.2.7])\n\
             \x20   by mail.example.org (Postfix) with ESMTPSA id 5C2A81B0A\n\
             From: Ada <ada@example.com>\n\
             To: bob@example.net\n\
             Subject: Lunch\n\
             Message-ID: <sent-7@example.com>\n\
             \n\
             --5C2A81B0A.1733047873/mail.example.org--\n",
        )
        .into_bytes()
    }

    fn recipient(address: &str) -> ReportRecipient {
        ReportRecipient {
            address: address.to_owned(),
            original_recipient: None,
            action: None,
            status: None,
            diagnostic: None,
            remote_server: None,
            retry_until: None,
            disposition: None,
        }
    }

    #[test]
    fn a_postfix_bounce_reports_the_refusal_of_each_address() {
        let found = body(id(), &dsn_message());
        let report = found.report.unwrap();
        assert_eq!(report.kind, ReportKind::Delivery);
        assert_eq!(report.reporter.as_deref(), Some("mail.example.org"));
        assert_eq!(
            report.original_message_id.as_deref(),
            Some("sent-7@example.com")
        );
        assert_eq!(
            report.recipients,
            [ReportRecipient {
                original_recipient: Some("bob@example.net".to_owned()),
                action: Some(DeliveryAction::Failed),
                status: Some("5.1.1".to_owned()),
                diagnostic: Some(
                    "smtp; 550 5.1.1 <bob@example.net>: Recipient address rejected: \
                     User unknown in virtual mailbox table"
                        .to_owned()
                ),
                remote_server: Some("mx.example.net".to_owned()),
                ..recipient("bob@example.net")
            }]
        );
        // What a person reads is still the explanation.
        let text = found.text.unwrap();
        assert!(
            text.starts_with("This is the mail system at host mail.example.org."),
            "{text}"
        );
        assert!(text.contains("User unknown in virtual"), "{text}");
    }

    #[test]
    fn a_delayed_notice_says_until_when_the_server_keeps_trying() {
        let raw = message(
            "Content-Type: multipart/report; report-type=delivery-status; boundary=\"r1\"\n\n\
             --r1\n\
             Content-Type: text/plain\n\n\
             Delivery is delayed.\n\
             --r1\n\
             Content-Type: message/delivery-status\n\n\
             Reporting-MTA: dns; mail.example.org\n\n\
             Final-Recipient: rfc822; carol@example.net\n\
             Action: delayed\n\
             Status: 4.4.1 (connection timed out)\n\
             Will-Retry-Until: Fri, 06 Dec 2024 10:11:12 +0000 (UTC)\n\
             \n\
             Final-Recipient: rfc822; dave@example.net\n\
             Action: failed\n\
             Status: 5.2.2\n\
             --r1--\n",
        );
        let report = body(id(), &raw).report.unwrap();
        assert_eq!(report.original_message_id, None);
        assert_eq!(report.recipients.len(), 2);
        assert_eq!(
            report.recipients[0],
            ReportRecipient {
                action: Some(DeliveryAction::Delayed),
                status: Some("4.4.1".to_owned()),
                // 2024-12-06 10:11:12 UTC.
                retry_until: Some(1_733_479_872),
                ..recipient("carol@example.net")
            }
        );
        assert_eq!(report.recipients[1].action, Some(DeliveryAction::Failed));
        assert_eq!(report.recipients[1].status.as_deref(), Some("5.2.2"));
    }

    #[test]
    fn a_gmail_read_receipt_says_who_displayed_which_message() {
        let raw = crlf(
            "From: Bob <bob@gmail.com>\n\
             To: ada@example.com\n\
             Subject: Read: Lunch\n\
             Date: Mon, 2 Dec 2024 12:30:00 +0000\n\
             Message-ID: <CAMDN7z@mail.gmail.com>\n\
             In-Reply-To: <orig-1@example.com>\n\
             MIME-Version: 1.0\n\
             Content-Type: multipart/report; report-type=disposition-notification;\n\
             \x20boundary=\"000000000000a1b2c3\"\n\
             \n\
             --000000000000a1b2c3\n\
             Content-Type: text/plain; charset=\"UTF-8\"\n\
             \n\
             The message sent on Mon, 2 Dec 2024 10:00:00 +0000 to Bob with subject \"Lunch\" has been displayed.\n\
             This is no guarantee that the message has been read or understood.\n\
             \n\
             --000000000000a1b2c3\n\
             Content-Type: message/disposition-notification\n\
             \n\
             Reporting-UA: mail.google.com; Gmail\n\
             Original-Recipient: rfc822;bob@gmail.com\n\
             Final-Recipient: rfc822; bob@gmail.com\n\
             Original-Message-ID: <orig-1@example.com>\n\
             Disposition: manual-action/MDN-sent-manually; displayed\n\
             \n\
             --000000000000a1b2c3--\n",
        )
        .into_bytes();
        let report = body(id(), &raw).report.unwrap();
        assert_eq!(report.kind, ReportKind::Receipt);
        assert_eq!(report.reporter.as_deref(), Some("mail.google.com; Gmail"));
        assert_eq!(
            report.original_message_id.as_deref(),
            Some("orig-1@example.com")
        );
        assert_eq!(report.recipients.len(), 1);
        let receipt = &report.recipients[0];
        assert_eq!(receipt.address, "bob@gmail.com");
        assert_eq!(receipt.original_recipient.as_deref(), Some("bob@gmail.com"));
        let disposition = receipt.disposition.as_ref().unwrap();
        assert_eq!(disposition.kind, ReceiptKind::Displayed);
        assert!(!disposition.automatic);
        assert!(disposition.modifiers.is_empty());
        assert_eq!((receipt.action, receipt.status.as_deref()), (None, None));
    }

    #[test]
    fn an_automatic_receipt_with_modifiers_says_so() {
        let raw = message(
            "Content-Type: multipart/report; report-type=disposition-notification; boundary=\"m1\"\n\n\
             --m1\n\
             Content-Type: text/plain\n\n\
             Auto.\n\
             --m1\n\
             Content-Type: message/disposition-notification\n\n\
             Reporting-UA: mx.example.org; Exchange\n\
             Final-Recipient: rfc822; bob@example.org\n\
             Disposition: automatic-action/MDN-sent-automatically; deleted/error,warning\n\
             --m1--\n",
        );
        let report = body(id(), &raw).report.unwrap();
        let disposition = report.recipients[0].disposition.clone().unwrap();
        assert_eq!(disposition.kind, ReceiptKind::Deleted);
        assert!(disposition.automatic);
        assert_eq!(disposition.modifiers, ["error", "warning"]);
        assert_eq!(report.original_message_id, None);
    }

    #[test]
    fn only_a_report_with_a_status_naming_an_address_is_a_report() {
        // A bounce forwarded as an attachment is not the message's own.
        let forwarded = message(&format!(
            "Content-Type: multipart/mixed; boundary=\"f1\"\n\n\
             --f1\nContent-Type: text/plain\n\nSee below.\n\
             --f1\nContent-Type: message/rfc822\n\n{}\n--f1--\n",
            String::from_utf8(dsn_message())
                .unwrap()
                .replace("\r\n", "\n")
        ));
        assert_eq!(body(id(), &forwarded).report, None);

        // A multipart/report without status fields.
        let bare = message(
            "Content-Type: multipart/report; report-type=delivery-status; boundary=\"r1\"\n\n\
             --r1\nContent-Type: text/plain\n\nNothing more.\n--r1--\n",
        );
        assert_eq!(body(id(), &bare).report, None);

        // A status that names no address.
        let nameless = message(
            "Content-Type: multipart/report; report-type=delivery-status; boundary=\"r1\"\n\n\
             --r1\nContent-Type: text/plain\n\nx\n\
             --r1\nContent-Type: message/delivery-status\n\nReporting-MTA: dns; a.example\n\
             --r1--\n",
        );
        assert_eq!(body(id(), &nameless).report, None);
        assert_eq!(body(id(), &plain("charset=utf-8", "hi")).report, None);
    }

    #[test]
    fn a_report_is_read_from_the_parts_of_a_heavy_message_too() {
        fn leaf(subtype_of: &str, params: &[(&str, &str)]) -> Structure {
            let (media, subtype) = subtype_of.split_once('/').unwrap();
            Structure {
                media_type: media.to_owned(),
                subtype: subtype.to_owned(),
                params: params
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                    .collect(),
                id: None,
                disposition: None,
                encoding: "7bit".to_owned(),
                size: 100,
                children: Vec::new(),
            }
        }
        let mut report = leaf(
            "multipart/report",
            &[("report-type", "delivery-status"), ("boundary", "r1")],
        );
        report.children = vec![
            leaf("text/plain", &[("charset", "utf-8")]),
            leaf("message/delivery-status", &[]),
            leaf("application/zip", &[("name", "huge.zip")]),
        ];
        // The status is wanted with the text, the attachment is not.
        assert_eq!(body_sections(&report), ["1", "2"]);

        let status = "Reporting-MTA: dns; mail.example.org\r\n\r\n\
                      Final-Recipient: rfc822; bob@example.net\r\n\
                      Action: failed\r\nStatus: 5.1.1\r\n";
        let fetched = |section: &str| match section {
            "1" => Some(b"Could not be delivered.".as_slice()),
            "2" => Some(status.as_bytes()),
            _ => None,
        };
        let header = b"From: MAILER-DAEMON@mail.example.org\r\nSubject: Returned\r\n";
        let found = body_from_structure(id(), header, &report, fetched);
        let report = found.report.unwrap();
        assert_eq!(report.reporter.as_deref(), Some("mail.example.org"));
        assert_eq!(report.recipients[0].address, "bob@example.net");
        assert_eq!(report.recipients[0].action, Some(DeliveryAction::Failed));
    }
}
