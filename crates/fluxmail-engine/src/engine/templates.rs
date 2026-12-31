//! Message templates: drafts kept under a name, with `{{placeholders}}` a
//! request fills in, and the mail merge that sends one template to many
//! people through the outbox.

use std::collections::{BTreeMap, HashSet};

use fluxmail_proto::{
    Account, AttachmentContent, ComposeId, Correspondent, Draft, Event, IdentityId, MergeFile,
    MergeRequest, Template, TemplateDraft, TemplateId, TemplateRequest,
};

use super::Engine;
use super::outgoing::{choose_identity, configured, validate_address};
use crate::compose::quote::escape;
use crate::shared::{Locked, Shared};
use crate::{Error, StorageError};

/// How many characters a name may have.
const MAX_NAME_CHARS: usize = 256;

/// How many messages one mail merge may queue.
const MAX_MERGE_ROWS: usize = fluxmail_proto::ContactMergeReview::MAX_ROWS;

impl Engine {
    pub(super) fn merge_history(
        &self,
        account: fluxmail_proto::AccountId,
        before: Option<fluxmail_proto::OutboxId>,
    ) -> Result<Option<fluxmail_proto::MergeHistory>, Error> {
        use fluxmail_proto::{FailureKind, MergeStatus, OutboxState};
        let storage = self.shared.lock()?;
        let owner = configured(&*storage, account)?;
        let mailbox = crate::driver::jmap::evidence_key(&*storage, &owner)?
            .ok_or(Error::RecordMailboxUnknown)?;
        let Some(mut history) = storage.merge_history(account, &mailbox, before)? else {
            return Ok(None);
        };
        let live: BTreeMap<_, _> = storage
            .outbox(Some(account))?
            .into_iter()
            .map(|entry| (entry.item.id, entry))
            .collect();
        for row in &mut history.rows {
            if let Some(entry) = live.get(&row.id) {
                row.status = match &entry.item.state {
                    _ if entry.delivered || entry.item.accepted => MergeStatus::Sent,
                    _ if entry.uncertain => MergeStatus::Unknown,
                    OutboxState::Failed(error) if error.kind == FailureKind::Unconfirmed => {
                        MergeStatus::Unknown
                    }
                    OutboxState::Failed(_) => MergeStatus::Failed,
                    OutboxState::Queued | OutboxState::Working => MergeStatus::Waiting,
                    OutboxState::Returned => MergeStatus::Canceled,
                };
            }
        }
        Ok(Some(history))
    }

