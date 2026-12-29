//! A signed-in CardDAV session: discovery, the changes of an address book,
//! and reading and writing its cards.

use std::collections::BTreeMap;

use fluxmail_engine::{
    AddressBookSession, BookChanges, BookState, Condition, Fetched, RemoteAddressBook, RemoteCard,
    RemoteEntry, RemoteError, RemoteErrorKind, Removed, Stored,
};

use crate::http::{Http, Reply, protocol};
use crate::url::{as_collection, last_segment, origin, path, resolve, same_resource};
use crate::xml::{self, Multistatus, escape};

const XML: &str = "application/xml; charset=utf-8";
const VCARD: &str = "text/vcard; charset=utf-8";
const WELL_KNOWN: &str = "/.well-known/carddav";
/// Cards asked for in one `addressbook-multiget`: servers limit the size of
/// a request.
const MULTIGET_BATCH: usize = 40;
/// Pages of a `sync-collection` report followed (a server may truncate an
/// answer and ask to continue from the token it gave).
const MAX_PAGES: usize = 200;

const PRINCIPAL_PROPS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav"><D:prop><D:resourcetype/><D:displayname/><D:current-user-principal/><C:addressbook-home-set/></D:prop></D:propfind>"#;
const HOME_PROPS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav"><D:prop><C:addressbook-home-set/></D:prop></D:propfind>"#;
const BOOK_PROPS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:"><D:prop><D:resourcetype/><D:displayname/></D:prop></D:propfind>"#;
const TAG_PROPS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:" xmlns:CS="http://calendarserver.org/ns/"><D:prop><CS:getctag/><D:sync-token/></D:prop></D:propfind>"#;
const ETAG_PROPS: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:"><D:prop><D:getetag/><D:resourcetype/></D:prop></D:propfind>"#;

/// What asking a `sync-collection` report came to.
enum Sync {
    /// What changed since the token (every card, for an empty one), and the
    /// token to ask from next time.
    Done {
        token: String,
        /// A card's `href` with its entity tag, or `None` when it was removed.
        cards: BTreeMap<String, Option<String>>,
    },
    /// The server does not know the token.
    UnknownToken,
    /// The server cannot report changes.
    Unsupported,
}

pub(crate) struct CardDavSession {
    http: Http,
    /// The URL the account was set up with.
    url: String,
}

impl CardDavSession {
    pub(crate) const fn new(http: Http, url: String) -> Self {
        Self { http, url }
    }

    fn propfind(&self, url: &str, depth: &str, body: &str) -> Result<Multistatus, RemoteError> {
        let reply = self
            .http
            .call(
                "PROPFIND",
                url,
                &[("Depth", depth), ("Content-Type", XML)],
                body.as_bytes(),
            )?
            .expect(207)?;
        xml::parse(&reply.body)
    }

    /// Where discovery starts: the URL of the account, and the server's
    /// well-known address (RFC 6764) when that is another place.
    fn starts(&self) -> Vec<String> {
        let mut starts = vec![self.url.clone()];
        if let Some(origin) = origin(&self.url)
            && path(&self.url) != WELL_KNOWN
        {
            starts.push(format!("{origin}{WELL_KNOWN}"));
        }
        starts
    }

