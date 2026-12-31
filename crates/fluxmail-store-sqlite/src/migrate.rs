//! Bringing a database file to the schema this build reads and writes.
//!
//! `PRAGMA user_version` counts the applied [`MIGRATIONS`]. Opening a database
//! that has steps pending first checks it is intact, backs it up, and then
//! applies each step in its own transaction together with the version bump:
//! a step that fails leaves the database as it was. A database written by a
//! newer build is refused without being touched.
//!
//! Development builds additionally run SeaORM's schema sync from the
//! entities (see [`SchemaMode`]), so an edited entity shows up in the
//! database before its migration is written.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fluxmail_engine::{GeneratedAddress, drawable_svg};
use fluxmail_proto::SenderLogo;
use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, ErrorCode, TransactionBehavior, params};
use sea_orm::sea_query::{Alias, Expr, ExprTrait, Query};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbErr};

use crate::{OpenError, categories};

/// How long a statement waits for another connection's lock.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// How many integrity problems an error reports.
const PROBLEMS_SHOWN: usize = 5;

/// Message content slice: what a message says about its own urgency and
/// list (`messages.priority`: -1 low, 1 high, `NULL` normal;
/// `messages.sensitivity`: 1 personal, 2 private, 3 company confidential;
/// `messages.list_id`), and `remote_content_rules`, the senders and domains
/// whose messages may load remote content; and `identities.signature_position`
/// (0 below a quoted message, 1 above it).
const MESSAGE_CONTENT_STEP: &str = "ALTER TABLE messages ADD COLUMN priority INTEGER;
    ALTER TABLE identities ADD COLUMN signature_position INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE messages ADD COLUMN sensitivity INTEGER;
    ALTER TABLE messages ADD COLUMN list_id TEXT;
    CREATE TABLE remote_content_rules (
        kind TEXT NOT NULL,
        value TEXT NOT NULL,
        PRIMARY KEY (kind, value)
    ) STRICT, WITHOUT ROWID;";

const ATTACHMENT_USAGE_STEP: &str = include_str!("migrate/attachment_usage.sql");
const ATTACHMENT_ARCHIVE_STEP: &str = include_str!("migrate/attachment_archive.sql");
const ATTACHMENT_ARCHIVE_FILES_STEP: &str = include_str!("migrate/attachment_archive_files.sql");

