//! The tables as entities: what the code reads and writes, and what the
//! development-time schema sync compares the database with.
//!
//! The released schema is the SQL of [`crate::migrate::MIGRATIONS`]; editing
//! an entity without appending the matching migration step fails the
//! `migrations_produce_the_entity_schema` test.
//!
//! Integers are `INTEGER`, text and JSON are `TEXT`, flags are `INTEGER`
//! (0 or 1), and every table is `STRICT`: the column types below say so
//! explicitly (`Text`, `Integer`, `Blob`), as the default Rust-type mapping
//! would name types a `STRICT` table refuses.

pub mod account;
pub mod mailbox;
pub mod message;
pub mod message_body;
