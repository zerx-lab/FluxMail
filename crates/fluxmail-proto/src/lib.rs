//! The protocol between FluxMail's UI and a mail engine.
//!
//! The UI never calls the engine directly: it sends [`Query`] and [`Command`]
//! values and applies the [`Event`]s that follow. A local client carries them
//! over an in-process channel; a remote client serializes the same values
//! (serde, adjacently tagged JSON) over the network. Everything here compiles
//! for every target, the web included.

/// Declares an engine-assigned integer id: opaque to clients, transparent
/// on the wire.
macro_rules! id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord,
            serde::Serialize, serde::Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(i64);

        impl $name {
            pub const fn new(raw: i64) -> Self {
                Self(raw)
            }

            pub const fn get(self) -> i64 {
                self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

mod account;
mod acl;
mod address;
mod attachment_catalog;
mod attachment_security;
mod auth;
mod autocrypt;
mod bytes;
mod calendar;
mod compose;
mod contacts;
mod directory;
mod failure;
mod junk;
mod keys;
mod mail;
mod network;
mod operation;
mod organizer;
mod protocol;
mod reminder;
mod retention;
mod review;
mod rules;
mod screening;
mod search;
mod server;
mod settings;
mod submission;
mod tag;
mod template;
mod transfer;
mod translate;
mod trust;

pub use account::{
    Account, AccountId, AccountRemovalData, AccountRemovalImpact, JmapAccount, NewAccount,
};
pub use acl::{AclEntry, AclRights, PrincipalKind, SharingPrincipal};
pub use address::{AddressError, EmailAddress};
pub use attachment_catalog::{
    ATTACHMENT_CHUNK_BYTES, ArchiveProgress, ArchiveState, ArchivedId, AttachmentCategory,
    AttachmentChange, AttachmentComparison, AttachmentFilter, AttachmentKind, AttachmentMatch,
    AttachmentOrder, AttachmentProgress, AttachmentRef, AttachmentResults, LocalAttachmentPreview,
    MAX_COMPARE_FILES, StagedProbe, attachment_kind,
};
pub use attachment_security::{
    AttachmentAction, AttachmentFinding, AttachmentLocation, AttachmentRiskLevel,
    AttachmentSecurityReport, AttachmentThreatKind,
};
pub use auth::{
    ArcResult, AuthVerdict, DkimAlgorithm, DkimKeyConfig, DkimKeySource, DkimPublication,
    DkimSignatureResult, DmarcAlignment, DmarcPolicy, DmarcPsd, DmarcResult, DomainIcon,
    DomainLogo, MarkCertificate, MessageAuthentication, ReportedAuthentication, ReportedDkim,
    SenderLogo, SiteIcon, SpfCheck, SpfIdentity, SpfReport, SpfVerdict, author_domain,
};
pub use autocrypt::{AutocryptPreference, DiscoveredKey, EncryptionRecommendation};
pub use bytes::Bytes;
pub use calendar::{
    CALENDAR_UNDO_SECONDS, Calendar, CalendarEvent, CalendarEventDraft, CalendarEventId,
    CalendarHold, CalendarId, CalendarImport, CalendarKind, CalendarMeetingChange,
    CalendarMeetingReview, CalendarMeetingState, CalendarOccurrence, CalendarPattern,
    CalendarPreviewTime, CalendarReplyScope, CalendarSchedule, CalendarSlot, EventOverride,
    EventReminder, EventStatus, EventTime, EventZone, Invitation, InvitationMethod,
    InvitationResponse, InvitationState, MAX_CALENDAR_BYTES, NewInvitation, Participant,
    ParticipantRole, ParticipationStatus, PatternException, ScheduleChange, ScheduleOrigin,
    ScheduleSource,
};
pub use compose::{
    AttachmentContent, BlindCopy, BlindCopyState, ComposeId, DeliverBy, DeliverByMode, Draft,
    DraftHeader, DraftSource, DsnNotify, DsnRequest, DsnReturn, EditableDraft, Identity,
    IdentityFields, IdentityId, InvitationReply, MeetingNotice, NewAttachment, OutboxId,
    OutboxItem, OutboxKind, OutboxState, Priority, Protection, QuoteKind, QuoteLabels,
    QuoteRequest, QuoteStyle, QuotedBody, ReplyActivity, ReplyHistoryGap, ReplySource, ReplyTiming,
    Scheduled, ScheduledSend, SendUndo, Sensitivity, SentReply, SignaturePosition,
};
pub use contacts::{
    CardDavSettings, Contact, ContactAddress, ContactDate, ContactEmail, ContactFields,
    ContactGroup, ContactGroupReview, ContactId, ContactImport, ContactImportReview,
    ContactMergeField, ContactMergeReview, ContactMergeSelection, ContactMergeSource, ContactPage,
    ContactPageRequest, ContactPhone, ContactPhoto, ContactRosterAction, ContactRosterReview,
    ContactRosterRow, ContactScope, ContactSort, ContactSource, ContactSummary, ContactTeam,
    ContactUrl, ContactWorkChange,
};
pub use directory::{
    Directory, DirectoryEntry, DirectoryId, DirectoryLogin, DirectorySearch, DiscoveredCertificate,
    NewDirectory,
};
pub use failure::{Failure, FailureKind, UnsubscribeError};
pub use junk::JunkFilter;
pub use keys::{
    AddressVerification, KeyAlgorithm, KeyGeneration, KeyId, KeyImport, KeyInfo, KeyOrigin,
    KeyPublication, KeyPublicationState, KeyPublishTarget, KeyRevocationReason, KeyVerification,
    Keyserver, KeyserverProtocol, OpenPgpVersion, SecretKeyExport, SecretKeyFormat,
    VerificationStatus,
};
pub use mail::{
    AbuseKind, AccountSync, Attachment, AttachmentGroup, BLOCKED_IMAGE_SRC, CodeExposure,
    Correspondent, CryptoScheme, DeliveryAction, FlagChange, FollowUp, GmailView, JunkState,
    KEYWORD_JUNK, KEYWORD_MDN_SENT, KEYWORD_NOT_JUNK, KEYWORD_PHISHING, KeywordColor, KeywordHue,
    ListInfo, MAX_ORIGINALS, MailCategory, MailOriginal, MailView, Mailbox, MailboxColor,
    MailboxId, MailboxRights, MailboxRole, MessageBody, MessageFlags, MessageFormat, MessageId,
    MessageScope, MessageSecurity, MessageSource, MessageSummary, ORIGINALS_PER_FOLDER,
    OriginalScope, PartId, ProtectedHeaders, ReceiptDisposition, ReceiptKind, RemoteContentRule,
    Report, ReportKind, ReportRecipient, Signature, SignatureStatus, SyncState, ThreadId,
    Unsubscribe, UnsubscribeHint, UnsubscribeMethod, VerificationCode, reader_image_sources,
};
pub use network::{
    AccountProxy, CertificateInfo, CertificatePin, NetworkSettings, NewProxy, NewProxyRoute,
    PinKind, Proxy, ProxyKind, ProxyLogin, ProxyMode, ProxyRoute, ProxyTraffic, RevocationPolicy,
    ServerProtocol, SystemProxy, SystemProxyEntry, SystemProxyProblem, SystemProxySource,
};
pub use operation::{
    MessageMove, OperationId, OperationKind, PendingOperation, UndoOutcome, UndoneMove,
};
pub use organizer::{
    AttachmentCache, CleanupCriteria, CleanupFilter, Expense, ExpenseFile, ExpenseFilter,
    ExpenseStatus, LocalMailCoverage, MailTask, MessageRecord, OrganizerCursor, OrganizerItem,
    OrganizerPage, OrganizerQuery, OrganizerView, RECEIPT_TERMS, RECORD_ARCHIVE_LIMIT,
    RecordAddition, RecordArchive, RecordImport, RecordState, RecordStateCounts,
    SubscriptionFilter, SubscriptionKey, TaskActivity, TaskFilter, TaskLabelField, TaskStatus,
    TaskStep, TaskStepChange, TaskStepSelection,
};
pub use protocol::{Command, Event, Query, Response};
pub use reminder::{ReplyAudience, ReplyEvidence, ReplyRecipient, ReplyReminder};
pub use retention::{RetentionAction, RetentionPolicy};
pub use review::{
    ReviewDecision, ReviewEdit, ReviewKey, ReviewMail, ReviewPerson, ReviewRegister, ReviewVersion,
};
pub use rules::{
    MatchKind, Rule, RuleAction, RuleCondition, RuleHost, RuleSet, TextMatch, Vacation,
};
pub use screening::{
    ScopeCounts, ScopePage, ScopePageRequest, ScopePick, ScreenedSender, Screening, SenderCopies,
    SenderDecision, SenderGroup, SenderGroupCursor, SenderGrouping, SenderPolicies, sender_key,
};
pub use search::{
    Correspondence, CorrespondenceCursor, CorrespondenceDirection, CorrespondencePage,
    CorrespondenceStats, RemoteSearch, SavedSearch, SavedSearchId, Search, SearchCriteria,
    SearchCursor, SearchResult, SearchScope, SearchSnippet, ThreadNode, ThreadSummary,
};
pub use server::{OtherQuota, Quota, QuotaLimit, QuotaResource, QuotaRoot, SieveScript};
pub use settings::{
    Auth, CustomOAuth, Endpoint, GmailPubSub, GmailSettings, GraphSettings, ImapSettings,
    JmapSettings, OAuthClientAuth, OAuthProvider, OAuthSasl, Pop3Retention, Pop3Settings,
    ReceiptPolicy, Security, ServerSettings,
};
pub use submission::{HoldLimit, SubmissionCapabilities};
pub use tag::{Tag, TagId, is_keyword_atom};
pub use template::{
    MergeDelivery, MergeFile, MergeHistory, MergeRequest, MergeRow, MergeStatus, Template,
    TemplateDraft, TemplateId, TemplateRequest,
};
pub use transfer::{
    ArchiveFilter, ArchiveFormat, ArchiveScope, ArchiveSource, BackupExport, BackupIssue,
    BackupItem, BackupReason, ExportFilter, ExportProgress, ExportReport, ExportRequest,
    ExportSource, ImportCheck, ImportDestination, ImportReport, MAX_ARCHIVE_SELECTION,
    MAX_IMPORT_CHECKS, MailImportSource, MailboxNotify, NewMailSettings, Pop3MaildirInbox,
    RestoreReport, RestoredAccount, RestoredAccountOutcome, ReviewedMail, SettingsApplied,
    SettingsMerge, TransferDelegate, TransferMailbox,
};
pub use translate::{TranslationProvider, TranslationRequest, TranslationResult};
pub use trust::{SmimeTrust, TrustedCertificate};