/// Schema steps; the database's `user_version` is the number applied.
/// Append only: a released step never changes, and an entity edit comes with
/// the step that makes the same change.
///
/// Step 1 (accounts) is released. Step 2 adds server settings to `accounts`
/// (all `NULL` while the account is not configured) and the tables
/// synchronization fills:
///
/// - `path`, `sender` and `recipients` hold JSON; roles are the text of
///   `convert::role_text`.
/// - A mailbox's `status_*` columns are the server's last report
///   (`MailboxStatus`), `NULL` together before the first sync.
/// - Raw bodies sit in `message_bodies`, away from the rows lists scan.
/// - `messages_by_mailbox_date` serves a folder's pages and
///   `messages_by_date` an all-accounts page by role: it carries
///   `mailbox_id`, so the role test needs no message row. `messages_dirty`
///   holds only the few messages whose flags still have to reach the server.
///
/// Step 3 keeps the account's server settings as one JSON column, the
/// serialized `ServerSettings`: an account configured under step 2 becomes an
/// IMAP account signing in with a password and having no ManageSieve server
/// (`starttls` is spelled `start_tls` now), and the columns it came from are
/// dropped.
///
/// Step 4 keeps what the engine's protocols need beyond IMAP:
///
/// - `messages` gain `thread` (a conversation's id: the lowest id among its
///   messages and the threads merged into it), `cc`, `keywords` (JSON),
///   `forwarded`, `has_attachments`, `remote_id` (the string id of a JMAP,
///   Graph or POP3 message; unique within its mailbox by the code that
///   writes it, and the index is partial, so IMAP rows cost nothing) and
///   `pending` (moved or copied here before the server answered; a partial
///   index finds them). `message_links` holds
///   what links a message to others (Message-ID, In-Reply-To and
///   References entries, the server's thread id) per account, so a new
///   message finds its conversation by index.
/// - `mailboxes` gain `subscribed`, `selectable`, `local` (exists on this
///   device only), `parent_remote`, `sync_state` and `has_older`; `accounts`
///   gain `sync_state`.
/// - `message_search` is an FTS5 table over subject, sender, recipients and
///   body text with the trigram tokenizer, so that any substring is found,
///   Chinese included. Its `rowid` is the message's id; `body` is `NULL`
///   until the message's text was read. A trigger removes the row with its
///   message, whichever way the message goes.
/// - `message_structures` and `message_parts` cache a message's body
///   structure and the parts fetched; `pop_downloads` holds the UIDLs a POP3
///   account downloaded and when; `queued_ops` is the queue of operations waiting to
///   reach a server.
/// - `identities` (one default per account, kept by the code that writes
///   them), `outbox`, `keys` and `autocrypt_peers`. Accounts that were
///   configured get their default identity.
///
/// Step 5 drops `accounts.sync_state`, the account-wide state string no
/// protocol reads or writes any more (every mailbox keeps its own). Step 6
/// adds `queued_ops.discarded`, set when the person gives a queued
/// operation up. Step 7 adds `dkim_keys`: how an identity signs its mail
/// (the private key is in the secret store).
///
/// Step 8 keeps the network settings every connection shares: `proxy` (at
/// most one row, `id` 1; its password is in the secret store),
/// `trusted_authorities` (the certificate authorities a person added, with
/// the DER the engine hands to TLS) and `certificate_pins` (one leaf
/// certificate trusted for one `host:port`). Rows keep the order they were
/// added in by `id`.
///
/// Step 9 adds `keys.protected` (the secret part is stored under a
/// passphrase) and `keys.pending` (an S/MIME key pair that awaits its
/// certificate).
///
/// Step 10 adds `pop_downloads.downloaded_at`, the time a POP3 message was
/// first downloaded, which a retention in days counts from. Step 11 adds
/// `mailboxes.color` and `identities.remote_id`, the server's id of an
/// identity imported from it. Step 12 adds `messages.snoozed_until`, when a
/// snoozed message comes back, with a partial index over the snoozed ones.
/// Step 13 adds `mailboxes.status_size`, the bytes of a mailbox's messages
/// as the server last reported them (IMAP `STATUS SIZE`); `NULL` where the
/// server does not tell. Unlike the other `status_*` columns it is not tied
/// to them by the `CHECK`. Step 14 adds `messages.focused`, Outlook's
/// Focused Inbox classification (`NULL` where the server gives none). Step
/// 15 adds `identities.signature_html`, the HTML form of a signature.
/// Step 16 adds `messages.email_id` (the object id of a message on an IMAP
/// server with OBJECTID, indexed so that a moved message is found by it),
/// and `mailboxes.shared` and `mailboxes.rights` (whether a folder lies in
/// another user's namespace, and what the account may do in it).
///
/// Step 17 adds the local junk filter: `junk_filters` (an account's switch
/// and how many messages it learned as junk and as not junk), `junk_tokens`
/// (in how many of each a token appeared) and `junk_trainings` (how a
/// message was learned, so that learning it again takes back those counts;
/// the record goes with the message, what it added to the counts stays).
///
/// Step 18 adds what the engine runs itself for an account whose server has
/// no rules: `local_rules` (its rules and automatic reply, as JSON),
/// `vacation_replies` (when the automatic reply last went to each sender)
/// and `receipt_policies` (what it does with read receipts it is asked for).
/// Step 21 completes Autocrypt and key trust: `keys.verified_at` (when the
/// person verified the key), `autocrypt_peers.gossip_key_id` and
/// `gossip_timestamp` (the key a third party's `Autocrypt-Gossip` header
/// carried, and the date of that message) and
/// `accounts.autocrypt_prefer_encrypt` (what the account's own header says).
/// Step 22 adds `invitations`: what an account remembers of each calendar
/// event (iTIP, RFC 5546) per UID and instance.
///
/// Step 23 adds the address book: `contacts` (kept, collected and synced
/// ones), `address_books` (what an account's CardDAV server holds and where
/// the last sync stands) and `card_dav_settings` (an account's server).
/// The calendar steps add `calendars`, `calendar_events` and the announced
/// reminder keys (`calendar_reminder_fires`).
///
/// The generated contacts step changes no table: it takes out what mail
/// collected as contacts before it could tell generated addresses. Nor does
/// the undrawable logos step, which takes out brand logos stored unchecked.
pub(crate) const MIGRATIONS: &[&str] = &[
    "CREATE TABLE accounts (
        id INTEGER PRIMARY KEY,
        display_name TEXT NOT NULL,
        address TEXT NOT NULL UNIQUE COLLATE NOCASE
    ) STRICT;",
    "ALTER TABLE accounts ADD COLUMN incoming_host TEXT;
    ALTER TABLE accounts ADD COLUMN incoming_port INTEGER;
    ALTER TABLE accounts ADD COLUMN incoming_security TEXT;
    ALTER TABLE accounts ADD COLUMN outgoing_host TEXT;
    ALTER TABLE accounts ADD COLUMN outgoing_port INTEGER;
    ALTER TABLE accounts ADD COLUMN outgoing_security TEXT;
    ALTER TABLE accounts ADD COLUMN username TEXT;

    CREATE TABLE mailboxes (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        remote TEXT NOT NULL,
        path TEXT NOT NULL,
        role TEXT NOT NULL,
        total INTEGER NOT NULL DEFAULT 0,
        unread INTEGER NOT NULL DEFAULT 0,
        uid_validity INTEGER,
        status_uid_validity INTEGER,
        status_uid_next INTEGER,
        status_exists INTEGER,
        status_unseen INTEGER,
        status_mod_seq INTEGER,
        UNIQUE (account_id, remote),
        CHECK ((status_uid_validity IS NULL) = (status_exists IS NULL)
           AND (status_uid_validity IS NULL) = (status_unseen IS NULL))
    ) STRICT;

    CREATE TABLE messages (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        mailbox_id INTEGER NOT NULL REFERENCES mailboxes (id) ON DELETE CASCADE,
        uid INTEGER NOT NULL,
        subject TEXT NOT NULL,
        sender TEXT,
        recipients TEXT NOT NULL,
        date INTEGER NOT NULL,
        seen INTEGER NOT NULL,
        flagged INTEGER NOT NULL,
        answered INTEGER NOT NULL,
        draft INTEGER NOT NULL,
        size INTEGER NOT NULL,
        dirty INTEGER NOT NULL DEFAULT 0,
        preview TEXT,
        UNIQUE (mailbox_id, uid)
    ) STRICT;

    CREATE TABLE message_bodies (
        message_id INTEGER PRIMARY KEY REFERENCES messages (id) ON DELETE CASCADE,
        raw BLOB NOT NULL
    ) STRICT;

    CREATE INDEX messages_by_mailbox_date ON messages (mailbox_id, date DESC, id DESC);
    CREATE INDEX messages_by_date ON messages (date DESC, id DESC, mailbox_id);
    CREATE INDEX messages_dirty ON messages (mailbox_id, uid) WHERE dirty = 1;",
    "ALTER TABLE accounts ADD COLUMN settings TEXT;

    UPDATE accounts SET settings = json_object(
        'protocol', 'imap',
        'data', json_object(
            'incoming', json_object(
                'host', incoming_host,
                'port', incoming_port,
                'security', replace(incoming_security, 'starttls', 'start_tls')),
            'outgoing', json_object(
                'host', outgoing_host,
                'port', outgoing_port,
                'security', replace(outgoing_security, 'starttls', 'start_tls')),
            'username', username,
            'auth', json_object('type', 'password'),
            'sieve', NULL))
    WHERE incoming_host IS NOT NULL;

    ALTER TABLE accounts DROP COLUMN incoming_host;
    ALTER TABLE accounts DROP COLUMN incoming_port;
    ALTER TABLE accounts DROP COLUMN incoming_security;
    ALTER TABLE accounts DROP COLUMN outgoing_host;
    ALTER TABLE accounts DROP COLUMN outgoing_port;
    ALTER TABLE accounts DROP COLUMN outgoing_security;
    ALTER TABLE accounts DROP COLUMN username;",
    "ALTER TABLE accounts ADD COLUMN sync_state TEXT;

    ALTER TABLE mailboxes ADD COLUMN subscribed INTEGER NOT NULL DEFAULT 1;
    ALTER TABLE mailboxes ADD COLUMN selectable INTEGER NOT NULL DEFAULT 1;
    ALTER TABLE mailboxes ADD COLUMN local INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE mailboxes ADD COLUMN parent_remote TEXT;
    ALTER TABLE mailboxes ADD COLUMN sync_state TEXT;
    ALTER TABLE mailboxes ADD COLUMN has_older INTEGER NOT NULL DEFAULT 0;

    ALTER TABLE messages ADD COLUMN thread INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE messages ADD COLUMN cc TEXT NOT NULL DEFAULT '[]';
    ALTER TABLE messages ADD COLUMN keywords TEXT NOT NULL DEFAULT '[]';
    ALTER TABLE messages ADD COLUMN forwarded INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE messages ADD COLUMN has_attachments INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE messages ADD COLUMN remote_id TEXT;
    ALTER TABLE messages ADD COLUMN pending INTEGER NOT NULL DEFAULT 0;
    UPDATE messages SET thread = id;

    CREATE INDEX messages_by_thread ON messages (thread, mailbox_id, date, id);
    CREATE INDEX messages_by_remote ON messages (mailbox_id, remote_id)
        WHERE remote_id IS NOT NULL;
    CREATE INDEX messages_pending ON messages (mailbox_id, uid) WHERE pending = 1;

    CREATE TABLE message_links (
        message_id INTEGER NOT NULL REFERENCES messages (id) ON DELETE CASCADE,
        kind INTEGER NOT NULL,
        link TEXT NOT NULL,
        account_id INTEGER NOT NULL,
        PRIMARY KEY (message_id, kind, link)
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX message_links_by_link ON message_links (account_id, link);

    CREATE TABLE message_structures (
        message_id INTEGER PRIMARY KEY REFERENCES messages (id) ON DELETE CASCADE,
        structure BLOB NOT NULL
    ) STRICT;

    CREATE TABLE message_parts (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        message_id INTEGER NOT NULL REFERENCES messages (id) ON DELETE CASCADE,
        part TEXT NOT NULL,
        data BLOB NOT NULL,
        UNIQUE (message_id, part)
    ) STRICT;

    CREATE VIRTUAL TABLE message_search USING fts5 (
        subject, sender, recipients, body, tokenize = 'trigram'
    );
    CREATE TRIGGER messages_search_delete AFTER DELETE ON messages
    BEGIN
        DELETE FROM message_search WHERE rowid = old.id;
    END;
    INSERT INTO message_search (rowid, subject, sender, recipients, body)
    SELECT m.id, m.subject,
        COALESCE(CASE WHEN COALESCE(json_extract(m.sender, '$.name'), '') = ''
            THEN json_extract(m.sender, '$.address')
            ELSE json_extract(m.sender, '$.name') || ' ' || json_extract(m.sender, '$.address')
            END, ''),
        COALESCE((SELECT group_concat(CASE WHEN COALESCE(json_extract(r.value, '$.name'), '') = ''
                THEN json_extract(r.value, '$.address')
                ELSE json_extract(r.value, '$.name') || ' ' || json_extract(r.value, '$.address')
                END, ' ')
            FROM json_each(m.recipients) AS r), ''),
        NULL
    FROM messages AS m;

    CREATE TABLE pop_downloads (
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        uidl TEXT NOT NULL,
        PRIMARY KEY (account_id, uidl)
    ) STRICT, WITHOUT ROWID;

    CREATE TABLE queued_ops (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        kind TEXT NOT NULL,
        payload BLOB NOT NULL,
        queued_at INTEGER NOT NULL,
        attempts INTEGER NOT NULL DEFAULT 0,
        failure TEXT
    ) STRICT;
    CREATE INDEX queued_ops_by_account ON queued_ops (account_id, id);

    CREATE TABLE identities (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        name TEXT NOT NULL,
        address TEXT NOT NULL,
        reply_to TEXT,
        signature TEXT NOT NULL,
        is_default INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX identities_by_account ON identities (account_id, id);
    INSERT INTO identities (account_id, name, address, reply_to, signature, is_default)
    SELECT id, display_name, address, NULL, '', 1 FROM accounts WHERE settings IS NOT NULL;

    CREATE TABLE outbox (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        compose INTEGER NOT NULL,
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        kind TEXT NOT NULL,
        subject TEXT NOT NULL,
        recipients TEXT NOT NULL,
        envelope TEXT NOT NULL,
        replaces INTEGER,
        reply_of INTEGER,
        forward_of INTEGER,
        queued_at INTEGER NOT NULL,
        state TEXT NOT NULL,
        attempts INTEGER NOT NULL DEFAULT 0,
        raw BLOB NOT NULL
    ) STRICT;
    CREATE INDEX outbox_by_account ON outbox (account_id, queued_at, id);

    CREATE TABLE keys (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        scheme TEXT NOT NULL,
        fingerprint TEXT NOT NULL,
        addresses TEXT NOT NULL,
        names TEXT NOT NULL,
        secret INTEGER NOT NULL,
        account_id INTEGER REFERENCES accounts (id) ON DELETE CASCADE,
        created INTEGER NOT NULL,
        expires INTEGER,
        origin TEXT NOT NULL,
        public BLOB NOT NULL,
        UNIQUE (scheme, fingerprint)
    ) STRICT;

    CREATE TABLE autocrypt_peers (
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        address TEXT NOT NULL,
        key_id INTEGER REFERENCES keys (id) ON DELETE SET NULL,
        last_seen INTEGER NOT NULL,
        autocrypt_timestamp INTEGER NOT NULL,
        prefer_encrypt INTEGER NOT NULL,
        PRIMARY KEY (account_id, address)
    ) STRICT, WITHOUT ROWID;",
    "ALTER TABLE accounts DROP COLUMN sync_state;",
    "ALTER TABLE queued_ops ADD COLUMN discarded INTEGER NOT NULL DEFAULT 0;",
    "CREATE TABLE dkim_keys (
        identity_id INTEGER PRIMARY KEY REFERENCES identities (id) ON DELETE CASCADE,
        domain TEXT NOT NULL,
        selector TEXT NOT NULL,
        algorithm TEXT NOT NULL,
        record TEXT NOT NULL
    ) STRICT;",
    "CREATE TABLE proxy (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        kind TEXT NOT NULL,
        host TEXT NOT NULL,
        port INTEGER NOT NULL,
        username TEXT
    ) STRICT;

    CREATE TABLE trusted_authorities (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        sha256 TEXT NOT NULL UNIQUE,
        der BLOB NOT NULL,
        subject TEXT NOT NULL,
        issuer TEXT NOT NULL,
        not_before INTEGER NOT NULL,
        not_after INTEGER NOT NULL,
        names TEXT NOT NULL
    ) STRICT;

    CREATE TABLE certificate_pins (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        host TEXT NOT NULL,
        port INTEGER NOT NULL,
        sha256 TEXT NOT NULL,
        UNIQUE (host, port)
    ) STRICT;",
    "ALTER TABLE keys ADD COLUMN protected INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE keys ADD COLUMN pending INTEGER NOT NULL DEFAULT 0;",
    // Rows from before this step get the moment of the migration: their real
    // time is unknown, and a retention in days must not delete mail that
    // was downloaded long ago the moment it is chosen.
    "ALTER TABLE pop_downloads ADD COLUMN downloaded_at INTEGER NOT NULL DEFAULT 0;
    UPDATE pop_downloads SET downloaded_at = CAST(strftime('%s', 'now') AS INTEGER);",
    "ALTER TABLE mailboxes ADD COLUMN color TEXT;
    ALTER TABLE identities ADD COLUMN remote_id TEXT;
    CREATE UNIQUE INDEX identities_by_remote ON identities(account_id, remote_id);",
    "ALTER TABLE messages ADD COLUMN snoozed_until INTEGER;
    CREATE INDEX messages_snoozed ON messages (snoozed_until) WHERE snoozed_until IS NOT NULL;",
    "ALTER TABLE mailboxes ADD COLUMN status_size INTEGER;",
    "ALTER TABLE messages ADD COLUMN focused INTEGER;",
    "ALTER TABLE identities ADD COLUMN signature_html TEXT;",
    "ALTER TABLE messages ADD COLUMN email_id TEXT;
    ALTER TABLE mailboxes ADD COLUMN shared INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE mailboxes ADD COLUMN rights TEXT;
    CREATE INDEX messages_by_email_id ON messages (email_id) WHERE email_id IS NOT NULL;",
    "CREATE TABLE junk_filters (
        account_id INTEGER PRIMARY KEY REFERENCES accounts (id) ON DELETE CASCADE,
        enabled INTEGER NOT NULL DEFAULT 0,
        junk_messages INTEGER NOT NULL DEFAULT 0,
        ham_messages INTEGER NOT NULL DEFAULT 0
    ) STRICT;
    CREATE TABLE junk_tokens (
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        token TEXT NOT NULL,
        junk INTEGER NOT NULL DEFAULT 0,
        ham INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (account_id, token)
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE junk_trainings (
        message_id INTEGER PRIMARY KEY REFERENCES messages (id) ON DELETE CASCADE,
        junk INTEGER NOT NULL,
        tokens TEXT NOT NULL
    ) STRICT;",
    "CREATE TABLE local_rules (
        account_id INTEGER PRIMARY KEY REFERENCES accounts (id) ON DELETE CASCADE,
        rules TEXT NOT NULL,
        vacation TEXT NOT NULL
    ) STRICT;
    CREATE TABLE vacation_replies (
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        sender TEXT NOT NULL,
        replied_at INTEGER NOT NULL,
        PRIMARY KEY (account_id, sender)
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE receipt_policies (
        account_id INTEGER PRIMARY KEY REFERENCES accounts (id) ON DELETE CASCADE,
        policy TEXT NOT NULL
    ) STRICT;",
    // A server may have several pins, and a pin is a certificate or a public
    // key: `certificate_pins` is rebuilt with `kind` and a key over the whole
    // pin (SQLite cannot drop the old `UNIQUE (host, port)`). Rows keep their
    // ids, so their order.
    "CREATE TABLE certificate_pins_new (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        host TEXT NOT NULL,
        port INTEGER NOT NULL,
        kind TEXT NOT NULL DEFAULT 'certificate',
        sha256 TEXT NOT NULL,
        UNIQUE (host, port, kind, sha256)
    ) STRICT;
    INSERT INTO certificate_pins_new (id, host, port, sha256)
        SELECT id, host, port, sha256 FROM certificate_pins;
    DROP TABLE certificate_pins;
    ALTER TABLE certificate_pins_new RENAME TO certificate_pins;
    CREATE TABLE network_options (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        mode TEXT NOT NULL,
        bypass TEXT NOT NULL,
        revocation TEXT NOT NULL
    ) STRICT;
    CREATE TABLE account_proxies (
        account_id INTEGER PRIMARY KEY REFERENCES accounts (id) ON DELETE CASCADE,
        route TEXT NOT NULL
    ) STRICT;",
    // The S/MIME trust a person set (authorities and per-address trust in a
    // certificate) and the LDAP directories they search; a directory's bind
    // password is in the secret store.
    "CREATE TABLE smime_authorities (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        sha256 TEXT NOT NULL UNIQUE,
        der BLOB NOT NULL,
        subject TEXT NOT NULL,
        issuer TEXT NOT NULL,
        not_before INTEGER NOT NULL,
        not_after INTEGER NOT NULL,
        names TEXT NOT NULL
    ) STRICT;
    CREATE TABLE smime_trusts (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        fingerprint TEXT NOT NULL,
        address TEXT NOT NULL,
        UNIQUE (fingerprint, address)
    ) STRICT;
    CREATE TABLE directories (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL,
        host TEXT NOT NULL,
        port INTEGER NOT NULL,
        security TEXT NOT NULL,
        base_dn TEXT NOT NULL,
        bind_dn TEXT
    ) STRICT;",
    // Autocrypt gossip and key verification.
    "ALTER TABLE keys ADD COLUMN verified_at INTEGER;
    ALTER TABLE autocrypt_peers ADD COLUMN gossip_key_id INTEGER REFERENCES keys (id) ON DELETE SET NULL;
    ALTER TABLE autocrypt_peers ADD COLUMN gossip_timestamp INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE accounts ADD COLUMN autocrypt_prefer_encrypt INTEGER NOT NULL DEFAULT 0;",
    // What an account remembers of calendar events from the iTIP messages it
    // saw and sent (`instance` is empty for the event itself).
    "CREATE TABLE invitations (
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        uid TEXT NOT NULL,
        instance TEXT NOT NULL,
        sequence INTEGER NOT NULL,
        cancelled INTEGER NOT NULL,
        organizer TEXT,
        response TEXT,
        attendees TEXT NOT NULL,
        PRIMARY KEY (account_id, uid, instance)
    ) STRICT, WITHOUT ROWID;",
    // The address book: a CardDAV server per account, its address books and
    // the contacts. A contact's `search` is the lowercase text a search looks
    // in; `state` is where the contact stands against its server. The
    // server's password is in the secret store.
    "CREATE TABLE card_dav_settings (
        account_id INTEGER PRIMARY KEY REFERENCES accounts (id) ON DELETE CASCADE,
        url TEXT NOT NULL,
        username TEXT
    ) STRICT;
    CREATE TABLE address_books (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        href TEXT NOT NULL,
        name TEXT NOT NULL,
        ctag TEXT,
        sync_token TEXT,
        UNIQUE (account_id, href)
    ) STRICT;
    CREATE TABLE contacts (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        uid TEXT NOT NULL,
        name TEXT NOT NULL,
        emails TEXT NOT NULL,
        phones TEXT NOT NULL,
        organization TEXT NOT NULL,
        notes TEXT NOT NULL,
        search TEXT NOT NULL,
        collected INTEGER NOT NULL,
        uses INTEGER NOT NULL,
        last_used INTEGER,
        account_id INTEGER REFERENCES accounts (id) ON DELETE CASCADE,
        addressbook TEXT NOT NULL,
        book_href TEXT,
        href TEXT,
        etag TEXT,
        vcard TEXT,
        state TEXT NOT NULL
    ) STRICT;
    CREATE INDEX contacts_by_book ON contacts (account_id, book_href);",
    RULES_SIEVE_STEP,
    IMAP_EXTENSIONS_STEP,
    MESSAGE_CONTENT_STEP,
    OPENPGP_LIFECYCLE_STEP,
    GRAPH_GAPS_STEP,
    SEARCH_STEP,
    LDAP_DIRECTORY_STEP,
    CONTACT_FIELDS_STEP,
    KEY_PUBLISH_STEP,
    MAIL_ORGANIZATION_STEP,
    TRANSFER_STEP,
    ATTACHMENT_FLAGS_STEP,
    ACCOUNT_SYNC_INTERVAL_STEP,
    "CREATE TABLE contact_preferences (
        id INTEGER PRIMARY KEY,
        remember_recipients INTEGER NOT NULL
    ) STRICT;",
    "CREATE INDEX messages_by_thread_date ON messages (thread, date, id);",
    // Schema discovery needs a named column for each indexed term. SQLite
    // computes this one from the envelope, including on existing messages.
    "ALTER TABLE messages ADD COLUMN sender_address TEXT COLLATE NOCASE
        GENERATED ALWAYS AS (CASE WHEN json_valid(sender) THEN json_extract(sender, '$.address') END) VIRTUAL;
     CREATE INDEX messages_by_sender_date ON messages (sender_address, date, id) WHERE draft = 0;",
    "ALTER TABLE messages ADD COLUMN unsubscribe_hint INTEGER;",
    CONTACT_SCAN_STEP,
    SENDER_LOGO_STEP,
    SITE_ICON_STEP,
    FORGOTTEN_ADDRESS_STEP,
    TAGS_STEP,
    KEYWORD_REMOVALS_STEP,
    IMAP_CONTINUITY_STEP,
    FLAG_EDITS_STEP,
    "CREATE TABLE outbox_copies (
        id INTEGER PRIMARY KEY,
        outbox_id INTEGER NOT NULL REFERENCES outbox (id) ON DELETE CASCADE,
        recipient TEXT NOT NULL,
        state TEXT NOT NULL,
        raw BLOB NOT NULL
    ) STRICT;",
    INBOX_MARKS_STEP,
    ANSWERED_RECEIPTS_STEP,
    PARKED_MESSAGES_STEP,
    CATEGORY_STEP,
    CALENDAR_STEP,
    CALENDAR_REMINDER_STEP,
    include_str!("migrate/attachment_index.sql"),
    // Where a cleanup rule archives: the folder the person chose, `NULL` for
    // the server's own.
    "ALTER TABLE retention_policies ADD COLUMN archive_id INTEGER
        REFERENCES mailboxes (id) ON DELETE SET NULL;",
    // When a message last came back from a snooze: cleanup rules count its
    // days from then.
    "ALTER TABLE messages ADD COLUMN returned_at INTEGER;
    ALTER TABLE parked_messages ADD COLUMN returned_at INTEGER;",
    ARRIVAL_STEP,
    GENERATED_CONTACTS_STEP,
    SITE_ICON_MISSES_STEP,
    // Who else may change an event an account was invited to (`SENT-BY`), and
    // the `DTSTAMP` of the version it holds.
    "ALTER TABLE invitations ADD COLUMN sent_by TEXT;
    ALTER TABLE invitations ADD COLUMN stamp INTEGER;",
    INVITATION_SENDER_STEP,
    COPIED_LOGOS_STEP,
    ATTACHMENT_USAGE_STEP,
    ATTACHMENT_ARCHIVE_STEP,
    ATTACHMENT_ARCHIVE_FILES_STEP,
    "CREATE TABLE message_records (
        message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
        record TEXT NOT NULL CHECK(json_valid(record))
    ) STRICT;
    CREATE INDEX messages_lists ON messages(mailbox_id, date, id)
        WHERE list_id IS NOT NULL OR unsubscribe_hint IS NOT NULL;",
    // A manually linked event outlives the original mail. The invitation
    // mirror has its own life cycle, so only unlink a local calendar.
    "CREATE INDEX calendar_events_by_message ON calendar_events(message_id)
        WHERE message_id IS NOT NULL;
    CREATE TRIGGER detach_local_event AFTER DELETE ON messages
    BEGIN
        UPDATE calendar_events SET message_id = NULL
         WHERE message_id = OLD.id AND calendar_id IN (SELECT id FROM calendars WHERE kind = 'local');
    END;",
    // SeaORM's SQLite schema reader requires named index columns.
    "ALTER TABLE message_records ADD COLUMN remind_at INTEGER;
    UPDATE message_records SET remind_at = json_extract(record,'$.task.remind_at');
    CREATE INDEX record_reminders ON message_records(remind_at, message_id)
        WHERE remind_at IS NOT NULL;",
    // Count indexed bodies from a covering index, without having to read
    // the FTS contents again every time a person opens advanced search.
    "ALTER TABLE messages ADD COLUMN body_indexed INTEGER NOT NULL DEFAULT 0;
    UPDATE messages SET body_indexed = 1
        WHERE id IN (SELECT rowid FROM message_search WHERE body IS NOT NULL);
    CREATE INDEX messages_by_body_index ON messages(mailbox_id, body_indexed);",
    "ALTER TABLE accounts ADD COLUMN last_mail_sync INTEGER;",
    "CREATE TABLE unsubscribe_requests (
        message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
        requested_at INTEGER NOT NULL
    ) STRICT;",
    "ALTER TABLE parked_messages ADD COLUMN record TEXT
        CHECK (record IS NULL OR json_valid(record));
     ALTER TABLE parked_messages ADD COLUMN unsubscribe_requested_at INTEGER;",
    // Keep existing reminder history. Only new deliveries can be opened
    // or deferred. Old versions could leave fires after account removal.
    "DELETE FROM calendar_reminder_fires
        WHERE NOT EXISTS (SELECT 1 FROM calendar_events WHERE id = event_id);
    ALTER TABLE calendar_reminder_fires ADD COLUMN instance_start INTEGER;
    ALTER TABLE calendar_reminder_fires ADD COLUMN notice_token TEXT;
    ALTER TABLE calendar_reminder_fires ADD COLUMN snoozed_until INTEGER;
    CREATE UNIQUE INDEX calendar_reminders_by_notice ON calendar_reminder_fires(notice_token)
        WHERE notice_token IS NOT NULL;
    CREATE INDEX calendar_reminders_by_wake ON calendar_reminder_fires(snoozed_until)
        WHERE snoozed_until IS NOT NULL;",
    // SQLite allows repeated NULLs in a unique index. Match the entity in
    // both build modes while retaining legacy fires which have no token.
    "DROP INDEX IF EXISTS calendar_reminders_by_notice;
    CREATE UNIQUE INDEX calendar_reminders_by_notice ON calendar_reminder_fires(notice_token);",
    // Preserve the last accepted list request across deletion of its issue.
    // Old parked issues have no List-Id until they are restored.
    "CREATE TABLE subscription_requests (
        account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
        opened TEXT NOT NULL,
        sender TEXT NOT NULL,
        list_id TEXT NOT NULL,
        requested_at INTEGER NOT NULL,
        PRIMARY KEY (account_id, opened, sender, list_id)
    ) STRICT;
    INSERT INTO subscription_requests (account_id, opened, sender, list_id, requested_at)
        SELECT a.id, coalesce(a.opened_mailbox, ''),
           lower(trim(coalesce(m.sender_address, ''), ' ' || char(9, 10, 13))),
           lower(trim(coalesce(m.list_id, ''), ' ' || char(9, 10, 13))),
           max(u.requested_at)
        FROM unsubscribe_requests u
        JOIN messages m ON m.id = u.message_id
        JOIN mailboxes b ON b.id = m.mailbox_id
        JOIN accounts a ON a.id = b.account_id
        WHERE trim(coalesce(m.sender_address, ''), ' ' || char(9, 10, 13)) <> ''
        GROUP BY 1, 2, 3, 4;",
    CONTACT_DEPARTMENT_STEP,
    CONTACT_DIRECTORY_STEP,
    // There is no safe way to infer local authorship from existing iTIP mail.
    "ALTER TABLE invitations ADD COLUMN organizer_proof TEXT;",
    CALENDAR_PARKING_STEP,
    DELEGATED_MARKS_STEP,
    CALENDAR_SOURCE_LINKS_STEP,
    KEPT_RECORDS_STEP,
    "CREATE TABLE merge_deliveries (
        id INTEGER PRIMARY KEY,
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        mailbox TEXT NOT NULL,
        batch INTEGER NOT NULL,
        message_id TEXT NOT NULL,
        delivery TEXT NOT NULL
    );
    CREATE INDEX merge_delivery_batch ON merge_deliveries (account_id, mailbox, batch, id);
    CREATE INDEX merge_delivery_report ON merge_deliveries (account_id, mailbox, message_id);",
    "ALTER TABLE reply_reminders ADD COLUMN required_replies TEXT;
     ALTER TABLE parked_messages ADD COLUMN required_replies TEXT;",
    "ALTER TABLE calendar_events ADD COLUMN transparent INTEGER NOT NULL DEFAULT 0;",
    "CREATE TABLE calendar_holds (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        identity_id INTEGER NOT NULL REFERENCES identities (id) ON DELETE CASCADE,
        expires INTEGER NOT NULL,
        data TEXT NOT NULL
    ) STRICT;",
    "ALTER TABLE calendar_events ADD COLUMN schedule TEXT;",
    "CREATE TABLE reply_deliveries (
        id INTEGER PRIMARY KEY,
        message_id INTEGER NOT NULL REFERENCES messages (id) ON DELETE CASCADE,
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE
    ) STRICT;
    CREATE INDEX reply_delivery_message ON reply_deliveries (message_id, id);
    CREATE INDEX reply_delivery_sender ON reply_deliveries (account_id);",
];

