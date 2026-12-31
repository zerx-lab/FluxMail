use std::fmt;
use std::sync::Arc;

use async_channel::Receiver;
use fluxmail_proto::{Command, Event, Query, Response};

use crate::shared::Shared;
use crate::{Abandon, EngineOptions, Error, Services};

pub(crate) mod accounts;
mod acl;
mod attachments;
pub(crate) mod authentication;
pub(crate) mod authorize;
mod backup;
pub(crate) mod calendar;
pub(crate) mod capabilities;
pub(crate) mod contacts;
mod directories;
mod dkim;
mod editable;
mod flags;
mod folders;
pub(crate) mod junk;
pub(crate) mod keys;
mod listing;
mod marks;
pub(crate) mod moves;
mod network;
pub(crate) mod notify;
mod organizer;
pub(crate) mod outgoing;
mod outlook;
mod place;
mod queue;
mod quote;
mod read;
pub(crate) mod reminders;
mod remote_content;
pub(crate) mod retention;
pub(crate) mod rules;
mod saved_searches;
pub(crate) mod senders;
pub(crate) mod sieve;
pub(crate) mod site_icons;
pub(crate) mod snooze;
mod subscriptions;
mod tags;
mod templates;
mod transfer;
mod translate;
mod trust;

/// One engine instance: its storage and services, the subscribers to its
/// events and a sync worker thread for each configured account.
///
/// `Send + Sync`: share it as `Arc<Engine>` and call it from any thread.
/// [`query`](Self::query) and [`execute`](Self::execute) block on storage
/// I/O (and, for a message body or server settings, on the network), so
/// callers on a UI or async-executor thread move them to a blocking thread
/// first.
///
/// Dropping the engine tells its workers to stop and returns at once; a
/// worker in the middle of a server call ends when the call does.
///
/// The methods answering queries and commands live in the modules below,
/// one per area, so that each can grow on its own: `accounts`, `flags`,
/// `moves`, `folders` and `read` (mail), `outgoing` (sending), `authorize`,
/// `sieve`, `junk`, `keys` and `network`.
pub struct Engine {
    shared: Arc<Shared>,
    attachments: attachments::Leases,
    subscriptions: subscriptions::Claims,
}

impl Engine {
    /// The longest display name accepted, counted in Unicode scalar values.
    pub const MAX_DISPLAY_NAME_CHARS: usize = 128;

    /// The most messages, threads or hits one query returns, whatever its
    /// `limit` asks for.
    pub const MAX_PAGE_SIZE: u32 = 500;

    /// An engine over `services`. Every account that already has server
    /// settings starts syncing at once; events about it reach those who
    /// [`subscribe`](Self::subscribe) afterwards through the sync states
    /// they query.
    pub fn new(mut services: Services, options: EngineOptions) -> Self {
        let scratch = services.scratch.take();
        let shared = Arc::new(Shared::new(services, options));
        network::restore(&shared);
        if let Err(error) = shared
            .lock()
            .and_then(|mut storage| outgoing::name_lost_answers(&mut storage))
        {
            log::error!("cannot correct the failures stored in the outbox: {error}");
        }
        let accounts = shared
            .lock()
            .and_then(|storage| storage.accounts().map_err(Error::from));
        match accounts {
            Ok(accounts) => {
                for account in accounts.iter().filter(|account| account.settings.is_some()) {
                    shared.start_worker(account.id);
                }
            }
            Err(error) => log::error!("cannot list the accounts to sync: {error}"),
        }
        shared.start_snooze_timer();
        Self {
            shared,
            attachments: attachments::Leases::new(scratch),
            subscriptions: subscriptions::Claims::default(),
        }
    }

    /// Answers `query`.
    pub fn query(&self, query: Query) -> Result<Response, Error> {
        self.query_unless(query, &Abandon::default())
    }

