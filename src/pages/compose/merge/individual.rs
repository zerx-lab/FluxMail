//! Table cells are literal filenames, never paths. Bind one immutable snapshot
//! to one recipient, including when a later attempt queues only some rows.

use std::{
    collections::{BTreeSet, HashMap},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    rc::Rc,
};

use fluxmail_proto::{Bytes, MergeFile, Template};
use nsh_core::{element::blocking, platform::Os, prelude::*};

use super::{Merge, PickedFile, Plan, RecipientPolicy, Run, Step};
use crate::recipient::mailbox_key;

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(super) struct Review {
    pub targets: Vec<(usize, String)>,
    pub missing: Vec<usize>,
    pub ambiguous: Vec<usize>,
    pub unreadable: Vec<usize>,
    desktop: HashMap<String, PathBuf>,
}

impl Review {
    pub fn skipped(&self) -> bool {
        !self.missing.is_empty() || !self.ambiguous.is_empty() || !self.unreadable.is_empty()
    }
}

fn snapshot(path: &Path, remaining: usize) -> Option<Vec<u8>> {
    // Reject links and non-regular entries before opening anything. Limit the
    // read itself too, even when the file grows after the metadata check.
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let input = File::open(path).ok()?;
    let meta = input.metadata().ok()?;
    let size = usize::try_from(meta.len()).ok()?;
    if !meta.is_file() || size == 0 || size > remaining.min(MergeFile::MAX_BYTES) {
        return None;
    }
    let mut data = Vec::with_capacity(size);
    input
        .take(meta.len().checked_add(1)?)
        .read_to_end(&mut data)
        .ok()?;
    (data.len() == size).then_some(data)
}

fn attach<'a>(
    mut plan: Plan,
    picked: impl IntoIterator<Item = &'a Path>,
    existing: BTreeSet<String>,
    mobile: bool,
) -> Result<Plan, ()> {
    let mut choices: HashMap<String, Vec<&Path>> = HashMap::new();
    for file in picked {
        if let Some(name) = file.file_name().and_then(|part| part.to_str()) {
            choices.entry(name.to_lowercase()).or_default().push(file);
        }
    }
    let mut names = HashMap::new();
    let mut recipients = HashMap::new();
    let review = &mut plan.files;
    if review.targets.len() != plan.rows.len() {
        return Err(());
    }
    for ((_, name), row) in review.targets.iter().zip(&plan.rows) {
        *names.entry(name.to_lowercase()).or_insert(0_usize) += 1;
        if let Some(key) = mailbox_key(&row.to.address) {
            *recipients.entry(key).or_insert(0_usize) += 1;
        }
    }
    let mut remaining = MergeFile::MAX_BATCH_BYTES;
    for ((line, name), mut row) in std::mem::take(&mut review.targets)
        .into_iter()
        .zip(std::mem::take(&mut plan.rows))
    {
        let key = name.to_lowercase();
        if !MergeFile::valid_name(&name) {
            review.missing.push(line);
            continue;
        }
        if names.get(&key) != Some(&1)
            || existing.contains(&key)
            || mailbox_key(&row.to.address).and_then(|key| recipients.get(&key)) != Some(&1)
            || choices.get(&key).is_some_and(|matches| matches.len() > 1)
        {
            review.ambiguous.push(line);
            continue;
        }
        let Some(file) = choices
            .get(&key)
            .and_then(|files| files.first())
            .filter(|file| file.file_name().and_then(|part| part.to_str()) == Some(name.as_str()))
        else {
            review.missing.push(line);
            continue;
        };
        let Some(data) = snapshot(file, remaining) else {
            review.unreadable.push(line);
            continue;
        };
        remaining -= data.len();
        if !mobile {
            review.desktop.insert(name.clone(), file.to_path_buf());
        }
        row.personal_file = Some(MergeFile {
            address: row.to.address.clone(),
            name,
            data: Bytes(data),
        });
        plan.rows.push(row);
    }
    // These duplicates were held back in full, never merely warned about.
    plan.repeated.clear();
    Ok(plan)
}