/// What is kept of the messages sync drops before their new copy is stored
/// (see `kept_records`).
const KEPT_RECORDS_STEP: &str = "CREATE TABLE kept_records (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
        opened TEXT,
        link TEXT NOT NULL,
        sender TEXT NOT NULL,
        date INTEGER NOT NULL,
        record TEXT CHECK (record IS NULL OR json_valid(record)),
        unsubscribe_requested_at INTEGER
    ) STRICT;
    CREATE INDEX kept_records_by_link ON kept_records (account_id, link);";

/// No historical mail can be inferred from a meeting UID. Only a switch
/// with the original server message still present can populate this table.
const CALENDAR_SOURCE_LINKS_STEP: &str = "CREATE TABLE calendar_source_links (
        event_id INTEGER NOT NULL REFERENCES calendar_events (id) ON DELETE CASCADE,
        old_message_id INTEGER NOT NULL,
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        opened TEXT NOT NULL,
        folder TEXT NOT NULL,
        remote_id TEXT NOT NULL,
        sender TEXT NOT NULL,
        date INTEGER NOT NULL,
        link TEXT,
        PRIMARY KEY (event_id, old_message_id)
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX calendar_source_links_by_mailbox ON calendar_source_links (account_id, opened);";

/// Keep calendar/event ids, deferred reminders and organizer evidence intact
/// across mailbox switches. Existing data belongs to the current scope (0).
const CALENDAR_PARKING_STEP: &str = "CREATE TABLE calendar_parking (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        opened TEXT,
        UNIQUE (account_id, opened)
    ) STRICT;
    ALTER TABLE calendars ADD COLUMN parking INTEGER NOT NULL DEFAULT 0;
    CREATE TABLE scoped_invitations (
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        parking INTEGER NOT NULL DEFAULT 0,
        uid TEXT NOT NULL,
        instance TEXT NOT NULL,
        sequence INTEGER NOT NULL,
        cancelled INTEGER NOT NULL,
        organizer TEXT,
        response TEXT,
        attendees TEXT NOT NULL,
        sent_by TEXT,
        stamp INTEGER,
        sender TEXT,
        organizer_proof TEXT,
        PRIMARY KEY (account_id, parking, uid, instance)
    ) STRICT, WITHOUT ROWID;
    INSERT INTO scoped_invitations
        (account_id, uid, instance, sequence, cancelled, organizer, response,
         attendees, sent_by, stamp, sender, organizer_proof)
    SELECT account_id, uid, instance, sequence, cancelled, organizer, response,
           attendees, sent_by, stamp, sender, organizer_proof FROM invitations;
    DROP TABLE invitations;
    ALTER TABLE scoped_invitations RENAME TO invitations;";