    /// The address books reached from `start`.
    fn discover(&self, start: &str) -> Result<Vec<RemoteAddressBook>, RemoteError> {
        let answer = self.propfind(start, "0", PRINCIPAL_PROPS)?;
        let Some(first) = answer.members.into_iter().next() else {
            return Err(protocol(format!("{start} did not answer for itself")));
        };
        let here = first.props;
        if here.address_book {
            let href = as_collection(&resolve(start, &first.href));
            return Ok(vec![RemoteAddressBook {
                name: book_name(here.name, &href),
                href,
            }]);
        }
        let mut homes = here.homes;
        if homes.is_empty() {
            let Some(principal) = here.principal else {
                return Err(protocol(format!(
                    "{start} is not a CardDAV service: it names neither a principal nor an address book home"
                )));
            };
            let principal = resolve(start, &principal);
            let answer = self.propfind(&principal, "0", HOME_PROPS)?;
            homes = answer
                .members
                .into_iter()
                .flat_map(|member| member.props.homes)
                .map(|home| resolve(&principal, &home))
                .collect();
            if homes.is_empty() {
                return Err(protocol(format!(
                    "the principal {principal} has no address book home"
                )));
            }
        }
        let mut books: Vec<RemoteAddressBook> = Vec::new();
        for home in homes {
            let home = resolve(start, &home);
            for member in self.propfind(&home, "1", BOOK_PROPS)?.members {
                if !member.props.address_book {
                    continue;
                }
                let href = as_collection(&resolve(&home, &member.href));
                if books.iter().all(|book| !same_resource(&book.href, &href)) {
                    books.push(RemoteAddressBook {
                        name: book_name(member.props.name, &href),
                        href,
                    });
                }
            }
        }
        Ok(books)
    }

    /// One `sync-collection` report, followed through the pages the server
    /// splits its answer into.
    fn sync_collection(&self, book: &str, token: &str) -> Result<Sync, RemoteError> {
        let mut token = token.to_owned();
        let mut cards: BTreeMap<String, Option<String>> = BTreeMap::new();
        for _ in 0..MAX_PAGES {
            let body = format!(
                r#"<?xml version="1.0" encoding="utf-8"?>
<D:sync-collection xmlns:D="DAV:"><D:sync-token>{}</D:sync-token><D:sync-level>1</D:sync-level><D:prop><D:getetag/></D:prop></D:sync-collection>"#,
                escape(&token)
            );
            let reply = self.http.call(
                "REPORT",
                book,
                &[("Depth", "0"), ("Content-Type", XML)],
                body.as_bytes(),
            )?;
            match reply.status {
                207 => {}
                403 | 409 | 412 if names_precondition(&reply, "valid-sync-token") => {
                    return Ok(Sync::UnknownToken);
                }
                403 | 404 | 405 | 415 | 501 => return Ok(Sync::Unsupported),
                _ => return Err(reply.error()),
            }
            let answer = xml::parse(&reply.body)?;
            let Some(next) = answer.sync_token else {
                // Not what a `sync-collection` report is answered with.
                return Ok(Sync::Unsupported);
            };
            let mut truncated = false;
            for member in answer.members {
                let href = resolve(book, &member.href);
                if same_resource(&href, book) {
                    // The server has more than it said (RFC 6578 §3.6).
                    truncated |= member.status == Some(507);
                    continue;
                }
                if href.ends_with('/') {
                    continue;
                }
                let etag = match member.status {
                    Some(404 | 410) => None,
                    // Any other failure is about a card that is there: it is
                    // listed as changed, of a version unknown, to be read.
                    Some(code) if !(200..300).contains(&code) => Some(String::new()),
                    _ => Some(member.props.etag.unwrap_or_default()),
                };
                cards.insert(href, etag);
            }
            token = next;
            if !truncated {
                return Ok(Sync::Done { token, cards });
            }
        }
        Err(protocol("the server never finishes its list of changes"))
    }

    /// Changes for a server that has no `sync-collection`: the change tag
    /// says whether anything changed, and a change is found by listing every
    /// entity tag.
    fn tagged(&self, book: &str, state: &BookState) -> Result<BookChanges, RemoteError> {
        let props = self
            .propfind(book, "0", TAG_PROPS)?
            .members
            .into_iter()
            .next()
            .map(|member| member.props)
            .unwrap_or_default();
        let ctag = props.ctag.or(props.sync_token);
        if ctag.is_some() && ctag == state.ctag && state.sync_token.is_none() {
            return Ok(BookChanges::Unchanged);
        }
        let mut entries = Vec::new();
        for member in self.propfind(book, "1", ETAG_PROPS)?.members {
            let href = resolve(book, &member.href);
            if member.props.collection
                || href.ends_with('/')
                || same_resource(&href, book)
                || matches!(member.status, Some(404 | 410))
            {
                continue;
            }
            // A card whose entity tag the server failed to give is there
            // all the same.
            let etag = member.props.etag.unwrap_or_default();
            entries.push(RemoteEntry { href, etag });
        }
        Ok(BookChanges::Full {
            state: BookState {
                ctag,
                sync_token: None,
            },
            entries,
        })
    }

