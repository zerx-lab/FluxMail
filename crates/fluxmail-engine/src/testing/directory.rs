//! Scripted adapters for what a certificate points to and for LDAP
//! directories: what each answers is set by the test, and what the engine
//! asked is shown back.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use fluxmail_proto::Directory;

use super::engine::{
    CertificateFetcher, DirectoryAuth, DirectoryConnector, DirectoryQuery, DirectoryRecord,
    HttpAnswer, RemoteError, RemoteErrorKind,
};

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One search a [`FakeDirectory`] answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Search {
    pub(crate) host: String,
    pub(crate) password: Option<String>,
    /// The certificates (DER, concatenated) offered for `EXTERNAL`.
    pub(crate) certificates: Option<Vec<u8>>,
    /// The directory as the engine passed it, search settings included.
    pub(crate) directory: Directory,
    /// `address:` or `text:` and what was looked for.
    pub(crate) query: String,
}

/// Directories by host: the entries each holds. Clones share state.
#[derive(Clone, Default)]
pub(crate) struct FakeDirectory(Arc<Mutex<DirectoryData>>);

#[derive(Default)]
struct DirectoryData {
    records: HashMap<String, Vec<DirectoryRecord>>,
    down: HashSet<String>,
    searches: Vec<Search>,
}

impl FakeDirectory {
    /// Adds an entry to the directory at `host`.
    pub(crate) fn put(&self, host: &str, record: DirectoryRecord) {
        locked(&self.0)
            .records
            .entry(host.to_owned())
            .or_default()
            .push(record);
    }

    /// Drops every entry of the directory at `host`.
    pub(crate) fn clear(&self, host: &str) {
        locked(&self.0).records.remove(host);
    }

    /// Makes the directory at `host` unreachable.
    pub(crate) fn take_down(&self, host: &str) {
        locked(&self.0).down.insert(host.to_owned());
    }

    pub(crate) fn searches(&self) -> Vec<Search> {
        locked(&self.0).searches.clone()
    }
}

impl DirectoryConnector for FakeDirectory {
    fn search(
        &self,
        directory: &Directory,
        auth: DirectoryAuth<'_>,
        query: &DirectoryQuery<'_>,
    ) -> Result<Vec<DirectoryRecord>, RemoteError> {
        let mut data = locked(&self.0);
        data.searches.push(Search {
            host: directory.host.clone(),
            password: match auth {
                DirectoryAuth::Password(password) => Some(password.to_owned()),
                DirectoryAuth::Anonymous | DirectoryAuth::Certificate(_) => None,
            },
            certificates: match auth {
                DirectoryAuth::Certificate(certificate) => Some(certificate.certificates.to_vec()),
                DirectoryAuth::Anonymous | DirectoryAuth::Password(_) => None,
            },
            directory: directory.clone(),
            query: match query {
                DirectoryQuery::Address(address) => format!("address:{address}"),
                DirectoryQuery::Text(text) => format!("text:{text}"),
            },
        });
        if data.down.contains(&directory.host) {
            return Err(RemoteError::new(
                RemoteErrorKind::Unreachable,
                "the directory is down",
            ));
        }
        let records = data
            .records
            .get(&directory.host)
            .cloned()
            .unwrap_or_default();
        Ok(records
            .into_iter()
            .filter(|record| match query {
                DirectoryQuery::Address(address) => record
                    .addresses
                    .iter()
                    .any(|candidate| candidate.eq_ignore_ascii_case(address)),
                DirectoryQuery::Text(text) => {
                    let text = text.to_lowercase();
                    record.name.to_lowercase().contains(&text)
                        || record
                            .addresses
                            .iter()
                            .any(|address| address.to_lowercase().contains(&text))
                }
            })
            .collect())
    }
}

/// What the hosts at some URLs answer. Clones share state.
#[derive(Clone, Default)]
pub(crate) struct FakeCertificates(Arc<Mutex<CertificateData>>);

#[derive(Default)]
struct CertificateData {
    answers: HashMap<String, HttpAnswer>,
    held: Option<(Sender<()>, Receiver<()>)>,
    requests: Vec<String>,
    posted: Vec<(String, Vec<u8>)>,
}

impl FakeCertificates {
    /// Makes `url` answer `body`.
    pub(crate) fn serve(&self, url: &str, body: &[u8]) {
        self.redirect(url, url, body);
    }

    /// Makes `url` lead to `landed`, which answers `body`.
    pub(crate) fn redirect(&self, url: &str, landed: &str, body: &[u8]) {
        self.answer(url, landed, 200, body);
    }

    /// Makes `url` answer the HTTP error `status`.
    pub(crate) fn refuse(&self, url: &str, status: u16) {
        self.answer(url, url, status, b"");
    }

    /// Cuts `url` off again.
    pub(crate) fn cut(&self, url: &str) {
        locked(&self.0).answers.remove(url);
    }

    /// Makes the next GET say that it began, then wait for a word (or for
    /// the sender to go away) before it is answered.
    pub(crate) fn hold_next_get(&self) -> (Receiver<()>, Sender<()>) {
        let (begins, began) = channel();
        let (release, released) = channel();
        locked(&self.0).held = Some((begins, released));
        (began, release)
    }

    /// Makes `url` lead to `landed`, which answers `status` with `body`.
    pub(crate) fn answer(&self, url: &str, landed: &str, status: u16, body: &[u8]) {
        locked(&self.0).answers.insert(
            url.to_owned(),
            HttpAnswer {
                url: landed.to_owned(),
                status,
                body: body.to_vec(),
            },
        );
    }

    /// The requests the engine made, as `GET url` and `POST url type`.
    pub(crate) fn requests(&self) -> Vec<String> {
        locked(&self.0).requests.clone()
    }

    /// The URL and body of each POST the engine made, oldest first.
    pub(crate) fn posted(&self) -> Vec<(String, Vec<u8>)> {
        locked(&self.0).posted.clone()
    }
}

impl CertificateFetcher for FakeCertificates {
    fn fetch(&self, url: &str) -> Result<HttpAnswer, RemoteError> {
        let held = {
            let mut data = locked(&self.0);
            data.requests.push(format!("GET {url}"));
            data.held.take()
        };
        if let Some((begins, released)) = held {
            begins.send(()).ok();
            released.recv().ok();
        }
        locked(&self.0).answers.get(url).cloned().ok_or_else(|| {
            RemoteError::new(RemoteErrorKind::Unreachable, format!("nothing at {url}"))
        })
    }

    fn post(&self, url: &str, content_type: &str, body: &[u8]) -> Result<Vec<u8>, RemoteError> {
        let mut data = locked(&self.0);
        data.requests.push(format!("POST {url} {content_type}"));
        data.posted.push((url.to_owned(), body.to_vec()));
        let answer = data.answers.get(url).cloned().ok_or_else(|| {
            RemoteError::new(RemoteErrorKind::Unreachable, format!("nothing at {url}"))
        })?;
        answer.into_body()
    }
}