/// Keep deleted-copy marks within the JMAP mailbox that owned the copy.
/// A pre-migration row has no reliable owning mailbox. Leave it unscoped:
/// ordinary accounts can reclaim it, but no delegate may guess it belongs
/// to that mailbox. Active messages already have their own mark columns.
const DELEGATED_MARKS_STEP: &str = "ALTER TABLE kept_marks ADD COLUMN opened TEXT;
    CREATE TRIGGER kept_marks_scope AFTER INSERT ON kept_marks
    WHEN new.opened IS NULL AND EXISTS (
        SELECT 1 FROM accounts WHERE id = new.account_id AND opened_mailbox IS NOT NULL
    )
    BEGIN
        UPDATE kept_marks SET opened =
            (SELECT opened_mailbox FROM accounts WHERE id = new.account_id)
        WHERE id = new.id;
    END;
    ALTER TABLE parked_messages ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE parked_messages ADD COLUMN set_aside INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE parked_messages ADD COLUMN muted INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE parked_messages ADD COLUMN screening INTEGER NOT NULL DEFAULT 0;";

/// Make directory queries independent of the size of photos and notes.
const CONTACT_DIRECTORY_STEP: &str = "ALTER TABLE contacts ADD COLUMN department TEXT;
     ALTER TABLE contacts ADD COLUMN title TEXT NOT NULL DEFAULT '';
     UPDATE contacts SET
         department = CASE WHEN json_type(details, '$.department') = 'text'
                           THEN json_extract(details, '$.department') END,
         title = CASE WHEN json_type(details, '$.title') = 'text'
                      THEN json_extract(details, '$.title') ELSE '' END
     WHERE json_valid(details);";