    pub(super) fn confirm_merge(
        &self,
        account: fluxmail_proto::AccountId,
        id: fluxmail_proto::OutboxId,
        previous: Option<i64>,
        confirmed: bool,
    ) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let owner = configured(&*storage, account)?;
        let mailbox = crate::driver::jmap::evidence_key(&*storage, &owner)?
            .ok_or(Error::RecordMailboxUnknown)?;
        let now = confirmed.then(|| self.shared.clock.now());
        if !storage.confirm_merge(account, &mailbox, id, previous, now)? {
            return Err(invalid("this batch or its confirmation has changed"));
        }
        storage.publish(Event::MergeHistoryChanged { account });
        Ok(())
    }

    pub(super) fn templates(&self) -> Result<Vec<Template>, Error> {
        Ok(self.shared.lock()?.templates()?)
    }

    pub(super) fn add_template(&self, name: &str, mut draft: TemplateDraft) -> Result<(), Error> {
        let name = checked_name(name)?;
        self.materialize_template(&mut draft)?;
        self.shared
            .lock()?
            .insert_template(name, &draft)
            .map_err(|error| named(error, name))?;
        announce(&self.shared)
    }

    pub(super) fn update_template(
        &self,
        id: TemplateId,
        name: &str,
        mut draft: TemplateDraft,
    ) -> Result<(), Error> {
        let name = checked_name(name)?;
        self.materialize_template(&mut draft)?;
        self.shared
            .lock()?
            .update_template(id, name, &draft)
            .map_err(|error| named(error, name))?
            .ok_or(Error::TemplateNotFound(id))?;
        announce(&self.shared)
    }

    pub(super) fn remove_template(&self, id: TemplateId) -> Result<(), Error> {
        if !self.shared.lock()?.delete_template(id)? {
            return Err(Error::TemplateNotFound(id));
        }
        announce(&self.shared)
    }

    /// A draft made of the template, its subject and bodies filled with the
    /// request's values. Nothing is saved.
    pub(super) fn template_draft(&self, request: &TemplateRequest) -> Result<Draft, Error> {
        let (template, identity) =
            self.load(request.template, request.account, request.identity)?;
        if request
            .expected_template
            .as_ref()
            .is_some_and(|expected| *expected != template.merge_text_fingerprint())
        {
            return Err(Error::MergeTemplateChanged);
        }
        Ok(fill_draft(
            &template,
            request.account,
            request.compose,
            identity,
            Recipients::Template,
            &request.values,
        ))
    }

    /// Queues one message per row, as [`Engine::send_message`] queues one.
    pub(super) fn send_merge(
        &self,
        request: MergeRequest,
        selection: Option<fluxmail_proto::ContactMergeSelection>,
        receipt: Option<fluxmail_proto::Bytes>,
    ) -> Result<(), Error> {
        if receipt
            .as_ref()
            .is_some_and(|token| token.0.len() != MergeRequest::RECEIPT_BYTES)
        {
            return Err(invalid("invalid mail merge receipt identifier"));
        }
        let account = request.account;
        let identity = request.identity;
        let first = request.compose;
        let rows = u32::try_from(request.rows.len()).unwrap_or(u32::MAX);
        let mut queued = Vec::new();
        let result = self.queue_merge(request, selection, &mut queued);
        if let Some(receipt) = receipt {
            // A failed command may have committed any prefix, including all
            // the rows. Report it independently of the final outbox read.
            let announced = self.shared.lock().map(|storage| {
                storage.publish(Event::MergeQueued {
                    receipt,
                    account,
                    identity,
                    first,
                    rows,
                    queued,
                });
            });
            return result.and(announced);
        }
        result
    }

    fn queue_merge(
        &self,
        request: MergeRequest,
        selection: Option<fluxmail_proto::ContactMergeSelection>,
        queued: &mut Vec<fluxmail_proto::OutboxId>,
    ) -> Result<(), Error> {
        if request.rows.is_empty() {
            return Err(invalid("a mail merge needs at least one row"));
        }
        if request.rows.len() > MAX_MERGE_ROWS {
            return Err(invalid(&format!(
                "a mail merge may have {MAX_MERGE_ROWS} rows at most"
            )));
        }
        for row in &request.rows {
            validate_address(&row.to.address)?;
        }
        let (template, identity) =
            self.load(request.template, request.account, request.identity)?;
        // The template can change between approval and dispatch. Compare
        // against the same owned draft used for every row, before queuing any.
        let reviewed = match &request.expected_template {
            Some(expected) => *expected == template.merge_text_fingerprint(),
            None => request.rows.iter().all(|row| row.personal_file.is_none()),
        };
        if !reviewed {
            return Err(Error::MergeTemplateChanged);
        }
        if template.attachments != request.checked_attachments {
            return Err(invalid(
                "the template attachments changed; check them again",
            ));
        }
        verify_row_files(&request, selection.is_some())?;
        let check = match selection {
            Some(selection) => Some(super::contacts::MergeCheck::new(
                &self.shared.lock()?,
                &request,
                selection,
                &template,
            )?),
            None => None,
        };
        let MergeRequest {
            account,
            expected_sender,
            expected_mailbox,
            compose,
            rows,
            checked_attachments,
            ..
        } = request;
        drop(checked_attachments);
        // Every row's compose id is known before the first is queued.
        let overflow = u64::try_from(rows.len())
            .ok()
            .and_then(|count| compose.0.checked_add(count))
            .is_none();
        if overflow {
            return Err(invalid("the compose ids of the rows overflow"));
        }
        let drafts = (0u64..).zip(rows).map(|(offset, row)| {
            let mut draft = fill_draft(
                &template,
                account,
                ComposeId(compose.0.saturating_add(offset)),
                identity,
                Recipients::Only(row.to),
                &row.values,
            );
            draft.expected_sender.clone_from(&expected_sender);
            draft.expected_mailbox.clone_from(&expected_mailbox);
            if let Some(file) = row.personal_file {
                draft.attachments.push(file.into_attachment());
            }
            draft
        });
        self.send_all(account, drafts, check, queued)
    }

    /// The template, and the identity a draft of it for `account` is sent
    /// as: the one asked for, else the template's when it is the account's,
    /// else `None` (the default).
    fn load(
        &self,
        id: TemplateId,
        account: fluxmail_proto::AccountId,
        wanted: Option<IdentityId>,
    ) -> Result<(TemplateDraft, Option<IdentityId>), Error> {
        let mut storage = self.shared.lock()?;
        let template = storage.template(id)?.ok_or(Error::TemplateNotFound(id))?;
        let account = configured(&*storage, account)?;
        let identity = identity_for(&mut storage, &account, wanted, &template.draft)?;
        Ok((template.draft, identity))
    }
}

