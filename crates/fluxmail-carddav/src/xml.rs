//! WebDAV answers (RFC 4918 `multistatus`) as far as CardDAV reads them.
//! `roxmltree` refuses DTDs, so a server cannot make this read anything it
//! did not send or expand without limit.

use fluxmail_engine::RemoteError;
use roxmltree::{Document, Node};

use crate::http::protocol;

pub(crate) const DAV: &str = "DAV:";
pub(crate) const CARD: &str = "urn:ietf:params:xml:ns:carddav";
/// The namespace of `getctag`, which servers older than RFC 6578 use.
pub(crate) const CS: &str = "http://calendarserver.org/ns/";

/// The properties a resource has, the ones the server answered with a 2xx.
#[derive(Debug, Default)]
pub(crate) struct Props {
    pub(crate) name: Option<String>,
    pub(crate) etag: Option<String>,
    pub(crate) ctag: Option<String>,
    pub(crate) sync_token: Option<String>,
    pub(crate) address_book: bool,
    pub(crate) collection: bool,
    pub(crate) address_data: Option<String>,
    pub(crate) principal: Option<String>,
    pub(crate) homes: Vec<String>,
}

impl Props {
    fn merge(&mut self, other: Self) {
        self.name = self.name.take().or(other.name);
        self.etag = self.etag.take().or(other.etag);
        self.ctag = self.ctag.take().or(other.ctag);
        self.sync_token = self.sync_token.take().or(other.sync_token);
        self.address_book |= other.address_book;
        self.collection |= other.collection;
        self.address_data = self.address_data.take().or(other.address_data);
        self.principal = self.principal.take().or(other.principal);
        self.homes.extend(other.homes);
    }
}

/// One `response` of a `multistatus`.
#[derive(Debug)]
pub(crate) struct Member {
    pub(crate) href: String,
    /// The status of the response itself, which a removal in a
    /// `sync-collection` report carries (404).
    pub(crate) status: Option<u16>,
    pub(crate) props: Props,
}

#[derive(Debug)]
pub(crate) struct Multistatus {
    pub(crate) members: Vec<Member>,
    /// The `sync-token` of a `sync-collection` report.
    pub(crate) sync_token: Option<String>,
}

fn is(node: Node<'_, '_>, namespace: &str, name: &str) -> bool {
    node.is_element()
        && node.tag_name().namespace() == Some(namespace)
        && node.tag_name().name() == name
}

fn child<'a, 'input>(
    node: Node<'a, 'input>,
    namespace: &str,
    name: &str,
) -> Option<Node<'a, 'input>> {
    node.children().find(|child| is(*child, namespace, name))
}