const CONTACT_DEPARTMENT_STEP: &str = "-- Recover departments from saved contact cards.";

/// [`copy_logos`] is all of this step.
const COPIED_LOGOS_STEP: &str = "-- Puts copies any thread can draw in place of brand logos.";

/// Schema step of `invitations.sender`, the service an event came from.
/// Builds that added it in the step before have the column already, so
/// [`add_invitation_sender`] looks first.
const INVITATION_SENDER_STEP: &str = "-- invitations.sender, unless it is there";

/// Data step of the site icons not found before the search followed a home
/// page's redirects and `www`: they are looked for again.
const SITE_ICON_MISSES_STEP: &str = "DELETE FROM site_icons WHERE data IS NULL;";

/// [`drop_generated_contacts`] is all of this step.
const GENERATED_CONTACTS_STEP: &str = "-- Drops collected contacts with a generated address.";

/// Schema step of `messages.arrived_at`, when the account's server received
/// the message, which a move leaves alone while `saved_at` follows it. Of the
/// messages stored before, the save date is the best that is known.
const ARRIVAL_STEP: &str = "ALTER TABLE messages ADD COLUMN arrived_at INTEGER;
    UPDATE messages SET arrived_at = saved_at WHERE saved_at IS NOT NULL;";

/// Schema step of the calendar reminders already announced, so a restart
/// during an ongoing event does not announce them again.
const CALENDAR_REMINDER_STEP: &str = "CREATE TABLE calendar_reminder_fires (
        event_id INTEGER NOT NULL,
        occurrence INTEGER NOT NULL,
        minutes_before INTEGER NOT NULL,
        fired_at INTEGER NOT NULL,
        PRIMARY KEY (event_id, occurrence, minutes_before)
    ) STRICT, WITHOUT ROWID;";

/// Schema step of switching mailboxes: `accounts.opened_mailbox` names the
/// mailbox an account has open, and `parked_messages` keeps the snoozes,
/// tags and reply reminders of the messages of one it switched away from.
const PARKED_MESSAGES_STEP: &str = "ALTER TABLE accounts ADD COLUMN opened_mailbox TEXT;
    CREATE TABLE parked_messages (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        opened TEXT NOT NULL,
        folder TEXT NOT NULL,
        remote_id TEXT,
        link TEXT,
        sender TEXT NOT NULL,
        date INTEGER NOT NULL,
        snoozed_until INTEGER,
        tags TEXT NOT NULL,
        reminder_due INTEGER,
        reminder_fired INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX parked_messages_by_mailbox ON parked_messages (account_id, opened);";

/// Schema step of the stored categories: `messages.category`, which
/// [`categories::backfill`] fills in, and the index that counts and pages one:
/// it carries `mailbox_id`, so the role test needs no message row.
const CATEGORY_STEP: &str =
    "ALTER TABLE messages ADD COLUMN category TEXT NOT NULL DEFAULT 'primary';
    CREATE INDEX messages_by_category ON messages (category, date DESC, id DESC, mailbox_id);";

/// Schema step of the calendar: local calendars and each account's
/// invitation calendar (`calendars`), and their events
/// (`calendar_events`, times as JSON and as Unix seconds for the range
/// query). An event's `(calendar_id, uid)` is unique, as iCalendar makes a
/// UID within a calendar.
const CALENDAR_STEP: &str = "CREATE TABLE calendars (
        id INTEGER PRIMARY KEY,
        name TEXT NOT NULL,
        color TEXT NOT NULL,
        kind TEXT NOT NULL,
        account_id INTEGER,
        enabled INTEGER NOT NULL,
        read_only INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX calendars_by_account ON calendars (account_id);
    CREATE TABLE calendar_events (
        id INTEGER PRIMARY KEY,
        calendar_id INTEGER NOT NULL,
        uid TEXT NOT NULL,
        summary TEXT NOT NULL,
        description TEXT,
        location TEXT,
        start_json TEXT NOT NULL,
        end_json TEXT NOT NULL,
        start_seconds INTEGER NOT NULL,
        end_seconds INTEGER NOT NULL,
        recurrence TEXT,
        exdates TEXT NOT NULL,
        overrides TEXT NOT NULL,
        status TEXT NOT NULL,
        organizer TEXT NOT NULL,
        attendees TEXT NOT NULL,
        reminders TEXT NOT NULL,
        message_id INTEGER,
        created INTEGER NOT NULL,
        updated INTEGER NOT NULL,
        UNIQUE (calendar_id, uid)
    ) STRICT;
    CREATE INDEX calendar_events_by_range ON calendar_events (start_seconds, end_seconds);
    CREATE INDEX calendar_events_by_calendar ON calendar_events (calendar_id);";

/// Schema step of the answered read receipts. What the `$MDNSent` keyword of
/// a stored message says is taken over: a server that does not keep the
/// keyword would clear it.
const ANSWERED_RECEIPTS_STEP: &str = "CREATE TABLE answered_receipts (
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        link TEXT NOT NULL,
        sender TEXT NOT NULL,
        date INTEGER NOT NULL,
        PRIMARY KEY (account_id, link, sender, date)
    ) STRICT, WITHOUT ROWID;
    INSERT OR IGNORE INTO answered_receipts (account_id, link, sender, date)
    SELECT b.account_id,
        coalesce((SELECT min(l.link) FROM message_links AS l
                  WHERE l.message_id = m.id AND l.kind = 0), ''),
        lower(trim(coalesce(m.sender_address, ''), ' ' || char(9, 10, 13))),
        m.date
    FROM messages AS m JOIN mailboxes AS b ON b.id = m.mailbox_id
    WHERE m.keywords LIKE '%\"$MDNSent\"%';";

