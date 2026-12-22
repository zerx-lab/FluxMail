//! Runs one of the system's own commands and reads what it prints, for as
//! long as a connection can afford to wait.

use std::io::{self, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// How long a command may take: they answer within milliseconds.
pub(super) const LIMIT: Duration = Duration::from_secs(2);

/// More than any proxy settings; a command that prints more is cut off.
const MAX_OUTPUT: u64 = 1024 * 1024;

#[derive(Debug)]
pub(super) enum Failure {
    /// The command is not installed.
    Missing,
    /// It ran and reported a failure.
    Refused,
    /// It could not be run, or did not finish.
    Broken(String),
}

pub(super) fn run(program: &str, args: &[&str], limit: Duration) -> Result<String, Failure> {
    let broken = |error: io::Error| Failure::Broken(format!("{program}: {error}"));
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => Failure::Missing,
            _ => broken(error),
        })?;
    let output = read_within(&mut child, limit);
    if output.is_err()
        && let Err(error) = child.kill()
    {
        log::debug!("cannot stop {program}: {error}");
    }
    let status = child.wait().map_err(broken)?;
    let output = output.map_err(broken)?;
    if !status.success() {
        return Err(Failure::Refused);
    }
    String::from_utf8(output)
        .map_err(|_| Failure::Broken(format!("{program} printed something else than UTF-8")))
}

/// What `child` prints until it closes its output.
fn read_within(child: &mut Child, limit: Duration) -> io::Result<Vec<u8>> {
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("no output to read"))?;
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("fluxmail-system-proxy".to_owned())
        .spawn(move || {
            let mut output = Vec::new();
            let read = stdout.take(MAX_OUTPUT).read_to_end(&mut output);
            // Nobody waits for it any more after the limit.
            drop(sender.send(read.map(|_| output)));
        })?;
    receiver
        .recv_timeout(limit)
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_answers_fails_or_is_missing() {
        assert_eq!(run("/bin/echo", &["hi"], LIMIT).unwrap(), "hi\n");
        assert!(matches!(
            run("/bin/sh", &["-c", "exit 3"], LIMIT),
            Err(Failure::Refused)
        ));
        assert!(matches!(
            run("/nonexistent/fluxmail", &[], LIMIT),
            Err(Failure::Missing)
        ));
    }

    /// The command would outlive the test runner's own limit.
    #[test]
    fn a_command_that_hangs_is_stopped() {
        assert!(matches!(
            run("/bin/sleep", &["600"], Duration::from_millis(50)),
            Err(Failure::Broken(_))
        ));
    }
}
