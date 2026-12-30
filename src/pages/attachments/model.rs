//! A virtual row index over message groups. Only the affected group's rows
//! change on disclosure or selection; later groups just shift their end offset.
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

use fluxmail_proto::{
    AccountId, Attachment, AttachmentFilter, AttachmentGroup, AttachmentMatch, AttachmentRef,
    MessageId, PartId,
};
use nsh_core::prelude::SharedString;

use crate::ui::attachments::{Line, Place, Row, Rows};

#[cfg(test)]
mod tests;

const FOLDED_FILES: usize = 3;

/// Where the archived file `files[index]` is among those of its message once
/// that is stored: only then its server's own part ids are known.
pub(super) fn counterpart(
    files: &[Attachment],
    index: usize,
    stored: &[Attachment],
) -> Option<usize> {
    let wanted = files.get(index)?;
    let earlier = files.iter().take(index);
    let nth = earlier.filter(|file| file.name == wanted.name).count();
    stored
        .iter()
        .enumerate()
        .filter(|(_, file)| file.name == wanted.name)
        .map(|(index, _)| index)
        .nth(nth)
        .or_else(|| (files.len() == stored.len()).then_some(index))
}

#[derive(Clone)]
pub(super) struct Group {
    pub id: MessageId,
    pub generation: u64,
    pub files: Rc<[Attachment]>,
    matched: HashSet<PartId>,
    retained: HashSet<PartId>,
    subject: SharedString,
    person: SharedString,
    sent: bool,
    date: i64,
    rows: Vec<Row>,
    end: usize,
}

impl Group {
    pub fn new(hit: AttachmentMatch) -> Self {
        let AttachmentMatch {
            group:
                AttachmentGroup {
                    message,
                    attachments,
                },
            generation,
            sent,
            matched,
            retained,
        } = hit;
        let person = if sent {
            message.to.first().or(message.cc.first())
        } else {
            message.from.as_ref()
        };
        let person = person
            .map(|c| {
                c.name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&c.address)
                    .to_owned()
            })
            .unwrap_or_default();
        Self {
            id: message.id,
            generation,
            date: message.date,
            sent,
            person: person.into(),
            subject: message.subject.into(),
            files: attachments.into(),
            matched: matched.into_iter().collect(),
            retained: retained.into_iter().collect(),
            rows: Vec::new(),
            end: 0,
        }
    }

    // Folding is cosmetic. A filter constrains group operations until the
    // user explicitly asks to include the other files.
    pub fn targets(&self, expanded: bool) -> impl Iterator<Item = &Attachment> + Clone {
        self.files
            .iter()
            .filter(move |file| expanded || self.matched.contains(&file.part))
    }

    fn render(&self, choices: &Choices, rows: &mut Vec<Row>) {
        let id = self.id;
        let expanded = choices.expanded.contains_key(&id);
        let collapsed = choices.collapsed.contains(&id);
        let count = if expanded {
            self.files.len()
        } else {
            self.matched.len()
        };
        let nested = count > 1;
        let files = self.targets(expanded);
        let mut row = Row {
            id,
            line: Line::Header,
            date: self.date,
            sent: self.sent,
            subject: if self.subject.trim().is_empty() {
                nsh_core::t!("mail.no_subject").into()
            } else {
                self.subject.clone()
            },
            person: self.person.clone(),
            count,
            filtered: count < self.files.len(),
            selected: false,
            partial: false,
            collapsed,
            bytes: files
                .clone()
                .fold(0_u64, |sum, f| sum.saturating_add(f.size)),
        };
        if nested {
            rows.push(row.clone());
            if collapsed {
                return;
            }
        }
        let limit = if expanded { count } else { FOLDED_FILES };
        for (index, file) in self
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| expanded || self.matched.contains(&file.part))
            .take(limit)
        {
            rows.push(Row {
                line: Line::File {
                    files: Rc::clone(&self.files),
                    index,
                    nested,
                    retained: self.retained.contains(&file.part),
                },
                bytes: file.size,
                ..row.clone()
            });
        }
        if !expanded {
            let hidden = self.files.len().saturating_sub(count.min(limit));
            if hidden > 0 {
                row.line = Line::More {
                    count: hidden,
                    related: self.files.len() > count,
                };
                rows.push(row);
            }
        }
    }

    /// Whether `selection` holds all `row` stands for, or else a part of it.
    fn marks(&self, row: &Row, selection: &Selection) -> (bool, bool) {
        let parts = selection.parts(self.id, self.generation);
        let selected = parts.map_or(0, HashMap::len);
        let holds = |file: &Attachment| parts.is_some_and(|s| s.contains_key(&file.part));
        match &row.line {
            Line::File { files, index, .. } => (files.get(*index).is_some_and(holds), false),
            Line::Header => {
                let all = selected == row.count;
                (all, selected != 0 && !all)
            }
            // It stands for the files that are not shown.
            Line::More { count, .. } => {
                let shown = self.targets(false).take(FOLDED_FILES);
                let in_sight = shown.filter(|file| holds(file)).count();
                (selected - in_sight == *count, false)
            }
        }
    }

    fn check_rows(&mut self, selection: &Selection) {
        let mut rows = std::mem::take(&mut self.rows);
        for row in &mut rows {
            (row.selected, row.partial) = self.marks(row, selection);
        }
        self.rows = rows;
    }

    fn rebuild(&mut self, choices: &Choices) {
        let mut rows = std::mem::take(&mut self.rows);
        rows.clear();
        self.render(choices, &mut rows);
        self.rows = rows;
        self.check_rows(&choices.selection);
    }
}