    /// Asks for the card at `href` by itself (`GET`) and adds what comes of
    /// it to `found`: nothing when there is none.
    fn get_card(&self, href: &str, found: &mut Fetched) -> Result<(), RemoteError> {
        let reply = self
            .http
            .call("GET", href, &[("Accept", "text/vcard")], &[])?;
        match reply.status {
            200 => found.cards.push(RemoteCard {
                href: href.to_owned(),
                etag: reply.etag.unwrap_or_default(),
                vcard: crlf(&String::from_utf8_lossy(&reply.body)),
            }),
            404 | 410 => {}
            // The login, a rate limit or a server that is away: that is
            // about every card, and ends the sync.
            401 | 408 | 429 | 502..=504 => return Err(reply.error()),
            // Anything else is about this card alone.
            _ => found.unread.push(href.to_owned()),
        }
        Ok(())
    }
}

impl Drop for CardDavSession {
    fn drop(&mut self) {
        self.http.close();
    }
}

/// `text` with every line ending a CRLF, as a vCard has them (RFC 6350
/// §3.2). An XML parser has turned the CRLF of a card in a `multistatus`
/// into LF (XML 1.0 §2.11), and some servers store LF.
pub(crate) fn crlf(text: &str) -> String {
    let mut lines = text.split('\n').peekable();
    let mut out = String::with_capacity(text.len() + text.len() / 32);
    while let Some(line) = lines.next() {
        out.push_str(line.strip_suffix('\r').unwrap_or(line));
        if lines.peek().is_some() {
            out.push_str("\r\n");
        }
    }
    out
}

/// The name of an address book: what the server calls it, else the last
/// part of its URL.
fn book_name(name: Option<String>, href: &str) -> String {
    name.or_else(|| last_segment(href))
        .unwrap_or_else(|| String::from("Contacts"))
}

/// Whether the error body of `reply` names `precondition`.
fn names_precondition(reply: &Reply, precondition: &str) -> bool {
    std::str::from_utf8(&reply.body)
        .ok()
        .and_then(xml::precondition)
        .is_some_and(|name| name == precondition)
}

impl AddressBookSession for CardDavSession {
    fn address_books(&mut self) -> Result<Vec<RemoteAddressBook>, RemoteError> {
        let mut last = None;
        for start in self.starts() {
            match self.discover(&start) {
                Ok(books) => return Ok(books),
                // Another place may do better; a refused login, an
                // untrusted certificate or no connection would not.
                Err(error) if error.kind == RemoteErrorKind::Protocol => last = Some(error),
                Err(error) => return Err(error),
            }
        }
        Err(last.unwrap_or_else(|| protocol("the server has no CardDAV service")))
    }

    fn changes(&mut self, book: &str, state: &BookState) -> Result<BookChanges, RemoteError> {
        if let Some(known) = &state.sync_token
            && let Sync::Done { token, cards } = self.sync_collection(book, known)?
        {
            if cards.is_empty() && &token == known {
                return Ok(BookChanges::Unchanged);
            }
            let mut changed = Vec::new();
            let mut removed = Vec::new();
            for (href, etag) in cards {
                match etag {
                    Some(etag) => changed.push(RemoteEntry { href, etag }),
                    None => removed.push(href),
                }
            }
            return Ok(BookChanges::Delta {
                state: BookState {
                    ctag: state.ctag.clone(),
                    sync_token: Some(token),
                },
                changed,
                removed,
            });
        }
        // A book last synced by its change tag is served by it again: a
        // server that has `sync-collection` always gave a token.
        if state.sync_token.is_none() && state.ctag.is_some() {
            return self.tagged(book, state);
        }
        match self.sync_collection(book, "")? {
            Sync::Done { token, cards } => Ok(BookChanges::Full {
                state: BookState {
                    ctag: state.ctag.clone(),
                    sync_token: Some(token),
                },
                entries: cards
                    .into_iter()
                    .filter_map(|(href, etag)| Some(RemoteEntry { href, etag: etag? }))
                    .collect(),
            }),
            Sync::UnknownToken | Sync::Unsupported => self.tagged(book, state),
        }
    }

