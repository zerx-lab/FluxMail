//! Setting the limits of a mail server's quota roots, for the people who
//! administer it (IMAP `SETQUOTA`).

use fluxmail_proto::{Account, AccountId, OtherQuota, Quota, QuotaLimit, QuotaResource, QuotaRoot};
use nsh_core::prelude::*;

use super::{
    guard::{Guard, error_line},
    shell::{server_view, tool_dialog},
};
use crate::{
    i18n::tr,
    mail_security::format_file_size,
    store::{LimitsRefusal, Message, ServerData, Store},
    ui::{self, Variant},
};

const MEBIBYTE: u64 = 1024 * 1024;

/// What can be limited, in the order the fields show.
const RESOURCES: [QuotaResource; 4] = [
    QuotaResource::Storage,
    QuotaResource::Messages,
    QuotaResource::Mailboxes,
    QuotaResource::AnnotationStorage,
];

fn is_size(resource: QuotaResource) -> bool {
    matches!(
        resource,
        QuotaResource::Storage | QuotaResource::AnnotationStorage
    )
}

fn field_label(resource: QuotaResource) -> &'static str {
    match resource {
        QuotaResource::Storage => "accounts.limits.storage",
        QuotaResource::Messages => "accounts.limits.messages",
        QuotaResource::Mailboxes => "accounts.limits.folders",
        QuotaResource::AnnotationStorage => "accounts.limits.annotations",
    }
}

fn amount(resource: QuotaResource, value: u64) -> String {
    if is_size(resource) {
        format_file_size(value)
    } else {
        value.to_string()
    }
}

/// A limit as its field shows it: megabytes for sizes, nothing for none.
fn limit_text(resource: QuotaResource, limit: Option<u64>) -> String {
    limit.map_or_else(String::new, |limit| {
        if is_size(resource) {
            limit.div_ceil(MEBIBYTE)
        } else {
            limit
        }
        .to_string()
    })
}

/// The limit typed for `quota`. A field left as it was keeps the server's
/// exact figure, which the field may have rounded. `Err` when it is not a
/// whole number.
fn read_limit(quota: &Quota, typed: &str) -> Result<Option<u64>, ()> {
    let typed = typed.trim();
    if typed == limit_text(quota.resource, quota.limit) {
        return Ok(quota.limit);
    }
    if typed.is_empty() {
        return Ok(None);
    }
    let value: u64 = typed.parse().map_err(|_| ())?;
    if is_size(quota.resource) {
        value.checked_mul(MEBIBYTE).map(Some).ok_or(())
    } else {
        Ok(Some(value))
    }
}

/// Every resource of a root, limited or not: a server names only the limited
/// ones, and a limit that was lifted has to be found again.
fn resources(root: &str, quotas: &[Quota]) -> [Quota; 4] {
    RESOURCES.map(|resource| {
        quotas
            .iter()
            .find(|quota| quota.resource == resource)
            .cloned()
            .unwrap_or_else(|| Quota {
                root: root.to_owned(),
                resource,
                used: 0,
                limit: None,
            })
    })
}

/// What to have confirmed before limits change.
#[derive(Debug, Default, PartialEq)]
struct Risks {
    /// The resources that lose their limit.
    lifted: Vec<QuotaResource>,
    /// The resources whose new limit is used up already.
    full: Vec<QuotaResource>,
}

impl Risks {
    fn note(&mut self, quota: &Quota, next: Option<u64>) {
        match next {
            _ if next == quota.limit => {}
            None => self.lifted.push(quota.resource),
            Some(limit) if limit <= quota.used => self.full.push(quota.resource),
            Some(_) => {}
        }
    }

    /// The question and what to say below it; `None` without a risk.
    fn question(&self) -> Option<(String, &'static str)> {
        let names = |resources: &[QuotaResource]| {
            let names: Vec<String> = resources
                .iter()
                .map(|resource| nsh_core::t!(field_label(*resource)))
                .collect();
            names.join(&nsh_core::t!("accounts.limits.separator"))
        };
        let (title, hint) = match (self.full.is_empty(), self.lifted.is_empty()) {
            (true, true) => return None,
            (true, false) => (
                nsh_core::t!("accounts.limits.lift_title", limits = names(&self.lifted)),
                "accounts.limits.lift_hint",
            ),
            (false, true) => (
                nsh_core::t!("accounts.limits.full_title", limits = names(&self.full)),
                "accounts.limits.full_hint",
            ),
            (false, false) => (
                nsh_core::t!("accounts.limits.full_title", limits = names(&self.full)),
                "accounts.limits.full_and_lift_hint",
            ),
        };
        Some((title, hint))
    }
}

/// The limits FluxMail has no name for, as the server words them.
fn others_text(others: &[OtherQuota]) -> String {
    let limits: Vec<String> = others
        .iter()
        .map(|other| format!("{} {}/{}", other.resource, other.used, other.limit))
        .collect();
    nsh_core::t!(
        "accounts.limits.others",
        limits = limits.join(&nsh_core::t!("accounts.limits.separator"))
    )
}