/// Schema step of the inbox marks: `messages.pinned`, `set_aside`, `muted`
/// and `screening` (`0` clear, `1` held, `2` blocked), the decisions about
/// senders, the screening switch, and `kept_marks`, where the trigger puts
/// the marks of a message that is dropped unless another copy of it carries
/// them all: a copy without them does not speak for the one that had them.
/// The rows of a deleted account are deleted with it in code: a foreign key
/// would refuse those the trigger writes during the deletion.
const INBOX_MARKS_STEP: &str = "ALTER TABLE messages ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE messages ADD COLUMN set_aside INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE messages ADD COLUMN muted INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE messages ADD COLUMN screening INTEGER NOT NULL DEFAULT 0;
    CREATE INDEX messages_marked ON messages (mailbox_id)
        WHERE pinned = 1 OR set_aside = 1 OR muted = 1 OR screening <> 0;
    CREATE INDEX messages_withheld ON messages (mailbox_id)
        WHERE set_aside = 1 OR screening <> 0;
    CREATE TABLE sender_policies (
        address TEXT PRIMARY KEY,
        blocked INTEGER NOT NULL
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE sender_screening (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        since INTEGER NOT NULL,
        last_message INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE kept_marks (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        account_id INTEGER NOT NULL,
        link TEXT NOT NULL,
        sender TEXT NOT NULL,
        date INTEGER NOT NULL,
        thread INTEGER NOT NULL,
        pinned INTEGER NOT NULL,
        set_aside INTEGER NOT NULL,
        muted INTEGER NOT NULL,
        screening INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX kept_marks_by_link ON kept_marks (account_id, link);
    CREATE INDEX kept_marks_by_thread ON kept_marks (thread);
    CREATE TRIGGER messages_keep_marks BEFORE DELETE ON messages
    WHEN old.pinned = 1 OR old.set_aside = 1 OR old.muted = 1 OR old.screening <> 0
    BEGIN
        INSERT INTO kept_marks
            (account_id, link, sender, date, thread, pinned, set_aside, muted, screening)
        SELECT l.account_id, l.link,
            lower(trim(coalesce(old.sender_address, ''), ' ' || char(9, 10, 13))),
            old.date, old.thread, old.pinned, old.set_aside, old.muted, old.screening
        FROM message_links AS l
        WHERE l.message_id = old.id AND l.kind = 0
          AND NOT EXISTS (
              SELECT 1 FROM message_links AS s JOIN messages AS m ON m.id = s.message_id
              WHERE s.account_id = l.account_id AND s.kind = 0 AND s.link = l.link
                AND m.id <> old.id AND m.date = old.date
                AND m.sender_address IS old.sender_address
                AND m.pinned >= old.pinned AND m.set_aside >= old.set_aside
                AND m.muted >= old.muted AND m.screening >= old.screening);
        DELETE FROM kept_marks WHERE id <= (SELECT max(id) FROM kept_marks) - 10000;
    END;";

/// Schema step of flag edits: `messages.edited_flags` and
/// `messages.added_keywords`, with `removed_keywords`, say what of a dirty
/// message the server has to be told.
///
/// What was changed of a message that is dirty already is not known: all of
/// it is sent, as before the step.
const FLAG_EDITS_STEP: &str =
    "ALTER TABLE messages ADD COLUMN edited_flags INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE messages ADD COLUMN added_keywords TEXT NOT NULL DEFAULT '[]';
    UPDATE messages SET edited_flags = 63, added_keywords = keywords WHERE dirty = 1;
    UPDATE messages SET removed_keywords = '[]' WHERE dirty = 0 AND removed_keywords <> '[]';";

/// Schema step of gapless IMAP mailboxes: `mailboxes.history_from` (from
/// which uid on every message was read) and `queued_ops.mark` (what tells
/// whether an unanswered attempt at an operation was carried out).
///
/// Before the step a message stored by a search could pass for the oldest
/// one read, and `has_older` for exhausted, so neither can be trusted: only
/// what arrives after the last sync is known to be without gaps. Paging back
/// reads the older messages once more and skips those stored. A status
/// without a next uid is that of an empty mailbox.
const IMAP_CONTINUITY_STEP: &str = "ALTER TABLE mailboxes ADD COLUMN history_from INTEGER;
    UPDATE mailboxes
    SET history_from = COALESCE(status_uid_next, 1), has_older = status_exists > 0
    WHERE status_uid_validity IS NOT NULL;
    ALTER TABLE queued_ops ADD COLUMN mark BLOB;";

/// Schema step of explicit keyword removals: `messages.removed_keywords`
/// (a JSON array, default `[]`) carries the keywords a local change removed
/// until the server has received them, so a driver can remove exactly those
/// labels instead of guessing from a stale keyword list.
const KEYWORD_REMOVALS_STEP: &str =
    "ALTER TABLE messages ADD COLUMN removed_keywords TEXT NOT NULL DEFAULT '[]';";

/// Schema step of tags: per-message local tags (`messages.tags`, a JSON
/// array of tag ids, default `[]`) and the tags themselves (`tags`: a name
/// unique regardless of case and a color). The deduplication of copies in
/// views probes `remote_id` across an account, which
/// `messages_by_remote_value` answers.
const TAGS_STEP: &str = "ALTER TABLE messages ADD COLUMN tags TEXT NOT NULL DEFAULT '[]';
    CREATE TABLE tags (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL UNIQUE COLLATE NOCASE,
        color TEXT NOT NULL
    ) STRICT;
    CREATE INDEX messages_by_remote_value ON messages (remote_id)
        WHERE remote_id IS NOT NULL;";

/// Schema step of removed collected contacts: the lowercase addresses mail
/// no longer collects.
const FORGOTTEN_ADDRESS_STEP: &str = "CREATE TABLE forgotten_addresses (
        address TEXT PRIMARY KEY
    ) STRICT, WITHOUT ROWID;";

/// Schema step of site icons: what was last found of each sender domain's
/// website icon (`media_type` and `data` are `NULL` when there is none).
const SITE_ICON_STEP: &str = "CREATE TABLE site_icons (
        domain TEXT PRIMARY KEY,
        media_type TEXT,
        data BLOB,
        checked_at INTEGER NOT NULL
    ) STRICT, WITHOUT ROWID;";

/// Schema step of sender logos: what was last found of each sender domain's
/// brand logo (`logo` is the JSON of the proto `SenderLogo`, `NULL` when the
/// domain shows none).
const SENDER_LOGO_STEP: &str = "CREATE TABLE sender_logos (
        domain TEXT PRIMARY KEY,
        logo TEXT,
        checked_at INTEGER NOT NULL
    ) STRICT, WITHOUT ROWID;";

/// Schema step of collected contacts from mail history: how far each
/// account's messages were read into contact history.
const CONTACT_SCAN_STEP: &str = "CREATE TABLE contact_scans (
        account_id INTEGER PRIMARY KEY REFERENCES accounts (id) ON DELETE CASCADE,
        last_message_id INTEGER NOT NULL
    ) STRICT;";

/// Schema step of the transfer slice (backup, export and new mail
/// settings): `mailbox_notifications` (whether a folder announces its new
/// mail, against the default of its role; a row goes with its folder) and
/// `vip_senders` (the senders whose new mail is marked, lowercase).
const TRANSFER_STEP: &str = "CREATE TABLE mailbox_notifications (
        mailbox_id INTEGER PRIMARY KEY REFERENCES mailboxes (id) ON DELETE CASCADE,
        notify INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE vip_senders (
        address TEXT PRIMARY KEY
    ) STRICT, WITHOUT ROWID;";

/// Schema step of the rules and Sieve slice: the ids the local `duplicate`
/// rule condition has seen (when each was last delivered).
const RULES_SIEVE_STEP: &str = "CREATE TABLE duplicate_ids (
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        id TEXT NOT NULL,
        seen_at INTEGER NOT NULL,
        PRIMARY KEY (account_id, id)
    ) STRICT, WITHOUT ROWID;";

/// Slice "IMAP extensions": `messages.saved_at`, when the message reached
/// its mailbox (IMAP `SAVEDATE`, RFC 8514), which searches by save date
/// read. Rows from before the step have none and count by `date`.
const IMAP_EXTENSIONS_STEP: &str = "ALTER TABLE messages ADD COLUMN saved_at INTEGER;";

/// Schema step of the OpenPGP key lifecycle slice: whether a key carries a
/// revocation signature (`keys.revoked`).
const OPENPGP_LIFECYCLE_STEP: &str =
    "ALTER TABLE keys ADD COLUMN revoked INTEGER NOT NULL DEFAULT 0;";

/// Schema step of the Graph gaps slice: the due and completion dates of a
/// message's follow-up flag (`messages.follow_up_due`, `messages.follow_up_done`,
/// Unix seconds, `NULL` where the server gives none).
const GRAPH_GAPS_STEP: &str = "ALTER TABLE messages ADD COLUMN follow_up_due INTEGER;
    ALTER TABLE messages ADD COLUMN follow_up_done INTEGER;";

/// Schema step of the search slice. `message_search` gains `attachments`
/// (the names of a message's files, one per line) and `media_types` (their
/// types, one per line), `NULL` until the message's body was read, like
/// `body`. An FTS5 table cannot take columns, so the step builds a new one,
/// copies the rows over (the trigram index is rebuilt by the inserts) and
/// puts it in the old one's place; the bodies stored before the step get
/// their file names when the engine next reads their text
/// (`Storage::unindexed_bodies`). `saved_searches` keeps named searches
/// (`search` is the JSON of the proto `Search`).
const SEARCH_STEP: &str = "DROP TRIGGER messages_search_delete;
    CREATE VIRTUAL TABLE message_search_next USING fts5 (
        subject, sender, recipients, body, attachments, media_types, tokenize = 'trigram'
    );
    INSERT INTO message_search_next (rowid, subject, sender, recipients, body)
    SELECT rowid, subject, sender, recipients, body FROM message_search;
    DROP TABLE message_search;
    ALTER TABLE message_search_next RENAME TO message_search;
    CREATE TRIGGER messages_search_delete AFTER DELETE ON messages
    BEGIN
        DELETE FROM message_search WHERE rowid = old.id;
    END;

    CREATE TABLE saved_searches (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL UNIQUE COLLATE NOCASE,
        search TEXT NOT NULL
    ) STRICT;";

/// Schema step of the LDAP directory slice: a client certificate to
/// authenticate with (SASL `EXTERNAL`), the result limit, the filter
/// template and the extra attributes of a directory's searches. A directory
/// from before the step has none of them, which is the default search.
const LDAP_DIRECTORY_STEP: &str = "ALTER TABLE directories ADD COLUMN client_certificate INTEGER;
    ALTER TABLE directories ADD COLUMN result_limit INTEGER;
    ALTER TABLE directories ADD COLUMN search_filter TEXT;
    ALTER TABLE directories ADD COLUMN extra_attributes TEXT NOT NULL DEFAULT '[]';";

/// Schema step of the contact fields and groups slice: `contacts.details`
/// (JSON of the fields beyond name, addresses, numbers, organization and
/// notes: given and family name, nickname, title, postal addresses,
/// birthday, anniversary, web addresses, photo, categories) and
/// `contacts.members` (the `UID`s a contact group lists; `NULL` for a
/// contact, which is how groups are told from contacts).
const CONTACT_FIELDS_STEP: &str =
    "ALTER TABLE contacts ADD COLUMN details TEXT NOT NULL DEFAULT '{}';
    ALTER TABLE contacts ADD COLUMN members TEXT;";

