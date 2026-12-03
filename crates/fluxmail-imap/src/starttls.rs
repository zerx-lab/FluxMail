//! The plaintext half of STARTTLS (RFC 3501 section 6.2.1).
//!
//! The session's client starts on an encrypted stream, so the few lines
//! exchanged before encryption are spoken here, on the bare socket, which is
//! then handed back for the TLS handshake.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;

use fluxmail_engine::RemoteError;

use crate::error::{from_io, no_connection, protocol};
use crate::login::check_greeting;

/// The tag of the one command sent. The client that takes over after the
/// handshake numbers its own from the start.
const TAG: &str = "s1";

/// The longest line accepted before encryption, and how many lines may
/// precede the answer: whoever sits on the wire at this point is not yet
/// authenticated, so neither may grow without limit.
const MAX_LINE: u64 = 8 * 1024;
const MAX_LINES: usize = 16;

/// Reads the greeting, asks the server to switch to TLS and returns the
/// socket for the TLS handshake. A server that does not agree is refused:
/// the caller must not send credentials in the clear.
pub(crate) fn negotiate(tcp: TcpStream) -> Result<TcpStream, RemoteError> {
    let mut reader = BufReader::new(&tcp);
    if check_greeting(&read_line(&mut reader)?)?.preauth {
        // A claim of being logged in, made in the clear, proves nothing.
        return Err(protocol(
            "the server greets with PREAUTH ahead of the TLS handshake",
        ));
    }

    let mut writer = &tcp;
    writer
        .write_all(format!("{TAG} STARTTLS\r\n").as_bytes())
        .and_then(|()| writer.flush())
        .map_err(|error| from_io(&error))?;

    for _ in 0..MAX_LINES {
        let line = read_line(&mut reader)?;
        let Some(status) = line
            .strip_prefix(TAG)
            .and_then(|rest| rest.strip_prefix(' '))
        else {
            // An untagged line (`* OK ...`): not the answer yet.
            continue;
        };
        if !status
            .split(' ')
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case("OK"))
        {
            return Err(protocol(format!(
                "the server does not offer STARTTLS, so no credentials were sent: {}",
                line.trim_end()
            )));
        }
        // Bytes that arrived with the answer were sent before encryption
        // began; they must not be mistaken for part of the TLS stream.
        if !reader.buffer().is_empty() {
            return Err(protocol("the server sent data ahead of the TLS handshake"));
        }
        drop(reader);
        return Ok(tcp);
    }
    Err(protocol("the server did not answer STARTTLS"))
}

fn read_line(reader: &mut BufReader<&TcpStream>) -> Result<String, RemoteError> {
    let mut line = Vec::new();
    let read = reader
        .by_ref()
        .take(MAX_LINE)
        .read_until(b'\n', &mut line)
        .map_err(|error| from_io(&error))?;
    if read == 0 {
        return Err(no_connection("the server closed the connection"));
    }
    if !line.ends_with(b"\n") {
        return Err(protocol("the server sent an incomplete or over-long line"));
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}