/// All the text inside `node`, trimmed; `None` when there is none.
fn text(node: Node<'_, '_>) -> Option<String> {
    let text: String = node
        .descendants()
        .filter(Node::is_text)
        .filter_map(|text| text.text())
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// The code of a status line (`HTTP/1.1 404 Not Found`).
fn status_code(node: Node<'_, '_>) -> Option<u16> {
    text(node)?.split_whitespace().nth(1)?.parse().ok()
}

fn props(prop: Node<'_, '_>) -> Props {
    let mut props = Props::default();
    for node in prop.children().filter(Node::is_element) {
        let namespace = node.tag_name().namespace().unwrap_or_default();
        match (namespace, node.tag_name().name()) {
            (DAV, "displayname") => props.name = text(node),
            (DAV, "getetag") => props.etag = text(node),
            (CS, "getctag") => props.ctag = text(node),
            (DAV, "sync-token") => props.sync_token = text(node),
            (DAV, "resourcetype") => {
                for kind in node.children().filter(Node::is_element) {
                    props.address_book |= is(kind, CARD, "addressbook");
                    props.collection |= is(kind, DAV, "collection");
                }
            }
            (CARD, "address-data") => {
                // A card is read as sent.
                let data: String = node
                    .descendants()
                    .filter(Node::is_text)
                    .filter_map(|text| text.text())
                    .collect();
                props.address_data = Some(data);
            }
            (DAV, "current-user-principal") => {
                props.principal = child(node, DAV, "href").and_then(text);
            }
            (CARD, "addressbook-home-set") => {
                props.homes.extend(
                    node.children()
                        .filter(|href| is(*href, DAV, "href"))
                        .filter_map(text),
                );
            }
            _ => {}
        }
    }
    props
}

fn member(response: Node<'_, '_>) -> Option<Member> {
    let href = child(response, DAV, "href").and_then(text)?;
    let status = child(response, DAV, "status").and_then(status_code);
    let mut merged = Props::default();
    for propstat in response
        .children()
        .filter(|node| is(*node, DAV, "propstat"))
    {
        let ok = child(propstat, DAV, "status")
            .and_then(status_code)
            .is_none_or(|code| (200..300).contains(&code));
        if ok && let Some(prop) = child(propstat, DAV, "prop") {
            merged.merge(props(prop));
        }
    }
    Some(Member {
        href,
        status,
        props: merged,
    })
}

/// A `multistatus` answer.
pub(crate) fn parse(body: &[u8]) -> Result<Multistatus, RemoteError> {
    let text_body =
        std::str::from_utf8(body).map_err(|_| protocol("the server's answer is not UTF-8 text"))?;
    let document = Document::parse(text_body)
        .map_err(|error| protocol(format!("the server's answer is not XML: {error}")))?;
    let root = document.root_element();
    if !is(root, DAV, "multistatus") {
        return Err(protocol(format!(
            "the server answered {} where a multistatus was expected",
            root.tag_name().name()
        )));
    }
    Ok(Multistatus {
        members: root
            .children()
            .filter(|node| is(*node, DAV, "response"))
            .filter_map(member)
            .collect(),
        sync_token: child(root, DAV, "sync-token").and_then(text),
    })
}

/// The name of the precondition a WebDAV `error` body names (RFC 4918
/// §16): `no-uid-conflict`, `valid-sync-token`, ...
pub(crate) fn precondition(body: &str) -> Option<String> {
    let document = Document::parse(body).ok()?;
    let root = document.root_element();
    if !is(root, DAV, "error") {
        return None;
    }
    root.children()
        .find(Node::is_element)
        .map(|node| node.tag_name().name().to_owned())
}

/// `text` as XML character data.
pub(crate) fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            other => escaped.push(other),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_multistatus_gives_only_what_the_server_found() {
        let answer = br#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:card="urn:ietf:params:xml:ns:carddav" xmlns:cs="http://calendarserver.org/ns/">
 <d:response>
  <d:href>/dav/books/ada/main/</d:href>
  <d:propstat>
   <d:prop>
    <d:displayname> Friends </d:displayname>
    <d:resourcetype><d:collection/><card:addressbook/></d:resourcetype>
    <cs:getctag>c-7</cs:getctag>
   </d:prop>
   <d:status>HTTP/1.1 200 OK</d:status>
  </d:propstat>
  <d:propstat>
   <d:prop><d:getetag/></d:prop>
   <d:status>HTTP/1.1 404 Not Found</d:status>
  </d:propstat>
 </d:response>
 <d:response>
  <d:href>/dav/books/ada/main/gone.vcf</d:href>
  <d:status>HTTP/1.1 404 Not Found</d:status>
 </d:response>
 <d:sync-token>http://example.com/sync/9</d:sync-token>
</d:multistatus>"#;
        let status = parse(answer).unwrap();
        assert_eq!(
            status.sync_token.as_deref(),
            Some("http://example.com/sync/9")
        );
        let [book, gone] = status.members.as_slice() else {
            panic!("two responses expected: {status:?}");
        };
        assert_eq!(book.props.name.as_deref(), Some("Friends"));
        assert_eq!(book.props.ctag.as_deref(), Some("c-7"));
        assert!(book.props.address_book && book.props.collection);
        assert_eq!(book.props.etag, None, "a property the server lacks is none");
        assert_eq!(gone.status, Some(404));
        assert_eq!(gone.props.etag, None);
    }

    #[test]
    fn card_data_survives_cdata_and_entities() {
        let answer = br#"<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:carddav">
 <d:response><d:href>/a.vcf</d:href><d:propstat><d:prop>
  <d:getetag>"1"</d:getetag>
  <c:address-data><![CDATA[BEGIN:VCARD
FN:Ada &amp; Co
END:VCARD
]]></c:address-data>
 </d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
</d:multistatus>"#;
        let status = parse(answer).unwrap();
        let member = status.members.first().unwrap();
        assert_eq!(member.props.etag.as_deref(), Some("\"1\""));
        assert!(
            member
                .props
                .address_data
                .as_deref()
                .unwrap()
                .contains("FN:Ada &amp; Co"),
            "CDATA is literal"
        );
    }

    #[test]
    fn what_is_not_a_multistatus_is_refused() {
        assert!(parse(b"<html/>").is_err());
        assert!(parse(b"not xml").is_err());
        // A DTD is how an entity bomb is declared.
        let bomb = br#"<?xml version="1.0"?><!DOCTYPE d [<!ENTITY a "aaaa">]><d:multistatus xmlns:d="DAV:">&a;</d:multistatus>"#;
        assert!(parse(bomb).is_err());
    }

    #[test]
    fn an_error_body_names_its_precondition() {
        let body = r#"<d:error xmlns:d="DAV:"><d:valid-sync-token/></d:error>"#;
        assert_eq!(precondition(body).as_deref(), Some("valid-sync-token"));
        assert_eq!(precondition("<html/>"), None);
    }
}
