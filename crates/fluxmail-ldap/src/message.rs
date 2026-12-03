//! The LDAP messages a directory search uses (RFC 4511): bind, search,
//! unbind and the StartTLS extended operation, encoded and decoded.

use crate::ber::{
    self, ENUMERATED, Malformed, Reader, SEQUENCE, SET, boolean, constructed, element, integer,
    octet_string,
};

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
/// `requestName`, `[0]`.
const REQUEST_NAME: u8 = 0x80;

const BIND_RESPONSE: u8 = 0x61;
const SEARCH_ENTRY: u8 = 0x64;
const SEARCH_DONE: u8 = 0x65;
const SEARCH_REFERENCE: u8 = 0x73;
const EXTENDED_RESPONSE: u8 = 0x78;

/// The Start TLS extended operation (RFC 4511 section 4.14.1).
const START_TLS: &str = "1.3.6.1.4.1.1466.20037";

/// `wholeSubtree`: the base entry and everything below it.
const WHOLE_SUBTREE: u32 = 2;
/// `neverDerefAliases`.
const NEVER_DEREF: u32 = 0;
/// LDAP version 3.
const VERSION: u32 = 3;

/// `success`.
pub(crate) const SUCCESS: u32 = 0;
/// `sizeLimitExceeded`: the server stopped at the limit the request set.
pub(crate) const SIZE_LIMIT_EXCEEDED: u32 = 4;

/// A search filter (RFC 4511 section 4.5.1): only the shapes a person
/// search needs. Values are sent as the octets they are, so no character of
/// one needs escaping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Filter<'a> {
    Or(Vec<Filter<'a>>),
    /// `(attribute=value)`.
    Equals(&'a str, &'a str),
    /// `(attribute=*value*)`.
    Contains(&'a str, &'a str),
}

impl Filter<'_> {
    pub(crate) fn encode(&self) -> Vec<u8> {
        match self {
            Self::Or(filters) => {
                let parts: Vec<Vec<u8>> = filters.iter().map(Filter::encode).collect();
                constructed(0xa1, &parts)
            }
            Self::Equals(attribute, value) => constructed(
                0xa3,
                &[
                    octet_string(attribute.as_bytes()),
                    octet_string(value.as_bytes()),
                ],
            ),
            Self::Contains(attribute, value) => constructed(
                0xa4,
                &[
                    octet_string(attribute.as_bytes()),
                    // `substrings` holds `any` (`[1]`) here.
                    constructed(SEQUENCE, &[element(0x81, value.as_bytes())]),
                ],
            ),
        }
    }
}

/// What a search asks for.
pub(crate) struct Search<'a> {
    pub(crate) base: &'a str,
    pub(crate) filter: &'a Filter<'a>,
    pub(crate) attributes: &'a [&'a str],
    /// Entries the server returns at most.
    pub(crate) size_limit: u32,
    /// Seconds the server searches at most.
    pub(crate) time_limit: u32,
}

