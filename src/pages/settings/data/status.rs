//! The transfer that runs, and how the last one ended.

use std::{path::PathBuf, rc::Rc};

use fluxmail_proto::{
    BackupIssue, BackupItem, BackupReason, RestoreReport, RestoredAccount, RestoredAccountOutcome,
};
use nsh_base::theme;
use nsh_core::{RevealOptions, element::reveal_path, platform::Os, prelude::*};

use crate::{
    i18n::tr,
    mail_security::format_file_size,
    nav::{SettingsSection, ensure_nav},
    store::{
        ImportFailure, Message, Store, TransferJob, TransferOutcome, TransferResult, describe,
    },
    ui::{self, Variant, reader::can_save_files},
};

/// A text in the language shown.
type Line = Rc<dyn Fn() -> String>;

/// Where the status shows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Settings,
    /// A dialog over the mail, from which no settings page opens.
    Dialog,
}

pub(super) fn view(store: Store, place: Place) -> impl IntoElement {
    store.show_transfers();
    let running = computed(move || store.transfer().map(|now| (now.job, now.subject)));
    dynamic(move || {
        if let Some((job, subject)) = running.get() {
            return Some(untracked(|| {
                in_sight(progress(store, job, subject)).into_element()
            }));
        }
        let last = store.last_transfer()?;
        Some(untracked(|| {
            in_sight(ended(store, last, place)).into_element()
        }))
    })
}

/// Scrolls to `card` as it appears: the controls that start a transfer can be
/// screens below it. Only its first layout does: later ones leave the page
/// where the person scrolled it.
fn in_sight(card: impl IntoElement) -> View {
    let shown = element_ref();
    let fresh = stored(true);
    ui::cross_fade(card)
        .element_ref(&shown)
        .on_layout(move |_: &Bounds<Points>| {
            if fresh.replace(false) {
                shown.reveal(RevealOptions::default().animated(false));
            }
        })
}

fn progress(store: Store, job: TransferJob, subject: SharedString) -> impl IntoElement {
    let title = move || match job {
        TransferJob::Backup => nsh_core::t!("data.backup.running"),
        TransferJob::Restore => nsh_core::t!("data.restore.running"),
        TransferJob::Export => nsh_core::t!("data.export.running", name = subject.as_ref()),
        TransferJob::Import => nsh_core::t!("data.import.running", name = subject.as_ref()),
    };
    let amount = move || {
        let now = store.transfer()?;
        if let Some(messages) = now.messages {
            Some(nsh_core::t!("data.import.found", messages = messages))
        } else if let Some((done, total)) = now.counted {
            Some(nsh_core::t!(
                "data.export.progress",
                done = done,
                total = total,
                size = format_file_size(now.written)
            ))
        } else {
            (job == TransferJob::Export).then(|| nsh_core::t!("data.export.counting"))
        }
    };
    let stopping = move || store.transfer().is_some_and(|now| now.stopping);
    ui::section(
        title,
        nsh_core::prelude::view()
            .gap_1()
            .child(ui::loading_banner(if job == TransferJob::Export {
                "data.export.background"
            } else {
                "data.running"
            }))
            .child(when(
                move || amount().is_some(),
                move || ui::note(move || amount().unwrap_or_default()),
            ))
            .child((job == TransferJob::Export).then(|| {
                ui::button(Variant::Outline, move || {
                    nsh_core::t!(if stopping() {
                        "data.export.stopping"
                    } else {
                        "data.export.stop"
                    })
                })
                .self_start()
                .disabled(stopping)
                .on_press(move || store.stop_export())
            })),
    )
}

