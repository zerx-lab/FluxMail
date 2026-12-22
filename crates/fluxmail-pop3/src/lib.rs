//! POP3 for FluxMail's engine: [`Pop3Connector`] implements
//! [`PopConnector`](fluxmail_engine::PopConnector) over rustls (the `ring`
//! provider, no C code).
//!
//! - RFC 1939: `USER`/`PASS`, `APOP`, `UIDL`, `LIST`, `TOP`, `RETR`, `DELE`,
//!   `QUIT`.
//! - RFC 2449: `CAPA`; `PIPELINING` batches `TOP` and `DELE` and sends `UIDL`
//!   with `LIST` in one write.
//! - RFC 2595: TLS from the first byte, or `STLS`; a server that does not
//!   take `STLS` is refused before any credential is sent.
//! - RFC 2449 also announces `LOGIN-DELAY` and `EXPIRE`: both reach the
//!   engine in [`PopFeatures`](fluxmail_engine::PopFeatures).
//! - RFC 3206: response codes decide whether a refusal means the credentials
//!   (`Rejected`) or a server that is busy (`Unreachable`, with the wait to
//!   retry after: `[IN-USE]`, `[LOGIN-DELAY]`, `[SYS/TEMP]`). The words of
//!   RFC 1939 for a locked maildrop count as `[IN-USE]`, and a server that
//!   announces `AUTH-RESP-CODE` means the credentials only with `[AUTH]`.
//! - RFC 5034: `AUTH` with `PLAIN`, `XOAUTH2` and `OAUTHBEARER`.
//! - RFC 6856: `UTF8` before `USER`, `PASS` or `APOP` carry more than ASCII.
//! - A failed `DELE` batch is followed by `RSET`, so a `QUIT` after it
//!   removes nothing.
//!
//! A server without `UIDL` is refused at connect: without stable ids the
//! engine cannot tell downloaded messages from new ones.

mod capa;
mod connector;
mod error;
mod login;
mod session;
mod transport;
mod wire;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use connector::Pop3Connector;