fn identity_for(
    storage: &mut Locked<'_>,
    account: &Account,
    wanted: Option<IdentityId>,
    template: &TemplateDraft,
) -> Result<Option<IdentityId>, Error> {
    if wanted.is_some() {
        return Ok(Some(choose_identity(storage, account, wanted)?.id));
    }
    Ok(match template.identity {
        Some(id) => storage
            .identity(id)?
            .filter(|identity| identity.account == account.id)
            .map(|identity| identity.id),
        None => None,
    })
}

// Validate the complete batch before sending even the first message. An
// interrupted run retries a subset with the same address/file bindings.
fn verify_row_files(request: &MergeRequest, directory: bool) -> Result<(), Error> {
    if !request.rows.iter().any(|row| row.personal_file.is_some()) {
        return Ok(());
    }
    if directory {
        return Err(invalid("individual files require a reviewed spreadsheet"));
    }
    let mut names: HashSet<_> = request
        .checked_attachments
        .iter()
        .map(|f| f.name.trim().to_lowercase())
        .collect();
    let shared = fluxmail_proto::MergeFile::shared_contents(&request.checked_attachments);
    let mut addresses = HashSet::new();
    let mut total = 0_usize;
    for row in &request.rows {
        let Some(file) = &row.personal_file else {
            return Err(invalid("missing individual attachment"));
        };
        let address = super::contacts::roster_address(&row.to.address)
            .ok_or_else(|| invalid("invalid individual attachment recipient"))?;
        total = total.saturating_add(file.data.0.len());
        if file.address != row.to.address
            || !MergeFile::valid_name(&file.name)
            || file.data.0.is_empty()
            || file.data.0.len() > MergeFile::MAX_BYTES
            || total > MergeFile::MAX_BATCH_BYTES
            || !names.insert(file.name.to_lowercase())
            || shared.contains(file.data.0.as_slice())
            || !addresses.insert(address)
        {
            return Err(invalid("invalid or ambiguous individual attachment"));
        }
    }
    Ok(())
}

/// Who a draft made of a template goes to.
enum Recipients {
    /// The template's own.
    Template,
    /// This person alone.
    Only(Correspondent),
}

fn fill_draft(
    template: &TemplateDraft,
    account: fluxmail_proto::AccountId,
    compose: ComposeId,
    identity: Option<IdentityId>,
    recipients: Recipients,
    values: &BTreeMap<String, String>,
) -> Draft {
    let (to, cc, bcc) = match recipients {
        Recipients::Template => (
            template.to.clone(),
            template.cc.clone(),
            template.bcc.clone(),
        ),
        Recipients::Only(person) => (vec![person], Vec::new(), Vec::new()),
    };
    Draft {
        compose,
        account,
        identity,
        expected_sender: None,
        expected_mailbox: None,
        to,
        cc,
        bcc,
        subject: fill(&template.subject, values, Context::Header),
        text: template
            .text
            .as_deref()
            .map(|text| fill(text, values, Context::Text)),
        html: template
            .html
            .as_deref()
            .map(|html| fill(html, values, Context::Html)),
        attachments: template.attachments.clone(),
        reply_of: None,
        forward_of: None,
        request_receipt: false,
        protection: None,
        dsn: None,
        require_tls: false,
        priority: None,
        sensitivity: None,
        reply_to: None,
        headers: Vec::new(),
        invitation: None,
        deliver_by: None,
    }
}

