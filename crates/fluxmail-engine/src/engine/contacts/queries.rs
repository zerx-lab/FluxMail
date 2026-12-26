use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::HashSet;

use fluxmail_proto::{
    AccountId, Contact, ContactId, ContactPage, ContactPageRequest, ContactScope, ContactSort,
    ContactSummary,
};
use pinyin::ToPinyin;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

use super::{Engine, Error, MemberIndex, frecency, new_source, visible_group};

impl Engine {
    pub(in crate::engine) fn contact_page(
        &self,
        request: ContactPageRequest,
    ) -> Result<ContactPage, Error> {
        let ContactPageRequest {
            search,
            scope,
            sort,
            offset,
            limit,
        } = request;
        let terms: Vec<_> = search
            .split_whitespace()
            .map(fold)
            .filter(|term| !term.is_empty())
            .collect();
        let storage = self.shared.lock()?;
        let candidates = storage.contact_candidates(!terms.is_empty())?;
        let selected = match scope {
            ContactScope::Group(id) => match visible_group(&*storage, id) {
                Ok(group) => {
                    let index = MemberIndex::new(&candidates);
                    Members::Ids(
                        group
                            .members
                            .iter()
                            .flatten()
                            .filter_map(|key| index.resolve(&group.contact.source, key))
                            .collect(),
                    )
                }
                Err(Error::ContactNotFound(_)) => Members::Ids(HashSet::new()),
                Err(error) => return Err(error),
            },
            ContactScope::Ids(ids) => Members::Ids(ids.into_iter().collect()),
            scope => Members::Scope(scope),
        };
        if matches!(&selected, Members::Ids(ids) if ids.is_empty()) {
            return Ok(ContactPage {
                items: Vec::new(),
                total: 0,
                initials: Vec::new(),
            });
        }
        drop(storage);

        let now = (sort == ContactSort::Relevance).then(|| self.shared.clock.now());
        let mut ranked: Vec<_> = candidates
            .into_iter()
            .filter(|candidate| selected.contains(&candidate.summary))
            .filter_map(|candidate| {
                let contact = candidate.summary;
                let name = fold(display_name(&contact));
                let pinyin = name_pinyin(&name);
                let relevance = score(
                    &terms,
                    &contact,
                    &name,
                    pinyin.as_deref(),
                    &candidate.search,
                )?;
                let sort_name = pinyin.map_or_else(
                    || name.into_owned(),
                    |words| words.split_whitespace().collect::<String>(),
                );
                let usage = now.map_or(0, |now| frecency(contact.uses, contact.last_used, now));
                Some(RankedContact {
                    contact,
                    sort_name,
                    relevance,
                    usage,
                })
            })
            .collect();
        let total = u32::try_from(ranked.len()).unwrap_or(u32::MAX);
        let offset = usize::try_from(offset).unwrap_or(usize::MAX);
        if offset >= ranked.len() {
            return Ok(ContactPage {
                items: Vec::new(),
                total,
                initials: Vec::new(),
            });
        }
        ranked.sort_unstable_by(|a, b| a.compare(b, sort));
        let limit = match limit {
            0 => Self::MAX_PAGE_SIZE,
            n => n.min(Self::MAX_PAGE_SIZE),
        };
        let mut initials = Vec::new();
        let items = ranked
            .into_iter()
            .skip(offset)
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .map(|row| {
                if sort == ContactSort::Name {
                    initials.push(initial(&row.sort_name));
                }
                row.contact
            })
            .collect();
        Ok(ContactPage {
            items,
            total,
            initials,
        })
    }

    pub(in crate::engine) fn contacts_by_email(
        &self,
        address: &str,
    ) -> Result<Vec<Contact>, Error> {
        let address = address.trim();
        if address.is_empty() {
            return Ok(Vec::new());
        }
        let mut contacts = self.shared.lock()?.contacts_by_email(address)?;
        contacts.sort_unstable_by_key(|stored| (stored.contact.collected, stored.contact.id));
        Ok(contacts.into_iter().map(|stored| stored.contact).collect())
    }