fn message(id: u32, operation: Vec<u8>) -> Vec<u8> {
    constructed(SEQUENCE, &[integer(ber::INTEGER, id), operation])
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

pub(crate) fn search_request(id: u32, search: &Search<'_>) -> Vec<u8> {
    let attributes: Vec<Vec<u8>> = search
        .attributes
        .iter()
        .map(|attribute| octet_string(attribute.as_bytes()))
        .collect();
    message(
        id,
        constructed(
            SEARCH_REQUEST,
            &[
                octet_string(search.base.as_bytes()),
                integer(ENUMERATED, WHOLE_SUBTREE),
                integer(ENUMERATED, NEVER_DEREF),
                integer(ber::INTEGER, search.size_limit),
                integer(ber::INTEGER, search.time_limit),
                boolean(false),
                search.filter.encode(),
                constructed(SEQUENCE, &attributes),
            ],
        ),
    )
}

pub(crate) fn unbind_request(id: u32) -> Vec<u8> {
    message(id, element(UNBIND_REQUEST, &[]))
}

pub(crate) fn start_tls_request(id: u32) -> Vec<u8> {
    message(
        id,
        constructed(EXTENDED_REQUEST, &[element(REQUEST_NAME, START_TLS.as_bytes())]),
    )
}

/// How an operation ended (`LDAPResult`, RFC 4511 section 4.1.9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LdapResult {
    pub(crate) code: u32,
    pub(crate) diagnostic: String,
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
    /// A continuation reference: another server holds more. Not followed.
    Reference,
    Extended(LdapResult),
    /// An operation a search never gets an answer in; the identifier names
    /// it.
    Other(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Message {
    pub(crate) id: i64,
    pub(crate) operation: Operation,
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
        SEARCH_REFERENCE => Operation::Reference,
        EXTENDED_RESPONSE => Operation::Extended(result(body)?),
        other => Operation::Other(other),
    };
    Ok(Message { id, operation })
}

fn result(body: &[u8]) -> Result<LdapResult, Malformed> {
    let mut reader = Reader::new(body);
    let code = reader.enumerated()?;
    let _matched = reader.octet_string()?;
    let diagnostic = reader.text()?;
    Ok(LdapResult { code, diagnostic })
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
            [0x30, 0x0c, 0x02, 0x01, 0x01, 0x60, 0x07, 0x02, 0x01, 0x03, 0x04, 0x00, 0x80, 0x00]
        );
    }

    #[test]
    fn a_simple_bind_carries_the_name_and_password() {
        // RFC 4511 describes the shape; the bytes are what OpenLDAP's
        // `ldapsearch -D cn=a -w pw` sends.
        assert_eq!(
            bind_request(1, "cn=a", "pw"),
            [
                0x30, 0x12, 0x02, 0x01, 0x01, 0x60, 0x0d, 0x02, 0x01, 0x03, 0x04, 0x04, b'c',
                b'n', b'=', b'a', 0x80, 0x02, b'p', b'w'
            ]
        );
    }

    #[test]
    fn unbind_and_start_tls_have_their_fixed_encodings() {
        assert_eq!(unbind_request(2), [0x30, 0x05, 0x02, 0x01, 0x02, 0x42, 0x00]);
        let mut expected = vec![0x30, 0x1d, 0x02, 0x01, 0x01, 0x77, 0x18, 0x80, 0x16];
        expected.extend_from_slice(b"1.3.6.1.4.1.1466.20037");
        assert_eq!(start_tls_request(1), expected);
    }

    #[test]
    fn a_search_request_is_the_rfc_4511_sequence() {
        let filter = Filter::Equals("mail", "a@b");
        let request = search_request(
            2,
            &Search {
                base: "dc=x",
                filter: &filter,
                attributes: &["cn", "mail"],
                size_limit: 10,
                time_limit: 5,
            },
        );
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
    fn a_substring_filter_holds_the_text_as_any() {
        let filter = Filter::Or(vec![
            Filter::Contains("cn", "ad"),
            Filter::Equals("mail", "x"),
        ]);
        #[rustfmt::skip]
        let expected = [
            0xa1, 0x17,
                0xa4, 0x0a,
                    0x04, 0x02, b'c', b'n',
                    0x30, 0x04, 0x81, 0x02, b'a', b'd',
                0xa3, 0x09,
                    0x04, 0x04, b'm', b'a', b'i', b'l',
                    0x04, 0x01, b'x',
        ];
        assert_eq!(filter.encode(), expected);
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
                }),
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
        let Message { id, operation } = decode(&entry).unwrap();
        assert_eq!(id, 2);
        assert_eq!(
            operation,
            Operation::Entry(Entry {
                dn: "cn=a".to_owned(),
                attributes: vec![(
                    "mail".to_owned(),
                    vec![b"a@".to_vec(), vec![0xff, 0x00]],
                )],
            })
        );
    }

    #[test]
    fn an_entry_cut_short_is_malformed() {
        let entry = [0x02, 0x01, 0x02, 0x64, 0x06, 0x04, 0x04, b'c', b'n', b'=', b'a'];
        assert!(decode(&entry).is_err());
    }
}