fn ended(store: Store, last: Rc<TransferResult>, place: Place) -> AnyElement {
    let title: Line = {
        let last = Rc::clone(&last);
        Rc::new(move || match &last.result {
            Ok(outcome) => outcome.summary(),
            Err(_) => nsh_core::t!(last.job.failure()),
        })
    };
    let (facts, problems) = match &last.result {
        Ok(outcome) => (facts(outcome), problems(outcome)),
        Err(message) => {
            let message = message.clone();
            let reason: Line = Rc::new(move || message.text());
            (Vec::new(), vec![reason])
        }
    };
    let outcome = last.result.as_ref().ok();
    let path = outcome
        .and_then(TransferOutcome::path)
        .map(|path| path.to_owned());
    let sign_in = place == Place::Settings
        && matches!(outcome, Some(TransferOutcome::Restored(report))
            if report.accounts.iter().any(|account| account.needs_credentials));
    let heading = Rc::clone(&title);
    ui::section(
        move || heading(),
        nsh_core::prelude::view()
            .gap_3()
            .child(result(title, facts, problems, path.as_ref()))
            .child(outcome.map(details))
            .child(
                nsh_core::prelude::view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .child(sign_in.then(|| {
                        let nav = ensure_nav();
                        ui::button(Variant::Primary, tr("data.restore.sign_in"))
                            .on_press(move || nav.open_settings(SettingsSection::Accounts))
                    }))
                    .child(
                        path.filter(|_| can_save_files())
                            .map(|path| reveal_button(store, path)),
                    )
                    .child(
                        ui::button(Variant::Ghost, tr("data.dismiss"))
                            .on_press(move || store.dismiss_transfer()),
                    ),
            ),
    )
}

/// The final figures and what failed. A screen reader reads them with the
/// title, once, as they appear.
fn result(title: Line, facts: Vec<Line>, problems: Vec<Line>, path: Option<&PathBuf>) -> View {
    let spoken: Vec<Line> = std::iter::once(title)
        .chain(facts.iter().cloned())
        .chain(problems.iter().cloned())
        .collect();
    nsh_core::prelude::view()
        .gap_2()
        .role(AccessibilityRole::Alert)
        .label(move || {
            let lines: Vec<String> = spoken.iter().map(|line| line()).collect();
            SharedString::from(lines.join("\n"))
        })
        .children(
            facts
                .into_iter()
                .map(|line| ui::note(move || line()))
                .collect::<Vec<_>>(),
        )
        .children(
            problems
                .into_iter()
                .map(|line| {
                    text(move || line())
                        .text_sm()
                        .text_color(move || theme().destructive)
                })
                .collect::<Vec<_>>(),
        )
        .child(path.map(|path| ui::note(path.display().to_string())))
}

fn reveal_button(store: Store, path: PathBuf) -> impl IntoElement {
    let label = match os() {
        Os::MacOs => "data.reveal_mac",
        Os::Windows => "data.reveal_windows",
        _ => "data.reveal",
    };
    ui::button(Variant::Outline, tr(label)).on_press(move || {
        let shown = reveal_path(path.clone());
        store.run_operation(async move {
            if let Err(error) = shown.await {
                store.report("data.reveal_failed", Message::Unavailable(error));
            }
        });
    })
}

/// What the title leaves out of the result.
fn facts(outcome: &TransferOutcome) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    match outcome {
        TransferOutcome::BackedUp { .. } => {
            lines.push(Rc::new(|| nsh_core::t!("data.backup.keep_safe")));
        }
        TransferOutcome::Exported { report, .. } => {
            let from_server = report.from_server;
            if from_server > 0 {
                lines.push(Rc::new(move || {
                    nsh_core::t!("data.export.from_server", messages = from_server)
                }));
            }
            let unlisted = report.unlisted;
            if unlisted > 0 {
                lines.push(Rc::new(move || {
                    nsh_core::t!("data.export.unlisted", folders = unlisted)
                }));
            }
            let skipped = report.skipped;
            if skipped > 0 {
                lines.push(Rc::new(move || {
                    nsh_core::t!("data.export.skipped", messages = skipped)
                }));
            }
            let unreadable = report.unreadable;
            if unreadable > 0 {
                lines.push(Rc::new(move || {
                    nsh_core::t!("data.export.unreadable", messages = unreadable)
                }));
            }
        }
        TransferOutcome::Imported {
            messages,
            skipped,
            unconfirmed,
            uploads,
            failed,
        } => {
            let (stored, skipped, uploads) = (*messages, *skipped, *uploads);
            let unconfirmed = *unconfirmed;
            if skipped > 0 {
                lines.push(Rc::new(move || {
                    nsh_core::t!("data.import.skipped", messages = skipped)
                }));
            }
            if unconfirmed > 0 {
                lines.push(Rc::new(move || {
                    nsh_core::t!("data.import.unconfirmed", messages = unconfirmed)
                }));
            }
            if stored > 0 {
                lines.push(Rc::new(move || {
                    nsh_core::t!(if uploads {
                        "data.import.uploads"
                    } else {
                        "data.import.stays"
                    })
                }));
            }
            if stored > 0 && !failed.is_empty() {
                lines.push(Rc::new(|| nsh_core::t!("data.import.again")));
            }
        }
        TransferOutcome::Restored(report) => {
            let (contacts, searches, keys) = (report.contacts, report.saved_searches, report.keys);
            lines.push(Rc::new(move || {
                nsh_core::t!(
                    "data.restore.added",
                    contacts = contacts,
                    searches = searches,
                    keys = keys
                )
            }));
        }
    }
    lines
}

