use fluxmail_proto::{Quota, QuotaResource};
use nsh_core::prelude::*;

use super::{Mode, Panel};
use crate::{
    i18n::tr,
    mail_security::format_file_size,
    store::Message,
    ui::{self, Variant},
};

pub(super) fn view(panel: Panel) -> impl IntoElement {
    let back = element_ref();
    let focus_back = stored(is_desktop());
    let quotas = resource(
        move || Some(panel.account),
        move |account, _| async move { panel.store.folder_quota(account).await },
    );
    nsh_core::prelude::view()
        .test_id("folder-quota")
        .flex_1()
        .min_h(px(0.0))
        .child(
            scroll().flex_1().min_h(px(0.0)).child(
                ui::dialog_body()
                    .gap_3()
                    .child(ui::note(move || {
                        panel.store.folder_account_address(panel.account)
                    }))
                    .child(
                        when(
                            move || quotas.loading(),
                            || ui::loading_banner("mailbox.manage.quota_loading"),
                        )
                        .otherwise(move || {
                            dynamic(move || {
                                if quotas.with_error(|error| error.is_some()) {
                                    return ui::inline_error(move || {
                                        quotas.with_error(|error| {
                                            error.map_or_else(String::new, Message::text)
                                        })
                                    })
                                    .into_element();
                                }
                                quotas.with(|quotas| match quotas {
                                    Some(Some(rows)) if !rows.is_empty() => {
                                        nsh_core::prelude::view()
                                            .gap_3()
                                            .children(
                                                rows.iter().map(quota_row).collect::<Vec<_>>(),
                                            )
                                            .into_element()
                                    }
                                    Some(Some(_)) => {
                                        ui::note(tr("mailbox.manage.quota_empty")).into_element()
                                    }
                                    _ => ui::note(tr("mailbox.manage.quota_unsupported"))
                                        .into_element(),
                                })
                            })
                        }),
                    ),
            ),
        )
        .child(ui::dialog_footer(
            nsh_core::prelude::view()
                .flex_row()
                .gap_2()
                .child(
                    ui::button(Variant::Ghost, tr("mailbox.manage.back"))
                        .element_ref(&back)
                        .on_layout(move |_: &Bounds<Points>| {
                            if focus_back.replace(false) {
                                back.focus();
                            }
                        })
                        .on_press(move || panel.mode.set(Mode::Browse)),
                )
                .child(
                    ui::button(Variant::Outline, tr("mailbox.manage.quota_refresh"))
                        .disabled(move || {
                            quotas.loading()
                                || quotas.with(|result| result.is_some_and(Option::is_none))
                        })
                        .on_press(move || {
                            quotas.refetch();
                        }),
                ),
        ))
}

fn quota_row(quota: &Quota) -> View {
    let (resource, size) = match quota.resource {
        QuotaResource::Storage => ("mailbox.manage.quota_storage", true),
        QuotaResource::AnnotationStorage => ("mailbox.manage.quota_annotations", true),
        QuotaResource::Messages => ("mailbox.manage.quota_messages", false),
        QuotaResource::Mailboxes => ("mailbox.manage.quota_folders", false),
    };
    let value = |amount: u64| {
        if size {
            format_file_size(amount)
        } else {
            amount.to_string()
        }
    };
    let root = SharedString::from(quota.root.clone());
    let used = value(quota.used);
    let limit = quota.limit.map(value);
    nsh_core::prelude::view()
        .gap_0p5()
        .child(ui::caption(move || {
            let resource = nsh_core::t!(resource);
            if root.is_empty() {
                resource
            } else {
                nsh_core::t!(
                    "mailbox.manage.quota_root",
                    resource = resource,
                    root = root.as_ref()
                )
            }
        }))
        .child(ui::note(move || {
            if let Some(limit) = limit.as_deref() {
                nsh_core::t!("mailbox.manage.quota_limit", used = &used, limit = limit)
            } else {
                nsh_core::t!("mailbox.manage.quota_used", used = &used)
            }
        }))
}
