//! The app's languages: the translations compiled in from `locales/`, the
//! language the person picked, and the one way UI code reads a text.
//!
//! Every user-facing string is a key in `locales/*.json`. Read it through
//! [`tr`] where it shows (a closure, so it follows a change of language) or
//! `nsh_core::t!` where a value is built once (a dialog's title).

use std::collections::HashMap;

use nsh_core::{i18n::Translations, platform::Locale};

use crate::store::Language;

/// The `locales/` files, by language tag. `zh` is Simplified Chinese: the
/// fallback of every `zh-*` tag the systems report (`zh-Hans-CN` on Apple
/// platforms, `zh-CN` on Windows and Linux).
const LOCALES: &[(&str, &str)] = &[
    ("en", include_str!("../locales/en.json")),
    ("zh", include_str!("../locales/zh.json")),
];

/// The text of `key` in the language shown, read again when the language
/// changes: pass it where an element takes text (`text(tr("app.name"))`).
pub(crate) fn tr(key: &'static str) -> impl Fn() -> String + Copy + 'static {
    move || nsh_core::t!(key)
}

/// The translations compiled into the app: what `nsh run`'s generated root
/// reads from `locales/`, for the roots this crate makes itself
/// ([`crate::root`]: `cargo run`, the Rust tests). A file that does not
/// parse is logged and left out.
pub(crate) fn translations() -> Translations {
    let map: HashMap<String, HashMap<String, String>> = LOCALES
        .iter()
        .filter_map(|(tag, json)| match serde_json::from_str(json) {
            Ok(texts) => Some(((*tag).to_owned(), texts)),
            Err(error) => {
                log::warn!("locales/{tag}.json: {error}");
                None
            }
        })
        .collect();
    Translations::from_map(map)
}

/// The locale the app shows for `language`; `None` follows the system's.
pub(crate) fn locale_of(language: Language) -> Option<Locale> {
    match language {
        Language::System => None,
        Language::English => Locale::parse("en"),
        Language::SimplifiedChinese => Locale::parse("zh-Hans"),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    use super::*;

    fn rust_files(folder: &Path, files: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, files);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }

    /// The string literals in the first argument of every call of `name`,
    /// those in the branches of an `if` or a `match` as well.
    fn keys_read(source: &str, name: &str) -> Vec<String> {
        let mut keys = Vec::new();
        let mut rest = source;
        while let Some((before, after)) = rest.split_once(&format!("{name}(")) {
            rest = after;
            // The end of another name, such as `format!`.
            if before.ends_with(|last: char| last.is_alphanumeric() || last == '_') {
                continue;
            }
            let mut depth = 0_u32;
            let mut argument = after.chars();
            while let Some(next) = argument.next() {
                match next {
                    '"' => keys.push(argument.by_ref().take_while(|c| *c != '"').collect()),
                    '(' | '[' | '{' => depth += 1,
                    ',' | ')' | ']' | '}' if depth == 0 => break,
                    ')' | ']' | '}' => depth -= 1,
                    _ => {}
                }
            }
        }
        keys
    }

    /// A key in no file shows as itself (`en.mail.example`).
    #[test]
    fn every_key_the_code_reads_has_a_text() {
        let texts: HashMap<String, String> = serde_json::from_str(LOCALES[0].1).unwrap();
        let mut files = Vec::new();
        rust_files(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        let mut read = 0;
        let mut missing = Vec::new();
        for file in files {
            let source = fs::read_to_string(&file).unwrap();
            for key in ["tr", "t!"]
                .into_iter()
                .flat_map(|name| keys_read(&source, name))
            {
                read += 1;
                if !texts.contains_key(&key) {
                    missing.push(format!("{}: {key}", file.display()));
                }
            }
        }
        assert!(read > 0, "no call was found");
        assert!(missing.is_empty(), "{missing:#?}");
    }

    /// A key missing in one language shows its English text, which the
    /// fallback hides at run time: every file has exactly the same keys.
    #[test]
    fn every_locale_parses_and_has_the_same_keys() {
        assert_eq!(translations().locales(), ["en", "zh"]);
        let keys = |json: &str| {
            let texts: HashMap<String, String> = serde_json::from_str(json).unwrap();
            let mut keys: Vec<String> = texts.into_keys().collect();
            keys.sort();
            keys
        };
        let english = keys(LOCALES[0].1);
        for (tag, json) in LOCALES {
            assert_eq!(keys(json), english, "locales/{tag}.json");
        }
    }

    #[test]
    fn every_language_picks_a_locale_with_translations() {
        let translations = translations();
        for language in [Language::English, Language::SimplifiedChinese] {
            let locale = locale_of(language).unwrap();
            assert!(translations.pick([locale]).is_some(), "{language:?}");
        }
        assert_eq!(locale_of(Language::System), None);
    }
}