/// The files that did not come in whole, each with its name, or why a
/// restore stopped.
fn problems(outcome: &TransferOutcome) -> Vec<Line> {
    let failed = match outcome {
        TransferOutcome::Imported { failed, .. } => failed,
        TransferOutcome::Restored(RestoreReport {
            failure: Some(failure),
            ..
        }) => {
            let reason = describe(failure);
            return vec![
                Rc::new(move || reason.text()),
                Rc::new(|| nsh_core::t!("data.restore.rest")),
            ];
        }
        _ => return Vec::new(),
    };
    failed
        .iter()
        .cloned()
        .map(
            |ImportFailure {
                 name,
                 stored,
                 reason,
             }|
             -> Line {
                Rc::new(move || {
                    if stored > 0 {
                        nsh_core::t!(
                            "data.import.file_partial",
                            name = name.as_ref(),
                            messages = stored,
                            reason = reason.text()
                        )
                    } else {
                        nsh_core::t!(
                            "data.import.file_failed",
                            name = name.as_ref(),
                            reason = reason.text()
                        )
                    }
                })
            },
        )
        .collect()
}

/// What was left out, item by item.
fn details(outcome: &TransferOutcome) -> View {
    let groups = nsh_core::prelude::view().gap_4();
    match outcome {
        TransferOutcome::BackedUp { issues, .. } => groups.child(group(
            "data.backup.left_out",
            issues
                .iter()
                .map(|issue| issue_line(issue, not_backed_up(issue.reason)))
                .collect(),
        )),
        TransferOutcome::Restored(report) => restored(groups, report),
        TransferOutcome::Exported { .. } | TransferOutcome::Imported { .. } => groups,
    }
}

fn restored(groups: View, report: &RestoreReport) -> View {
    let (waiting, skipped): (Vec<_>, Vec<_>) = report
        .issues
        .iter()
        .partition(|issue| needs_person(issue.reason));
    let lines = |issues: Vec<&BackupIssue>| {
        issues
            .into_iter()
            .map(|issue| issue_line(issue, not_restored(issue.reason)))
            .collect::<Vec<_>>()
    };
    let sign_ins = report
        .accounts
        .iter()
        .filter(|account| account.needs_credentials)
        .map(|account| line(address(account), "data.restore.needs_sign_in"));
    groups
        .child(group(
            "data.restore.group_restored",
            report.accounts.iter().map(account_line).collect(),
        ))
        .child(group("data.restore.group_skipped", lines(skipped)))
        .child(group(
            "data.restore.group_needs_you",
            sign_ins.chain(lines(waiting)).collect(),
        ))
}

fn group(title: &'static str, lines: Vec<View>) -> Option<View> {
    (!lines.is_empty()).then(|| {
        nsh_core::prelude::view()
            .gap_2()
            .child(ui::group_heading(tr(title)))
            .children(lines)
    })
}

fn line(subject: impl IntoReactive<SharedString>, state: &'static str) -> View {
    nsh_core::prelude::view()
        .gap_0p5()
        .child(ui::caption(subject))
        .child(ui::note(tr(state)))
}

fn address(account: &RestoredAccount) -> SharedString {
    account.address.to_string().into()
}

