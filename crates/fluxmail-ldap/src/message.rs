//! The LDAP messages a directory search uses (RFC 4511): bind (simple and
//! SASL `EXTERNAL`), search with the paged results control (RFC 2696),
//! unbind and the StartTLS extended operation, encoded and decoded.

use crate::ber::{
    self, ENUMERATED, Malformed, OCTET_STRING, Reader, SEQUENCE, SET, boolean, constructed,
    element, integer, octet_string,
};
use crate::filter::Filter;

/// `bindRequest`, `[APPLICATION 0]`.
const BIND_REQUEST: u8 = 0x60;
/// `unbindRequest`, `[APPLICATION 2]`.
const UNBIND_REQUEST: u8 = 0x42;
/// `searchRequest`, `[APPLICATION 3]`.
const SEARCH_REQUEST: u8 = 0x63;
/// `extendedReq`, `[APPLICATION 23]`.
const EXTENDED_REQUEST: u8 = 0x77;
/// `simple` authentication, `[0]`.
const SIMPLE: u8 = 0x80;
/// `sasl` authentication, `[3]`.
const SASL: u8 = 0xa3;
/// `controls`, `[0]`, at the end of an LDAPMessage.
const CONTROLS: u8 = 0xa0;
/// `referral`, `[3]`, at the end of an LDAPResult.
const REFERRAL_LIST: u8 = 0xa3;
/// `requestName`, `[0]`.
const REQUEST_NAME: u8 = 0x80;

const BIND_RESPONSE: u8 = 0x61;
const SEARCH_ENTRY: u8 = 0x64;
const SEARCH_DONE: u8 = 0x65;
const SEARCH_REFERENCE: u8 = 0x73;
const EXTENDED_RESPONSE: u8 = 0x78;

/// The Start TLS extended operation (RFC 4511 section 4.14.1).
const START_TLS: &str = "1.3.6.1.4.1.1466.20037";
/// The Simple Paged Results control (RFC 2696).
const PAGED_RESULTS: &str = "1.2.840.113556.1.4.319";
/// The SASL mechanism that takes the identity from the TLS client
/// certificate (RFC 4422 appendix A).
const EXTERNAL: &str = "EXTERNAL";

/// How deep a search goes (`scope`, RFC 4511 section 4.5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Scope {
    /// The base entry only.
    Base,
    /// The entries directly below the base.
    One,
    /// The base entry and everything below it.
    Sub,
}

impl Scope {
    fn value(self) -> u32 {
        match self {
            Self::Base => 0,
            Self::One => 1,
            Self::Sub => 2,
        }
    }
}

/// `neverDerefAliases`.
const NEVER_DEREF: u32 = 0;
/// LDAP version 3.
const VERSION: u32 = 3;

/// `success`.
pub(crate) const SUCCESS: u32 = 0;
/// `sizeLimitExceeded`: the server stopped at the limit the request set.
pub(crate) const SIZE_LIMIT_EXCEEDED: u32 = 4;
/// `referral`: the entries are elsewhere, at the URLs the result lists.
pub(crate) const REFERRAL: u32 = 10;

/// One page of a paged search (RFC 2696): how many entries the client
/// takes, and where the previous page ended (empty for the first).
#[derive(Debug, Clone, Copy)]
pub(crate) struct Page<'a> {
    pub(crate) size: u32,
    pub(crate) cookie: &'a [u8],
}

/// What a search asks for.
pub(crate) struct Search<'a> {
    pub(crate) base: &'a str,
    pub(crate) scope: Scope,
    pub(crate) filter: &'a Filter,
    pub(crate) attributes: &'a [String],
    /// Entries the server returns at most, in all pages together.
    pub(crate) size_limit: u32,
    /// Seconds the server searches at most.
    pub(crate) time_limit: u32,
    /// Asks for the results a page at a time, without making it a
    /// requirement: a server that does not know the control sends them all.
    pub(crate) page: Option<Page<'a>>,
}