/// What was typed for a root whose limits somebody else changed meanwhile.
#[derive(Clone, PartialEq)]
struct Typed {
    root: String,
    fields: Vec<(QuotaResource, String)>,
}

impl Typed {
    /// The text typed for `resource` of `root`, where it was changed.
    fn field(&self, root: &str, resource: QuotaResource) -> Option<&str> {
        let (_, text) = self
            .fields
            .iter()
            .filter(|_| self.root == root)
            .find(|(typed, _)| *typed == resource)?;
        Some(text)
    }
}

#[derive(Clone, Copy)]
struct Form {
    /// The root whose fields hold changes.
    dirty: Signal<Option<usize>>,
    /// Kept while the fields show the limits as somebody else set them.
    typed: Signal<Option<Typed>>,
    busy: Signal<bool>,
    error: Signal<Option<Message>>,
}

pub(super) fn limits_dialog(
    store: Store,
    account: ReadSignal<Account>,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let id = account.with_untracked(|account| account.id);
    let roots = signal(ServerData::<Vec<QuotaRoot>>::Loading);
    let form = Form {
        dirty: signal(None),
        typed: signal(None),
        busy: signal(false),
        error: signal(None),
    };
    let guard = Guard::new(form.error);
    guard.hold(
        move || form.dirty.with(Option::is_some),
        move || form.busy.get(),
    );
    let load = move || {
        form.typed.set(None);
        roots.set(ServerData::Loading);
        store.run_operation(async move {
            let answer = store.quota_roots(id).await;
            roots.try_set(answer);
        });
    };
    load();
    let dismiss = move || {
        if !form.busy.get_untracked() {
            guard.leave(form.dirty.get_untracked().is_some(), close);
        }
    };
    let body =
        ui::dialog_body()
            .gap_4()
            .child(ui::note(tr("accounts.limits.audience")))
            .child(server_view(
                move || roots.get(),
                "accounts.limits.loading",
                "accounts.limits.failed",
                load,
                move |listed| {
                    if listed.is_empty() {
                        return ui::note(tr("accounts.limits.none")).into_element();
                    }
                    view()
                        .gap_4()
                        .children(listed.into_iter().enumerate().map(move |(at, root)| {
                            root_form(store, id, at, root, form, roots, load)
                        }))
                        .into_element()
                },
            ));
    let footer = ui::dialog_footer(
        view().flex_1().gap_2().child(error_line(form.error)).child(
            view().flex_row().justify_end().child(
                ui::button(Variant::Ghost, tr("common.close"))
                    .disabled(move || form.busy.get())
                    .on_press(dismiss),
            ),
        ),
    );
    tool_dialog(
        tr("accounts.limits.title"),
        ui::FORM_DIALOG_WIDTH,
        dismiss,
        body,
        footer,
    )
}

