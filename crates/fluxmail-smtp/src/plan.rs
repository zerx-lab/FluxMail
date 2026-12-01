//! The commands that open one mail transaction, checked against what the
//! server offers before anything goes on the wire.

use fluxmail_engine::{DsnNotify, DsnRequest, DsnReturn, Envelope, RemoteError};

use crate::body::Body;
use crate::capabilities::Capabilities;
use crate::error::protocol;

/// `MAIL FROM` and `RCPT TO` of one message.
pub(crate) struct Plan<'a> {
    /// The whole `MAIL FROM` line, line break included.
    pub(crate) mail: String,
    /// Each distinct recipient and its whole `RCPT TO` line.
    pub(crate) recipients: Vec<(&'a str, String)>,
}

impl<'a> Plan<'a> {
    /// Builds the commands for `envelope` and `body`, or says why the server
    /// cannot take the message. Nothing here touches the network, so a
    /// message refused here has not been partly sent.
    pub(crate) fn new(
        envelope: &'a Envelope,
        body: &Body<'_>,
        server: &Capabilities,
    ) -> Result<Self, RemoteError> {
        check_address(&envelope.from, true)?;
        let mut distinct: Vec<&str> = Vec::with_capacity(envelope.recipients.len());
        for recipient in &envelope.recipients {
            check_address(recipient, false)?;
            if !distinct.contains(&recipient.as_str()) {
                distinct.push(recipient);
            }
        }
        if distinct.is_empty() {
            return Err(protocol("the message has no recipients"));
        }

        let international =
            !envelope.from.is_ascii() || distinct.iter().any(|address| !address.is_ascii());
        if international && !server.smtp_utf8 {
            return Err(protocol(
                "an address has non-ASCII characters and the server does not offer SMTPUTF8",
            ));
        }
        if body.is_eight_bit() && !server.eight_bit_mime {
            return Err(protocol(
                "the message has 8-bit content and the server does not offer 8BITMIME",
            ));
        }
        if envelope.dsn.is_some() && !server.dsn {
            return Err(protocol(
                "delivery status notifications were asked for and the server does not offer DSN",
            ));
        }
        let size = u64::try_from(body.as_bytes().len()).unwrap_or(u64::MAX);
        if let Some(limit) = server.size.filter(|&limit| limit > 0)
            && size > limit
        {
            return Err(protocol(format!(
                "the message is {size} bytes and the server takes at most {limit}"
            )));
        }

        let mut mail = format!("MAIL FROM:<{}>", envelope.from);
        if server.size.is_some() {
            mail.push_str(&format!(" SIZE={size}"));
        }
        if body.is_eight_bit() {
            mail.push_str(" BODY=8BITMIME");
        }
        if international {
            mail.push_str(" SMTPUTF8");
        }
        let dsn = envelope.dsn.as_ref();
        if let Some(dsn) = dsn {
            mail.push_str(&mail_dsn(dsn));
        }
        mail.push_str("\r\n");

        let notify = dsn.map(|dsn| notify(dsn.notify)).unwrap_or_default();
        let recipients = distinct
            .into_iter()
            .map(|address| (address, format!("RCPT TO:<{address}>{notify}\r\n")))
            .collect();
        Ok(Self { mail, recipients })
    }
}

/// The `MAIL` parameters of a DSN request (RFC 3461 section 4.3).
fn mail_dsn(dsn: &DsnRequest) -> String {
    let mut parameters = String::new();
    match dsn.ret {
        Some(DsnReturn::Full) => parameters.push_str(" RET=FULL"),
        Some(DsnReturn::Headers) => parameters.push_str(" RET=HDRS"),
        None => {}
    }
    if let Some(id) = &dsn.envelope_id {
        parameters.push_str(" ENVID=");
        parameters.push_str(&xtext(id));
    }
    parameters
}

/// The `RCPT` parameter of a DSN request (RFC 3461 section 4.1); empty
/// when the request leaves the choice to the server.
fn notify(choice: DsnNotify) -> String {
    match choice {
        DsnNotify::Never => " NOTIFY=NEVER".to_owned(),
        DsnNotify::On {
            success,
            failure,
            delay,
        } => {
            let events: Vec<&str> = [(success, "SUCCESS"), (failure, "FAILURE"), (delay, "DELAY")]
                .into_iter()
                .filter_map(|(set, name)| set.then_some(name))
                .collect();
            if events.is_empty() {
                String::new()
            } else {
                format!(" NOTIFY={}", events.join(","))
            }
        }
    }
}