fn message(id: u32, operation: Vec<u8>) -> Vec<u8> {
    constructed(SEQUENCE, &[integer(ber::INTEGER, id), operation])
}

/// A message that carries `controls`.
fn message_with(id: u32, operation: Vec<u8>, controls: Vec<Vec<u8>>) -> Vec<u8> {
    let mut parts = vec![integer(ber::INTEGER, id), operation];
    if !controls.is_empty() {
        parts.push(constructed(CONTROLS, &controls));
    }
    constructed(SEQUENCE, &parts)
}

/// The paged results control of a request (RFC 2696 section 2): not
/// critical, so a server that does not support it ignores it.
fn paged_control(page: Page<'_>) -> Vec<u8> {
    let value = constructed(
        SEQUENCE,
        &[integer(ber::INTEGER, page.size), octet_string(page.cookie)],
    );
    constructed(
        SEQUENCE,
        &[octet_string(PAGED_RESULTS.as_bytes()), octet_string(&value)],
    )
}

/// A simple bind. The empty name with the empty password is the anonymous
/// bind.
pub(crate) fn bind_request(id: u32, name: &str, password: &str) -> Vec<u8> {
    message(
        id,
        constructed(
            BIND_REQUEST,
            &[
                integer(ber::INTEGER, VERSION),
                octet_string(name.as_bytes()),
                element(SIMPLE, password.as_bytes()),
            ],
        ),
    )
}

/// A SASL bind with the `EXTERNAL` mechanism and no authorization identity:
/// the server takes the identity from the client certificate of the TLS
/// connection.
pub(crate) fn external_bind_request(id: u32) -> Vec<u8> {
    message(
        id,
        constructed(
            BIND_REQUEST,
            &[
                integer(ber::INTEGER, VERSION),
                octet_string(b""),
                constructed(
                    SASL,
                    &[octet_string(EXTERNAL.as_bytes()), octet_string(b"")],
                ),
            ],
        ),
    )
}

pub(crate) fn search_request(id: u32, search: &Search<'_>) -> Vec<u8> {
    let attributes: Vec<Vec<u8>> = search
        .attributes
        .iter()
        .map(|attribute| octet_string(attribute.as_bytes()))
        .collect();
    let controls = search.page.map(paged_control).into_iter().collect();
    message_with(
        id,
        constructed(
            SEARCH_REQUEST,
            &[
                octet_string(search.base.as_bytes()),
                integer(ENUMERATED, search.scope.value()),
                integer(ENUMERATED, NEVER_DEREF),
                integer(ber::INTEGER, search.size_limit),
                integer(ber::INTEGER, search.time_limit),
                boolean(false),
                search.filter.encode(),
                constructed(SEQUENCE, &attributes),
            ],
        ),
        controls,
    )
}

pub(crate) fn unbind_request(id: u32) -> Vec<u8> {
    message(id, element(UNBIND_REQUEST, &[]))
}

pub(crate) fn start_tls_request(id: u32) -> Vec<u8> {
    message(
        id,
        constructed(
            EXTENDED_REQUEST,
            &[element(REQUEST_NAME, START_TLS.as_bytes())],
        ),
    )
}

/// How an operation ended (`LDAPResult`, RFC 4511 section 4.1.9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LdapResult {
    pub(crate) code: u32,
    pub(crate) diagnostic: String,
    /// The URLs of the servers a `referral` result points to.
    pub(crate) referrals: Vec<String>,
}