    /// [`query`](Self::query) for a caller that may stop waiting: after
    /// `abandon` is given up, an attachment whose download has not begun is
    /// not fetched, an export of mail ends, and the query fails.
    pub fn query_unless(&self, query: Query, abandon: &Abandon) -> Result<Response, Error> {
        match query {
            Query::Accounts => Ok(Response::Accounts(self.shared.lock()?.accounts()?)),
            Query::AccountRemovalImpact(id) => self
                .account_removal_impact(id)
                .map(Response::AccountRemovalImpact),
            Query::OutgoingServerChange { account, settings } => self
                .outgoing_server_change(account, &settings)
                .map(Response::OutgoingServerChange),
            Query::ServerSettings { address } => self
                .discovered_settings(&address)
                .map(Response::ServerSettings),
            Query::NetworkSettings => self.network_settings().map(Response::NetworkSettings),
            Query::SystemProxy => Ok(Response::SystemProxy(self.shared.network.system_proxy())),
            Query::ServerCertificate {
                protocol,
                endpoint,
                account,
            } => self
                .server_certificate(protocol, &endpoint, account)
                .map(Response::ServerCertificate),
            Query::Mailboxes => {
                let storage = self.shared.lock()?;
                Ok(Response::Mailboxes(storage.shown_mailboxes(None)?))
            }
            Query::BeginAttachmentStage { size } => self
                .attachments
                .begin_stage(size)
                .map(Response::BeginAttachmentStage),
            Query::AppendAttachmentStage {
                token,
                offset,
                bytes,
            } => {
                self.attachments.append_stage(&token, offset, &bytes.0)?;
                Ok(Response::AppendAttachmentStage)
            }
            Query::FinishAttachmentStage { token } => self
                .attachments
                .finish_stage(&token)
                .map(Response::FinishAttachmentStage),
            Query::StagedAttachmentProbe { token } => self
                .attachments
                .probe(&token)
                .map(Response::StagedAttachmentProbe),
            Query::StageAttachment { bytes } => self
                .attachments
                .stage(&bytes.0)
                .map(Response::StageAttachment),
            Query::StagedAttachment { token } => self
                .staged_attachment(&token)
                .map(Response::StagedAttachment),
            Query::BeginAttachmentRetention => self
                .attachments
                .begin()
                .map(Response::BeginAttachmentRetention),
            Query::SetAttachmentRetained {
                source,
                retained,
                operation,
            } => self.set_attachment_retained(&source, retained, operation),
            Query::AttachmentGeneration { message } => Ok(Response::AttachmentGeneration(
                self.shared.lock()?.attachment_generation(message)?,
            )),
            Query::ValidateAttachments { files } => {
                let storage = self.shared.lock()?;
                Ok(Response::ValidateAttachments(
                    files
                        .iter()
                        .map(|source| storage.attachment_member(source))
                        .collect::<Result<_, _>>()?,
                ))
            }
            Query::RefreshAttachmentIndex {
                account,
                before,
                limit,
                cached_only,
                download,
            } => self
                .refresh_attachment_index(account, before, limit, cached_only, download)
                .map(Response::RefreshAttachmentIndex),
            Query::CompareAttachments { files } => self
                .compare_attachments(files)
                .map(Response::CompareAttachments),
            Query::LocalAttachmentPreview { source, remaining } => self
                .local_attachment_preview(&source, remaining)
                .map(Response::LocalAttachmentPreview),
            Query::LocalMessageFiles { account, message } => self
                .local_message_files(account, message)
                .map(Response::LocalMessageFiles),
            Query::AttachmentArchive { account } => self
                .attachment_archive(account)
                .map(Response::AttachmentArchive),
            Query::ScanAttachmentArchive { account } => self
                .scan_attachment_archive(account)
                .map(Response::ScanAttachmentArchive),
            Query::OpenArchived { id } => self.open_archived(id).map(Response::OpenArchived),
            Query::AttachmentResults {
                filter,
                offset,
                limit,
            } => Ok(Response::AttachmentResults(
                self.shared.lock()?.attachment_results(
                    &filter,
                    offset,
                    limit.min(Self::MAX_PAGE_SIZE),
                )?,
            )),
            Query::Messages {
                scope,
                before,
                limit,
            } => self.messages(scope, before, limit).map(Response::Messages),
            Query::Threads {
                scope,
                before,
                limit,
            } => self.threads(scope, before, limit).map(Response::Threads),
            Query::Thread { id } => self.thread(id).map(Response::Thread),
            Query::ThreadPage {
                id,
                exclude,
                after,
                limit,
            } => self
                .thread_page(id, exclude, after, limit)
                .map(Response::ThreadPage),
            Query::MessageBody { id } => self.message_body(id).map(Response::MessageBody),
            Query::ReaderBody { id, local_only } => {
                self.reader_body(id, local_only).map(Response::ReaderBody)
            }
            Query::RemoteHtml { id } => self.remote_html(id).map(Response::RemoteHtml),
            Query::MessageSource { id } => self.message_source(id).map(Response::MessageSource),
            Query::MailOriginals(scope) => self.mail_originals(scope).map(Response::MailOriginals),
            Query::DownloadOriginal {
                message,
                mailbox,
                generation,
            } => self
                .download_original(message, mailbox, generation)
                .map(Response::DownloadOriginal),
            Query::ForwardedMessage { id } => {
                self.forwarded_message(id).map(Response::ForwardedMessage)
            }
            Query::UnsubscribeMethod { message } => self
                .unsubscribe_method(message)
                .map(Response::UnsubscribeMethod),
            Query::UnsubscribeMail { message } => self
                .unsubscribe_mail(message)
                .map(Response::UnsubscribeMail),
            Query::ExportMessages { messages, format } => self
                .export_messages(&messages, format)
                .map(Response::ExportMessages),
            Query::MessageAuthentication { id } => self
                .message_authentication(id)
                .map(Response::MessageAuthentication),
            Query::SenderLogo { message } => self.sender_logo(message).map(Response::SenderLogo),
            Query::SenderLogos => self.sender_logos().map(Response::SenderLogos),
            Query::SiteIcons => self.site_icons().map(Response::SiteIcons),
            Query::DkimKey { identity } => self.dkim_key(identity).map(Response::DkimKey),
            Query::DkimPublication { identity } => self
                .dkim_publication(identity)
                .map(Response::DkimPublication),
            Query::Attachment {
                message,
                part,
                range,
            } => self
                .attachment(message, part, range, abandon)
                .map(Response::Attachment),
            Query::IndexedAttachment {
                message,
                generation,
                part,
                range,
            } => {
                let check = || -> Result<(), Error> {
                    if self.shared.lock()?.attachment_generation(message)? != Some(generation) {
                        return Err(Error::MessageGone(message));
                    }
                    Ok(())
                };
                check()?;
                let bytes = self.attachment(message, part, range, abandon)?;
                check()?;
                Ok(Response::IndexedAttachment(bytes))
            }
            Query::Search(search) => self.search(search, None).map(Response::Search),
            Query::SearchChecked {
                search,
                address,
                settings,
            } => self
                .search(search, Some((address, settings)))
                .map(Response::SearchChecked),
            Query::Correspondence(request) => {
                self.correspondence(request).map(Response::Correspondence)
            }
            Query::CorrespondenceStats { people } => self
                .correspondence_stats(people)
                .map(Response::CorrespondenceStats),
            Query::MessageSummary { id } => self.message_summary(id).map(Response::MessageSummary),
            Query::ReplyActivity { source } => {
                self.reply_activity(source).map(Response::ReplyActivity)
            }
            Query::JunkFilter { account } => self.junk_filter(account).map(Response::JunkFilter),
            Query::SyncStates => {
                let storage = self.shared.lock()?;
                let accounts = storage.accounts()?;
                Ok(Response::SyncStates(self.shared.sync_states(&accounts)))
            }
            Query::PendingOperations => self.pending_operations().map(Response::PendingOperations),
            Query::Identities => self.identities().map(Response::Identities),
            Query::SmimeTrust => self.smime_trust().map(Response::SmimeTrust),
            Query::Directories => self.directories().map(Response::Directories),
            Query::Contacts { search, limit } => {
                self.contacts(&search, limit).map(Response::Contacts)
            }
            Query::ContactPage { request } => self.contact_page(request).map(Response::ContactPage),
            Query::ContactTeams => self.contact_teams().map(Response::ContactTeams),
            Query::ContactsByEmail { address } => self
                .contacts_by_email(&address)
                .map(Response::ContactsByEmail),
            Query::ContactAccounts => self.contact_accounts().map(Response::ContactAccounts),
            Query::RememberRecipients => {
                self.remember_recipients().map(Response::RememberRecipients)
            }
            Query::ForgottenAddresses => {
                self.forgotten_addresses().map(Response::ForgottenAddresses)
            }
            Query::Contact { id } => self.contact(id).map(Response::Contact),
            Query::ContactRemovalReview { people } => self
                .contact_removal_review(people)
                .map(Response::ContactRemovalReview),
            Query::VcardImportReview { data } => self
                .vcard_import_review(data)
                .map(Response::VcardImportReview),
            Query::ContactRosterReview { rows } => self
                .contact_roster_review(rows)
                .map(Response::ContactRosterReview),
            Query::ExportVcard { ids } => self.export_vcard(&ids).map(Response::ExportVcard),
            Query::ContactGroups => self.contact_groups().map(Response::ContactGroups),
            Query::ContactGroupReview { id, scope } => self
                .contact_group_review(id, &scope)
                .map(Response::ContactGroupReview),
            Query::Calendars => self.calendars().map(Response::Calendars),
            Query::CalendarRepeatPreview {
                pattern,
                from,
                zone,
            } => {
                calendar::preview::times(*pattern, from, &zone).map(Response::CalendarRepeatPreview)
            }
            Query::CalendarHolds => self.calendar_holds().map(Response::CalendarHolds),
            Query::CalendarScheduleNames { calendar } => self
                .calendar_schedule_names(calendar)
                .map(Response::CalendarScheduleNames),
            Query::CalendarSchedule {
                calendar,
                source,
                data,
            } => self
                .calendar_schedule(calendar, source, &data.0, None)
                .map(Response::CalendarSchedule),
            Query::CalendarImportPreview { calendar, data } => self
                .calendar_import(calendar, &data.0, None)
                .map(Response::CalendarImportPreview),
            Query::CalendarExport { calendar, event } => self
                .calendar_export(calendar, event)
                .map(Response::CalendarExport),
            Query::CalendarShare {
                occurrence,
                zone,
                include_location,
            } => self
                .calendar_share(&occurrence, zone.as_deref(), include_location)
                .map(Response::CalendarShare),
            Query::CalendarMeetingReview {
                account,
                event,
                instance,
            } => self
                .calendar_meeting_review(account, event, instance)
                .map(Response::CalendarMeetingReview),
            Query::CalendarOrganizer {
                account,
                event,
                instance,
            } => self
                .calendar_organizer(account, event, instance)
                .map(Response::CalendarOrganizer),
            Query::CalendarEvents { from, to, zone } => self
                .calendar_events(from, to, zone)
                .map(Response::CalendarEvents),
            Query::CalendarEvent { id } => self
                .calendar_event(id)
                .map(|event| Response::CalendarEvent(event.map(Box::new))),
            Query::CalendarReminder { token } => self
                .calendar_reminder(&token)
                .map(|item| Response::CalendarReminder(item.map(Box::new))),
            Query::CardDav { account } => self.card_dav(account).map(Response::CardDav),
            Query::DiscoverCardDav {
                account,
                username,
                password,
            } => self
                .discover_card_dav(account, username, password)
                .map(Response::DiscoverCardDav),
            Query::DirectorySearch { query } => {
                self.directory_search(&query).map(Response::DirectorySearch)
            }
            Query::DiscoverCertificates { address } => self
                .discover_certificates(&address)
                .map(Response::DiscoveredCertificates),
            Query::Outbox => self.outbox().map(Response::Outbox),
            Query::Keys => self.keys().map(Response::Keys),
            Query::ExportKey { id } => self.export_key(id).map(Response::ExportKey),
            Query::RevocationCertificate { id } => self
                .revocation_certificate(id)
                .map(Response::RevocationCertificate),
            Query::ExportSecretKey { id, passphrase } => self
                .export_secret_key(id, &passphrase)
                .map(Response::ExportSecretKey),
            Query::CertificateRequest { id } => self
                .certificate_request(id)
                .map(Response::CertificateRequest),
            Query::SieveScripts { account } => {
                self.sieve_scripts(account).map(Response::SieveScripts)
            }
            Query::Quota { account } => self.quota(account).map(Response::Quota),
            Query::QuotaRoots { account } => self.quota_roots(account).map(Response::QuotaRoots),
            Query::DiscoverOAuth { issuer } => {
                self.discover_oauth(&issuer).map(Response::DiscoverOAuth)
            }
            Query::ReceiptReport { message } => {
                self.receipt_report(message).map(Response::ReceiptReport)
            }
            Query::ReceiptPending { message } => {
                self.receipt_pending(message).map(Response::ReceiptPending)
            }
            Query::AbuseContact { message } => {
                self.abuse_contact(message).map(Response::AbuseContact)
            }
            Query::CodeExposure { id } => self.code_exposure(id).map(Response::CodeExposure),
            Query::MailboxAcl { account, mailbox } => {
                self.mailbox_acl(account, mailbox).map(Response::MailboxAcl)
            }
            Query::MailboxAclRights {
                account,
                mailbox,
                identifier,
            } => self
                .mailbox_acl_rights(account, mailbox, &identifier)
                .map(Response::MailboxAclRights),
            Query::Rules { account } => self.rules(account).map(Response::Rules),
            Query::Vacation { account } => self.vacation(account).map(Response::Vacation),
            Query::SubmissionCapabilities { account } => self
                .submission_capabilities(account)
                .map(Response::SubmissionCapabilities),
            Query::ReceiptPolicy { account } => {
                self.receipt_policy(account).map(Response::ReceiptPolicy)
            }
            Query::DiscoverKeys { address } => {
                self.discover_keys(&address).map(Response::DiscoveredKeys)
            }
            Query::AutocryptPreference { account } => self
                .autocrypt_preference(account)
                .map(Response::AutocryptPreference),
            Query::EncryptionRecommendation {
                account,
                recipients,
                reply_to,
            } => self
                .encryption_recommendation(account, &recipients, reply_to)
                .map(Response::EncryptionRecommendation),
            Query::AutocryptSetupCode => self
                .autocrypt_setup_code()
                .map(Response::AutocryptSetupCode),
            Query::QuotedDraft { request } => self
                .quoted_draft(&request)
                .map(|(draft, unsigned)| Response::QuotedDraft { draft, unsigned }),
            Query::EditableDraft { source, compose } => self
                .editable_draft(source, compose)
                .map(|draft| Response::EditableDraft(Box::new(draft))),
            Query::Keyservers => self.keyservers().map(Response::Keyservers),
            Query::KeyPublications => self.key_publications().map(Response::KeyPublications),
            Query::RemoteContentRules => self
                .remote_content_rules()
                .map(Response::RemoteContentRules),
            Query::StrandedOutgoing { account } => {
                self.stranded_outgoing(account).map(Response::Outbox)
            }
            Query::JmapAccounts { account } => {
                self.jmap_accounts(account).map(Response::JmapAccounts)
            }
            Query::JmapOpenedAccount { account } => self
                .jmap_opened_account(account)
                .map(Response::JmapOpenedAccount),
            Query::SharingPrincipals { account } => self
                .sharing_principals(account)
                .map(Response::SharingPrincipals),
            Query::KeywordColors { account } => {
                self.keyword_colors(account).map(Response::KeywordColors)
            }
            Query::SavedSearches => self.saved_searches().map(Response::SavedSearches),
            Query::Tags => self.tags().map(Response::Tags),
            Query::Templates => self.templates().map(Response::Templates),
            Query::MergeHistory { account, before } => self
                .merge_history(account, before)
                .map(Response::MergeHistory),
            Query::ContactMergeReview { source } => self
                .contact_merge_review(&source)
                .map(Response::ContactMergeReview),
            Query::TemplateDraft { request } => {
                self.template_draft(&request).map(Response::TemplateDraft)
            }
            Query::ReplyReminders => self.reply_reminders().map(Response::ReplyReminders),
            Query::ReplyAudience(id) => self.reply_audience(id).map(Response::ReplyAudience),
            Query::RetentionPreview(policy) => {
                let (count, more) = self.retention_preview(policy)?;
                Ok(Response::RetentionPreview { count, more })
            }
            Query::RetentionPolicies => self.retention_policies().map(Response::RetentionPolicies),
            Query::ExportMailbox {
                mailbox,
                format,
                path,
            } => self
                .export_mailbox(mailbox, format, &path, abandon)
                .map(Response::ExportMailbox),
            Query::ExportAccount {
                account,
                format,
                path,
            } => self
                .export_account(account, format, &path, abandon)
                .map(Response::ExportAccount),
            Query::ExportArchive {
                scope,
                format,
                source,
                path,
            } => self
                .export_archive(scope, format, source, &path, abandon)
                .map(Response::ExportArchive),
            Query::ExportMail(request) => self
                .export_mail(&request, abandon)
                .map(Response::ExportMail),
            Query::ExportBackup {
                secret_key_passphrase,
            } => self
                .export_backup(secret_key_passphrase.as_deref())
                .map(Response::ExportBackup),
            Query::SettingsEdited { state, left_out } => self
                .settings_edited(state.as_ref(), &left_out)
                .map(Response::SettingsEdited),
            Query::MergeSettings {
                cloud,
                state,
                left_out,
                remove,
            } => self
                .merge_settings(cloud.as_ref(), state.as_ref(), &left_out, &remove)
                .map(Response::MergeSettings),
            Query::NewMailSettings => self.new_mail_settings().map(Response::NewMailSettings),
            Query::SenderGroups {
                scope,
                by,
                before,
                limit,
            } => Ok(Response::SenderGroups(
                self.shared
                    .lock()?
                    .sender_groups(scope, by, before, limit)?,
            )),
            Query::Organizer(request) => self.organizer(request).map(Response::Organizer),
            Query::TaskLabels {
                account,
                field,
                text,
            } => self
                .task_labels(account, field, &text)
                .map(Response::TaskLabels),
            Query::MessageRecord(id) => self.message_record(id).map(Response::MessageRecord),
            Query::ReviewRegister(id) => self.review_register(id).map(Response::ReviewRegister),
            Query::TransferMailbox(account) => self
                .transfer_mailbox(account)
                .map(Response::TransferMailbox),
            Query::RecordArchive(account) => {
                self.record_archive(account).map(Response::RecordArchive)
            }
            Query::RecordArchiveParts(account) => self
                .record_archive_parts(account)
                .map(Response::RecordArchiveParts),
            Query::RecordImportPreview(data) => self
                .record_import_preview(data)
                .map(Response::RecordImportPreview),
            Query::LocalMailCoverage(scope) => Ok(Response::LocalMailCoverage(
                self.shared.lock()?.local_mail_coverage(scope)?,
            )),
            Query::AttachmentCache => Ok(Response::AttachmentCache(
                self.shared.lock()?.attachment_cache()?,
            )),
            Query::AccountAttachmentCache(account) => self
                .account_attachment_cache(account)
                .map(Response::AccountAttachmentCache),
            Query::ScopePage(request) => self.scope_page(&request).map(Response::ScopePage),
            Query::SenderCopies(request) => {
                self.sender_copies(&request).map(Response::SenderCopies)
            }
            Query::SenderPolicies => self.sender_policies().map(Response::SenderPolicies),
            Query::ScreenedSenders => Ok(Response::ScreenedSenders(
                self.shared.lock()?.screened_senders()?,
            )),
            Query::Translate(request) => self.translate(request).map(Response::Translate),
        }
    }

