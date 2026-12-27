//! The Maildir file format as mail programs write it: where a message goes,
//! what its name says of its flags, and how the folders of an account are
//! named in a Maildir++ tree.
//!
//! A message is a file in `cur` or `new`. A name is `<unique>:2,<letters>`,
//! the letters the flags in ASCII order: `D` draft, `F` flagged, `P` passed
//! (forwarded), `R` replied (answered), `S` seen, and `T` trashed, which a
//! reader drops as it drops the mbox `deleted` flag. A message in `new` was
//! never looked at by a program and is unread whatever its name says. One
//! with no flag at all is written to `new`, without the `:2,`. Windows does
//! not allow `:` in a file name: there `;` takes its place, as other mail
//! programs do it, and a reader takes either.
//!
//! In a Maildir++ tree the inbox is the directory itself and every other
//! folder a directory `.Parent.Child` below it, with a `maildirfolder`
//! marker file. The folder names are the engine's (UTF-8), and a character
//! that cannot stand in a directory name on some system or is the separator
//! (`%`, `.`, `/`, `\`, `:`, `?`, `*`, `"`, `<`, `>`, `|`) is written `%` and
//! its two hex digits. Folders whose names differ by case only would be one on
//! a file system that ignores it: all but one end in `%~2`, `%~3` and so on,
//! which a reader drops.

use std::collections::HashMap;

use fluxmail_proto::MessageFlags;
use unicode_normalization::UnicodeNormalization;

/// The directories of a Maildir.
pub(super) const CUR: &str = "cur";
pub(super) const NEW: &str = "new";
pub(super) const TMP: &str = "tmp";

/// The empty file that marks a directory as a Maildir++ folder.
pub(super) const FOLDER_MARKER: &str = "maildirfolder";

/// What sets a name apart from one that differs by case only, before the
/// number. [`escape`] writes `%` before hex digits alone, so it never writes
/// this.
const TWIN_MARK: &str = "%~";

/// What stands between the unique part of a name and its flags.
const INFO_MARK: char = if cfg!(windows) { ';' } else { ':' };

/// The letters of `flags`, in the order a name wants them.
fn letters(flags: MessageFlags) -> String {
    [
        (flags.draft, 'D'),
        (flags.flagged, 'F'),
        (flags.forwarded, 'P'),
        (flags.answered, 'R'),
        (flags.seen, 'S'),
    ]
    .into_iter()
    .filter_map(|(set, letter)| set.then_some(letter))
    .collect()
}

/// Where the message goes in its Maildir and under what name. `unique` is
/// unlike that of any other message there.
pub(super) fn file_name(date: i64, unique: &str, flags: MessageFlags) -> (&'static str, String) {
    file_name_with(INFO_MARK, date, unique, flags)
}

fn file_name_with(
    mark: char,
    date: i64,
    unique: &str,
    flags: MessageFlags,
) -> (&'static str, String) {
    let unique = format!("{date}.{unique}.fluxmail");
    let letters = letters(flags);
    if letters.is_empty() {
        (NEW, unique)
    } else {
        (CUR, format!("{unique}{mark}2,{letters}"))
    }
}

/// The flags a message has: those its name in `cur` says, none in `new`.
pub(super) fn flags_of(name: &str, directory: &str) -> MessageFlags {
    let mut flags = MessageFlags::default();
    if directory != CUR {
        return flags;
    }
    let Some((_, info)) = name.rsplit_once([':', ';']) else {
        return flags;
    };
    let Some(letters) = info.strip_prefix("2,") else {
        return flags;
    };
    for letter in letters.chars() {
        match letter {
            'D' => flags.draft = true,
            'F' => flags.flagged = true,
            'P' => flags.forwarded = true,
            'R' => flags.answered = true,
            'S' => flags.seen = true,
            _ => {}
        }
    }
    flags
}

/// A folder name as a piece of a file name.
pub(super) fn escape(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        match u8::try_from(ch) {
            Ok(byte)
                if ch.is_ascii()
                    && (matches!(
                        ch,
                        '%' | '.' | '/' | '\\' | ':' | '?' | '*' | '"' | '<' | '>' | '|'
                    ) || ch.is_control()) =>
            {
                out.push_str(&format!("%{byte:02X}"));
            }
            _ => out.push(ch),
        }
    }
    out
}

