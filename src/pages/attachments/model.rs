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

    fn check_rows(&mut self, selection: &Selection) {
        let parts = selection.parts(self.id, self.generation);
        let selected = parts.map_or(0, HashMap::len);
        let mut in_sight = 0;
        for row in &mut self.rows {
            match &row.line {
                Line::File { files, index, .. } => {
                    row.selected = files
                        .get(*index)
                        .is_some_and(|file| parts.is_some_and(|s| s.contains_key(&file.part)));
                    in_sight += usize::from(row.selected);
                }
                Line::Header => {
                    row.selected = selected == row.count;
                    row.partial = selected != 0 && !row.selected;
                }
                // It comes last and stands for the files that are not shown.
                Line::More { count, .. } => row.selected = selected - in_sight == *count,
            }
        }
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

#[derive(Clone, Default)]
pub(super) struct Selection {
    parts: HashMap<MessageId, (u64, Parts)>,
    pub count: usize,
    // Keep the exact sum even when removing a file after display saturation.
    bytes: u128,
    retained: usize,
}

impl Selection {
    pub fn parts(&self, id: MessageId, generation: u64) -> Option<&Parts> {
        let (selected, parts) = self.parts.get(&id)?;
        (*selected == generation).then_some(parts)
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

/// What a result list answers: the accounts there are, and the search.
pub(super) type Question = (Vec<AccountId>, AttachmentFilter);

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
        let group = self
            .groups
            .get(self.groups.partition_point(|g| g.end <= index))?;
        group.rows.get(index - (group.end - group.rows.len()))
    }

    fn position(&self, place: &Place) -> Option<usize> {
        let group = self.group(place.message())?;
        let row = group.rows.iter().position(|row| row.place() == *place)?;
        Some(group.end - group.rows.len() + row)
    }
}

impl Display {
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
        let reordered = self.question.as_ref().is_some_and(|(accounts, filter)| {
            *accounts == question.0
                && AttachmentFilter {
                    sort: question.1.sort,
                    ..filter.clone()
                } == question.1
        });
        if !reordered {
            self.choices = Choices::default();
        }
        self.question = Some(question);
        true
    }

    pub fn replace(&mut self, groups: Vec<Group>) {
        self.groups.clear();
        self.append(groups);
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
