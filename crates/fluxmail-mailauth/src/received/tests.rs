use super::*;

fn receiving() -> Vec<String> {
    vec!["imap.recv.test".to_owned()]
}

fn border_of(headers: &str) -> Option<Border> {
    let raw = format!("{headers}From: ada@example.test\r\nSubject: x\r\n\r\nbody\r\n");
    let message = Message::parse(raw.as_bytes()).unwrap();
    border(&message, &receiving())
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
fn the_lowest_hop_of_the_infrastructure_is_the_border() {
    // mx2 received the message from mx1 on the internal network; mx1 took it
    // from the outside.
    let internal = "Received: from mx1.recv.test (mx1.recv.test [203.0.113.10])\r\n\tby mx2.recv.test with ESMTP id 2; Tue, 01 Dec 2026 10:00:02 +0000\r\n";
    let outside = "Received: from relay.example.net (relay.example.net [192.0.2.5])\r\n\tby mx1.recv.test with ESMTP id 1; Tue, 01 Dec 2026 10:00:01 +0000\r\n";
    let found = border_of(&format!("{RETURN_PATH}{internal}{outside}")).unwrap();
    assert_eq!(found.ip, "192.0.2.5".parse::<IpAddr>().unwrap());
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
