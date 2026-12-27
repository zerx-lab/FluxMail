//! Publishing a key through the mail protocol of the Web Key Directory
//! (draft-koch-openpgp-webkey-service, section 4):
//!
//! 1. The key goes, as a PGP/MIME `application/pgp-keys` part, to the
//!    submission address the domain's directory names, encrypted to that
//!    address's key when it has one.
//! 2. The provider answers with a confirmation request: a signed message
//!    whose `application/vnd.gnupg.wks` part is encrypted to the key. When
//!    the person opens it, the engine checks the provider's signature and
//!    what the request says, and sends the confirmation response (signed
//!    with the key, encrypted to the provider's key). The provider
//!    publishes the key once it has checked the nonce.
//!
//! Both mails go through the outbox like any other, from the account the
//! key belongs to.

use std::sync::Arc;

use fluxmail_proto::{
    AccountId, ComposeId, Correspondent, CryptoScheme, EmailAddress, Event, KeyPublication,
    KeyPublicationState, KeyPublishTarget, MessageSecurity, OutboxKind, SignatureStatus,
};

use super::{open, recipient_key, require_secret};
use crate::compose::{self, Outgoing};
use crate::engine::outgoing::enqueue;
use crate::shared::Shared;
use crate::{
    CryptoError, Error, HeldKey, NewOutbox, OutboxPhase, Protect, RemoteErrorKind, StoredKey, parse,
};

use super::discovery;
use super::publish::set_publication;

/// The submission address file is one line: anything longer is not it.
const SUBMISSION_FILE_LIMIT: usize = 1024;

/// A publication that waits for the confirmation request of the provider
/// whose submission address is `submission`.
pub(super) struct Awaiting {
    publication: KeyPublication,
    key: HeldKey,
    /// The address the key is published for.
    address: EmailAddress,
    pub(super) submission: EmailAddress,
}

/// Mails the key to the submission address of `address`'s domain and returns
/// that address.
pub(super) fn submit(
    shared: &Arc<Shared>,
    account: AccountId,
    key: &HeldKey,
    address: &EmailAddress,
) -> Result<EmailAddress, Error> {
    let submission = submission_address(shared, address)?;
    let provider = provider_key(shared, account, &submission)?;
    let armored = shared.crypto.export(CryptoScheme::OpenPgp, &key.public)?;
    let entity = format!(
        "Content-Type: application/pgp-keys\r\n\r\n{}\r\n",
        crlf(&armored)
    )
    .into_bytes();
    let entity = match &provider {
        Some(provider) => shared.crypto.protect(&Protect {
            scheme: CryptoScheme::OpenPgp,
            entity: &entity,
            sign: None,
            encrypt_to: &[provider.public.as_slice()],
            hidden_to: &[],
            inline: false,
        })?,
        None => entity,
    };
    queue(
        shared,
        account,
        address,
        &submission,
        "Key publishing request",
        &entity,
    )?;
    Ok(submission)
}

/// The publications of keys of `account` that wait for a confirmation
/// request from `sender`.
pub(super) fn awaiting(
    shared: &Shared,
    account: AccountId,
    sender: &str,
) -> Result<Vec<Awaiting>, Error> {
    let storage = shared.lock()?;
    let mut waiting = Vec::new();
    for publication in storage.key_publications()? {
        let (
            KeyPublicationState::AwaitingConfirmation { submission },
            KeyPublishTarget::WebKeyDirectory { address },
        ) = (&publication.state, &publication.target)
        else {
            continue;
        };
        if !submission.as_str().eq_ignore_ascii_case(sender) {
            continue;
        }
        let (submission, address) = (submission.clone(), address.clone());
        let Some(key) = storage.key(publication.key)? else {
            continue;
        };
        if key.info.account == Some(account) {
            waiting.push(Awaiting {
                publication,
                key,
                address,
                submission,
            });
        }
    }
    Ok(waiting)
}