/// Only these two properties are needed for the selection bar across pages.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Selected {
    bytes: u64,
    retained: bool,
}

type Parts = HashMap<PartId, Selected>;

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Selection {
    parts: HashMap<MessageId, (u64, Parts)>,
    pub count: usize,
    // Keep the exact sum even when removing a file after display saturation.
    bytes: u128,
    retained: usize,
}

impl Selection {
    /// A lookup list for retrying a save. The current search supplies the
    /// file metadata. These temporary entries are never used for display.
    pub(super) fn for_retry(files: Vec<AttachmentRef>) -> Self {
        let mut wanted = Self::default();
        for file in files {
            wanted.insert(file.message, file.generation, file.part, 0, false);
        }
        wanted
    }

    pub(super) fn one_message(&self) -> Option<MessageId> {
        if self.parts.len() != 1 {
            return None;
        }
        self.parts.keys().next().copied()
    }

    pub fn parts(&self, id: MessageId, generation: u64) -> Option<&Parts> {
        let (selected, parts) = self.parts.get(&id)?;
        (*selected == generation).then_some(parts)
    }

    /// Every selected file, those on pages that are not loaded included.
    pub fn places(&self) -> impl Iterator<Item = Place> {
        self.parts.iter().flat_map(|(id, (_, parts))| {
            parts.keys().map(move |part| Place::File(*id, part.clone()))
        })
    }

    fn remove(&mut self, id: MessageId) {
        if let Some((_, parts)) = self.parts.remove(&id) {
            self.count -= parts.len();
            for file in parts.into_values() {
                self.bytes -= u128::from(file.bytes);
                self.retained -= usize::from(file.retained);
            }
        }
    }

    /// Removes one part; `false` if it was not selected from this source.
    pub fn take(&mut self, id: MessageId, generation: u64, part: &PartId) -> bool {
        let Some((selected, parts)) = self.parts.get_mut(&id) else {
            return false;
        };
        if *selected != generation {
            return false;
        }
        let Some(old) = parts.remove(part) else {
            return false;
        };
        self.count -= 1;
        self.bytes -= u128::from(old.bytes);
        self.retained -= usize::from(old.retained);
        if parts.is_empty() {
            self.parts.remove(&id);
        }
        true
    }

    fn insert(&mut self, id: MessageId, generation: u64, part: PartId, bytes: u64, retained: bool) {
        if self.parts.get(&id).is_some_and(|(g, _)| *g != generation) {
            self.remove(id);
        }
        let (_, parts) = self
            .parts
            .entry(id)
            .or_insert_with(|| (generation, Parts::new()));
        if let Some(old) = parts.insert(part, Selected { bytes, retained }) {
            self.bytes -= u128::from(old.bytes);
            self.retained -= usize::from(old.retained);
        } else {
            self.count += 1;
        }
        self.bytes += u128::from(bytes);
        self.retained += usize::from(retained);
    }