fn account_line(account: &RestoredAccount) -> View {
    line(
        address(account),
        match account.outcome {
            RestoredAccountOutcome::Added => "data.restore.account_added",
            RestoredAccountOutcome::Kept => "data.restore.account_kept",
        },
    )
}

fn issue_line(issue: &BackupIssue, next: &'static str) -> View {
    let issue = issue.clone();
    line(
        move || {
            let mut subject = nsh_core::t!(item_label(issue.item));
            if let Some(name) = &issue.name {
                subject = nsh_core::t!("data.item.named", item = subject, name = name);
            }
            if let Some(account) = &issue.account {
                subject = nsh_core::t!("data.item.of", item = subject, account = account.as_str());
            }
            SharedString::from(subject)
        },
        next,
    )
}

/// Whether the person can get the item back by doing something first.
fn needs_person(reason: BackupReason) -> bool {
    match reason {
        BackupReason::PassphraseNeeded
        | BackupReason::PasswordNeeded
        | BackupReason::SecretsUnavailable
        | BackupReason::AccountMissing
        | BackupReason::FolderMissing => true,
        // A restore meets no locked key: only a backup reads those here.
        BackupReason::KeyLocked
        | BackupReason::ServerManaged
        | BackupReason::Incomplete
        | BackupReason::Failed => false,
    }
}

/// Why a restore left the item out, and what to do about it.
fn not_restored(reason: BackupReason) -> &'static str {
    match reason {
        BackupReason::PassphraseNeeded => "data.restore.why.passphrase",
        BackupReason::PasswordNeeded => "data.restore.why.password",
        BackupReason::SecretsUnavailable => "data.restore.why.secrets",
        BackupReason::AccountMissing => "data.restore.why.account",
        BackupReason::FolderMissing => "data.restore.why.folder",
        BackupReason::Incomplete => "data.restore.why.incomplete",
        BackupReason::KeyLocked | BackupReason::ServerManaged | BackupReason::Failed => {
            "data.restore.why.failed"
        }
    }
}

/// Why a backup lacks the item, and what to do about it.
fn not_backed_up(reason: BackupReason) -> &'static str {
    match reason {
        BackupReason::KeyLocked => "data.backup.why.locked",
        BackupReason::ServerManaged => "data.backup.why.server",
        BackupReason::AccountMissing => "data.backup.why.account",
        BackupReason::FolderMissing => "data.backup.why.folder",
        BackupReason::PassphraseNeeded
        | BackupReason::PasswordNeeded
        | BackupReason::SecretsUnavailable
        | BackupReason::Incomplete
        | BackupReason::Failed => "data.backup.why.failed",
    }
}

fn item_label(item: BackupItem) -> &'static str {
    match item {
        BackupItem::ServerSettings => "data.item.server_settings",
        BackupItem::Credentials => "data.item.credentials",
        BackupItem::Identity => "data.item.identity",
        BackupItem::Rules => "data.item.rules",
        BackupItem::AutomaticReply => "data.item.automatic_reply",
        BackupItem::JunkFilter => "data.item.junk_filter",
        BackupItem::AccountProxy => "data.item.account_proxy",
        BackupItem::Tag => "data.item.tag",
        BackupItem::SavedSearch => "data.item.saved_search",
        BackupItem::Contact => "data.item.contact",
        BackupItem::ContactGroup => "data.item.contact_group",
        BackupItem::Proxy => "data.item.proxy",
        BackupItem::ProxyMode => "data.item.proxy_mode",
        BackupItem::ProxyBypass => "data.item.proxy_bypass",
        BackupItem::RevocationPolicy => "data.item.revocation",
        BackupItem::CertificateAuthority => "data.item.authority",
        BackupItem::PinnedCertificate => "data.item.pin",
        BackupItem::SmimeAuthority => "data.item.smime_authority",
        BackupItem::SmimeCertificate => "data.item.smime_certificate",
        BackupItem::Key => "data.item.key",
        BackupItem::KeyVerification => "data.item.key_verification",
        BackupItem::FolderNotifications => "data.item.folder_notifications",
    }
}
