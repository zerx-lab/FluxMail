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
mod protocol;
mod rules;
mod search;
mod server;
mod settings;
mod submission;
mod trust;

pub use account::{Account, AccountId, NewAccount};
pub use acl::{AclEntry, AclRights};
pub use address::{AddressError, EmailAddress};
pub use auth::{
    ArcResult, AuthVerdict, DkimAlgorithm, DkimKeyConfig, DkimKeySource, DkimSignatureResult,
    DmarcAlignment, DmarcPolicy, DmarcPsd, DmarcResult, MarkCertificate, MessageAuthentication,
    ReportedAuthentication, ReportedDkim, SenderLogo, SpfCheck, SpfIdentity, SpfReport,
    SpfVerdict,
};
pub use autocrypt::{AutocryptPreference, DiscoveredKey, EncryptionRecommendation};
pub use bytes::Bytes;
pub use calendar::{
    EventStatus, EventTime, EventZone, Invitation, InvitationMethod, InvitationResponse,
    InvitationState, NewInvitation, Participant, ParticipantRole, ParticipationStatus,
};
pub use compose::{
    AttachmentContent, ComposeId, Draft, DraftHeader, DsnNotify, DsnRequest, DsnReturn, Identity,
    IdentityFields, IdentityId, NewAttachment, OutboxId, OutboxItem, OutboxKind, OutboxState,
    Priority, Protection, Scheduled, SendUndo, Sensitivity,
};
pub use contacts::{
    CardDavSettings, Contact, ContactEmail, ContactFields, ContactId, ContactPhone, ContactSource,
};
pub use failure::{Failure, FailureKind};
pub use junk::JunkFilter;
pub use keys::{
    KeyAlgorithm, KeyGeneration, KeyId, KeyImport, KeyInfo, KeyOrigin, KeyVerification,
    SecretKeyExport, SecretKeyFormat,
};
pub use mail::{
    AccountSync, Attachment, Correspondent, CryptoScheme, DeliveryAction, FlagChange, Mailbox,
    MailboxColor, MailboxId, MailboxRights, MailboxRole, MessageBody, MessageFlags, MessageFormat,
    MessageId, MessageScope, MessageSecurity, MessageSource, MessageSummary, PartId,
    ProtectedHeaders, ReceiptDisposition, ReceiptKind, Report, ReportKind, ReportRecipient,
    Signature, SignatureStatus, SyncState, ThreadId, Unsubscribe, UnsubscribeMethod,
};
pub use network::{
    AccountProxy, CertificateInfo, CertificatePin, NetworkSettings, NewProxy, NewProxyRoute,
    PinKind, Proxy, ProxyKind, ProxyLogin, ProxyMode, ProxyRoute, RevocationPolicy, ServerProtocol,
};
pub use operation::{OperationId, OperationKind, PendingOperation};
pub use protocol::{Command, Event, Query, Response};
pub use rules::{
    MatchKind, Rule, RuleAction, RuleCondition, RuleHost, RuleSet, TextMatch, Vacation,
};
pub use search::{
    RemoteSearch, Search, SearchCriteria, SearchResult, SearchScope, SearchSnippet, ThreadSummary,
};
pub use server::{Quota, QuotaResource, SieveScript};
pub use settings::{
    Auth, CustomOAuth, Endpoint, GmailPubSub, GmailSettings, GraphSettings, ImapSettings,
    JmapSettings, OAuthClientAuth, OAuthProvider, OAuthSasl, Pop3Retention, Pop3Settings,
    ReceiptPolicy, Security, ServerSettings,
};
pub use submission::{HoldLimit, SubmissionCapabilities};
pub use directory::{Directory, DirectoryEntry, DirectoryId, DirectoryLogin, NewDirectory};
pub use trust::{SmimeTrust, TrustedCertificate};