    /// Applies `command`, then sends its events to every subscriber before
    /// returning. A refused command changes nothing and sends nothing.
    ///
    /// Commands that touch a mail server ([`Command::ConfigureAccount`]
    /// logs in to verify the settings) block on it.
    pub fn execute(&self, command: Command) -> Result<(), Error> {
        match command {
            Command::ReleaseStagedAttachment { token } => self.attachments.release(&token),
            Command::CancelAttachmentRetention { operation } => self.attachments.cancel(operation),
            Command::RecordAttachmentUse { source } => self.record_attachment_use(&source),
            Command::ClearAttachmentHistory { account } => {
                let mut storage = self.shared.lock()?;
                storage.clear_attachment_history(account, self.shared.clock.now())?;
                storage.publish(Event::AttachmentChanged {
                    change: fluxmail_proto::AttachmentChange::RecentUsage,
                });
                Ok(())
            }
            Command::AddAccount(account) => self.add_account(account),
            Command::ConfigureAccount {
                id,
                settings,
                secret,
            } => self.configure_account(id, &settings, secret.as_deref(), &[], None),
            Command::ConfigureAccountChecked {
                id,
                previous,
                settings,
                secret,
                expected,
            } => self.configure_account(
                id,
                &settings,
                secret.as_deref(),
                &[],
                Some((&previous, &expected)),
            ),
            Command::OpenMailbox {
                id,
                settings,
                secret,
                abandon,
            } => self.configure_account(id, &settings, secret.as_deref(), &abandon, None),
            Command::RemoveAccount { id } => self.remove_account(id, None),
            Command::RemoveAccountChecked { id, expected } => {
                self.remove_account(id, Some(&expected))
            }
            Command::HoldDownloads { id, hold } => self.hold_downloads(id, hold),
            Command::UpdateAccount { id, display_name } => self.update_account(id, &display_name),
            Command::SetAccountSyncInterval { id, interval_secs } => {
                self.set_account_sync_interval(id, interval_secs)
            }
            Command::DiscardOperation { id } => self.discard_operation(id),
            Command::Authorize {
                account,
                provider,
                settings,
            } => self.authorize(account, provider, settings.as_ref()),
            Command::CompleteAuthorization {
                account,
                redirect_url,
            } => self.complete_authorization(account, redirect_url),
            Command::AuthorizeWithDeviceCode {
                account,
                provider,
                settings,
            } => self.authorize_with_device_code(account, provider, settings.as_ref()),
            Command::CancelAuthorization { account } => self.cancel_authorization(account),
            Command::Sync { account } => self.sync(account),
            Command::AddSmimeAuthority { pem } => self.add_smime_authority(&pem),
            Command::RemoveSmimeAuthority { sha256 } => self.remove_smime_authority(&sha256),
            Command::TrustSmimeCertificate {
                fingerprint,
                address,
            } => self.trust_smime_certificate(&fingerprint, &address),
            Command::UntrustSmimeCertificate {
                fingerprint,
                address,
            } => self.untrust_smime_certificate(&fingerprint, &address),
            Command::AddDirectory(directory) => self.add_directory(directory),
            Command::AddContact {
                fields,
                account,
                group,
            } => self.add_contact(fields, account, group, None).map(drop),
            Command::UpdateContact { id, fields } => self.update_contact(id, None, fields),
            Command::EditContactChecked { original, fields } => {
                self.update_contact(original.id, Some(&original), *fields)
            }
            Command::RemoveContact { id } => self.remove_contact(id, None),
            Command::RemoveContacts { ids } => self.remove_contacts(&ids),
            Command::RemoveContactsChecked { people, expected } => {
                self.remove_contacts_checked(people, expected)
            }
            Command::RemoveContactChecked { original } => {
                self.remove_contact(original.id, Some(&original))
            }
            Command::SetRememberRecipients { enabled } => self.set_remember_recipients(enabled),
            Command::RestoreForgottenAddresses { addresses } => {
                self.restore_forgotten_addresses(&addresses)
            }
            Command::ImportVcard { data } => self.import_vcard(data, None, true),
            Command::ImportVcardChecked {
                data,
                expected,
                replace_existing,
            } => self.import_vcard(data, Some(expected), replace_existing),
            Command::ImportContactRoster {
                rows,
                expected,
                fill_empty,
                replace_rows,
            } => self.import_contact_roster(rows, expected, fill_empty, replace_rows),
            Command::AddContactGroup {
                name,
                members,
                account,
            } => self.add_contact_group(&name, &members, account),
            Command::CreateContactGroupChecked { name, people } => {
                self.create_contact_group_checked(&name, &people)
            }
            Command::ApplyContactGroupReview {
                id,
                scope,
                expected,
                add,
                remove,
            } => self.apply_contact_group_review(id, &scope, expected, &add, &remove),
            Command::RenameContactGroup { id, name } => self.rename_contact_group(id, &name),
            Command::AddContactGroupMembers { id, members } => {
                self.add_contact_group_members(id, &members)
            }
            Command::RemoveContactGroupMembers { id, members } => {
                self.remove_contact_group_members(id, &members)
            }
            Command::RemoveContactGroup { id } => self.remove_contact_group(id),
            Command::SetCardDav {
                account,
                settings,
                password,
            } => self.set_card_dav(account, settings, password),
            Command::SyncContacts { account } => self.sync_contacts(account),
            Command::SaveCalendar {
                id,
                name,
                color,
                enabled,
            } => self.save_calendar(id, name, color, enabled),
            Command::DeleteCalendar { id } => self.delete_calendar(id),
            Command::ApplyCalendarSchedule {
                calendar,
                source,
                data,
                revision,
                selected,
            } => self
                .calendar_schedule(calendar, source, &data.0, Some((revision, selected)))
                .map(|_| ()),
            Command::ImportCalendar {
                calendar,
                data,
                expected,
            } => self
                .calendar_import(calendar, &data.0, Some(expected))
                .map(drop),
            Command::ReviseCalendarMeeting { expected, change } => {
                self.revise_calendar_meeting(&expected, change)
            }
            Command::HoldCalendarTimes { hold, zone } => self.hold_calendar_times(*hold, &zone),
            Command::ChooseCalendarTime {
                expected,
                start,
                zone,
            } => self.decide_calendar_hold(*expected, Some((start, zone))),
            Command::ReleaseCalendarTimes { expected } => {
                self.decide_calendar_hold(*expected, None)
            }
            Command::SaveCalendarEvent { draft } => self.save_calendar_event(draft),
            Command::RespondToCalendarInvitation {
                occurrence,
                zone,
                scope,
                response,
            } => self.respond_to_calendar_invitation(*occurrence, zone.as_deref(), scope, response),
            Command::DeleteCalendarEvent { id, recurrence_id } => {
                self.delete_calendar_event(id, recurrence_id)
            }
            Command::UndoCalendarDeletion { calendar, id, uid } => {
                self.undo_calendar_deletion(calendar, id, &uid)
            }
            Command::SnoozeCalendarReminder { token, minutes } => {
                self.snooze_calendar_reminder(&token, minutes)
            }
            Command::RemoveDirectory { id } => self.remove_directory(id),
            Command::ImportDiscoveredCertificate {
                address,
                fingerprint,
            } => self.import_discovered_certificate(&address, &fingerprint),
            Command::SetProxy { proxy } => self.set_proxy(proxy),
            Command::AddTrustedCertificate { pem } => self.add_trusted_certificate(&pem),
            Command::RemoveTrustedCertificate { sha256 } => {
                self.remove_trusted_certificate(&sha256)
            }
            Command::PinCertificate { host, port, sha256 } => {
                self.pin_certificate(&host, port, &sha256)
            }
            Command::UnpinCertificate { host, port } => self.unpin_certificate(&host, port),
            Command::SetProxyMode { mode } => self.set_proxy_mode(mode),
            Command::SetProxyBypass { rules } => self.set_proxy_bypass(rules),
            Command::SetAccountProxy { account, route } => self.set_account_proxy(account, route),
            Command::SetRevocationPolicy { policy } => self.set_revocation_policy(policy),
            Command::PinPublicKey { host, port, sha256 } => {
                self.pin_public_key(&host, port, &sha256)
            }
            Command::RemovePin { host, port, sha256 } => self.remove_pin(&host, port, &sha256),
            Command::FetchOlder { mailbox, count } => self.fetch_older(mailbox, count),
            Command::FetchThread { thread } => self.fetch_thread(thread),
            Command::SetFlags { messages, change } => self.set_flags(messages, &change),
            Command::MoveMessages { messages, to } => self.move_messages(messages, to),
            Command::UndoMessageMoves { moves } => self.undo_message_moves(moves),
            Command::CopyMessages { messages, to } => self.copy_messages(messages, to),
            Command::DeleteMessages {
                messages,
                permanently,
            } => self.delete_messages(messages, permanently),
            Command::MarkJunk { messages, junk } => self.mark_junk(messages, junk),
            Command::ReportPhishing { messages } => self.report_phishing(messages),
            Command::SetQuota {
                account,
                root,
                limits,
            } => self.set_quota(account, root, limits),
            Command::SetJunkFilter { account, enabled } => self.set_junk_filter(account, enabled),
            Command::Snooze { messages, until } => self.snooze(messages, until),
            Command::SaveMailReview { expected, change } => {
                self.save_mail_review(&expected, change)
            }
            Command::SetMessageRecord {
                message,
                expected,
                record,
            } => self.set_message_record(message, &expected, &record),
            Command::SaveTaskVersions {
                message,
                expected,
                record,
                origins,
            } => self.save_task_versions(message, &expected, &record, &origins),
            Command::SetSelectedTask {
                expected,
                task,
                hidden_folder,
            } => self.set_selected_task(&expected, task, hidden_folder),
            Command::ChangeTaskSteps {
                account,
                selections,
                change,
            } => self.change_task_steps(account, selections, &change),
            Command::ImportRecords { data, expected } => self.import_records(data, expected),
            Command::ClearAttachmentCache => self.clear_attachment_cache(None, None),
            Command::ClearAttachmentCacheChecked { account, expected } => {
                self.clear_attachment_cache(account, Some(expected))
            }
            Command::SetPinned { messages, pinned } => self.set_pinned(messages, pinned),
            Command::SetAside { messages, aside } => self.set_aside(messages, aside),
            Command::MuteThreads { threads, muted } => self.mute_threads(threads, muted),
            Command::SetSenderScreening { enabled } => self.set_sender_screening(enabled),
            Command::DecideSenders { senders, decision } => self.decide_senders(&senders, decision),
            Command::ForgetSenders { senders } => self.forget_senders(&senders),
            Command::RetryAttachments { account } => self.retry_attachments(account),
            Command::ClearAttachmentArchive { account } => {
                Ok(self.shared.lock()?.clear_archive(account)?)
            }
            Command::ImportMessages {
                mailbox,
                format,
                data,
            } => self.import_messages(mailbox, format, &data),
            Command::CreateMailbox {
                account,
                parent,
                name,
                role,
            } => self.create_mailbox(account, parent, &name, role),
            Command::RenameMailbox { id, parent, name } => self.rename_mailbox(id, parent, &name),
            Command::DeleteMailbox { id } => self.delete_mailbox(id),
            Command::EmptyMailbox { id } => self.empty_mailbox(id),
            Command::MarkAllRead { scope } => self.mark_all_read(scope),
            Command::SetSubscribed { id, subscribed } => self.set_subscribed(id, subscribed),
            Command::AddIdentity { account, fields } => self.add_identity(account, fields),
            Command::UpdateIdentity { id, fields } => self.update_identity(id, fields),
            Command::RemoveIdentity { id } => self.remove_identity(id),
            Command::SendMessage { draft, replaces } => self.send_message(draft, replaces),
            Command::SendReviewedReply {
                draft,
                replaces,
                timing,
                reviewed,
            } => self.send_reviewed_reply(draft, replaces, timing, &reviewed),
            Command::SendWithUndo {
                draft,
                replaces,
                seconds,
            } => self.send_with_undo(draft, replaces, seconds),
            Command::SendLater {
                draft,
                replaces,
                at,
                server_hold,
            } => self.send_later(draft, replaces, at, server_hold),
            Command::SaveDraft { draft, replaces } => self.save_draft(draft, replaces),
            Command::CancelOutgoing { id } => self.cancel_outgoing(id),
            Command::TakeBackOutgoing { id } => self.take_back_outgoing(id),
            Command::ReturnHeldOutgoing {
                id,
                account,
                compose,
            } => self.return_held_outgoing(id, account, compose),
            Command::EndUndoWindows => self.end_undo_windows(),
            Command::RetryOutgoing { id } => self.retry_outgoing(id),
            Command::SendReceipt { message } => self.send_receipt(message),
            Command::RespondToInvitation {
                account,
                message,
                response,
                comment,
            } => self.respond_to_invitation(account, message, response, comment),
            Command::Unsubscribe { message } => self.unsubscribe(message, None, None),
            Command::UnsubscribeConfirmed { id, method } => {
                self.unsubscribe(id, Some(method), None)
            }
            Command::UnsubscribeListOnce { message, expected } => self.unsubscribe(
                message,
                Some(fluxmail_proto::UnsubscribeMethod::OneClick),
                Some(expected),
            ),
            Command::SetDkimKey {
                identity,
                domain,
                selector,
                source,
            } => self.set_dkim_key(identity, &domain, &selector, source),
            Command::RemoveDkimKey { identity } => self.remove_dkim_key(identity),
            Command::ImportKey(import) => self.import_key(import),
            Command::GenerateKey { account, options } => self.generate_key(account, options),
            Command::RemoveKey { id } => self.remove_key(id),
            Command::UnlockKey { id, passphrase } => self.unlock_key(id, &passphrase),
            Command::RevokeKey {
                id,
                reason,
                description,
            } => self.revoke_key(id, reason, &description),
            Command::SetKeyExpiry {
                id,
                expires_in_days,
            } => self.set_key_expiry(id, expires_in_days),
            Command::ChangeKeyPassphrase { id, current, new } => {
                self.change_key_passphrase(id, current.as_deref(), new.as_deref())
            }
            Command::LockKey { id } => self.lock_key(id),
            Command::AddSavedSearch { name, search } => self.add_saved_search(&name, search),
            Command::UpdateSavedSearch { id, name, search } => {
                self.update_saved_search(id, &name, search)
            }
            Command::RemoveSavedSearch { id } => self.remove_saved_search(id),
            Command::AddTag { name, color } => self.add_tag(&name, color),
            Command::UpdateTag { id, name, color } => self.update_tag(id, &name, color),
            Command::RemoveTag { id } => self.remove_tag(id),
            Command::SetTags {
                messages,
                add,
                remove,
            } => self.set_tags(messages, add, remove),
            Command::AddTemplate { name, draft } => self.add_template(&name, draft),
            Command::UpdateTemplate { id, name, draft } => self.update_template(id, &name, draft),
            Command::RemoveTemplate { id } => self.remove_template(id),
            Command::ConfirmMergeDelivery {
                account,
                id,
                previous,
                confirmed,
            } => self.confirm_merge(account, id, previous, confirmed),
            Command::SendMerge { request, receipt } => self.send_merge(request, None, receipt),
            Command::SendContactMerge {
                request,
                selection,
                receipt,
            } => self.send_merge(request, Some(*selection), receipt),
            Command::SetReplyReminder { message, due } => self.set_reply_reminder(message, due),
            Command::SetReplyAudience {
                expected,
                due,
                required,
            } => self.set_reply_audience(expected.message, due, Some((&expected, &required))),
            Command::CancelReplyReminder { message } => self.cancel_reply_reminder(message),
            Command::SetRetention { policy } => self.set_retention(policy),
            Command::RemoveRetention { mailbox } => self.remove_retention(mailbox),
            Command::PutSieveScript { account, script } => self.put_sieve_script(account, script),
            Command::DeleteSieveScript { account, name } => self.delete_sieve_script(account, name),
            Command::ActivateSieveScript { account, name } => {
                self.activate_sieve_script(account, name)
            }
            Command::RenameSieveScript { account, from, to } => {
                self.rename_sieve_script(account, from, to)
            }
            Command::SetRules { account, rules } => self.set_rules(account, rules),
            Command::SetVacation { account, vacation } => self.set_vacation(account, vacation),
            Command::SetMailboxColor { mailbox, color } => {
                self.set_mailbox_color(mailbox, color.as_ref())
            }
            Command::SendDisposition { message, kind } => self.send_disposition(message, kind),
            Command::SetReceiptPolicy { account, policy } => {
                self.set_receipt_policy(account, policy)
            }
            Command::SetMailboxAcl {
                account,
                mailbox,
                identifier,
                rights,
            } => self.set_mailbox_acl(account, mailbox, &identifier, &rights),
            Command::DeleteMailboxAcl {
                account,
                mailbox,
                identifier,
            } => self.delete_mailbox_acl(account, mailbox, &identifier),
            Command::ImportDiscoveredKey {
                address,
                fingerprint,
            } => self.import_discovered_key(&address, &fingerprint),
            Command::SetKeyVerified {
                fingerprint,
                verified,
            } => self.set_key_verified(&fingerprint, verified),
            Command::SetAutocryptPreference {
                account,
                preference,
            } => self.set_autocrypt_preference(account, preference),
            Command::SendAutocryptSetupMessage {
                account,
                setup_code,
            } => self.send_autocrypt_setup_message(account, &setup_code),
            Command::ImportAutocryptSetupMessage {
                message,
                setup_code,
            } => self.import_autocrypt_setup_message(message, &setup_code),
            Command::AllowRemoteContent { rule } => self.allow_remote_content(rule),
            Command::RevokeRemoteContent { rule } => self.revoke_remote_content(rule),
            Command::ReportAbuse {
                message,
                kind,
                to,
                comment,
            } => self.report_abuse(message, kind, to.as_ref(), comment.as_deref()),
            Command::SetFocused { messages, focused } => self.set_focused(messages, focused),
            Command::SetKeywordColor {
                account,
                keyword,
                color,
            } => self.set_keyword_color(account, keyword, color),
            Command::SetKeyservers { servers } => self.set_keyservers(servers),
            Command::PublishKey { key, target } => self.publish_key(key, target),
            Command::ImportMaildir { mailbox, path } => self.import_maildir(mailbox, &path),
            Command::ImportMaildirTree { account, path } => {
                self.import_maildir_tree(account, &path)
            }
            Command::RetryMailImport { source, checks } => self.import_from(None, source, checks),
            Command::ImportMailTracked {
                request,
                source,
                checks,
            } => self.import_from(Some(request), source, checks),
            Command::StopExport { path } => {
                self.stop_export(&path);
                Ok(())
            }
            Command::ApplySettings {
                data,
                state,
                left_out,
                add,
            } => self.apply_settings(&data, state.as_ref(), &left_out, &add),
            Command::RestoreBackup {
                data,
                secret_key_passphrase,
            } => self.restore_backup(None, &data.0, secret_key_passphrase.as_deref()),
            Command::RestoreBackupTracked {
                request,
                data,
                secret_key_passphrase,
            } => self.restore_backup(Some(request), &data.0, secret_key_passphrase.as_deref()),
            Command::SetMailboxNotify { mailbox, notify } => {
                self.set_mailbox_notify(mailbox, notify)
            }
            Command::SetVipSenders { addresses } => self.set_vip_senders(addresses),
            Command::CheckSenderLogo { message } => self.check_sender_logo(message),
            Command::FetchSiteIcon { domain } => self.fetch_site_icon(&domain),
            Command::SetSiteIcons { enabled } => {
                self.set_site_icons(enabled);
                Ok(())
            }
        }
    }

    /// Every event from now on, in the order the engine applied the changes.
    /// Dropping the receiver unsubscribes.
    pub fn subscribe(&self) -> Receiver<Event> {
        self.shared.subscribe()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shared.oauth_state.cancel_pending();
        self.shared.stop_all();
    }
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine")
            .field("subscribers", &self.shared.subscriber_count())
            .field("options", &self.shared.options)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod rig;

#[cfg(test)]
mod tests;
