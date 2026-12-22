use super::*;

fn receiving() -> Vec<String> {
    vec!["imap.recv.test".to_owned()]
}

fn border_of(headers: &str) -> Option<Border> {
    border_confirmed(headers, &|_, _| Some(false))
}

fn border_confirmed(headers: &str, confirm: &Confirm<'_>) -> Option<Border> {
    let raw = format!("{headers}From: ada@example.test\r\nSubject: x\r\n\r\nbody\r\n");
    let message = Message::parse(raw.as_bytes()).unwrap();
    block(&message, &receiving(), confirm).border
}

const RETURN_PATH: &str = "Return-Path: <ada@example.test>\r\n";
const BORDER: &str = "Received: from relay.example.net (relay.example.net [192.0.2.5])\r\n\tby mx.recv.test (Postfix) with ESMTPS id 1; Tue, 01 Dec 2026 10:00:01 +0000\r\n";

#[test]
fn the_border_hop_names_the_client_its_helo_and_the_envelope_sender() {
    let found = border_of(&format!("{RETURN_PATH}{BORDER}")).unwrap();
    assert_eq!(found.ip, "192.0.2.5".parse::<IpAddr>().unwrap());
    assert_eq!(found.helo.as_deref(), Some("relay.example.net"));
    assert_eq!(
        found.return_path,
        Some(ReturnPath::Address("ada@example.test".to_owned()))
    );
}

#[test]
fn a_hop_from_a_host_dns_confirms_is_internal_and_a_claimed_name_is_the_border() {
    // mx2 received the message from mx1, which has a public address; mx1 took
    // it from the outside.
    let internal = "Received: from mx1.recv.test (mx1.recv.test [203.0.113.10])\r\n\tby mx2.recv.test with ESMTP id 2; Tue, 01 Dec 2026 10:00:02 +0000\r\n";
    let outside = "Received: from relay.example.net (relay.example.net [192.0.2.5])\r\n\tby mx1.recv.test with ESMTP id 1; Tue, 01 Dec 2026 10:00:01 +0000\r\n";
    let headers = format!("{RETURN_PATH}{internal}{outside}");
    let mx1 = "203.0.113.10".parse::<IpAddr>().unwrap();
    let found = border_confirmed(&headers, &|name, ip| {
        Some(name == "mx1.recv.test" && ip == mx1)
    })
    .unwrap();
    assert_eq!(found.ip, "192.0.2.5".parse::<IpAddr>().unwrap());
    // The same fields from a client that only claims the name: the hop below
    // is the client's invention.
    assert_eq!(border_of(&headers).unwrap().ip, mx1);
    // While DNS does not answer, nobody can tell.
    assert_eq!(border_confirmed(&headers, &|_, _| None), None);
}

#[test]
fn hops_inside_the_infrastructure_are_recognized_by_how_they_were_made() {
    for internal in [
        // Fastmail: private addresses and host names of no public domain.
        "Received: from compute1.internal (compute1.nyi.internal [10.202.2.41])\r\n\tby sloti1n01 (Cyrus 3.9) with LMTPA; Tue, 01 Dec 2026 10:00:03 +0000\r\n",
        // Dovecot, handed over on a local socket.
        "Received: from mx.recv.test\r\n\tby mx.recv.test with LMTP\r\n\tid 1; Tue, 01 Dec 2026 10:00:03 +0000\r\n",
        // A content filter that put the message back through sendmail.
        "Received: by mx.recv.test (Postfix, from userid 5001)\r\n\tid 2; Tue, 01 Dec 2026 10:00:03 +0000\r\n",
        "Received: from localhost (localhost [127.0.0.1])\r\n\tby mx.recv.test (Postfix) with ESMTP id 3; Tue, 01 Dec 2026 10:00:03 +0000\r\n",
    ] {
        let found = border_of(&format!("{RETURN_PATH}{internal}{BORDER}")).unwrap();
        assert_eq!(
            found.ip,
            "192.0.2.5".parse::<IpAddr>().unwrap(),
            "{internal}"
        );
    }
}

