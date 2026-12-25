//! How the app connects: as the system says, directly, or through a proxy
//! of the person's own.

use fluxmail_proto::{NetworkSettings, ProxyMode};
use nsh_core::prelude::*;

use super::{Task, discard_edits, form::ProxyDraft, system};
use crate::{
    i18n::tr,
    nav::Nav,
    store::Store,
    ui::{self, Variant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    System,
    Direct,
    Custom,
}

impl Way {
    fn of(settings: &NetworkSettings) -> Self {
        match (settings.mode, &settings.proxy) {
            (ProxyMode::System, _) => Self::System,
            (ProxyMode::Manual, None) => Self::Direct,
            (ProxyMode::Manual, Some(_)) => Self::Custom,
        }
    }

    fn explanation(self) -> &'static str {
        match self {
            Self::System => "network.proxy.system_hint",
            Self::Direct => "network.proxy.direct_hint",
            Self::Custom => "network.proxy.custom_hint",
        }
    }
}

/// The destinations in a typed list, one per line or separated by commas.
fn destinations(text: &str) -> Vec<String> {
    let mut rules: Vec<String> = Vec::new();
    for rule in text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '，' | '；')) {
        if !rule.is_empty() && !rules.iter().any(|known| known == rule) {
            rules.push(rule.to_owned());
        }
    }
    rules
}

pub(super) fn section(store: Store, nav: Nav) -> impl IntoElement {
    let task = Task::new(store);
    let settings = computed(move || store.network().unwrap_or_default());
    let draft = ProxyDraft::new(settings.with_untracked(|settings| settings.proxy.clone()));
    let saved_bypass = signal(settings.with_untracked(|settings| settings.bypass.clone()));
    let bypass = signal(saved_bypass.with_untracked(|rules| rules.join("\n")));
    let bypass_changed =
        move || saved_bypass.with(|saved| bypass.with(|text| destinations(text) != *saved));
    effect(move || {
        let (proxy, rules) =
            settings.with(|settings| (settings.proxy.clone(), settings.bypass.clone()));
        untracked(|| {
            draft.follow(proxy);
            if !bypass_changed() {
                bypass.set(rules.join("\n"));
            }
            saved_bypass.set(rules);
        });
    });

    // The custom form opens before anything is saved.
    let opened = signal(false);
    let active = computed(move || settings.with(Way::of));
    let way = computed(move || {
        if opened.get() {
            Way::Custom
        } else {
            active.get()
        }
    });
    let dirty = computed(move || way.get() == Way::Custom && (draft.changed() || bypass_changed()));
    guard(nav, task, move || dirty.get());

    let choose = move |next: Way| {
        if next == way.get_untracked() {
            return;
        }
        match next {
            Way::Custom => opened.set(true),
            Way::System => task.run(store.follow_system_proxy(), move |()| opened.set(false)),
            Way::Direct => {
                let forgets = settings.with_untracked(|settings| settings.proxy.is_some());
                task.run(
                    async move {
                        let go = !forgets
                            || ui::confirm_destructive(
                                nsh_core::t!("network.proxy.forget_title"),
                                "network.proxy.forget_detail",
                                "network.proxy.forget_action",
                            )
                            .await?;
                        if go {
                            store.connect_directly().await?;
                        }
                        Ok(go)
                    },
                    move |went| {
                        if went {
                            opened.set(false);
                        }
                    },
                );
            }
        }
    };
    let save = move || {
        let proxy = match draft.read() {
            Ok(proxy) => proxy,
            Err(message) => return task.error.set(Some(message)),
        };
        let rules =
            untracked(bypass_changed).then(|| bypass.with_untracked(|text| destinations(text)));
        let sent = (proxy.clone(), rules.clone());
        task.run(store.use_custom_proxy(proxy, rules), move |()| {
            batch(|| {
                if let Some(proxy) = &sent.0 {
                    draft.accept(proxy);
                }
                if let Some(rules) = sent.1 {
                    bypass.set(rules.join("\n"));
                    saved_bypass.set(rules);
                }
                opened.set(false);
            });
        });
    };
    let can_save = move || !task.busy() && (dirty.get() || active.get() != Way::Custom);

    ui::section(
        tr("network.proxy.title"),
        view()
            .gap_4()
            .child(
                ui::choice(
                    "network.proxy.title",
                    vec![
                        ui::option(Way::System, "network.proxy.system"),
                        ui::option(Way::Direct, "network.proxy.direct"),
                        ui::option(Way::Custom, "network.proxy.custom"),
                    ],
                    move || way.get(),
                    choose,
                )
                .disabled(move || task.busy())
                .stacked(),
            )
            .child(ui::note(move || {
                SharedString::from(nsh_core::t!(way.get().explanation()))
            }))
            .child(when(
                move || way.get() == Way::System,
                move || system::status(store, move || choose(Way::Custom)),
            ))
            .child(when(
                move || way.get() == Way::Custom,
                move || {
                    ui::cross_fade(
                        view()
                            .gap_4()
                            .child(draft.fields(move || task.busy(), save))
                            .child(
                                view()
                                    .gap_1()
                                    .child(
                                        ui::text_field("network.proxy.bypass", bypass)
                                            .code()
                                            .optional()
                                            .multiline()
                                            .disabled(move || task.busy()),
                                    )
                                    .child(ui::note(tr("network.proxy.bypass_hint"))),
                            ),
                    )
                },
            ))
            .child(task.error_line())
            .child(when(
                move || way.get() == Way::Custom,
                move || {
                    view().flex_row().justify_end().child(
                        ui::button(Variant::Primary, move || {
                            if active.get() == Way::Custom {
                                nsh_core::t!("network.proxy.save")
                            } else {
                                nsh_core::t!("network.proxy.use")
                            }
                        })
                        .busy(move || task.busy())
                        .disabled(move || !can_save())
                        .on_press(save),
                    )
                },
            )),
    )
}

/// Leaving the page with edits asks first.
fn guard(nav: Nav, task: Task, dirty: impl Fn() -> bool + 'static) {
    let owner = Owner::current();
    let asking = stored(false);
    effect(move || {
        if !dirty() {
            return;
        }
        nav.guard_settings(move |leave| {
            if task.busy.get_untracked() || asking.replace(true) {
                return;
            }
            // The control that asked to leave may be gone during the alert.
            owner.run(|| {
                spawn(async move {
                    let answer = discard_edits().await;
                    asking.replace(false);
                    match answer {
                        Ok(true) => leave(),
                        Ok(false) => {}
                        Err(error) => task.error.set(Some(error)),
                    }
                });
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bypass_list_takes_lines_commas_and_repeats() {
        assert_eq!(
            destinations(" .example.com,10.0.0.0/8\n\n.example.com；mail.test "),
            [".example.com", "10.0.0.0/8", "mail.test"]
        );
        assert!(destinations(" \n").is_empty());
    }
}