/// Answers the confirmation request `entity` (the signed content of a
/// message from `sender`, which was judged as `security`) when it is one the
/// provider's signature, the key's fingerprint, its address and the
/// `sender` of the request all agree on with one of the `waiting`
/// publications. Whatever else it is, nothing is sent.
pub(super) fn answer(
    shared: &Arc<Shared>,
    account: AccountId,
    sender: &str,
    waiting: &[Awaiting],
    entity: &[u8],
    security: &MessageSecurity,
) -> Result<(), Error> {
    let Some(first) = waiting.first() else {
        return Ok(());
    };
    let Some(provider) = stored_provider_key(shared, account, &first.submission)? else {
        return Ok(());
    };
    let signed_by_provider = security.signature.as_ref().is_some_and(|signature| {
        matches!(
            signature.status,
            SignatureStatus::Valid | SignatureStatus::Unverified
        ) && signature
            .fingerprint
            .as_deref()
            .is_some_and(|fingerprint| fingerprint.eq_ignore_ascii_case(&provider.info.fingerprint))
    });
    if !signed_by_provider {
        log::info!("a message from {sender} is no confirmation request: not signed by its key");
        return Ok(());
    }
    let Some(sealed) = parse::wks::request_part(entity) else {
        return Ok(());
    };
    // The part is an armored message of its own, which only the key opens.
    let mut message = b"Content-Type: text/plain; charset=utf-8\r\n\r\n".to_vec();
    message.extend_from_slice(&sealed);
    let Some(opened) = open(shared, account, &message, Some(sender))? else {
        return Ok(());
    };
    let Some(request) = opened
        .entity
        .as_deref()
        .filter(|_| opened.security.decrypted)
        .and_then(parse::wks::text)
        .and_then(|text| parse::wks::confirmation_request(&text))
    else {
        log::info!("a message from {sender} holds no confirmation request");
        return Ok(());
    };
    let Some(target) = waiting.iter().find(|candidate| {
        candidate
            .key
            .info
            .fingerprint
            .eq_ignore_ascii_case(&request.fingerprint)
            && candidate
                .address
                .as_str()
                .eq_ignore_ascii_case(&request.address)
    }) else {
        log::warn!(
            "{sender} asks to confirm a key publication of {} that was never started",
            request.address
        );
        return Ok(());
    };
    // The response goes to the mailbox the request names, which must be the
    // one it came from.
    let Some(reply_to) = EmailAddress::parse(&request.sender)
        .ok()
        .filter(|reply_to| reply_to.as_str().eq_ignore_ascii_case(sender))
    else {
        log::warn!(
            "{sender} asks for the confirmation to go to {}",
            request.sender
        );
        return Ok(());
    };
    let text = format!(
        "type: confirmation-response\r\nsender: {}\r\naddress: {}\r\nnonce: {}\r\n",
        request.sender, request.address, request.nonce
    );
    let plain = format!(
        "Content-Type: application/vnd.gnupg.wks\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{text}"
    );
    let signer = StoredKey {
        public: target.key.public.clone(),
        secret: Some(require_secret(shared, &target.key.info)?),
    };
    let response = shared.crypto.protect(&Protect {
        scheme: CryptoScheme::OpenPgp,
        entity: plain.as_bytes(),
        sign: Some(&signer),
        encrypt_to: &[provider.public.as_slice()],
        hidden_to: &[],
        inline: false,
    })?;
    if !claim(shared, target)? {
        return Ok(());
    }
    let sent = queue(
        shared,
        account,
        &target.address,
        &reply_to,
        "Key publication confirmation",
        &response,
    );
    if sent.is_err() {
        // Nothing went out: the next time the request is opened answers it.
        set_publication(
            shared,
            target.publication.key,
            target.publication.target.clone(),
            target.publication.state.clone(),
        )?;
    }
    sent
}

/// Marks the publication confirmed, unless that already happened, so that
/// a request opened twice is answered once. Whether this call did.
fn claim(shared: &Shared, target: &Awaiting) -> Result<bool, Error> {
    let mut storage = shared.lock()?;
    let waiting = storage.key_publications()?.into_iter().any(|publication| {
        publication.key == target.publication.key
            && publication.target == target.publication.target
            && matches!(
                publication.state,
                KeyPublicationState::AwaitingConfirmation { .. }
            )
    });
    if !waiting {
        return Ok(false);
    }
    storage.put_key_publication(&KeyPublication {
        state: KeyPublicationState::Confirmed,
        updated: shared.clock.now(),
        ..target.publication.clone()
    })?;
    storage.publish(Event::KeyPublicationsChanged(storage.key_publications()?));
    Ok(true)
}