/// Schema step of the key publishing slice: the keyserver list the person
/// set (`key_settings`, one row; without it the engine's default list
/// applies) and how far publishing each key came (`key_publications`, one
/// row per key and target, gone with the key).
const KEY_PUBLISH_STEP: &str = "CREATE TABLE key_settings (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        keyservers TEXT NOT NULL
    ) STRICT;
    CREATE TABLE key_publications (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        key_id INTEGER NOT NULL REFERENCES keys (id) ON DELETE CASCADE,
        target TEXT NOT NULL,
        state TEXT NOT NULL,
        updated INTEGER NOT NULL,
        UNIQUE (key_id, target)
    ) STRICT;";

/// Schema step of the mail organization slice: `templates` (message
/// templates, `draft` is the JSON of the proto `TemplateDraft`),
/// `reply_reminders` (a sent message's reminder to follow up when nobody
/// answers; it goes with its message) and `retention_policies` (what the
/// engine does from time to time with the old messages of a mailbox; it goes
/// with its mailbox; `action` is `archive`, `trash` or `delete`).
const MAIL_ORGANIZATION_STEP: &str = "CREATE TABLE templates (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL UNIQUE COLLATE NOCASE,
        draft TEXT NOT NULL
    ) STRICT;
    CREATE TABLE reply_reminders (
        message_id INTEGER PRIMARY KEY REFERENCES messages (id) ON DELETE CASCADE,
        account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
        due INTEGER NOT NULL,
        fired INTEGER NOT NULL DEFAULT 0
    ) STRICT;
    CREATE TABLE retention_policies (
        mailbox_id INTEGER PRIMARY KEY REFERENCES mailboxes (id) ON DELETE CASCADE,
        older_than_days INTEGER NOT NULL,
        action TEXT NOT NULL,
        only_read INTEGER NOT NULL DEFAULT 0,
        skip_flagged INTEGER NOT NULL DEFAULT 0
    ) STRICT;";

/// Preserve existing bits while allowing new metadata-only rows to be unknown.
const ATTACHMENT_FLAGS_STEP: &str =
    "ALTER TABLE messages RENAME COLUMN has_attachments TO previous_has_attachments;
    ALTER TABLE messages ADD COLUMN has_attachments INTEGER;
    UPDATE messages SET has_attachments = previous_has_attachments;
    ALTER TABLE messages DROP COLUMN previous_has_attachments;";

/// Optional per-account sync interval override (in seconds).
const ACCOUNT_SYNC_INTERVAL_STEP: &str =
    "ALTER TABLE accounts ADD COLUMN sync_interval_secs INTEGER;";

/// How [`SqliteStorage`](crate::SqliteStorage) brings a database's schema up
/// to date when it opens it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaMode {
    /// Applies the pending migration steps. The release default: the
    /// database changes only through reviewed, versioned steps.
    Migrate,
    /// Applies the pending steps, then lets SeaORM add what the entities
    /// have and the database lacks (tables, columns, unique keys), logging
    /// each addition as a warning. The debug-build default; it never drops
    /// or alters anything.
    MigrateThenSync,
}

impl Default for SchemaMode {
    fn default() -> Self {
        if cfg!(debug_assertions) {
            Self::MigrateThenSync
        } else {
            Self::Migrate
        }
    }
}

#[derive(Clone, Copy)]
enum MigrationPlan {
    Refuse,
    Open,
    Initialize,
    Upgrade,
}

fn migration_plan(current: i64, supported: i64) -> MigrationPlan {
    if current > supported {
        MigrationPlan::Refuse
    } else if current == supported {
        MigrationPlan::Open
    } else if current > 0 {
        MigrationPlan::Upgrade
    } else {
        MigrationPlan::Initialize
    }
}

/// Sets `connection` up and migrates its database with `steps`.
///
/// `backup_base` is the database file, when there is one: a database with
/// pending steps is copied next to it first. Once the steps are done, the
/// copies of earlier upgrades go: each is as large as the database. When
/// this upgrade took several attempts, the copy from before the first one
/// stays too.
pub(crate) fn prepare(
    connection: &mut Connection,
    steps: &[&str],
    backup_base: Option<&Path>,
) -> Result<(), OpenError> {
    connection.busy_timeout(BUSY_TIMEOUT)?;
    let current = user_version(connection)?;
    let supported = i64::try_from(steps.len()).unwrap_or(i64::MAX);
    let plan = migration_plan(current, supported);
    let mut origin = current;
    match plan {
        MigrationPlan::Refuse => {
            return Err(OpenError::TooNew {
                found: current,
                supported,
            });
        }
        MigrationPlan::Upgrade => {
            check_integrity(connection)?;
            if let Some(base) = backup_base {
                back_up(connection, base, current)?;
                origin = upgrade_origin(base, current)?;
            }
        }
        MigrationPlan::Open | MigrationPlan::Initialize => {}
    }

    // In-memory databases answer "memory"; either answer is fine.
    connection.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
    connection.pragma_update(None, "synchronous", "NORMAL")?;
    connection.pragma_update(None, "foreign_keys", true)?;

    if matches!(plan, MigrationPlan::Open) {
        return Ok(());
    }
    let applied = align_record_preview(connection, steps, current)?;
    for (version, step) in (1_i64..)
        .zip(steps)
        .skip_while(|(version, _)| *version <= applied)
    {
        apply(connection, version, step)
            .map_err(|source| OpenError::Migration { version, source })?;
    }
    if let Some(base) = backup_base {
        drop_older_backups(base, current, origin);
        remove_leftover(&origin_path(base));
    }
    Ok(())
}

/// Preview builds started writing mail records immediately after attachment
/// usage. The two archive steps were released at those numbers instead. Only
/// the preview has the records schema without an archive. Add both missing
/// steps and move its version forward together, after the normal backup, so
/// an interrupted upgrade never looks like a half-migrated released build.
fn align_record_preview(
    connection: &mut Connection,
    steps: &[&str],
    current: i64,
) -> Result<i64, OpenError> {
    let version = |sql: &str| {
        (1_i64..)
            .zip(steps)
            .find_map(|(number, &step)| (step == sql).then_some(number))
    };
    let (Some(first), Some(last)) = (
        version(ATTACHMENT_ARCHIVE_STEP),
        version(CALENDAR_SOURCE_LINKS_STEP),
    ) else {
        return Ok(current);
    };
    if current < first || current > last - 2 {
        return Ok(current);
    }
    let preview: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'message_records')
            AND EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = 'messages_lists')
            AND NOT EXISTS(SELECT 1 FROM sqlite_master
                WHERE name IN ('attachment_archive', 'attachment_archive_files', 'attachment_coverage'))",
        [],
        |row| row.get(0),
    )?;
    if !preview {
        return Ok(current);
    }
    let version = current + 2;
    let sql = format!("{ATTACHMENT_ARCHIVE_STEP}\n{ATTACHMENT_ARCHIVE_FILES_STEP}");
    apply(connection, version, &sql).map_err(|source| OpenError::Migration { version, source })?;
    Ok(version)
}

#[derive(Clone, Copy)]
enum MigrationStep {
    Schema,
    Backfill,
    Version,
    Commit,
}

// The transaction stays owned by apply until the only committing transition.
// Any failed action (including SQLite auto-rollback on disk full) stops the chain.
#[expect(
    clippy::question_mark,
    reason = "keeps the migration proof step explicit"
)]
fn after_step<E>(
    step: MigrationStep,
    backfills: bool,
    result: Result<(), E>,
) -> Result<MigrationStep, E> {
    if let Err(error) = result {
        return Err(error);
    }
    Ok(match step {
        MigrationStep::Schema if backfills => MigrationStep::Backfill,
        MigrationStep::Schema | MigrationStep::Backfill => MigrationStep::Version,
        MigrationStep::Version | MigrationStep::Commit => MigrationStep::Commit,
    })
}

/// One step and its version bump, or neither.
fn apply(connection: &mut Connection, version: i64, step: &str) -> rusqlite::Result<()> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let backfill: Option<fn(&Connection) -> rusqlite::Result<()>> = match step {
        CONTACT_FIELDS_STEP => Some(backfill_contact_vcards),
        CONTACT_DEPARTMENT_STEP => Some(backfill_contact_departments),
        CATEGORY_STEP => Some(categories::backfill),
        GENERATED_CONTACTS_STEP => Some(drop_generated_contacts),
        INVITATION_SENDER_STEP => Some(add_invitation_sender),
        COPIED_LOGOS_STEP => Some(copy_logos),
        ATTACHMENT_USAGE_STEP => Some(crate::attachment_index::backfill_contacts),
        _ => None,
    };
    let mut action = MigrationStep::Schema;
    loop {
        let result = match action {
            MigrationStep::Schema => transaction.execute_batch(step),
            MigrationStep::Backfill => backfill.map_or(Ok(()), |backfill| backfill(&transaction)),
            MigrationStep::Version => transaction.pragma_update(None, "user_version", version),
            MigrationStep::Commit => return transaction.commit(),
        };
        action = after_step(action, backfill.is_some(), result)?;
    }
}

fn add_invitation_sender(db: &Connection) -> rusqlite::Result<()> {
    let there: bool = db.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('invitations') WHERE name = 'sender')",
        [],
        |row| row.get(0),
    )?;
    if there {
        return Ok(());
    }
    db.execute_batch("ALTER TABLE invitations ADD COLUMN sender TEXT;")
}

/// Older releases stored the full card even when its fields were hidden.
fn backfill_contact_vcards(db: &Connection) -> rusqlite::Result<()> {
    let mut select = db.prepare("SELECT id, vcard FROM contacts WHERE vcard IS NOT NULL")?;
    let mut update = db.prepare(
        "UPDATE contacts SET details = ?1, members = ?2, search = search || ?3 WHERE id = ?4",
    )?;
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()? {
        let Some((fields, members)) =
            fluxmail_engine::saved_vcard_details(row.get_ref(1)?.as_str()?)
        else {
            continue;
        };
        let mut search = String::new();
        for word in [&fields.nickname, &fields.title]
            .into_iter()
            .chain(&fields.categories)
        {
            search.push('\n');
            search.push_str(&word.to_lowercase());
        }
        let details = serde_json::to_string(&fields)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        let members = members
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        update.execute(rusqlite::params![
            details,
            members,
            search,
            row.get::<_, i64>(0)?
        ])?;
    }
    Ok(())
}

