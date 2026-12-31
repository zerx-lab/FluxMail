//! The tables as entities: what the code reads and writes, and what the
//! development-time schema sync compares the database with.
//!
//! The released schema is the SQL of [`crate::migrate::MIGRATIONS`]; editing
//! an entity without appending the matching migration step fails the
//! `migrations_produce_the_entity_schema` test. `message_search`, the FTS5
//! table, has no entity: SeaORM does not model virtual tables, and the code
//! reads and writes it with SQL.
//!
//! Integers are `INTEGER`, text and JSON are `TEXT`, flags are `INTEGER`
//! (0 or 1), and every table is `STRICT`: the column types below say so
//! explicitly (`Text`, `Integer`, `Blob`), as the default Rust-type mapping
//! would name types a `STRICT` table refuses.
pub mod account;
pub mod account_proxy;
pub mod address_book;
pub mod answered_receipt;
pub mod attachment_archive;
pub mod attachment_archive_file;
pub mod attachment_contact;
pub mod attachment_coverage;
pub mod attachment_file;
pub mod attachment_index;
pub mod attachment_pin;
pub mod attachment_recent;
pub mod attachment_revision;
pub mod attachment_send;
pub mod autocrypt_peer;
pub mod calendar;
pub mod calendar_event;
pub mod calendar_hold;
pub mod calendar_parking;
pub mod calendar_reminder_fire;
pub mod calendar_source_link;
pub mod card_dav_setting;
pub mod certificate_pin;
pub mod contact;
pub mod contact_preference;
pub mod contact_scan;
pub mod directory;
pub mod dkim_key;
pub mod duplicate_id;
pub mod forgotten_address;
pub mod identity;
pub mod invitation;
pub mod junk_filter;
pub mod junk_token;
pub mod junk_training;
pub mod kept_mark;
pub mod kept_record;
pub mod key;
pub mod key_publication;
pub mod key_setting;
pub mod local_rule;
pub mod mailbox;
pub mod mailbox_notification;
pub mod merge_delivery;
pub mod message;
pub mod message_body;
pub mod message_link;
pub mod message_part;
pub mod message_record;
pub mod message_structure;
pub mod network_option;
pub mod outbox;
pub mod outbox_copy;
pub mod parked_message;
pub mod pop_download;
pub mod proxy;
pub mod queued_op;
pub mod receipt_policy;
pub mod remote_content_rule;
pub mod reply_delivery;
pub mod reply_reminder;
pub mod retention_policy;
pub mod saved_search;
pub mod sender_logo;
pub mod sender_policy;
pub mod sender_screening;
pub mod site_icon;
pub mod smime_authority;
pub mod smime_trust;
pub mod subscription_request;
pub mod tag;
pub mod template;
pub mod trusted_authority;
pub mod unsubscribe_request;
pub mod vacation_reply;
pub mod vip_sender;