/// The address a domain's directory names for key submissions: the one line
/// of `submission-address`, in the advanced directory at
/// `openpgpkey.<domain>` or else in the direct one at the domain itself.
fn submission_address(shared: &Shared, address: &EmailAddress) -> Result<EmailAddress, Error> {
    let domain = address
        .as_str()
        .rsplit_once('@')
        .map(|(_, domain)| domain)
        .filter(|domain| discovery::is_plain_domain(domain))
        .ok_or_else(|| {
            CryptoError::Unusable(format!(
                "no Web Key Directory can be asked for {}",
                address.as_str()
            ))
        })?;
    let urls = [
        format!("https://openpgpkey.{domain}/.well-known/openpgpkey/{domain}/submission-address"),
        format!("https://{domain}/.well-known/openpgpkey/submission-address"),
    ];
    let mut answered = false;
    let mut unreachable = None;
    for url in &urls {
        match shared.certificates.get(url) {
            Ok(body) => {
                answered = true;
                let found = Some(&body)
                    .filter(|body| body.len() <= SUBMISSION_FILE_LIMIT)
                    .and_then(|body| std::str::from_utf8(body).ok())
                    .and_then(|text| text.lines().next())
                    .and_then(|line| EmailAddress::parse(line.trim()).ok());
                if let Some(found) = found {
                    return Ok(found);
                }
                log::debug!("{url} names no submission address");
            }
            Err(error) => {
                log::debug!("no submission address at {url}: {error}");
                if error.kind == RemoteErrorKind::Unreachable {
                    unreachable.get_or_insert(error);
                } else {
                    answered = true;
                }
            }
        }
    }
    match unreachable {
        Some(error) if !answered => Err(error.into()),
        _ => Err(
            CryptoError::Unusable(format!("{domain} publishes no address to submit keys to"))
                .into(),
        ),
    }
}

/// The OpenPGP key held for the provider's submission address, looked up
/// and kept (unverified, like any key found by itself) when there is none;
/// `None` when the provider has no key to find.
pub(super) fn provider_key(
    shared: &Shared,
    account: AccountId,
    submission: &EmailAddress,
) -> Result<Option<HeldKey>, Error> {
    if let Some(held) = stored_provider_key(shared, account, submission)? {
        return Ok(Some(held));
    }
    let _scope = shared.network.enter(account);
    let found = match discovery::lookup(shared, submission) {
        Ok(found) => found,
        Err(error) => {
            log::info!("cannot look for a key of {}: {error}", submission.as_str());
            return Ok(None);
        }
    };
    let Some(first) = found.into_iter().next() else {
        return Ok(None);
    };
    discovery::store(shared, first)?;
    stored_provider_key(shared, account, submission)
}

fn stored_provider_key(
    shared: &Shared,
    account: AccountId,
    submission: &EmailAddress,
) -> Result<Option<HeldKey>, Error> {
    let now = shared.clock.now();
    recipient_key(
        shared,
        account,
        &submission.as_str().to_lowercase(),
        CryptoScheme::OpenPgp,
        now,
    )
}

/// Puts a message of `account` from `from` to `to` in the outbox. `entity`
/// is its whole MIME entity (header fields and body), which carries any
/// protection already.
fn queue(
    shared: &Arc<Shared>,
    account: AccountId,
    from: &EmailAddress,
    to: &EmailAddress,
    subject: &str,
    entity: &[u8],
) -> Result<(), Error> {
    let (name, remote) = {
        let storage = shared.lock()?;
        let row = storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?;
        let identity = storage
            .identities(Some(account))?
            .into_iter()
            .find(|identity| {
                identity
                    .address
                    .as_str()
                    .eq_ignore_ascii_case(from.as_str())
            });
        match identity {
            Some(identity) => (identity.name, identity.remote_id),
            None => (row.display_name, None),
        }
    };
    let date = shared.clock.now();
    let outgoing = Outgoing {
        from: Correspondent {
            name: Some(name).filter(|name| !name.is_empty()),
            address: from.as_str().to_owned(),
        },
        reply_to: None,
        to: vec![Correspondent {
            name: None,
            address: to.as_str().to_owned(),
        }],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: subject.to_owned(),
        text: None,
        html: None,
        files: Vec::new(),
        reply: None,
        date,
        message_id: compose::new_message_id(from.as_str()),
        request_receipt: false,
        autocrypt: None,
        priority: None,
        sensitivity: None,
        headers: Vec::new(),
        calendar: None,
    };
    let envelope = match remote {
        Some(remote) => compose::envelope(&outgoing).with_identity(remote),
        None => compose::envelope(&outgoing),
    };
    enqueue(
        shared,
        NewOutbox {
            compose: ComposeId(0),
            account,
            kind: OutboxKind::Send,
            phase: OutboxPhase::Ready,
            raw: compose::wrap(&compose::headers(&outgoing), entity),
            envelope,
            subject: outgoing.subject,
            to: outgoing.to,
            replaces: None,
            reply_of: None,
            forward_of: None,
            receipt_for: None,
            queued_at: date,
            schedule: None,
        },
    )
}

/// `text` with CRLF line ends.
fn crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

#[cfg(test)]
mod tests {
    use super::crlf;

    #[test]
    fn line_ends_become_crlf_whatever_they_were() {
        assert_eq!(crlf("a\nb\r\nc"), "a\r\nb\r\nc");
    }
}