/// `text` as RFC 3461 `xtext`: `+` and `=` and everything outside printable
/// ASCII become `+` and two hex digits per byte.
fn xtext(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if (b'!'..=b'~').contains(&byte) && byte != b'+' && byte != b'=' {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("+{byte:02X}"));
        }
    }
    encoded
}

/// Refuses an address that would break out of its command: a line break
/// would start a command of the caller's choosing, angle brackets would end
/// the path early. `allow_empty` lets the null sender (`<>`) through.
fn check_address(address: &str, allow_empty: bool) -> Result<(), RemoteError> {
    if address.is_empty() && !allow_empty {
        return Err(protocol("a recipient address is empty"));
    }
    if address
        .chars()
        .any(|c| c.is_control() || c == '<' || c == '>')
    {
        return Err(protocol(format!("{address:?} is not a valid address")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(extensions: &[&str]) -> Capabilities {
        let mut lines = vec!["mx".to_owned()];
        lines.extend(extensions.iter().map(|line| (*line).to_owned()));
        Capabilities::parse(&crate::reply::Reply { code: 250, lines })
    }

    fn envelope(from: &str, to: &[&str]) -> Envelope {
        Envelope::new(from, to.iter().map(|a| (*a).to_owned()).collect())
    }

    fn plan_lines(envelope: &Envelope, message: &[u8], extensions: &[&str]) -> Vec<String> {
        let body = Body::new(message);
        let plan = Plan::new(envelope, &body, &server(extensions)).unwrap();
        let mut lines = vec![plan.mail.clone()];
        lines.extend(plan.recipients.iter().map(|(_, line)| line.clone()));
        lines
    }

    fn refusal(envelope: &Envelope, message: &[u8], extensions: &[&str]) -> String {
        let body = Body::new(message);
        match Plan::new(envelope, &body, &server(extensions)) {
            Ok(_) => panic!("the plan was accepted"),
            Err(error) => error.message,
        }
    }

    #[test]
    fn a_plain_message_needs_only_mail_and_rcpt() {
        let lines = plan_lines(
            &envelope("a@x.org", &["b@y.org", "c@z.org"]),
            b"hi\r\n",
            &[],
        );
        assert_eq!(
            lines,
            [
                "MAIL FROM:<a@x.org>\r\n",
                "RCPT TO:<b@y.org>\r\n",
                "RCPT TO:<c@z.org>\r\n"
            ]
        );
    }

    #[test]
    fn size_is_declared_when_the_server_offers_it() {
        let lines = plan_lines(
            &envelope("a@x.org", &["b@y.org"]),
            b"hello\r\n",
            &["SIZE 1000"],
        );
        assert_eq!(lines.first().unwrap(), "MAIL FROM:<a@x.org> SIZE=7\r\n");
        let unlimited = plan_lines(&envelope("a@x.org", &["b@y.org"]), b"hello\r\n", &["SIZE"]);
        assert_eq!(unlimited.first().unwrap(), "MAIL FROM:<a@x.org> SIZE=7\r\n");
    }

    #[test]
    fn a_message_over_the_limit_is_refused_before_anything_is_sent() {
        let message = [b'x'; 200];
        let error = refusal(&envelope("a@x.org", &["b@y.org"]), &message, &["SIZE 100"]);
        assert!(error.contains("200 bytes"), "{error}");
        assert!(error.contains("at most 100"), "{error}");
    }

    #[test]
    fn eight_bit_content_needs_the_extension() {
        let message = "caf\u{e9}\r\n".as_bytes();
        let to = envelope("a@x.org", &["b@y.org"]);
        assert_eq!(
            plan_lines(&to, message, &["8BITMIME"]).first().unwrap(),
            "MAIL FROM:<a@x.org> BODY=8BITMIME\r\n"
        );
        assert!(refusal(&to, message, &[]).contains("8BITMIME"));
    }

    #[test]
    fn international_addresses_need_the_extension() {
        let to = envelope("a@x.org", &["j\u{fc}rgen@b\u{fc}cher.example"]);
        let lines = plan_lines(&to, b"x\r\n", &["SMTPUTF8"]);
        assert_eq!(lines.first().unwrap(), "MAIL FROM:<a@x.org> SMTPUTF8\r\n");
        assert_eq!(&lines[1], "RCPT TO:<j\u{fc}rgen@b\u{fc}cher.example>\r\n");
        assert!(refusal(&to, b"x\r\n", &["8BITMIME"]).contains("SMTPUTF8"));
        let from = envelope("\u{e9}l\u{e8}ve@x.org", &["b@y.org"]);
        assert!(refusal(&from, b"x\r\n", &[]).contains("SMTPUTF8"));
    }

    #[test]
    fn dsn_parameters_follow_rfc_3461() {
        let request = DsnRequest {
            notify: DsnNotify::On {
                success: true,
                failure: true,
                delay: false,
            },
            ret: Some(DsnReturn::Headers),
            envelope_id: Some("id=1+2 x".to_owned()),
        };
        let to = envelope("a@x.org", &["b@y.org"]).with_dsn(request);
        let lines = plan_lines(&to, b"x\r\n", &["DSN"]);
        assert_eq!(
            lines,
            [
                "MAIL FROM:<a@x.org> RET=HDRS ENVID=id+3D1+2B2+20x\r\n",
                "RCPT TO:<b@y.org> NOTIFY=SUCCESS,FAILURE\r\n"
            ]
        );
        assert!(refusal(&to, b"x\r\n", &[]).contains("DSN"));
    }

    #[test]
    fn dsn_never_and_the_default_choice() {
        let never = envelope("a@x.org", &["b@y.org"]).with_dsn(DsnRequest {
            notify: DsnNotify::Never,
            ret: Some(DsnReturn::Full),
            envelope_id: None,
        });
        assert_eq!(
            plan_lines(&never, b"x\r\n", &["DSN"]),
            [
                "MAIL FROM:<a@x.org> RET=FULL\r\n",
                "RCPT TO:<b@y.org> NOTIFY=NEVER\r\n"
            ]
        );
        let server_default = envelope("a@x.org", &["b@y.org"]).with_dsn(DsnRequest {
            notify: DsnNotify::On {
                success: false,
                failure: false,
                delay: false,
            },
            ret: None,
            envelope_id: None,
        });
        assert_eq!(
            plan_lines(&server_default, b"x\r\n", &["DSN"]),
            ["MAIL FROM:<a@x.org>\r\n", "RCPT TO:<b@y.org>\r\n"]
        );
    }

    #[test]
    fn repeated_recipients_are_asked_once() {
        let lines = plan_lines(
            &envelope("a@x.org", &["b@y.org", "c@z.org", "b@y.org"]),
            b"x\r\n",
            &[],
        );
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn a_message_without_recipients_is_refused() {
        assert!(refusal(&envelope("a@x.org", &[]), b"x\r\n", &[]).contains("no recipients"));
    }

    #[test]
    fn addresses_cannot_carry_commands() {
        for bad in [
            "b@y.org>\r\nRSET",
            "b@y.org\nDATA",
            "<b@y.org>",
            "b@\0y.org",
            "",
        ] {
            let to = envelope("a@x.org", &[bad]);
            let body = Body::new(b"x\r\n");
            assert!(Plan::new(&to, &body, &server(&[])).is_err(), "{bad:?}");
        }
        let from = envelope("a@x.org\r\nRSET", &["b@y.org"]);
        assert!(Plan::new(&from, &Body::new(b"x\r\n"), &server(&[])).is_err());
    }

    #[test]
    fn the_null_sender_is_allowed() {
        let lines = plan_lines(&envelope("", &["b@y.org"]), b"x\r\n", &[]);
        assert_eq!(lines.first().unwrap(), "MAIL FROM:<>\r\n");
    }

    #[test]
    fn xtext_escapes_plus_equals_and_unprintable_bytes() {
        assert_eq!(xtext("plain-id.42"), "plain-id.42");
        assert_eq!(xtext("a+b=c d"), "a+2Bb+3Dc+20d");
        assert_eq!(xtext("\u{e9}"), "+C3+A9");
    }
}