/// One root's limits, saved together: the server replaces them as a set.
fn root_form(
    store: Store,
    account: AccountId,
    at: usize,
    root: QuotaRoot,
    form: Form,
    roots: Signal<ServerData<Vec<QuotaRoot>>>,
    reload: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let seen = root.clone();
    let QuotaRoot {
        root,
        quotas,
        others,
    } = root;
    let typed = form.typed.get_untracked();
    let rows = resources(&root, &quotas).map(|quota| {
        let text = typed
            .as_ref()
            .and_then(|typed| typed.field(&root, quota.resource))
            .map_or_else(|| limit_text(quota.resource, quota.limit), str::to_owned);
        (quota, signal(text))
    });
    // One root is changed at a time, so that saving one loses nothing typed
    // for another.
    let locked = move || form.busy.get() || form.dirty.get().is_some_and(|dirty| dirty != at);
    let fields = rows
        .iter()
        .map(|(quota, text)| {
            let resource = quota.resource;
            let used = quota.limit.map(|_| amount(resource, quota.used));
            // The field holds what was typed, not the server's limit.
            let now = typed
                .as_ref()
                .and_then(|typed| typed.field(&root, resource))
                .map(|_| quota.limit.map(|limit| amount(resource, limit)));
            view()
                .gap_1()
                .child(
                    ui::text_field(field_label(resource), *text)
                        .inline()
                        .placeholder("accounts.limits.unlimited")
                        .disabled(locked)
                        .on_edit(move || {
                            batch(|| {
                                form.dirty.set(Some(at));
                                form.error.set(None);
                            });
                        }),
                )
                .child(ui::note(move || match &used {
                    Some(used) => nsh_core::t!("accounts.limits.used", used = used),
                    None => nsh_core::t!("accounts.limits.use_unknown"),
                }))
                .child(now.map(|now| {
                    ui::note(move || match &now {
                        Some(limit) => nsh_core::t!("accounts.limits.now", limit = limit),
                        None => nsh_core::t!("accounts.limits.now_none"),
                    })
                }))
        })
        .collect::<Vec<_>>();
    let title = root.clone();
    let save = move || {
        if form.busy.get_untracked() {
            return;
        }
        let mut limits = Vec::with_capacity(rows.len());
        let mut risks = Risks::default();
        let mut typed = Vec::new();
        for (quota, text) in &rows {
            let text = text.get_untracked();
            let Ok(next) = read_limit(quota, &text) else {
                form.error
                    .set(Some(Message::Label("accounts.limits.invalid")));
                return;
            };
            risks.note(quota, next);
            if next != quota.limit {
                typed.push((quota.resource, text));
            }
            limits.extend(next.map(|limit| QuotaLimit {
                resource: quota.resource,
                limit,
            }));
        }
        let question = risks.question();
        batch(|| {
            form.busy.set(true);
            form.error.set(None);
        });
        let seen = seen.clone();
        store.run_operation(async move {
            let name = seen.root.clone();
            let result: Result<bool, LimitsRefusal> = async {
                if let Some((title, hint)) = question
                    && !ui::confirm_destructive(title, hint, "accounts.limits.save_anyway").await?
                {
                    return Ok(false);
                }
                store.set_quota(account, seen, limits).await?;
                Ok(true)
            }
            .await;
            let open = form.busy.try_set(false);
            match result {
                Ok(true) if open => {
                    form.dirty.set(None);
                    reload();
                }
                Ok(_) => {}
                Err(LimitsRefusal { message, now }) if open => batch(|| {
                    if let Some(now) = now {
                        form.dirty
                            .set(now.iter().position(|root| root.root == name));
                        form.typed.set(Some(Typed {
                            root: name,
                            fields: typed,
                        }));
                        roots.set(ServerData::Ready(now));
                    }
                    form.error.set(Some(message));
                }),
                Err(refusal) => store.report("notifications.limits", refusal.message),
            }
        });
    };
    let card = fields
        .into_iter()
        .fold(ui::form(), |card, field| card.row(field))
        .row(
            view().flex_row().justify_end().child(
                ui::button(Variant::Primary, tr("accounts.limits.save"))
                    .busy(move || form.busy.get() && form.dirty.get() == Some(at))
                    .disabled(move || form.busy.get() || form.dirty.get() != Some(at))
                    .on_press(save),
            ),
        );
    let card = if others.is_empty() {
        card
    } else {
        card.footer(move || others_text(&others))
    };
    ui::form_section(
        move || {
            if title.is_empty() {
                nsh_core::t!("accounts.limits.whole_account")
            } else {
                nsh_core::t!("accounts.limits.root", root = &title)
            }
        },
        card,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quota(root: &str, resource: QuotaResource, limit: Option<u64>) -> Quota {
        Quota {
            root: root.to_owned(),
            resource,
            used: 0,
            limit,
        }
    }

    #[test]
    fn an_untouched_limit_keeps_the_servers_exact_figure() {
        let storage = quota("", QuotaResource::Storage, Some(MEBIBYTE + 1));
        assert_eq!(limit_text(storage.resource, storage.limit), "2");
        assert_eq!(read_limit(&storage, "2"), Ok(Some(MEBIBYTE + 1)));
        assert_eq!(read_limit(&storage, "3"), Ok(Some(3 * MEBIBYTE)));
        assert_eq!(read_limit(&storage, " "), Ok(None));
    }

    #[test]
    fn a_limit_is_a_whole_number_that_fits() {
        let storage = quota("", QuotaResource::Storage, None);
        for typed in ["-1", "1.5", "ten", "18446744073709551615"] {
            assert_eq!(read_limit(&storage, typed), Err(()), "{typed}");
        }
        let messages = quota("", QuotaResource::Messages, None);
        assert_eq!(read_limit(&messages, "500"), Ok(Some(500)));
    }

    #[test]
    fn every_resource_has_a_field_whether_limited_or_not() {
        let found = resources("a", &[quota("a", QuotaResource::Messages, Some(9))]);
        assert_eq!(found.each_ref().map(|quota| quota.resource), RESOURCES);
        assert_eq!(
            found.each_ref().map(|quota| quota.limit),
            [None, Some(9), None, None]
        );
    }

    #[test]
    fn only_a_limit_lifted_or_newly_used_up_is_a_risk() {
        let mut storage = quota("", QuotaResource::Storage, Some(100));
        storage.used = 50;
        let risks = |next| {
            let mut risks = Risks::default();
            risks.note(&storage, next);
            (risks.lifted.len(), risks.full.len())
        };
        assert_eq!(risks(Some(100)), (0, 0));
        assert_eq!(risks(Some(51)), (0, 0));
        assert_eq!(risks(Some(50)), (0, 1));
        assert_eq!(risks(Some(0)), (0, 1));
        assert_eq!(risks(None), (1, 0));
        // Over its limit already, and left alone.
        storage.used = 200;
        let mut untouched = Risks::default();
        untouched.note(&storage, Some(100));
        assert_eq!(untouched, Risks::default());
    }
}
