use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

use fluxmail_proto::{
    AccountId, Contact, ContactId, ContactPage, ContactPageRequest, ContactScope, ContactSort,
    ContactSummary, ContactTeam, EmailAddress,
};
use pinyin::ToPinyin;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

use super::{Engine, Error, GroupBook, MemberIndex, frecency, new_source, visible_group};

impl Engine {
    pub(in crate::engine) fn contact_teams(&self) -> Result<Vec<ContactTeam>, Error> {
        let candidates = self.shared.lock()?.contact_candidates(false)?;
        let mut teams = BTreeMap::new();
        for candidate in candidates {
            let person = candidate.summary;
            let Some(book) = person.book else {
                continue;
            };
            if person.collected {
                continue;
            }
            let key = (
                book.clone(),
                person.organization.clone(),
                person.department.clone(),
            );
            let team = teams.entry(key).or_insert_with(|| ContactTeam {
                book,
                source: person.source,
                organization: person.organization,
                department: person.department,
                count: 0,
                example: String::new(),
            });
            team.count = team.count.saturating_add(1);
            if team.example.is_empty() || !person.name.is_empty() && person.name < team.example {
                team.example = person.name;
            }
        }
        Ok(teams.into_values().collect())
    }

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
                    let book = GroupBook::of(&*storage, &group)?;
                    Members::Ids(
                        group
                            .members
                            .iter()
                            .flatten()
                            .filter_map(|key| index.resolve(&book, key, true))
                            .collect(),
                    )
                }
                Err(Error::ContactNotFound(_)) => Members::Ids(HashSet::new()),
                Err(error) => return Err(error),
            },
            ContactScope::Ids(ids) => Members::Ids(ids.into_iter().collect()),
            scope => Members::scope(scope),
        };
        drop(storage);
        let mut selected = match selected {
            Members::Scope(ContactScope::Duplicates) => {
                Members::Duplicates(duplicate_addresses(&candidates, None))
            }
            Members::Scope(ContactScope::SharedAddress { contact, address }) => {
                Members::Duplicates(duplicate_addresses(&candidates, Some((contact, &address))))
            }
            selected => selected,
        };
        if matches!(&selected, Members::Ids(ids) if ids.is_empty()) {
            return Ok(ContactPage {
                items: Vec::new(),
                total: 0,
                initials: Vec::new(),
                duplicate_addresses: Vec::new(),
            });
        }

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
                duplicate_addresses: Vec::new(),
            });
        }
        ranked.sort_unstable_by(|a, b| a.compare(b, sort));
        let limit = match limit {
            0 => Self::MAX_PAGE_SIZE,
            n => n.min(Self::MAX_PAGE_SIZE),
        };
        let mut initials = Vec::new();
        let mut duplicate_addresses = Vec::new();
        let items = ranked
            .into_iter()
            .skip(offset)
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .map(|row| {
                if sort == ContactSort::Name {
                    initials.push(initial(&row.sort_name));
                }
                if let Members::Duplicates(matches) = &mut selected {
                    duplicate_addresses.push(matches.remove(&row.contact.id).unwrap_or_default());
                }
                row.contact
            })
            .collect();
        Ok(ContactPage {
            items,
            total,
            initials,
            duplicate_addresses,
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
    Duplicates(HashMap<ContactId, Vec<String>>),
}

/// The same saved contacts as the team pager, before sorting and paging.
pub(super) fn team_filter(scope: ContactScope) -> impl Fn(&ContactSummary) -> bool {
    let members = Members::scope(scope);
    move |person| members.contains(person)
}

impl Members {
    fn scope(mut scope: ContactScope) -> Self {
        if let ContactScope::Team { title, .. } = &mut scope {
            *title = fold(title.trim()).into_owned();
        }
        Self::Scope(scope)
    }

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
                ContactScope::Team {
                    book,
                    organization,
                    department,
                    title,
                } => {
                    !contact.collected
                        && contact.book.as_ref() == Some(book)
                        && organization
                            .as_ref()
                            .is_none_or(|org| org == &contact.organization)
                        && department
                            .as_ref()
                            .is_none_or(|unit| unit == &contact.department)
                        && (title.is_empty() || {
                            let held = fold(&contact.title);
                            title.split_whitespace().all(|term| held.contains(term))
                        })
                }
                ContactScope::Frequent => contact.uses > 0,
                ContactScope::Group(_)
                | ContactScope::Ids(_)
                | ContactScope::Duplicates
                | ContactScope::SharedAddress { .. } => false,
            },
            Self::Ids(ids) => ids.contains(&contact.id),
            Self::Duplicates(matches) => matches.contains_key(&contact.id),
        }
    }
}

/// Match whole addresses in a single physical book before ranking,
/// filtering or pagination. An account may have two books of the same
/// name. Until an upload establishes a collection, don't guess its book.
fn duplicate_addresses(
    candidates: &[crate::ContactCandidate],
    focus: Option<(ContactId, &str)>,
) -> HashMap<ContactId, Vec<String>> {
    let mut groups: HashMap<_, Vec<(ContactId, &str)>> = HashMap::new();
    for candidate in candidates {
        let contact = &candidate.summary;
        if contact.collected {
            continue;
        }
        let Some(book) = contact.book.as_deref() else {
            continue;
        };
        for email in &contact.emails {
            let address = email.address.trim();
            if focus.is_some_and(|(_, wanted)| !address.eq_ignore_ascii_case(wanted.trim()))
                || EmailAddress::parse(address).is_err()
            {
                continue;
            }
            let rows = groups
                .entry((book, address.to_ascii_lowercase()))
                .or_default();
            // A legacy card may list one address more than once.
            if rows.last().is_none_or(|(id, _)| *id != contact.id) {
                rows.push((contact.id, address));
            }
        }
    }
    let mut matches: HashMap<ContactId, Vec<String>> = HashMap::new();
    for rows in groups.into_values() {
        if rows.len() < 2
            || focus.is_some_and(|(origin, _)| !rows.iter().any(|(id, _)| *id == origin))
        {
            continue;
        }
        for (id, address) in rows {
            matches.entry(id).or_default().push(address.to_owned());
        }
    }
    for addresses in matches.values_mut() {
        addresses.sort_unstable();
    }
    matches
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