/// What [`escape`] made of a name; `None` for text it could not have made.
pub(super) fn unescape(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        if byte == b'%' {
            let digits = text.get(index + 1..index + 3)?;
            out.push(u8::from_str_radix(digits, 16).ok()?);
            index += 3;
        } else {
            out.push(byte);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The folder's directory below a Maildir++ root: `.Parent.Child`.
pub(super) fn folder_dir(path: &[String]) -> String {
    let mut name = String::new();
    for part in path {
        name.push('.');
        name.push_str(&escape(part));
    }
    name
}

/// The folder a directory of a Maildir++ root is: `None` for a name that is
/// no folder's (the root's own `cur`, a stray file).
pub(super) fn folder_of_dir(name: &str) -> Option<Vec<String>> {
    let mut rest = name.strip_prefix('.')?;
    if let Some((stem, number)) = rest.rsplit_once(TWIN_MARK)
        && !number.is_empty()
        && number.bytes().all(|byte| byte.is_ascii_digit())
    {
        rest = stem;
    }
    let parts: Option<Vec<String>> = rest.split('.').map(unescape).collect();
    parts.filter(|parts| parts.iter().all(|part| !part.is_empty()))
}

/// The name of the mbox file of a folder, without `.mbox`: its path joined by
/// dots.
pub(super) fn mbox_stem(path: &[String]) -> String {
    let joined: Vec<String> = path.iter().map(|part| escape(part)).collect();
    joined.join(".")
}

/// Sets `names` apart for a file system that ignores case and how accents are
/// composed, as APFS does: of those that differ only by these, the first in
/// byte order stays and the others are numbered from 2 in that order, so the
/// same folders get the same names.
pub(super) fn keep_apart(names: &mut [String]) {
    let mut sorted: Vec<&mut String> = names.iter_mut().collect();
    sorted.sort();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for name in sorted {
        let count = seen.entry(folded(name)).or_insert(0);
        *count += 1;
        if *count > 1 {
            name.push_str(&format!("{TWIN_MARK}{count}"));
        }
    }
}

/// What a file system that ignores case and composition compares of `name`.
fn folded(name: &str) -> String {
    let decomposed: String = name.nfd().collect();
    // Lower, upper, lower: `ẞ`, `ß` and `SS` are one name too.
    let cased = decomposed.to_lowercase().to_uppercase().to_lowercase();
    cased.nfd().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_a_file_system_takes_for_one_are_kept_apart() {
        for (first, second) in [
            ("cafe\u{301}", "caf\u{e9}"),
            ("CAFE\u{301}", "caf\u{e9}"),
            ("\u{1112}\u{1161}\u{11ab}", "\u{d55c}"),
            ("\u{df}", "\u{1e9e}"),
            ("SS", "\u{df}"),
        ] {
            let mut names = [second.to_owned(), first.to_owned()];
            keep_apart(&mut names);
            assert_eq!(names, [format!("{second}{TWIN_MARK}2"), first.to_owned()]);
        }
        let mut names = ["cafe".to_owned(), "caf\u{e9}".to_owned()];
        keep_apart(&mut names);
        assert_eq!(names, ["cafe", "caf\u{e9}"], "an accent sets names apart");
    }

    fn flags(letters: &str) -> MessageFlags {
        flags_of(&format!("1.M1:2,{letters}"), CUR)
    }

    #[test]
    fn letters_map_to_flags_and_back_in_ascii_order() {
        let all = MessageFlags {
            seen: true,
            flagged: true,
            answered: true,
            draft: true,
            forwarded: true,
        };
        assert_eq!(flags("DFPRS"), all);
        assert_eq!(letters(all), "DFPRS");
        // Order in the name is not the reader's concern; trashed is dropped.
        assert!(flags("SRTF").seen);
        assert_eq!(
            flags("TX"),
            MessageFlags::default(),
            "trashed and unknown letters set nothing"
        );
        assert_eq!(flags_of("1.M1", CUR), MessageFlags::default());
        assert_eq!(flags_of("1.M1:2,S", NEW), MessageFlags::default());
        assert_eq!(flags_of("1.M1:1,S", CUR), MessageFlags::default());
    }

    #[test]
    fn a_message_without_flags_goes_to_new_and_others_to_cur() {
        assert_eq!(
            file_name(100, "M7", MessageFlags::default()),
            (NEW, "100.M7.fluxmail".to_owned())
        );
        let seen = MessageFlags {
            seen: true,
            ..MessageFlags::default()
        };
        assert_eq!(
            file_name_with(':', 100, "M7", seen),
            (CUR, "100.M7.fluxmail:2,S".to_owned())
        );
    }

    /// The characters Windows refuses in a file name.
    const RESERVED: [char; 9] = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

    #[test]
    fn names_that_windows_accepts_keep_the_flags_and_the_folder() {
        let seen = MessageFlags {
            seen: true,
            ..MessageFlags::default()
        };
        let (directory, name) = file_name_with(';', 100, "M7", seen);
        assert!(!name.contains(RESERVED), "{name}");
        assert_eq!(flags_of(&name, directory), seen);

        let path = [r#"What? <a|b> "*""#.to_owned()];
        let dir = folder_dir(&path);
        assert!(!dir.contains(RESERVED), "{dir}");
        assert_eq!(folder_of_dir(&dir), Some(path.to_vec()));
        assert_eq!(mbox_stem(&["What?".to_owned()]), "What%3F");
    }

    #[test]
    fn folder_names_survive_the_directory_name() {
        let path = ["Work".to_owned(), "v1.2 / 100%".to_owned()];
        let dir = folder_dir(&path);
        assert_eq!(dir, ".Work.v1%2E2 %2F 100%25");
        assert_eq!(folder_of_dir(&dir), Some(path.to_vec()));
        assert_eq!(folder_of_dir("cur"), None);
        assert_eq!(folder_of_dir(".A..B"), None);
        assert_eq!(folder_of_dir(".A%zz"), None);
        assert_eq!(mbox_stem(&path), "Work.v1%2E2 %2F 100%25");
    }
}