#[test]
fn hops_the_sender_wrote_below_the_border_are_never_read() {
    let forged = "Received: from mail.bank.test (mail.bank.test [198.51.100.9])\r\n\tby mx.recv.test with ESMTP id 9; Tue, 01 Dec 2026 09:00:00 +0000\r\n";
    let found = border_of(&format!("{RETURN_PATH}{BORDER}{forged}")).unwrap();
    assert_eq!(found.ip, "192.0.2.5".parse::<IpAddr>().unwrap());
    // A border server that does not say who the client was ends the block too.
    let silent = "Received: by mx.recv.test with ESMTP id 7; Tue, 01 Dec 2026 10:00:01 +0000\r\n";
    assert_eq!(border_of(&format!("{RETURN_PATH}{silent}{forged}")), None);
}

#[test]
fn the_time_of_receipt_is_that_of_the_infrastructures_lowest_hop() {
    let received_at = |headers: &str| {
        let raw = format!("{headers}From: ada@example.test\r\n\r\nbody\r\n");
        let message = Message::parse(raw.as_bytes()).unwrap();
        block(&message, &receiving(), &unconfirmed).received_at()
    };
    let internal = "Received: by 10.0.0.5 with SMTP id 3; Tue, 01 Dec 2026 10:00:03 +0000\r\n";
    let forged = "Received: from a.example.org (a.example.org [198.51.100.9])\r\n\tby mx.recv.test with SMTP; Sun, 01 Nov 2026 10:00:00 +0000\r\n";
    assert_eq!(
        received_at(&format!("{internal}{BORDER}{forged}")),
        Some(1_796_119_201)
    );
    assert_eq!(
        received_at(&format!(
            "Received: by mx.recv.test with ESMTP id 7;\r\n\tTue, 01 Dec 2026\r\n\t12:00:01 +0200 (EET)\r\n{forged}"
        )),
        Some(1_796_119_201)
    );
    let upstream =
        "Received: from a by relay.example.net with SMTP; Tue, 01 Dec 2026 10:00:00 +0000\r\n";
    assert_eq!(received_at(upstream), None);
    assert_eq!(
        received_at("Received: by mx.recv.test; yesterday\r\n"),
        None
    );
}

#[test]
fn a_hop_by_an_address_neither_ends_the_block_nor_is_the_border() {
    let internal = "Received: by 10.0.0.5 with SMTP id 3; Tue, 01 Dec 2026 10:00:03 +0000\r\n";
    let found = border_of(&format!("{RETURN_PATH}{internal}{BORDER}")).unwrap();
    assert_eq!(found.ip, "192.0.2.5".parse::<IpAddr>().unwrap());
}

#[test]
fn hops_written_upstream_are_never_read() {
    let upstream = "Received: from origin.example.org (origin.example.org [198.51.100.9])\r\n\tby relay.example.net with SMTP; Tue, 01 Dec 2026 10:00:00 +0000\r\n";
    let found = border_of(&format!("{RETURN_PATH}{BORDER}{upstream}")).unwrap();
    assert_eq!(found.ip, "192.0.2.5".parse::<IpAddr>().unwrap());
    // Without a hop of the infrastructure on top there is no border.
    assert_eq!(border_of(&format!("{upstream}{BORDER}")), None);
}

#[test]
fn a_return_path_the_sender_could_have_written_is_not_read() {
    // Below the border hop: the sender's own header field.
    let found = border_of(&format!("{BORDER}{RETURN_PATH}")).unwrap();
    assert_eq!(found.return_path, None);
}

#[test]
fn a_bounce_has_a_null_return_path() {
    let found = border_of(&format!("Return-Path: <>\r\n{BORDER}")).unwrap();
    assert_eq!(found.return_path, Some(ReturnPath::Null));
}

