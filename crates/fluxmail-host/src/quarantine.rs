//! The mark a system keeps on a file that came from others: macOS quarantine,
//! the Mark of the Web on Windows. The system checks a marked program before it
//! runs, and an office suite opens a marked document protected. Only files
//! taken out of mail get it.

use std::{io, path::Path};

/// Marks the file at `path` as received from others. `false` where it cannot
/// be marked: the system then treats it as a file of the person's own, and the
/// caller decides what that means.
pub fn mark(path: &Path) -> bool {
    match write_mark(path) {
        Ok(()) => true,
        Err(error) => {
            log::warn!("an attachment could not be marked as quarantined: {error}");
            false
        }
    }
}

#[cfg(target_os = "macos")]
fn write_mark(path: &Path) -> io::Result<()> {
    use fluxmail_engine::{Clock, SystemClock};

    // Flags, the time in hex seconds, the program that wrote it and no
    // identifier: nothing about the sender or the message.
    let value = format!("0081;{:08x};FluxMail;", SystemClock.now());
    xattr::set(path, "com.apple.quarantine", value.as_bytes())
}

/// An NTFS alternate data stream; a file system without them refuses it.
#[cfg(windows)]
fn write_mark(path: &Path) -> io::Result<()> {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    // The internet zone, and no address the file came from.
    std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n")
}

/// Other systems keep no such mark.
#[cfg(not(any(target_os = "macos", windows)))]
fn write_mark(_: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    #[cfg(any(target_os = "macos", windows))]
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn a_marked_file_is_quarantined_without_a_word_about_the_mail() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("run.command");
        std::fs::write(&file, b"#!/bin/sh\n").unwrap();
        assert!(mark(&file));
        let value = xattr::get(&file, "com.apple.quarantine").unwrap().unwrap();
        let value = String::from_utf8(value).unwrap();
        let fields: Vec<&str> = value.split(';').collect();
        let [flags, time, agent, id] = fields.as_slice() else {
            panic!("{value}");
        };
        assert_eq!([*flags, *agent, *id], ["0081", "FluxMail", ""]);
        assert!(u64::from_str_radix(time, 16).is_ok_and(|time| time > 0));
        assert!(!mark(&folder.path().join("missing")));
    }

    #[cfg(windows)]
    #[test]
    fn a_marked_file_is_of_the_internet_zone_without_an_address() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("run.cmd");
        std::fs::write(&file, b"@echo off\r\n").unwrap();
        assert!(mark(&file));
        let mut stream = file.clone().into_os_string();
        stream.push(":Zone.Identifier");
        assert_eq!(
            std::fs::read(stream).unwrap(),
            b"[ZoneTransfer]\r\nZoneId=3\r\n"
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"@echo off\r\n");
    }
}
