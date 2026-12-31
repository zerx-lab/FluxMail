//! A local preview authorizes exactly the reviewed messages and folder.
//! Re-check before the first read, and again under each chunk's write lock.

use super::{Engine, Error, Placement, Storage, Tally, import_target, mbox};
use fluxmail_proto::{ImportDestination, MessageFormat, ReviewedMail};

pub(super) fn verify(db: &dyn Storage, review: &ImportDestination) -> Result<Placement, Error> {
    let (account, placement) = import_target(db, review.mailbox)?;
    let who = db
        .account(account)?
        .ok_or(Error::AccountNotFound(account))?;
    if account != review.account
        || review.uploads != (placement != Placement::Local)
        || who.mailbox_fingerprint() != review.fingerprint
        || Engine::transfer_target(db, &who)? != review.target
        || db
            .mailbox(review.mailbox)?
            .is_none_or(|f| f.mailbox.path != review.path || f.mailbox.role != review.role)
    {
        return Err(Error::CrossAccount);
    }
    Ok(placement)
}

impl Engine {
    pub(super) fn import_reviewed(
        &self,
        destination: ImportDestination,
        messages: Vec<ReviewedMail>,
        mut tally: Tally,
    ) -> Result<(), Error> {
        let placement = verify(&*self.shared.lock()?, &destination)?;
        let malformed = || Error::InvalidTransfer("invalid reviewed message selection".to_owned());
        if messages.is_empty()
            || messages.len() > ReviewedMail::MAX_MESSAGES
            || messages
                .iter()
                .fold(0_usize, |sum, m| sum.saturating_add(m.data.0.len()))
                > ReviewedMail::MAX_TOTAL_BYTES
        {
            return Err(malformed());
        }
        // Parse and validate all selections before the first insertion. An
        // ambiguous archive boundary cannot append an unreviewed message.
        let mut files = Vec::with_capacity(messages.len());
        for entry in messages {
            let file = match entry.format {
                MessageFormat::Eml => mbox::read_eml(&entry.data)?,
                MessageFormat::Mbox => {
                    let mut part = mbox::read(&entry.data)?;
                    if part.len() != 1 {
                        return Err(malformed());
                    }
                    part.pop().ok_or_else(malformed)?
                }
            };
            files.push(file);
        }
        let account = destination.account;
        let mailbox = destination.mailbox;
        tally.reviewed = Some(destination);
        let result = self.import_stream(
            account,
            mailbox,
            placement,
            files.into_iter().map(|file| Ok(Some(file))),
            &mut tally,
        );
        self.conclude_import(account, Some(mailbox), tally, result)
    }
}