/// An entry a search returned: its name and attributes, each with its
/// values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) dn: String,
    pub(crate) attributes: Vec<(String, Vec<Vec<u8>>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Operation {
    Bind(LdapResult),
    Entry(Entry),
    Done(LdapResult),
    /// A continuation reference: the URLs of the servers that hold more.
    Reference(Vec<String>),
    Extended(LdapResult),
    /// An operation a search never gets an answer in; the identifier names
    /// it.
    Other(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Message {
    pub(crate) id: i64,
    pub(crate) operation: Operation,
    /// The controls of the message, as `(object identifier, value)`.
    pub(crate) controls: Vec<(String, Vec<u8>)>,
}

impl Message {
    /// Where the server's page ended (RFC 2696 section 3): the cookie of
    /// the paged results control in the answer. `None` when the answer has
    /// no such control (the server does not page) or it holds no cookie
    /// (this was the last page).
    pub(crate) fn next_page(&self) -> Option<Vec<u8>> {
        let (_, value) = self.controls.iter().find(|(oid, _)| oid == PAGED_RESULTS)?;
        let mut reader = Reader::new(value);
        let mut sequence = Reader::new(reader.expect(SEQUENCE).ok()?);
        let _estimate = sequence.integer().ok()?;
        let cookie = sequence.octet_string().ok()?;
        Some(cookie.to_vec()).filter(|cookie| !cookie.is_empty())
    }
}

/// Decodes what [`read_message`](crate::ber::read_message) returned.
pub(crate) fn decode(content: &[u8]) -> Result<Message, Malformed> {
    let mut reader = Reader::new(content);
    let id = reader.integer()?;
    let (tag, body) = reader.element()?;
    let operation = match tag {
        BIND_RESPONSE => Operation::Bind(result(body)?),
        SEARCH_ENTRY => Operation::Entry(entry(body)?),
        SEARCH_DONE => Operation::Done(result(body)?),
        SEARCH_REFERENCE => Operation::Reference(uris(body)?),
        EXTENDED_RESPONSE => Operation::Extended(result(body)?),
        other => Operation::Other(other),
    };
    let mut controls = Vec::new();
    while !reader.is_empty() {
        let (tag, body) = reader.element()?;
        if tag == CONTROLS {
            controls = self::controls(body)?;
        }
    }
    Ok(Message {
        id,
        operation,
        controls,
    })
}

/// The `Control` elements of `body`: each object identifier with its value
/// (empty without one).
fn controls(body: &[u8]) -> Result<Vec<(String, Vec<u8>)>, Malformed> {
    let mut list = Reader::new(body);
    let mut controls = Vec::new();
    while !list.is_empty() {
        let mut control = Reader::new(list.expect(SEQUENCE)?);
        let oid = control.text()?;
        let mut value = Vec::new();
        while !control.is_empty() {
            let (tag, content) = control.element()?;
            if tag == OCTET_STRING {
                value = content.to_vec();
            }
        }
        controls.push((oid, value));
    }
    Ok(controls)
}

/// A run of URIs (`Referral`, `SearchResultReference`).
fn uris(body: &[u8]) -> Result<Vec<String>, Malformed> {
    let mut reader = Reader::new(body);
    let mut uris = Vec::new();
    while !reader.is_empty() {
        uris.push(reader.text()?);
    }
    Ok(uris)
}

fn result(body: &[u8]) -> Result<LdapResult, Malformed> {
    let mut reader = Reader::new(body);
    let code = reader.enumerated()?;
    let _matched = reader.octet_string()?;
    let diagnostic = reader.text()?;
    let mut referrals = Vec::new();
    while !reader.is_empty() {
        let (tag, content) = reader.element()?;
        if tag == REFERRAL_LIST {
            referrals = uris(content)?;
        }
    }
    Ok(LdapResult {
        code,
        diagnostic,
        referrals,
    })
}

fn entry(body: &[u8]) -> Result<Entry, Malformed> {
    let mut reader = Reader::new(body);
    let dn = reader.text()?;
    let mut list = Reader::new(reader.expect(SEQUENCE)?);
    let mut attributes = Vec::new();
    while !list.is_empty() {
        let mut attribute = Reader::new(list.expect(SEQUENCE)?);
        let name = attribute.text()?;
        let mut set = Reader::new(attribute.expect(SET)?);
        let mut values = Vec::new();
        while !set.is_empty() {
            values.push(set.octet_string()?.to_vec());
        }
        attributes.push((name, values));
    }
    Ok(Entry { dn, attributes })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_anonymous_bind_is_the_one_every_server_accepts() {
        assert_eq!(
            bind_request(1, "", ""),
            [
                0x30, 0x0c, 0x02, 0x01, 0x01, 0x60, 0x07, 0x02, 0x01, 0x03, 0x04, 0x00, 0x80, 0x00
            ]
        );
    }

    #[test]
    fn a_simple_bind_carries_the_name_and_password() {
        // RFC 4511 describes the shape; the bytes are what OpenLDAP's
        // `ldapsearch -D cn=a -w pw` sends.
        assert_eq!(
            bind_request(1, "cn=a", "pw"),
            [
                0x30, 0x12, 0x02, 0x01, 0x01, 0x60, 0x0d, 0x02, 0x01, 0x03, 0x04, 0x04, b'c', b'n',
                b'=', b'a', 0x80, 0x02, b'p', b'w'
            ]
        );
    }

    #[test]
    fn unbind_and_start_tls_have_their_fixed_encodings() {
        assert_eq!(
            unbind_request(2),
            [0x30, 0x05, 0x02, 0x01, 0x02, 0x42, 0x00]
        );
        let mut expected = vec![0x30, 0x1d, 0x02, 0x01, 0x01, 0x77, 0x18, 0x80, 0x16];
        expected.extend_from_slice(b"1.3.6.1.4.1.1466.20037");
        assert_eq!(start_tls_request(1), expected);
    }

    fn search<'a>(
        filter: &'a Filter,
        attributes: &'a [String],
        page: Option<Page<'a>>,
    ) -> Search<'a> {
        Search {
            base: "dc=x",
            scope: Scope::Sub,
            filter,
            attributes,
            size_limit: 10,
            time_limit: 5,
            page,
        }
    }

    #[test]
    fn a_search_request_is_the_rfc_4511_sequence() {
        let filter = Filter::Equals("mail".to_owned(), b"a@b".to_vec());
        let attributes = ["cn".to_owned(), "mail".to_owned()];
        let request = search_request(2, &search(&filter, &attributes, None));
        #[rustfmt::skip]
        let expected = [
            0x30, 0x33, 0x02, 0x01, 0x02,
            0x63, 0x2e,
                0x04, 0x04, b'd', b'c', b'=', b'x',
                0x0a, 0x01, 0x02,
                0x0a, 0x01, 0x00,
                0x02, 0x01, 0x0a,
                0x02, 0x01, 0x05,
                0x01, 0x01, 0x00,
                0xa3, 0x0b,
                    0x04, 0x04, b'm', b'a', b'i', b'l',
                    0x04, 0x03, b'a', b'@', b'b',
                0x30, 0x0a,
                    0x04, 0x02, b'c', b'n',
                    0x04, 0x04, b'm', b'a', b'i', b'l',
        ];
        assert_eq!(request, expected);
    }

    #[test]
    fn a_paged_search_carries_the_rfc_2696_control() {
        let filter = Filter::Present("cn".to_owned());
        let page = Page {
            size: 100,
            cookie: b"ck",
        };
        let request = search_request(3, &search(&filter, &[], Some(page)));
        // The control closes the message, after the request.
        #[rustfmt::skip]
        let control = [
            0xa0, 0x25,
                0x30, 0x23,
                    0x04, 0x16,
                        b'1', b'.', b'2', b'.', b'8', b'4', b'0', b'.', b'1', b'1', b'3', b'5',
                        b'5', b'6', b'.', b'1', b'.', b'4', b'.', b'3', b'1', b'9',
                    0x04, 0x09,
                        0x30, 0x07, 0x02, 0x01, 0x64, 0x04, 0x02, b'c', b'k',
        ];
        assert!(request.ends_with(&control), "{request:02x?}");
        let unpaged = search_request(3, &search(&filter, &[], None));
        assert_eq!(request.get(2..unpaged.len()), unpaged.get(2..));
    }

    #[test]
    fn the_external_bind_names_the_mechanism_and_no_identity() {
        #[rustfmt::skip]
        let expected = [
            0x30, 0x18, 0x02, 0x01, 0x01,
            0x60, 0x13,
                0x02, 0x01, 0x03,
                0x04, 0x00,
                0xa3, 0x0c,
                    0x04, 0x08, b'E', b'X', b'T', b'E', b'R', b'N', b'A', b'L',
                    0x04, 0x00,
        ];
        assert_eq!(external_bind_request(1), expected);
    }

    #[test]
    fn results_and_entries_decode() {
        let done = [
            0x02, 0x01, 0x02, 0x65, 0x0b, 0x0a, 0x01, 0x04, 0x04, 0x00, 0x04, 0x04, b't', b'o',
            b'o', b' ',
        ];
        assert_eq!(
            decode(&done).unwrap(),
            Message {
                id: 2,
                operation: Operation::Done(LdapResult {
                    code: SIZE_LIMIT_EXCEEDED,
                    diagnostic: "too ".to_owned(),
                    referrals: vec![],
                }),
                controls: vec![],
            }
        );
        #[rustfmt::skip]
        let entry = [
            0x02, 0x01, 0x02,
            0x64, 0x1a,
                0x04, 0x04, b'c', b'n', b'=', b'a',
                0x30, 0x12,
                    0x30, 0x10,
                        0x04, 0x04, b'm', b'a', b'i', b'l',
                        0x31, 0x08,
                            0x04, 0x02, b'a', b'@',
                            0x04, 0x02, 0xff, 0x00,
        ];
        let Message { id, operation, .. } = decode(&entry).unwrap();
        assert_eq!(id, 2);
        assert_eq!(
            operation,
            Operation::Entry(Entry {
                dn: "cn=a".to_owned(),
                attributes: vec![("mail".to_owned(), vec![b"a@".to_vec(), vec![0xff, 0x00]],)],
            })
        );
    }

    /// What `decode` reads of a message: its content, without the outer
    /// SEQUENCE header.
    fn content(message: Vec<u8>) -> Vec<u8> {
        Reader::new(&message).expect(SEQUENCE).unwrap().to_vec()
    }

    #[test]
    fn referrals_references_and_the_paging_cookie_decode() {
        let done = |controls: Vec<Vec<u8>>| {
            content(message_with(
                2,
                constructed(
                    SEARCH_DONE,
                    &[
                        integer(ENUMERATED, REFERRAL),
                        octet_string(b""),
                        octet_string(b""),
                        constructed(
                            REFERRAL_LIST,
                            &[octet_string(b"ldap://"), octet_string(b"ldaps://x/y")],
                        ),
                    ],
                ),
                controls,
            ))
        };
        // The answer's control has the request's shape: an estimate (here
        // 0) where the page size was, and the cookie.
        let paged = |cookie: &[u8]| paged_control(Page { size: 0, cookie });

        let paged_done = decode(&done(vec![paged(b"ck")])).unwrap();
        let Operation::Done(result) = &paged_done.operation else {
            panic!("not a search result: {paged_done:?}");
        };
        assert_eq!(result.code, REFERRAL);
        assert_eq!(result.referrals, ["ldap://", "ldaps://x/y"]);
        assert_eq!(paged_done.next_page(), Some(b"ck".to_vec()));

        // An empty cookie ends the paging, and so does no control at all.
        assert_eq!(decode(&done(vec![paged(b"")])).unwrap().next_page(), None);
        assert_eq!(decode(&done(vec![])).unwrap().next_page(), None);

        let reference = content(message(
            2,
            constructed(
                SEARCH_REFERENCE,
                &[octet_string(b"ldap://a/"), octet_string(b"ldap://b/")],
            ),
        ));
        assert_eq!(
            decode(&reference).unwrap().operation,
            Operation::Reference(vec!["ldap://a/".to_owned(), "ldap://b/".to_owned()])
        );
    }

    #[test]
    fn an_entry_cut_short_is_malformed() {
        let entry = [
            0x02, 0x01, 0x02, 0x64, 0x06, 0x04, 0x04, b'c', b'n', b'=', b'a',
        ];
        assert!(decode(&entry).is_err());
    }
}
