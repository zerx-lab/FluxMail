//! Table cells are literal filenames, never paths. Bind one immutable snapshot
//! to one recipient, including when a later attempt queues only some rows.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use fluxmail_proto::{Bytes, MergeFile, NewAttachment, Template};
use nsh_core::{element::blocking, platform::Os, prelude::*};
use sha2::{Digest, Sha256};

use super::{Merge, PickedFile, Plan, RecipientPolicy, Run, Step};
use crate::recipient::mailbox_key;

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(super) struct Review {
    pub targets: Vec<(usize, String)>,
    pub missing: Vec<usize>,
    pub ambiguous: Vec<usize>,
    pub unreadable: Vec<usize>,
    claims: HashMap<String, Claim>,
    desktop: HashMap<String, PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Claim {
    first: usize,
    repeated: bool,
}

/// Names and fingerprints are local to this one merge. A correction to
/// the table never makes a previously personal attachment public.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(super) struct PrivateCopies {
    by_name: HashMap<String, usize>,
    by_size: HashMap<usize, HashMap<[u8; 32], usize>>,
    // The picker must explicitly return an unreadable selection again.
    // Never reopen a remembered path, including after switching templates.
    unchecked: HashMap<PathBuf, Unchecked>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Unchecked {
    line: usize,
    // On a phone we only know the name of each temporary copy. One
    // successful retry cannot account for a group of same-named files.
    copies: usize,
}

impl PrivateCopies {
    pub fn remember_names(&mut self, review: &Review) {
        for (name, claim) in &review.claims {
            self.by_name.insert(name.clone(), claim.first);
        }
    }

    fn remember(&mut self, line: usize, data: &[u8]) {
        self.by_size
            .entry(data.len())
            .or_default()
            .entry(Sha256::digest(data).into())
            .or_insert(line);
    }

    pub fn shared_conflict(&self, shared: &[NewAttachment]) -> Option<usize> {
        shared.iter().find_map(|file| {
            if let Some(line) = self.by_name.get(&file.name.trim().to_lowercase()) {
                return Some(*line);
            }
            let fluxmail_proto::AttachmentContent::Bytes(data) = &file.content else {
                return None;
            };
            let candidates = self.by_size.get(&data.0.len())?;
            let digest: [u8; 32] = Sha256::digest(&data.0).into();
            candidates.get(&digest).copied()
        })
    }

    pub fn unchecked(&self, shared: &[NewAttachment]) -> Option<usize> {
        if shared.is_empty() {
            return None;
        }
        self.unchecked.values().map(|pending| pending.line).min()
    }
}

impl Review {
    pub fn claim(&mut self, line: usize, name: &str) {
        if !MergeFile::valid_name(name) {
            return;
        }
        let entry = self.claims.entry(name.to_lowercase()).or_insert(Claim {
            first: line,
            repeated: false,
        });
        entry.repeated |= entry.first != line;
    }

    pub fn shared_conflict(&self, shared: &[NewAttachment]) -> Option<usize> {
        shared.iter().find_map(|file| {
            self.claims
                .get(&file.name.trim().to_lowercase())
                .map(|claim| claim.first)
        })
    }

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

#[derive(Debug, PartialEq, Eq)]
enum PairingError {
    Shared(usize),
    Unchecked(usize),
    Incomplete,
}

fn attach<'a>(
    mut plan: Plan,
    picked: impl IntoIterator<Item = &'a Path>,
    shared: &[NewAttachment],
    mobile: bool,
    private: &mut PrivateCopies,
) -> Result<Plan, PairingError> {
    if let Some(line) = plan.files.shared_conflict(shared) {
        return Err(PairingError::Shared(line));
    }
    let mut choices: HashMap<String, Vec<&Path>> = HashMap::new();
    for file in picked {
        if let Some(name) = file.file_name().and_then(|part| part.to_str()) {
            choices.entry(name.to_lowercase()).or_default().push(file);
        }
    }
    let mut recipients = HashMap::new();
    let review = &mut plan.files;
    if review.targets.len() != plan.rows.len() {
        return Err(PairingError::Incomplete);
    }
    for row in &plan.rows {
        if let Some(key) = mailbox_key(&row.to.address) {
            *recipients.entry(key).or_insert(0_usize) += 1;
        }
    }
    let mut remaining = MergeFile::MAX_BATCH_BYTES;
    // A failed read must not conceal a later match. Carry failures across
    // partial retries, even for a held row or a template with no shared files.
    // On mobile a new selection has a new temporary parent directory.
    let mut failed = HashMap::new();
    let mut inspect = |line: usize, path: &Path, copies: usize| {
        let key = if mobile {
            path.file_name().map(Path::new).unwrap_or(path)
        } else {
            path
        };
        let required = private.unchecked.get(key).map_or(1, |old| old.copies);
        let Some(data) = snapshot(path, remaining) else {
            failed.insert(
                key.to_path_buf(),
                Unchecked {
                    line,
                    copies: copies.max(required),
                },
            );
            return None;
        };
        remaining -= data.len();
        if copies >= required {
            private.unchecked.remove(key);
        }
        private.remember(line, &data);
        Some(data)
    };
    for ((line, name), mut row) in std::mem::take(&mut review.targets)
        .into_iter()
        .zip(std::mem::take(&mut plan.rows))
    {
        let key = name.to_lowercase();
        if !MergeFile::valid_name(&name) {
            review.missing.push(line);
            continue;
        }
        if review
            .claims
            .get(&key)
            .is_none_or(|claim| claim.repeated || claim.first != line)
            || mailbox_key(&row.to.address).and_then(|key| recipients.get(&key)) != Some(&1)
            || choices.get(&key).is_some_and(|matches| matches.len() > 1)
        {
            review.ambiguous.push(line);
            continue;
        }
        let Some(file) = choices
            .get(&key)
            .and_then(|files| files.first())
            .copied()
            .filter(|file| file.file_name().and_then(|part| part.to_str()) == Some(name.as_str()))
        else {
            review.missing.push(line);
            continue;
        };
        choices.remove(&key);
        let Some(data) = inspect(line, file, 1) else {
            review.unreadable.push(line);
            continue;
        };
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
    // An explicitly picked file may belong to a held row. Never attach it,
    // but still check for renamed shared copies. Use only picker paths and
    // the same byte budget, after the matched rows have had their turn.
    for (name, paths) in choices {
        let Some(claim) = review.claims.get(&name) else {
            continue;
        };
        // Case folding keeps ambiguous files off the mail. To clear a
        // previous failed check, count only distinct, exact-name picks.
        let mut exact = HashMap::<_, HashSet<_>>::new();
        for path in paths {
            exact.entry(path.file_name()).or_default().insert(path);
        }
        for files in exact.into_values() {
            let copies = if mobile { files.len() } else { 1 };
            for path in files {
                drop(inspect(claim.first, path, copies));
            }
        }
    }
    private.unchecked.extend(failed);
    if let Some(line) = private.shared_conflict(shared) {
        return Err(PairingError::Shared(line));
    }
    if let Some(line) = private.unchecked(shared) {
        return Err(PairingError::Unchecked(line));
    }
    // These duplicates were held back in full, never merely warned about.
    plan.repeated.clear();
    Ok(plan)
}

impl Merge {
    pub(super) fn unchecked_attachment_warning(self, line: usize) {
        self.issue.set(Some(
            nsh_core::t!("compose.merge.individual.unchecked", line = line).into(),
        ));
    }

    pub(super) fn shared_attachment_warning(self, line: usize) {
        self.issue.set(Some(
            nsh_core::t!("compose.merge.individual.shared", line = line).into(),
        ));
    }

    pub(super) fn choose_individual(self, plan: Plan) {
        let Some(template) = self.template.get_untracked() else {
            return;
        };
        let template = Arc::new(template);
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
            let checked = Arc::clone(&template);
            let mut private = self.private_copies.get_untracked();
            let result = blocking(move || {
                let paired = attach(
                    plan,
                    files.iter().map(PickedFile::path),
                    &checked.draft.attachments,
                    mobile,
                    &mut private,
                );
                (paired, private)
            })
            .await;
            self.busy.set(false);
            let Ok((result, private)) = result else {
                self.issue
                    .set(Some(nsh_core::t!("compose.merge.individual.failed").into()));
                return;
            };
            // Keep what was checked even if the preview is now stale.
            self.private_copies.set(private);
            if self.step.get_untracked() != Step::Columns
                || self.table.get_untracked() != table
                || self.mapping.get_untracked() != mapping
                || self.stored_template().as_ref() != Some(template.as_ref())
            {
                self.issue
                    .set(Some(nsh_core::t!("office.review.merge_changed").into()));
                return;
            }
            match result {
                Err(PairingError::Shared(line)) => self.shared_attachment_warning(line),
                Err(PairingError::Unchecked(line)) => self.unchecked_attachment_warning(line),
                Ok(plan) if !plan.rows.is_empty() => self.preview_plan(plan),
                Ok(plan) => self.issue.set(Some(
                    nsh_core::t!(
                        "compose.merge.individual.none",
                        missing = plan.files.missing.len(),
                        ambiguous = plan.files.ambiguous.len(),
                        unreadable = plan.files.unreadable.len()
                    )
                    .into(),
                )),
                Err(PairingError::Incomplete) => self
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
    use std::collections::BTreeSet;

    fn common(name: &str, content: &str) -> NewAttachment {
        NewAttachment {
            name: name.into(),
            mime_type: "text/plain".into(),
            content_id: None,
            content: fluxmail_proto::AttachmentContent::Bytes(Bytes(content.as_bytes().to_vec())),
        }
    }

    #[test]
    fn private_columns_stay_private_when_remapped_or_disabled() {
        let table = csv::parse(
            "Email,Attachment filename,逐人附件,Letter\na@example.org,a.pdf,a.txt,a.docx\ninvalid,b.pdf,b.txt,b.docx",
        ).unwrap();
        let mut mapping = Mapping::guess(&table, BTreeSet::new());
        mapping.choose_attachment(Some(3));
        mapping.choose_attachment(None);
        let plan = Plan::new(&table, &mapping);
        assert!(plan.files.targets.is_empty());
        for name in ["b.PDF", "b.txt", "b.docx"] {
            assert_eq!(
                plan.files.shared_conflict(&[common(name, "public")]),
                Some(3)
            );
        }
        assert_eq!(
            plan.files.shared_conflict(&[common("safe.txt", "public")]),
            None
        );
    }

    #[test]
    fn held_files_are_checked_on_failure_and_retry_uses_only_new_picker_paths() {
        let dir = tempfile::tempdir().unwrap();
        let table = csv::parse(
            "Email,Attachment filename\na@example.org,a.pdf\nbad-address,b.pdf\nbad-address,c.pdf",
        )
        .unwrap();
        let mapping = Mapping::guess(&table, BTreeSet::new());
        let plan = Plan::new(&table, &mapping);
        let a = dir.path().join("a.pdf");
        let b = dir.path().join("b.pdf");
        let c = dir.path().join("c.pdf");
        std::fs::write(&a, "Alice").unwrap();
        std::fs::write(&b, b"").unwrap();
        std::fs::write(&c, "Carol").unwrap();
        let mut private = PrivateCopies::default();
        // Even a skipped, unreadable file cannot mask a renamed copy of a
        // different skipped file. Both checks survive a change of template.
        let picked = [a.as_path(), b.as_path(), c.as_path()];
        let public = [common("policy.pdf", "Policy")];
        assert_eq!(
            attach(
                plan.clone(),
                picked,
                &[common("renamed.pdf", "Carol")],
                true,
                &mut private
            ),
            Err(PairingError::Shared(4))
        );
        assert_eq!(private.unchecked(&public), Some(3));
        assert!(attach(plan.clone(), [a.as_path()], &[], true, &mut private).is_ok());
        assert_eq!(
            attach(plan.clone(), [a.as_path()], &public, true, &mut private),
            Err(PairingError::Unchecked(3))
        );
        // The mobile picker assigns a different temporary directory.
        let copies = tempfile::tempdir().unwrap();
        let repaired = copies.path().join("b.pdf");
        std::fs::write(&repaired, "Bob").unwrap();
        let ready = attach(
            plan,
            [a.as_path(), repaired.as_path()],
            &public,
            true,
            &mut private,
        )
        .unwrap();
        assert_eq!(ready.rows.len(), 1);
        assert_eq!(private.unchecked(&public), None);
        assert_eq!(
            private.shared_conflict(&[common("copy.pdf", "Carol")]),
            Some(4)
        );
    }

    #[test]
    fn mobile_retry_cannot_clear_an_unreadable_twin_with_one_copy() {
        let table =
            csv::parse("Email,Attachment filename\na@example.org,a.pdf\nb@example.org,b.pdf")
                .unwrap();
        let plan = Plan::new(&table, &Mapping::guess(&table, BTreeSet::new()));
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let retry = tempfile::tempdir().unwrap();
        let a = first.path().join("a.pdf");
        let b = first.path().join("b.pdf");
        let hidden = second.path().join("b.pdf");
        let again = retry.path().join("b.pdf");
        std::fs::write(&a, "Alice").unwrap();
        std::fs::write(&b, "Ben").unwrap();
        std::fs::write(&hidden, b"").unwrap();
        std::fs::write(&again, "Ben").unwrap();
        let public = [common("policy.pdf", "Private")];
        let mut private = PrivateCopies::default();
        let mut verify =
            |paths: Vec<&Path>| attach(plan.clone(), paths, &public, true, &mut private);
        assert_eq!(
            verify(vec![&a, &b, &hidden]),
            Err(PairingError::Unchecked(3))
        );
        // A second picker can hand us another copy of the *readable*
        // twin. That says nothing about the remaining file.
        assert_eq!(verify(vec![&a, &again]), Err(PairingError::Unchecked(3)));
        std::fs::write(&again, b"").unwrap();
        assert_eq!(verify(vec![&a, &again]), Err(PairingError::Unchecked(3)));
        std::fs::write(&again, "Ben").unwrap();
        assert_eq!(verify(vec![&a, &again]), Err(PairingError::Unchecked(3)));
        // Fold case to detect ambiguous recipients, but never count a
        // differently named file or a repeated picker path as a second
        // verified copy of the exact name we could not read.
        let extra = tempfile::tempdir().unwrap();
        let uppercase = extra.path().join("B.pdf");
        std::fs::write(&uppercase, "Another employee").unwrap();
        assert_eq!(
            verify(vec![&a, &again, &uppercase]),
            Err(PairingError::Unchecked(3))
        );
        assert_eq!(
            verify(vec![&a, &again, &again]),
            Err(PairingError::Unchecked(3))
        );
        std::fs::write(&hidden, "Private").unwrap();
        assert_eq!(
            verify(vec![&a, &again, &hidden]),
            Err(PairingError::Shared(3))
        );
        let safe = [common("policy.pdf", "Public")];
        assert_eq!(private.unchecked(&safe), None);
        assert!(
            attach(
                plan,
                [a.as_path(), again.as_path()],
                &safe,
                true,
                &mut private
            )
            .is_ok()
        );
    }

    #[test]
    fn paths_and_ambiguous_rows_are_never_attached_or_assigned_by_position() {
        let dir = tempfile::tempdir().unwrap();
        let pick = |name: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, name).unwrap();
            path
        };
        let table = csv::parse(concat!(
            "Email,Attachment filename\na@example.org,b.txt\nb@example.org,../a.txt\n",
            "c@example.org,a.txt\nd@example.org,C.txt\ne@example.org,c.txt\n",
            "f@example.org,shared.txt\ng@example.org,bad.txt\nG@example.org,other.txt\n",
            "bad-address,SHARED.txt",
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
        let pair = |files: &[NewAttachment]| {
            attach(
                plan.clone(),
                picked.iter().map(PathBuf::as_path),
                files,
                false,
                &mut PrivateCopies::default(),
            )
        };
        assert_eq!(
            pair(&[common("shared.txt", "private")]),
            Err(PairingError::Shared(7))
        );
        assert_eq!(
            pair(&[common("renamed.txt", "b.txt")]),
            Err(PairingError::Shared(2))
        );
        let mut private = PrivateCopies::default();
        assert_eq!(
            attach(
                plan.clone(),
                picked.iter().map(PathBuf::as_path),
                &[common("renamed.txt", "shared.txt")],
                true,
                &mut private
            ),
            Err(PairingError::Shared(7))
        );
        assert_eq!(
            private.shared_conflict(&[common("another.txt", "shared.txt")]),
            Some(7)
        );
        let plan = pair(&[common("policy.txt", "public")]).unwrap();
        assert_eq!(plan.unusable, [10]);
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