    pub(in crate::engine) fn contact_accounts(&self) -> Result<Vec<AccountId>, Error> {
        let storage = self.shared.lock()?;
        let mut eligible = Vec::new();
        for account in storage.accounts()? {
            if account.settings.is_none() {
                continue;
            }
            match new_source(&*storage, Some(account.id), false) {
                Ok(_) => eligible.push(account.id),
                Err(Error::InvalidContact(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(eligible)
    }
}

struct RankedContact {
    contact: ContactSummary,
    sort_name: String,
    relevance: u64,
    usage: u64,
}

impl RankedContact {
    fn compare(&self, other: &Self, sort: ContactSort) -> std::cmp::Ordering {
        let a = &self.contact;
        let b = &other.contact;
        let primary = match sort {
            ContactSort::Name => std::cmp::Ordering::Equal,
            ContactSort::Recent => b.last_used.cmp(&a.last_used),
            ContactSort::Frequency => (b.uses, b.last_used).cmp(&(a.uses, a.last_used)),
            ContactSort::Relevance => (a.collected, Reverse(self.relevance), Reverse(self.usage))
                .cmp(&(b.collected, Reverse(other.relevance), Reverse(other.usage))),
        };
        primary.then_with(|| (&self.sort_name, a.id).cmp(&(&other.sort_name, b.id)))
    }
}

enum Members {
    Scope(ContactScope),
    Ids(HashSet<ContactId>),
}

impl Members {
    fn contains(&self, contact: &ContactSummary) -> bool {
        match self {
            Self::Scope(scope) => match scope {
                ContactScope::Saved => !contact.collected,
                ContactScope::All => true,
                ContactScope::Collected => contact.collected,
                ContactScope::Local => !contact.collected && contact.source.is_none(),
                ContactScope::Account(id) => contact
                    .source
                    .as_ref()
                    .is_some_and(|source| source.account == *id),
                ContactScope::Frequent => contact.uses > 0,
                ContactScope::Group(_) | ContactScope::Ids(_) => false,
            },
            Self::Ids(ids) => ids.contains(&contact.id),
        }
    }
}

/// The letter a name files under, `#` when it starts with none.
fn initial(sort_name: &str) -> char {
    sort_name
        .chars()
        .next()
        .filter(|first| first.is_alphabetic())
        .and_then(|first| first.to_uppercase().next())
        .unwrap_or('#')
}

fn display_name(contact: &ContactSummary) -> &str {
    std::iter::once(contact.name.as_str())
        .chain(contact.emails.first().map(|email| email.address.as_str()))
        .chain(std::iter::once(contact.organization.as_str()))
        .map(str::trim)
        .find(|text| !text.is_empty())
        .unwrap_or_default()
}

fn fold(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        return if text.bytes().any(|byte| byte.is_ascii_uppercase()) {
            Cow::Owned(text.to_ascii_lowercase())
        } else {
            Cow::Borrowed(text)
        };
    }
    Cow::Owned(
        text.nfkd()
            .filter(|&ch| !is_combining_mark(ch))
            .flat_map(char::to_lowercase)
            .collect(),
    )
}

/// Transliterates Han characters individually and keeps the other words of
/// a mixed-script name. The original name also remains searchable.
fn name_pinyin(name: &str) -> Option<String> {
    if !name
        .chars()
        .any(|ch| !ch.is_ascii() && ch.to_pinyin().is_some())
    {
        return None;
    }
    let mut words = String::with_capacity(name.len());
    for ch in name.chars() {
        if let Some(syllable) = (!ch.is_ascii()).then(|| ch.to_pinyin()).flatten() {
            words.push(' ');
            words.push_str(syllable.plain());
            words.push(' ');
        } else {
            words.push(ch);
        }
    }
    Some(words)
}

fn score(
    terms: &[Cow<'_, str>],
    contact: &ContactSummary,
    name: &str,
    pinyin: Option<&str>,
    search: &str,
) -> Option<u64> {
    if terms.is_empty() {
        return Some(0);
    }
    let emails: Vec<_> = contact
        .emails
        .iter()
        .map(|email| fold(&email.address))
        .collect();
    let mut supplemental = None;
    let mut total = 0;
    for term in terms {
        let term = term.as_ref();
        let tier = if name == term || emails.iter().any(|email| email.as_ref() == term) {
            5
        } else if name.starts_with(term) || emails.iter().any(|email| email.starts_with(term)) {
            4
        } else if word_prefix(name, term) || emails.iter().any(|email| word_prefix(email, term)) {
            3
        } else if name.contains(term) || pinyin.is_some_and(|words| matches_pinyin(words, term)) {
            2
        } else if supplemental
            .get_or_insert_with(|| fold(search))
            .contains(term)
        {
            1
        } else {
            return None;
        };
        total += tier;
    }
    Some(total)
}

fn word_prefix(text: &str, term: &str) -> bool {
    text.split(|ch: char| !ch.is_alphanumeric())
        .any(|word| word.starts_with(term))
}

fn matches_pinyin(words: &str, term: &str) -> bool {
    if !term.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return false;
    }
    let syllables = || words.split_whitespace();
    syllables().any(|word| word.starts_with(term))
        || prefix_chars(syllables().flat_map(str::chars), term)
        || prefix_chars(syllables().filter_map(|word| word.chars().next()), term)
}

fn prefix_chars(mut chars: impl Iterator<Item = char>, prefix: &str) -> bool {
    prefix.chars().all(|ch| chars.next() == Some(ch))
}