/// Older clients preserved all ORG components in the original card.
/// Keep edits to other details and the pending upload state intact.
fn backfill_contact_departments(db: &Connection) -> rusqlite::Result<()> {
    let mut select = db.prepare(
        "SELECT id, vcard FROM contacts
         WHERE vcard IS NOT NULL AND members IS NULL AND json_valid(details)",
    )?;
    let mut update = db.prepare(
        "UPDATE contacts SET details = json_set(details, '$.department', ?1), search = search || ?2
         WHERE id = ?3 AND coalesce(json_extract(details, '$.department'), ?1) = ?1",
    )?;
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()? {
        let Some((fields, None)) = fluxmail_engine::saved_vcard_details(row.get_ref(1)?.as_str()?)
        else {
            continue;
        };
        if let Some(department) = fields.department {
            // Same bound as importing the card in the current engine.
            let department: String = department.chars().take(512).collect();
            let line = format!("\n{}", department.to_lowercase());
            update.execute(rusqlite::params![department, line, row.get::<_, i64>(0)?])?;
        }
    }
    Ok(())
}

/// Removes the contacts collected for addresses that mailing software made
/// up; contacts the person saved stay. So does one with a random identifier
/// that was used more than once: the person may keep writing to it.
fn drop_generated_contacts(db: &Connection) -> rusqlite::Result<()> {
    let mut select = db.prepare(
        "SELECT id, uses, json_extract(emails, '$[0].address') FROM contacts
         WHERE collected = 1 AND json_valid(emails)",
    )?;
    let mut generated = Vec::new();
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()? {
        let Some(address) = row.get_ref(2)?.as_str_or_null()? else {
            continue;
        };
        let drop = match GeneratedAddress::of(address) {
            Some(GeneratedAddress::Command) => true,
            Some(GeneratedAddress::Random) => row.get::<_, i64>(1)? <= 1,
            None => false,
        };
        if drop {
            generated.push(row.get::<_, i64>(0)?);
        }
    }
    let mut delete = db.prepare("DELETE FROM contacts WHERE id = ?1")?;
    for id in generated {
        delete.execute([id])?;
    }
    Ok(())
}

/// Puts its [`drawable_svg`] in place of each brand logo stored as it was
/// published, or removes it. The app draws all it knows whenever it starts:
/// one made to overflow the stack would end it each time. The next message
/// of its domain has a removed one checked again.
fn copy_logos(db: &Connection) -> rusqlite::Result<()> {
    let copied = |stored: &str| {
        let mut logo: SenderLogo = serde_json::from_str(stored).ok()?;
        let copy = drawable_svg(std::str::from_utf8(&logo.svg.0).ok()?)?;
        logo.svg = copy.into_bytes().into();
        serde_json::to_string(&logo).ok()
    };
    let mut select = db.prepare("SELECT domain, logo FROM sender_logos WHERE logo IS NOT NULL")?;
    let mut copies = Vec::new();
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()? {
        // Neither has to be UTF-8 in a damaged database.
        let domain = row.get_ref(0)?.as_bytes()?.to_vec();
        copies.push((domain, row.get_ref(1)?.as_str().ok().and_then(copied)));
    }
    let mut update = db.prepare("UPDATE sender_logos SET logo = ?2 WHERE domain = ?1")?;
    let mut delete = db.prepare("DELETE FROM sender_logos WHERE domain = ?1")?;
    for (domain, copy) in copies {
        let domain = ToSqlOutput::Borrowed(ValueRef::Text(&domain));
        match copy {
            Some(copy) => update.execute(params![domain, copy])?,
            None => delete.execute([domain])?,
        };
    }
    Ok(())
}

fn user_version(connection: &Connection) -> rusqlite::Result<i64> {
    connection.pragma_query_value(None, "user_version", |row| row.get(0))
}

/// Refuses a database SQLite finds damaged: migrating one would bury the
/// damage under a new schema. SQLite reports the worst damage as an error
/// of the check itself rather than as an answer.
fn check_integrity(connection: &Connection) -> Result<(), OpenError> {
    let answers = quick_check(connection).map_err(|error| match error.sqlite_error_code() {
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => OpenError::Corrupt {
            problems: error.to_string(),
        },
        _ => OpenError::Sqlite(error),
    })?;
    if answers.len() == 1 && answers.first().is_some_and(|answer| answer == "ok") {
        return Ok(());
    }
    Err(OpenError::Corrupt {
        problems: answers
            .into_iter()
            .take(PROBLEMS_SHOWN)
            .collect::<Vec<_>>()
            .join("; "),
    })
}

fn quick_check(connection: &Connection) -> rusqlite::Result<Vec<String>> {
    connection
        .prepare("PRAGMA quick_check")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect()
}

/// The file the backup of version `version` of `base` is kept in.
pub(crate) fn backup_path(base: &Path, version: i64) -> PathBuf {
    let mut name = OsString::from(base.as_os_str());
    name.push(format!(".v{version}.bak"));
    PathBuf::from(name)
}

/// The file a backup is written to until it is complete.
fn partial_path(backup: &Path) -> PathBuf {
    let mut name = OsString::from(backup.as_os_str());
    name.push(".partial");
    PathBuf::from(name)
}

/// The file that names the version an unfinished upgrade of `base` started
/// from.
fn origin_path(base: &Path) -> PathBuf {
    let mut name = OsString::from(base.as_os_str());
    name.push(".upgrade");
    PathBuf::from(name)
}

/// The version the upgrade of `base` started from: each step commits on its
/// own, so after a failed attempt that is before `current`. Notes it for the
/// next attempt when this is the first.
fn upgrade_origin(base: &Path, current: i64) -> Result<i64, OpenError> {
    let path = origin_path(base);
    let noted = fs::read_to_string(&path)
        .ok()
        .and_then(|text| text.trim().parse::<i64>().ok())
        // A later one is of a database that was replaced since.
        .filter(|version| (1..=current).contains(version));
    if let Some(version) = noted {
        return Ok(version);
    }
    match fs::write(&path, current.to_string()) {
        Ok(()) => Ok(current),
        Err(error) => Err(OpenError::Backup {
            path,
            source: Box::new(error),
        }),
    }
}

/// Removes the backups of versions before `newest`, except that of `origin`.
fn drop_older_backups(base: &Path, newest: i64, origin: i64) {
    for version in (1..newest).filter(|version| *version != origin) {
        let backup = backup_path(base, version);
        remove_leftover(&partial_path(&backup));
        remove_leftover(&backup);
    }
}

/// Removes a file of an earlier upgrade, if it is there. One that cannot be
/// removed is left for the next upgrade: the database itself is fine.
fn remove_leftover(path: &Path) {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => log::warn!("cannot remove {}: {error}", path.display()),
    }
}

/// Copies the database to `<base>.v<version>.bak`, replacing the backup of an
/// earlier attempt only once the new copy is complete.
fn back_up(connection: &Connection, base: &Path, version: i64) -> Result<(), OpenError> {
    let target = backup_path(base, version);
    let fail = |source: Box<dyn std::error::Error + Send + Sync>| OpenError::Backup {
        path: target.clone(),
        source,
    };
    let partial = partial_path(&target);
    let text = partial
        .to_str()
        .ok_or_else(|| fail("the path is not valid UTF-8".into()))?;

    match fs::remove_file(&partial) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(fail(Box::new(error))),
    }
    connection
        .execute("VACUUM INTO ?1", [text])
        .map_err(|error| fail(Box::new(error)))?;
    fs::rename(&partial, &target).map_err(|error| fail(Box::new(error)))
}

/// Development builds: adds to the database what the entities define and it
/// lacks, and warns about each addition, since each needs a migration step.
pub(crate) fn sync_entities(db: &DatabaseConnection) -> Result<(), OpenError> {
    let before = snapshot(db)?;
    db.get_schema_registry(crate::ENTITY_PREFIX).sync(db)?;
    let after = snapshot(db)?;
    let changes = changes(&before, &after);
    if !changes.is_empty() {
        log::warn!(
            "schema sync changed the database; write a migration step for: {}",
            changes.join("; ")
        );
    }
    Ok(())
}

/// Every schema object's name and SQL, whitespace-normalized.
pub(crate) fn snapshot(db: &DatabaseConnection) -> Result<BTreeMap<String, String>, DbErr> {
    let master = Alias::new("sqlite_master");
    let (name, sql) = (Alias::new("name"), Alias::new("sql"));
    let query = Query::select()
        .columns([name.clone(), sql.clone()])
        .from(master)
        .and_where(Expr::col(sql.clone()).is_not_null())
        .to_owned();
    db.query_all(&query)?
        .iter()
        .map(|row| {
            let name: String = row.try_get("", "name")?;
            let sql: String = row.try_get("", "sql")?;
            Ok((name, sql.split_whitespace().collect::<Vec<_>>().join(" ")))
        })
        .collect()
}

/// What differs between two snapshots, one line per object.
pub(crate) fn changes(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut changes = Vec::new();
    for (name, sql) in after {
        match before.get(name) {
            None => changes.push(format!("added {name}: {sql}")),
            Some(old) if old != sql => changes.push(format!("changed {name}: {old} -> {sql}")),
            Some(_) => {}
        }
    }
    for name in before.keys().filter(|name| !after.contains_key(*name)) {
        changes.push(format!("dropped {name}"));
    }
    changes
}

#[cfg(test)]
mod tests;
