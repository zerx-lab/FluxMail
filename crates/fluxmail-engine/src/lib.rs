//! FluxMail's mail engine.
//!
//! It owns mail state and answers the [`fluxmail_proto`] protocol: [`Engine::query`]
//! for reads, [`Engine::execute`] for changes, [`Engine::subscribe`] for the
//! [`Event`](fluxmail_proto::Event)s those changes produce. Each configured
//! account has a worker that synchronizes mail with its IMAP, POP3, JMAP,
//! Gmail or Graph server and processes queued changes.
//!
//! The host supplies [`Services`], including storage, the secret store,
//! protocol connectors, authorization and message protection.
//!
//! The engine knows accounts, never users. The native app hosts one engine
//! for its one user; a server hosting engines for many users keeps
//! authentication and tenant isolation in its own layer.

mod calendar;
pub mod category;
mod clock;
pub mod compose;
mod contacts;
mod crypto;
mod directory;
mod discovery;
mod driver;
mod engine;
mod error;
mod files;
mod generated_address;
mod idle;
mod invites;
mod junk;
mod login;
mod mailauth;
mod network;
mod oauth;
mod ops;
mod parked;
pub mod parse;
mod pop;
pub mod recurrence;
mod remote;
mod retry;
mod retry_after;
mod roles;
mod sanitize;
pub mod sasl;
mod secrets;
mod services;
mod shared;
mod sieve;
mod storage;
mod store_remote;
mod submit;
mod svg;
#[cfg(test)]
mod testing;
pub mod threading;
pub mod vcard;
mod verification;
mod worker;

pub use clock::{Clock, SystemClock};
pub use contacts::{
    AddressBookConnector, AddressBookSession, BookChanges, BookState, Condition, ContactCandidate,
    ContactLink, ContactRosterWrite, ContactState, Fetched, RemoteAddressBook, RemoteCard,
    RemoteEntry, Removed, Stored, StoredAddressBook, StoredContact, contact_search_text,
    saved_vcard_details,
};
pub use crypto::{
    AutocryptHeader, AutocryptSetupKey, CertificateTrust, CertificateUsage, Crypto, CryptoError,
    Fetch, Generate, KeyLookup, KeyMaterial, KeyQuery, Protect, ProtectFile, Revocation, Revoke,
    SecretExport, StoredKey, Unprotected,
};
pub use directory::{DirectoryAuth, DirectoryConnector, DirectoryQuery, DirectoryRecord};
pub use discovery::{Discovery, DiscoveryError};
pub use driver::jmap::mailbox_evidence_key;
pub use engine::Engine;
/// The Sieve script FluxMail keeps an account's rules in, for a server that
/// runs scripts of its own (ManageSieve, JMAP Sieve): what [`generate`](rule_script::generate)
/// writes and [`parse`](rule_script::parse) reads back.
pub use engine::rules::script as rule_script;
pub use error::Error;
pub use files::{FileEntry, FileError, FileErrorKind, FileWriter, Files};
pub use fluxmail_proto::{DsnNotify, DsnRequest, DsnReturn};
pub use generated_address::GeneratedAddress;
pub use login::{BearerMechanism, ClientCertificate, Credential, Login, credential_origin_allowed};
pub use mailauth::{DkimSigner, MailAuth, MailAuthError, NewDkimKey};
pub use network::{Authority, Network, NetworkConfig};
pub use oauth::{
    AuthError, AuthErrorKind, Authorizer, ClientRegistration, DeviceCode, DevicePoll,
    EmailVerification, Grant, IdentityClaim, MetadataUrls, PendingDevice, PendingGrant, Refreshed,
    Token, TokenPurpose, is_https_endpoint, metadata_urls, normalize_issuer, parse_metadata,
    select_identity_claim, select_yandex_identity,
};
pub use parked::{LeftMailbox, ParkedMatches};
pub use pop::{MaildropRename, PopConnector, PopEntry, PopExpire, PopFeatures, PopSession};
pub use remote::{
    AppendMessage, Appended, BodyPart, CatenatePart, Connector, CopyUid, Disposition, FlagState,
    FlagUpdate, FlagsLeft, IdleOutcome, Interrupt, MailSession, MailboxHits, MailboxStatus,
    MessageUrl, Namespace, Namespaces, Notified, PartEncoding, QresyncSelect, QresyncState,
    RemoteError, RemoteErrorKind, RemoteMailbox, RemoteMessage, SelectedMailbox, SessionFeatures,
    Uid, UrlAccess, cut,
};
pub use retry_after::parse_retry_after;
pub use secrets::{SecretSlot, Secrets, SecretsError};
pub use services::{
    CertificateFetcher, EngineOptions, HttpAnswer, ListVerifier, Services, Translator,
    UnsubscribeHttp,
};
pub use shared::Abandon;
pub use sieve::{SieveCapabilities, SieveConnector, SieveSession};
pub use storage::CalendarReminderFire;
pub use storage::{
    ARCHIVE_LIMIT, ARCHIVED_BY_DATE, ArchiveCoverage, ArchivedFiles, AttachmentListing,
    AutocryptPeer, BodyState, CopyState, DirectoryFields, DirtyMessage, DkimSetup, Filing,
    FlagEdits, HeldKey, HiddenCopy, Inserted, InvitationAttendee, InvitationDispatch,
    InvitationRecord, JunkModel, JunkTraining, LocalRules, MailboxAccess, MailboxRecord,
    MailboxSwitched, MailboxUpdate, MailboxesReplaced, MessageLocation, MessageRef, MessageText,
    NetworkOptions, NewCopy, NewKey, NewMessage, NewOp, NewOutbox, ObjectRef, OpId, OpKind,
    OutboxCopy, OutboxEntry, OutboxPhase, QueueImport, QueuedOp, RecordChange, RecordSource,
    Relocated, Relocation, Schedule, SenderLogoRecord, SiteIconRecord, Storage, StorageError,
    StoredMailbox, StoredNetwork, StoredSmimeTrust, ThreadLinks, TokenCounts, accepted, partial,
    undelivered,
};
pub use storage::{InvitationProof, InvitationRevision, NewMerge};
pub use store_remote::{
    ArchivePage, BackfillPage, Delta, Lookup, PubSub, RemoteEdit, RemoteFolder, RemoteItem,
    RemoteReceipt, SearchHits, ServerIdentity, ServerRule, StoreConnector, StoreFeatures,
    StoreSession, SubmissionStatus,
};
pub use submit::{
    Envelope, FutureRelease, SmtpFinalReply, SmtpTransfer, StoredPart, Submission,
    SubmissionFeatures, Submitter, smtp_final_reply,
};
pub use svg::drawable_svg;