    fn select_files<'a>(&mut self, group: &Group, files: impl Iterator<Item = &'a Attachment>) {
        for file in files {
            self.insert(
                group.id,
                group.generation,
                file.part.clone(),
                file.size,
                group.retained.contains(&file.part),
            );
        }
    }

    pub fn insert_hit(&mut self, hit: AttachmentMatch, expanded: bool) {
        let matched = (!expanded && hit.group.attachments.len() != hit.matched.len())
            .then(|| hit.matched.into_iter().collect::<HashSet<_>>());
        let retained: HashSet<_> = hit.retained.into_iter().collect();
        for file in hit.group.attachments {
            if matched
                .as_ref()
                .is_none_or(|parts| parts.contains(&file.part))
            {
                let kept = retained.contains(&file.part);
                self.insert(
                    hit.group.message.id,
                    hit.generation,
                    file.part,
                    file.size,
                    kept,
                );
            }
        }
    }

    fn reconcile(&mut self, group: &Group, expanded: bool) {
        let Some((generation, parts)) = self.parts.get_mut(&group.id) else {
            return;
        };
        if *generation != group.generation {
            self.remove(group.id);
            return;
        }
        let available = (expanded && group.matched.len() != group.files.len())
            .then(|| group.files.iter().map(|f| &f.part).collect::<HashSet<_>>());
        parts.retain(|part, old| {
            if available
                .as_ref()
                .map_or_else(|| group.matched.contains(part), |all| all.contains(part))
            {
                return true;
            }
            self.count -= 1;
            self.bytes -= u128::from(old.bytes);
            self.retained -= usize::from(old.retained);
            false
        });
        if parts.is_empty() {
            self.parts.remove(&group.id);
            return;
        }
        for file in group.targets(expanded) {
            if let Some(old) = parts.get_mut(&file.part) {
                self.bytes = self.bytes - u128::from(old.bytes) + u128::from(file.size);
                old.bytes = file.size;
                self.retained -= usize::from(old.retained);
                old.retained = group.retained.contains(&file.part);
                self.retained += usize::from(old.retained);
            }
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Choices {
    collapsed: HashSet<MessageId>,
    // Number of extra siblings disclosed on top of the filtered total.
    pub expanded: HashMap<MessageId, usize>,
    pub selection: Selection,
    /// The row a range starts from.
    pub anchor: Option<Place>,
    // Sorting preserves choices. Only a complete scan validates off-page counts.
    selection_revision: Option<u64>,
}

impl Choices {
    pub fn expanded(&self, id: MessageId) -> bool {
        self.expanded.contains_key(&id)
    }

    fn reconcile(&mut self, group: &Group) {
        let id = group.id;
        if let Some(extra) = self.expanded.get_mut(&id) {
            *extra = group.files.len() - group.matched.len();
        }
        self.selection.reconcile(group, self.expanded(id));
    }
}

/// A delegation can change twice while a picker remains open, leaving the
/// same account id and address but invalidating the original selection.
pub(super) type Mailboxes = HashMap<AccountId, u64>;
pub(super) type Question = (Mailboxes, AttachmentFilter);

pub(super) fn replaced(previous: &Mailboxes, current: &Mailboxes) -> bool {
    previous
        .iter()
        .any(|(id, epoch)| current.get(id) != Some(epoch))
}

#[derive(Clone, Default)]
pub(super) struct Display {
    /// What the rows answer; none before the first answer.
    pub question: Option<Question>,
    groups: Vec<Group>,
    pub choices: Choices,
    pub total: usize,
    pub next: Option<u32>,
    pub revision: Option<u64>,
    pub incomplete: u32,
}

impl Rows for Display {
    fn len(&self) -> usize {
        self.groups.last().map_or(0, |g| g.end)
    }

    fn get(&self, index: usize) -> Option<&Row> {
        self.at(index).map(|(_, row)| row)
    }

    fn position(&self, place: &Place) -> Option<usize> {
        let group = self.group(place.message())?;
        let row = group.rows.iter().position(|row| row.place() == *place)?;
        Some(group.end - group.rows.len() + row)
    }
}

impl Display {
    fn at(&self, index: usize) -> Option<(&Group, &Row)> {
        let group = self
            .groups
            .get(self.groups.partition_point(|g| g.end <= index))?;
        let row = group.rows.get(index - (group.end - group.rows.len()))?;
        Some((group, row))
    }

    /// Whether the row at `index` would be selected, or else partly, if
    /// `selection` were the list's.
    pub fn marks(&self, index: usize, selection: &Selection) -> Option<(bool, bool)> {
        self.at(index)
            .map(|(group, row)| group.marks(row, selection))
    }

    pub fn selected_bytes(&self) -> u64 {
        u64::try_from(self.choices.selection.bytes).unwrap_or(u64::MAX)
    }

    pub fn all_retained(&self) -> bool {
        let selection = &self.choices.selection;
        selection.count != 0 && selection.retained == selection.count
    }

    pub fn set_retained(&mut self, source: &AttachmentRef, retained: bool) {
        let selection = &mut self.choices.selection;
        if let Some((generation, parts)) = selection.parts.get_mut(&source.message)
            && *generation == source.generation
            && let Some(file) = parts.get_mut(&source.part)
        {
            selection.retained -= usize::from(file.retained);
            file.retained = retained;
            selection.retained += usize::from(retained);
        }
        if let Some(group) = self
            .groups
            .iter_mut()
            .find(|g| g.id == source.message && g.generation == source.generation)
        {
            if retained {
                group.retained.insert(source.part.clone());
            } else {
                group.retained.remove(&source.part);
            }
            for row in &mut group.rows {
                if let Line::File {
                    files,
                    index,
                    retained: kept,
                    ..
                } = &mut row.line
                    && files
                        .get(*index)
                        .is_some_and(|file| file.part == source.part)
                {
                    *kept = retained;
                }
            }
        }
    }

    pub fn group(&self, id: MessageId) -> Option<&Group> {
        self.groups.iter().find(|g| g.id == id)
    }

    pub fn all(&self) -> bool {
        self.total > 0
            && self.revision.is_some()
            && self.choices.selection_revision == self.revision
            && self.choices.selection.count
                == self.total + self.choices.expanded.values().sum::<usize>()
    }

    pub fn append(&mut self, groups: impl IntoIterator<Item = Group>) {
        for mut group in groups {
            self.choices.reconcile(&group);
            group.rebuild(&self.choices);
            group.end = self.len() + group.rows.len();
            self.groups.push(group);
        }
        if self.next.is_some() {
            return;
        }
        self.choices.selection_revision = self.revision;
        if !self.choices.selection.parts.is_empty()
            || !self.choices.expanded.is_empty()
            || !self.choices.collapsed.is_empty()
        {
            let ids: HashSet<_> = self.groups.iter().map(|g| g.id).collect();
            let selection = &mut self.choices.selection;
            selection.parts.retain(|id, (_, parts)| {
                if ids.contains(id) {
                    return true;
                }
                selection.count -= parts.len();
                for file in parts.values() {
                    selection.bytes -= u128::from(file.bytes);
                    selection.retained -= usize::from(file.retained);
                }
                false
            });
            self.choices.expanded.retain(|id, _| ids.contains(id));
            self.choices.collapsed.retain(|id| ids.contains(id));
        }
    }

    /// Prepares for the rows that answer `question`. Another order keeps
    /// what the person chose; another search starts over. Returns whether
    /// the question is a new one.
    pub fn ask(&mut self, question: Question) -> bool {
        if self.question.as_ref() == Some(&question) {
            return false;
        }
        let retain = self.question.as_ref().is_some_and(|(accounts, filter)| {
            !replaced(accounts, &question.0)
                && AttachmentFilter {
                    sort: question.1.sort,
                    ..filter.clone()
                } == question.1
        });
        if !retain {
            self.choices = Choices::default();
        }
        self.question = Some(question);
        true
    }

    pub fn replace(&mut self, groups: Vec<Group>) {
        self.groups.clear();
        self.append(groups);
    }

    /// Puts a message that is stored now in the place of the archived one it
    /// was, with what was chosen of it.
    pub fn adopt(&mut self, old: MessageId, hit: AttachmentMatch) {
        let mut group = Group::new(hit);
        let Some(index) = self.groups.iter().position(|g| g.id == old) else {
            return;
        };
        // Without files it has no rows. The next answer says what it holds,
        // and may have been here already.
        if group.files.is_empty() || self.group(group.id).is_some() {
            return;
        }
        let Some(slot) = self.groups.get_mut(index) else {
            return;
        };
        let same = |part: &PartId| {
            let at = slot.files.iter().position(|file| file.part == *part)?;
            let at = counterpart(&slot.files, at, &group.files)?;
            group.files.get(at).map(|file| file.part.clone())
        };
        let matched: HashSet<PartId> = slot.matched.iter().filter_map(same).collect();
        let choices = &mut self.choices;
        let chosen: HashSet<PartId> = choices
            .selection
            .parts(old, slot.generation)
            .map(|parts| parts.keys().filter_map(same).collect())
            .unwrap_or_default();
        group.matched = matched;
        choices.selection.remove(old);
        let files = Rc::clone(&group.files);
        let files = files.iter().filter(|file| chosen.contains(&file.part));
        choices.selection.select_files(&group, files);
        if choices.collapsed.remove(&old) {
            choices.collapsed.insert(group.id);
        }
        if choices.expanded.remove(&old).is_some() {
            let extra = group.files.len() - group.matched.len();
            choices.expanded.insert(group.id, extra);
        }
        if choices.anchor.as_ref().is_some_and(|a| a.message() == old) {
            choices.anchor = None;
        }
        group.rebuild(choices);
        *slot = group;
        let mut end = 0;
        for group in &mut self.groups {
            end += group.rows.len();
            group.end = end;
        }
    }

    pub fn remove(&mut self, ids: &[MessageId]) {
        for &id in ids {
            self.choices.selection.remove(id);
            self.choices.expanded.remove(&id);
            self.choices.collapsed.remove(&id);
        }
        let mut end = 0;
        self.groups.retain_mut(|g| {
            if ids.contains(&g.id) {
                self.total = self.total.saturating_sub(g.matched.len());
                return false;
            }
            end += g.rows.len();
            g.end = end;
            true
        });
        // The old offset cannot be used against the post-removal ordering.
        if self.groups.is_empty() {
            self.total = 0;
        }
        self.next = None;
        self.revision = None;
    }

    fn change(&mut self, id: MessageId, update: impl FnOnce(&mut Choices, &Group)) {
        let Some(index) = self.groups.iter().position(|g| g.id == id) else {
            return;
        };
        let Some(group) = self.groups.get_mut(index) else {
            return;
        };
        update(&mut self.choices, group);
        let old = group.rows.len();
        group.rebuild(&self.choices);
        let new = group.rows.len();
        if new != old {
            for group in self.groups.iter_mut().skip(index) {
                group.end = group.end - old + new;
            }
        }
    }

    pub fn toggle(&mut self, id: MessageId) {
        self.change(id, |choices, _| {
            if !choices.collapsed.remove(&id) {
                choices.collapsed.insert(id);
            }
        });
    }

    /// Shows all files of a message, and returns the first one that was not
    /// on screen before.
    pub fn expand(&mut self, id: MessageId) -> Option<PartId> {
        let mut shown = HashSet::new();
        self.change(id, |choices, group| {
            shown = group
                .rows
                .iter()
                .filter_map(|row| match row.place() {
                    Place::File(_, part) => Some(part),
                    _ => None,
                })
                .collect();
            choices
                .expanded
                .insert(id, group.files.len() - group.matched.len());
        });
        self.group(id)?
            .rows
            .iter()
            .find_map(|row| match row.place() {
                Place::File(_, part) if !shown.contains(&part) => Some(part),
                _ => None,
            })
    }

    /// The one message every selected file comes from.
    pub fn letter(&self) -> Option<MessageId> {
        let parts = &self.choices.selection.parts;
        parts.keys().next().copied().filter(|_| parts.len() == 1)
    }

    /// Selects the files of the row at `place` alone, and starts a range
    /// there.
    pub fn select_only(&mut self, place: Place) {
        let mut selection = Selection::default();
        if let Some(group) = self.group(place.message()) {
            let part = match &place {
                Place::File(_, part) => Some(part),
                _ => None,
            };
            let files = group
                .targets(self.choices.expanded(group.id))
                .filter(|f| part.is_none_or(|part| *part == f.part));
            selection.select_files(group, files);
        }
        self.choices.anchor = Some(place);
        self.set_selection(selection);
    }

    /// Selects what the rows from the anchor to `to` stand for, in the
    /// list's order. `from` starts the range where the anchor is not on
    /// screen; `additive` keeps what else is selected.
    pub fn extend(&mut self, from: Option<Place>, to: &Place, additive: bool) {
        let Some(end) = self.position(to) else {
            return;
        };
        let (anchor, start) = self
            .choices
            .anchor
            .take()
            .into_iter()
            .chain(from)
            .find_map(|place| {
                let index = self.position(&place)?;
                Some((place, index))
            })
            .unwrap_or_else(|| (to.clone(), end));
        let mut selection = if additive {
            self.choices.selection.clone()
        } else {
            Selection::default()
        };
        let (low, high) = (start.min(end), start.max(end));
        for group in &self.groups {
            let first = group.end - group.rows.len();
            if group.end <= low {
                continue;
            }
            if first > high {
                break;
            }
            let expanded = self.choices.expanded(group.id);
            for (index, row) in (first..).zip(&group.rows) {
                if index < low || index > high {
                    continue;
                }
                match &row.line {
                    Line::File {
                        files, index: file, ..
                    } => selection.select_files(group, files.get(*file).into_iter()),
                    // Over an open letter a range passes its row and takes the
                    // files it reaches. A range that starts or ends on the
                    // letter, or meets it folded, takes all of them.
                    Line::Header if row.collapsed || index == start || index == end => {
                        selection.select_files(group, group.targets(expanded));
                    }
                    Line::Header => {}
                    Line::More { .. } => {
                        selection.select_files(group, group.targets(expanded).skip(FOLDED_FILES));
                    }
                }
            }
        }
        self.choices.anchor = Some(anchor);
        self.set_selection(selection);
    }

    /// The files a band across the rows at `places` selects. Unlike a range,
    /// it takes only what it touches: an open letter's row stands for none of
    /// the files listed under it, a folded one for all of them.
    pub fn banded(&self, places: &HashSet<Place>) -> Selection {
        let mut touched: HashMap<MessageId, Vec<&Place>> = HashMap::new();
        for place in places {
            touched.entry(place.message()).or_default().push(place);
        }
        let mut selection = Selection::default();
        for group in &self.groups {
            let Some(places) = touched.remove(&group.id) else {
                continue;
            };
            let collapsed = self.choices.collapsed.contains(&group.id);
            let files = group
                .targets(self.choices.expanded(group.id))
                .enumerate()
                .filter(|(index, file)| {
                    places.iter().any(|place| match place {
                        Place::File(_, part) => *part == file.part,
                        Place::Group(_) => collapsed,
                        Place::More(_) => *index >= FOLDED_FILES,
                    })
                })
                .map(|(_, file)| file);
            selection.select_files(group, files);
        }
        // Only the selection knows the files of pages that are not loaded.
        for (id, places) in touched {
            let Some((generation, parts)) = self.choices.selection.parts.get(&id) else {
                continue;
            };
            for place in places {
                if let Place::File(_, part) = place
                    && let Some(file) = parts.get(part)
                {
                    selection.insert(id, *generation, part.clone(), file.bytes, file.retained);
                }
            }
        }
        selection
    }

    /// Adds the row's files to the selection, or takes them out.
    pub fn select(&mut self, id: MessageId, part: Option<&PartId>) {
        self.choices.anchor = Some(match part {
            Some(part) => Place::File(id, part.clone()),
            None => Place::Group(id),
        });
        let Some(group) = self.groups.iter_mut().find(|group| group.id == id) else {
            return;
        };
        {
            let files = group
                .targets(self.choices.expanded(id))
                .filter(|f| part.is_none_or(|part| *part == f.part));
            let selection = &mut self.choices.selection;
            let selected = selection.parts(id, group.generation);
            if selected.is_some_and(|parts| files.clone().all(|f| parts.contains_key(&f.part))) {
                if let Some((_, parts)) = selection.parts.get_mut(&id) {
                    for file in files {
                        if let Some(old) = parts.remove(&file.part) {
                            selection.count -= 1;
                            selection.bytes -= u128::from(old.bytes);
                            selection.retained -= usize::from(old.retained);
                        }
                    }
                    if parts.is_empty() {
                        selection.parts.remove(&id);
                    }
                }
            } else {
                selection.select_files(group, files);
            }
        }
        group.check_rows(&self.choices.selection);
    }

    pub fn set_selection(&mut self, selection: Selection) {
        self.choices.selection_revision = self.revision;
        let old = std::mem::replace(&mut self.choices.selection, selection);
        for group in &mut self.groups {
            if old.parts.get(&group.id) != self.choices.selection.parts.get(&group.id) {
                group.check_rows(&self.choices.selection);
            }
        }
    }

    /// Drops the parts a complete pass over `revision` did not find from the
    /// selection.
    pub fn forget(&mut self, revision: u64, gone: &Selection) {
        let mut selection = self.choices.selection.clone();
        for (id, (generation, parts)) in &gone.parts {
            for part in parts.keys() {
                selection.take(*id, *generation, part);
            }
        }
        let counted = self.choices.selection_revision;
        self.set_selection(selection);
        if self.revision != Some(revision) {
            self.choices.selection_revision = counted;
        }
    }

    pub fn select_all_loaded(&mut self) {
        if self.revision.is_none() {
            return;
        }
        if self.all() {
            self.set_selection(Selection::default());
            return;
        }
        let mut selection = Selection::default();
        for group in &self.groups {
            selection.select_files(group, group.targets(self.choices.expanded(group.id)));
        }
        self.set_selection(selection);
    }
}