impl Merge {
    pub(super) fn choose_individual(self, plan: Plan) {
        let Some(template) = self.template.get_untracked() else {
            return;
        };
        let shared = template
            .draft
            .attachments
            .iter()
            .map(|file| file.name.to_lowercase())
            .collect();
        let mapping = self.mapping.get_untracked();
        let table = self.table.get_untracked();
        let mobile = matches!(os(), Os::Ios | Os::Android);
        self.busy.set(true);
        self.issue.set(None);
        self.spawn(async move {
            let files = file_dialog()
                .title(nsh_core::t!("compose.merge.individual.choose"))
                .open_files()
                .await;
            let files = match files {
                Ok(files) if !files.is_empty() => PickedFile::all(files),
                other => {
                    self.busy.set(false);
                    if other.is_err() {
                        self.issue
                            .set(Some(nsh_core::t!("compose.merge.individual.failed").into()));
                    }
                    return;
                }
            };
            let result =
                blocking(move || attach(plan, files.iter().map(PickedFile::path), shared, mobile))
                    .await;
            self.busy.set(false);
            if self.step.get_untracked() != Step::Columns
                || self.mapping.get_untracked() != mapping
                || self.table.get_untracked() != table
                || self.stored_template().as_ref() != Some(&template)
            {
                self.issue
                    .set(Some(nsh_core::t!("office.review.merge_changed").into()));
                return;
            }
            match result {
                Ok(Ok(plan)) if !plan.rows.is_empty() => self.preview_plan(plan),
                Ok(Ok(plan)) => self.issue.set(Some(
                    nsh_core::t!(
                        "compose.merge.individual.none",
                        missing = plan.files.missing.len(),
                        ambiguous = plan.files.ambiguous.len(),
                        unreadable = plan.files.unreadable.len()
                    )
                    .into(),
                )),
                _ => self
                    .issue
                    .set(Some(nsh_core::t!("compose.merge.individual.failed").into())),
            }
        });
    }

    // The last confirmation may have been open for some time. Recheck
    // desktop files by content; a mobile picker hands over disposable copies.
    // Even after this check only the bytes that passed inspection may leave.
    pub(super) fn hand_over(self, run: Run, checked: Option<Template>, policy: RecipientPolicy) {
        let plan = self.plan.get_untracked();
        if plan.files.desktop.is_empty() {
            self.queue_checked(run, checked, policy);
            return;
        }
        let rows = self.attempt_rows(&run);
        let sources: Option<Vec<_>> = rows
            .iter()
            .map(|at| {
                let bound = run.file(*at)?;
                let path = plan.files.desktop.get(&bound.name)?;
                Some((path.clone(), bound.clone()))
            })
            .collect();
        let Some(sources) = sources else {
            self.issue
                .set(Some(nsh_core::t!("office.review.merge_changed").into()));
            return;
        };
        self.busy.set(true);
        self.spawn(async move {
            let changed = blocking(move || {
                sources.into_iter().find_map(|(path, file)| {
                    (snapshot(&path, file.data.0.len()).as_deref() != Some(file.data.0.as_slice()))
                        .then_some(file.name)
                })
            })
            .await;
            self.busy.set(false);
            let current = if self.has_results() {
                self.run.get_untracked().unwrap_or(run)
            } else {
                run
            };
            match changed {
                Ok(Some(name)) => self.issue.set(Some(
                    nsh_core::t!("compose.merge.individual.changed", name = name).into(),
                )),
                Ok(None)
                    if self.attempt_rows(&current) == rows
                        && self.stored_template() == checked
                        && Rc::ptr_eq(&plan, &self.plan.get_untracked()) =>
                {
                    self.queue_checked(current, checked, policy)
                }
                _ => self
                    .issue
                    .set(Some(nsh_core::t!("office.review.merge_changed").into())),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::super::plan::Mapping;
    use super::*;
    use crate::csv;

    #[test]
    fn paths_and_ambiguous_rows_are_not_read_or_assigned_by_position() {
        let dir = tempfile::tempdir().unwrap();
        let pick = |name: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, name).unwrap();
            path
        };
        let table = csv::parse(concat!(
            "Email,Attachment filename\na@example.org,b.txt\nb@example.org,../a.txt\n",
            "c@example.org,a.txt\nd@example.org,C.txt\ne@example.org,c.txt\n",
            "f@example.org,shared.txt\ng@example.org,bad.txt\nG@example.org,other.txt",
        ))
        .unwrap();
        let mapping = Mapping::guess(&table, BTreeSet::new());
        let plan = Plan::new(&table, &mapping);
        let picked = [
            pick("a.txt"),
            pick("b.txt"),
            pick("shared.txt"),
            pick("c.txt"),
        ];
        let plan = attach(
            plan,
            picked.iter().map(PathBuf::as_path),
            BTreeSet::from(["shared.txt".to_string()]),
            false,
        )
        .unwrap();
        assert_eq!(plan.files.missing, [3]);
        assert_eq!(plan.files.ambiguous, [5, 6, 7, 8, 9]);
        assert_eq!(plan.rows.len(), 2);
        for (row, name) in plan.rows.iter().zip(["b.txt", "a.txt"]) {
            let file = row.personal_file.as_ref().unwrap();
            assert_eq!(file.data.0, name.as_bytes());
            assert_eq!(file.address, row.to.address);
        }
        let path = dir.path().join("b.txt");
        std::fs::write(&path, b"x.txt").unwrap();
        assert_ne!(snapshot(&path, 5).unwrap(), b"b.txt");
    }
}