    fn fetch(&mut self, book: &str, hrefs: &[String]) -> Result<Fetched, RemoteError> {
        let mut found = Fetched {
            cards: Vec::with_capacity(hrefs.len()),
            unread: Vec::new(),
        };
        for batch in hrefs.chunks(MULTIGET_BATCH) {
            let mut body = String::from(
                r#"<?xml version="1.0" encoding="utf-8"?>
<C:addressbook-multiget xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav"><D:prop><D:getetag/><C:address-data/></D:prop>"#,
            );
            for href in batch {
                body.push_str("<D:href>");
                body.push_str(&escape(path(href)));
                body.push_str("</D:href>");
            }
            body.push_str("</C:addressbook-multiget>");
            let reply = self.http.call(
                "REPORT",
                book,
                &[("Depth", "1"), ("Content-Type", XML)],
                body.as_bytes(),
            )?;
            let report = match reply.status {
                // A report that is no XML may be so for one card alone (a
                // control character in it), so each is asked for by itself.
                207 => xml::parse(&reply.body).ok(),
                // A server without `addressbook-multiget`.
                // A 500 too: sabre/dav answers the whole report with one for
                // a card it cannot read. Asked for alone, only that card
                // fails.
                403 | 405 | 415 | 500 | 501 => None,
                _ => return Err(reply.error()),
            };
            let Some(report) = report else {
                for href in batch {
                    self.get_card(href, &mut found)?;
                }
                continue;
            };
            for member in report.members {
                if matches!(member.status, Some(404 | 410)) {
                    continue;
                }
                let href = resolve(book, &member.href);
                // The href the engine asked for, not the server's spelling
                // of it.
                let href = batch
                    .iter()
                    .find(|asked| same_resource(asked, &href))
                    .cloned()
                    .unwrap_or(href);
                match (member.status, member.props.address_data, member.props.etag) {
                    (None | Some(200..=299), Some(vcard), Some(etag)) => {
                        found.cards.push(RemoteCard {
                            href,
                            etag,
                            vcard: crlf(&vcard),
                        });
                    }
                    // A server may fail one card of a report and still give
                    // it when asked for that one alone.
                    _ => self.get_card(&href, &mut found)?,
                }
            }
        }
        Ok(found)
    }

    fn put(
        &mut self,
        href: &str,
        vcard: &str,
        condition: &Condition,
    ) -> Result<Stored, RemoteError> {
        let (name, value) = match condition {
            Condition::Create => ("If-None-Match", "*"),
            // A server that gave no entity tag cannot be held to one.
            Condition::Match(etag) if etag.is_empty() => ("If-Match", "*"),
            Condition::Match(etag) => ("If-Match", etag.as_str()),
        };
        let reply = self.http.call(
            "PUT",
            href,
            &[("Content-Type", VCARD), (name, value)],
            vcard.as_bytes(),
        )?;
        match reply.status {
            200 | 201 | 204 => Ok(Stored::Saved {
                href: None,
                etag: reply.etag,
            }),
            412 => Ok(Stored::Conflict { href: None }),
            _ => Err(reply.error()),
        }
    }

    fn delete(&mut self, href: &str, etag: &str) -> Result<Removed, RemoteError> {
        let condition = if etag.is_empty() { "*" } else { etag };
        let reply = self
            .http
            .call("DELETE", href, &[("If-Match", condition)], &[])?;
        match reply.status {
            200 | 204 => Ok(Removed::Removed),
            404 | 410 => Ok(Removed::Missing),
            412 => Ok(Removed::Conflict),
            _ => Err(reply.error()),
        }
    }
}