#[test]
fn a_return_path_that_is_no_address_is_ignored() {
    for value in [
        "<@relay:ada@example.test>",
        "ada@example.test",
        "<ada>",
        "<>x",
    ] {
        let found = border_of(&format!("Return-Path: {value}\r\n{BORDER}")).unwrap();
        assert_eq!(found.return_path, None, "{value}");
    }
}

#[test]
fn the_client_address_is_read_from_the_forms_servers_write() {
    for (hop, ip, helo) in [
        (
            "Received: from mail.example.net (mail.example.net [IPv6:2001:db8::25]) by mx.recv.test with ESMTP; Tue, 01 Dec 2026 10:00:01 +0000\r\n",
            "2001:db8::25",
            Some("mail.example.net"),
        ),
        (
            "Received: from [192.0.2.7] (helo-less) by mx.recv.test with ESMTP; Tue, 01 Dec 2026 10:00:01 +0000\r\n",
            "192.0.2.7",
            None,
        ),
        (
            "Received: from unknown (HELO client.example.net) (192.0.2.8) by mx.recv.test with SMTP; Tue, 01 Dec 2026 10:00:01 +0000\r\n",
            "192.0.2.8",
            Some("client.example.net"),
        ),
        (
            "Received: from client.example.net (192.0.2.9) by mx.recv.test with Microsoft SMTP Server; Tue, 01 Dec 2026 10:00:01 +0000\r\n",
            "192.0.2.9",
            Some("client.example.net"),
        ),
        (
            "Received: from client.example.net ([192.0.2.10]:49152) by mx.recv.test with ESMTP; Tue, 01 Dec 2026 10:00:01 +0000\r\n",
            "192.0.2.10",
            Some("client.example.net"),
        ),
    ] {
        let found = border_of(&format!("{RETURN_PATH}{hop}")).unwrap();
        assert_eq!(found.ip, ip.parse::<IpAddr>().unwrap(), "{hop}");
        assert_eq!(found.helo.as_deref(), helo, "{hop}");
    }
}

#[test]
fn an_address_the_client_gives_as_its_name_is_not_its_address() {
    for hop in [
        "Received: from unknown (HELO 10.0.0.1) (192.0.2.8) by mx.recv.test with SMTP; Tue, 01 Dec 2026 10:00:01 +0000\r\n",
        "Received: from 192.0.2.8 (EHLO 10.0.0.1) by mx.recv.test with SMTP; Tue, 01 Dec 2026 10:00:01 +0000\r\n",
        "Received: from [10.0.0.1] (10.0.0.1 [192.0.2.8]) by mx.recv.test with SMTP; Tue, 01 Dec 2026 10:00:01 +0000\r\n",
    ] {
        let found = border_of(&format!("{RETURN_PATH}{hop}")).unwrap();
        assert_eq!(found.ip, "192.0.2.8".parse::<IpAddr>().unwrap(), "{hop}");
    }
}

#[test]
fn a_client_on_a_private_network_cannot_be_checked() {
    for client in [
        "10.1.2.3",
        "192.168.0.4",
        "127.0.0.1",
        "169.254.1.1",
        "fc00::1",
        "::1",
    ] {
        let hop = format!(
            "Received: from relay.example.net (relay.example.net [{client}]) by mx.recv.test with ESMTP; Tue, 01 Dec 2026 10:00:01 +0000\r\n"
        );
        assert_eq!(border_of(&format!("{RETURN_PATH}{hop}")), None, "{client}");
    }
}

#[test]
fn a_hop_without_a_from_clause_names_no_client() {
    let hop = "Received: by mx.recv.test with ESMTP id 7; Tue, 01 Dec 2026 10:00:01 +0000\r\n";
    assert_eq!(border_of(&format!("{RETURN_PATH}{hop}")), None);
}

#[test]
fn a_from_word_inside_a_comment_is_not_the_clause() {
    let hop = "Received: (from root@localhost) by mx.recv.test with ESMTP; Tue, 01 Dec 2026 10:00:01 +0000\r\n";
    assert_eq!(border_of(&format!("{RETURN_PATH}{hop}")), None);
}