/// Where a filled text ends up, which decides how a value is written into it.
#[derive(Clone, Copy)]
enum Context {
    Text,
    /// A value is escaped: it is text, not markup.
    Html,
    /// A header field: line breaks in a value become blanks.
    Header,
}

/// `text` with each `{{name}}` replaced by the value of `name`. Blanks
/// around the name are ignored; a name is letters, digits, `_`, `-` and `.`.
/// What is not a placeholder, and a placeholder without a value, stays as
/// written.
fn fill(text: &str, values: &BTreeMap<String, String>, context: Context) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after_open)) = rest.split_once("{{") {
        out.push_str(before);
        let Some((inner, after)) = after_open.split_once("}}") else {
            out.push_str("{{");
            rest = after_open;
            break;
        };
        let name = inner.trim();
        let is_name = !name.is_empty()
            && name
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.'));
        let value = is_name.then(|| values.get(name)).flatten();
        match value {
            Some(value) => match context {
                Context::Text => out.push_str(value),
                Context::Html => out.push_str(&escape(value)),
                Context::Header => {
                    out.extend(
                        value
                            .chars()
                            .map(|ch| if ch.is_control() { ' ' } else { ch }),
                    );
                }
            },
            None if is_name => {
                out.push_str("{{");
                out.push_str(inner);
                out.push_str("}}");
            }
            // Not a placeholder: the braces may open another one.
            None => {
                out.push_str("{{");
                rest = after_open;
                continue;
            }
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// `name` trimmed, when it can name a template.
fn checked_name(name: &str) -> Result<&str, Error> {
    let name = name.trim();
    if name.is_empty() {
        return Err(invalid("a template needs a name"));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(invalid(&format!(
            "the name of a template is longer than {MAX_NAME_CHARS} characters"
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(invalid(
            "the name of a template contains control characters",
        ));
    }
    Ok(name)
}

impl Engine {
    /// Templates outlive the editor and belong to no account. Resolve
    /// staged files before taking the storage lock; never persist a token,
    /// source identity or a reference to a stored message.
    fn materialize_template(&self, draft: &mut TemplateDraft) -> Result<(), Error> {
        for file in &mut draft.attachments {
            match &file.content {
                AttachmentContent::Bytes(_) => {}
                AttachmentContent::Staged {
                    token,
                    size,
                    copied_from,
                    ..
                } => {
                    let bytes = self.staged_bytes(token, *size)?;
                    file.content =
                        AttachmentContent::Bytes(if matches!(copied_from, Some((_, None))) {
                            super::outgoing::without_blind(bytes)
                        } else {
                            bytes
                        });
                }
                AttachmentContent::Message(_) | AttachmentContent::Part { .. } => {
                    return Err(invalid(
                        "a template keeps attachments that hold their bytes only",
                    ));
                }
            }
        }
        Ok(())
    }
}

fn invalid(message: &str) -> Error {
    Error::InvalidTemplate(message.to_owned())
}

/// A name another template holds is a conflict; any other failure is the
/// storage's.
fn named(error: StorageError, name: &str) -> Error {
    match error {
        StorageError::Duplicate => Error::TemplateExists(name.to_owned()),
        other => other.into(),
    }
}

/// Tells the subscribers the templates as they are now.
fn announce(shared: &Shared) -> Result<(), Error> {
    let storage = shared.lock()?;
    storage.publish(Event::TemplatesChanged(storage.templates()?));
    Ok(())
}

#[cfg(test)]
mod tests;
