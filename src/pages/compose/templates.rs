//! Save, manage and apply reusable message content without losing a draft silently.

mod office;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use fluxmail_proto::{
    ComposeId, Draft, Event, Template, TemplateDraft, TemplateId, TemplateRequest,
};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, ButtonSize, ModalPlacement, Variant},
};

use super::{AttachedFile, AttachmentOrigin, ComposeFields, EditorMode, Issue, RecipientLists};

pub(super) struct Context<E> {
    pub(super) store: Store,
    pub(super) compose: ComposeId,
    pub(super) fields: ComposeFields,
    pub(super) editor_mode: Signal<EditorMode>,
    pub(super) selection_rev: Signal<u64>,
    pub(super) tab_title: Signal<Option<SharedString>>,
    pub(super) mark_dirty: E,
}

impl<E: Fn()> Context<E> {
    fn template_draft(&self) -> Result<TemplateDraft, Issue> {
        let fields = &self.fields;
        let RecipientLists { to, cc, bcc } = fields.recipients().for_draft(None)?;
        let (html, text) = fields.entered_body(self.editor_mode.get_untracked());
        Ok(TemplateDraft {
            identity: None,
            to,
            cc,
            bcc,
            subject: fields.subject.get_untracked(),
            text: (!text.is_empty()).then_some(text),
            html: (!html.is_empty()).then_some(html),
            attachments: fields.attachments.with_untracked(|files| {
                files
                    .iter()
                    .filter(|file| file.origin == AttachmentOrigin::Added)
                    .map(|file| file.attachment.clone())
                    .collect()
            }),
        })
    }

    fn has_draft_content(&self) -> bool {
        let fields = &self.fields;
        fields.subject.with_untracked(|subject| !subject.is_empty())
            || [fields.to_chips, fields.cc_chips, fields.bcc_chips]
                .into_iter()
                .any(|chips| chips.with_untracked(|chips| !chips.is_empty()))
            || [fields.to_input, fields.cc_input, fields.bcc_input]
                .into_iter()
                .any(|input| input.with_untracked(|input| !input.is_empty()))
            || fields.attachments.with_untracked(|files| {
                files
                    .iter()
                    .any(|file| file.origin == AttachmentOrigin::Added)
            })
            || self.has_entered_body()
    }

    fn has_entered_body(&self) -> bool {
        match self.editor_mode.get_untracked() {
            EditorMode::RichText => !self.fields.rich_doc.is_empty(),
            EditorMode::Markdown => self
                .fields
                .markdown
                .with_untracked(|value| !value.is_empty()),
        }
    }

    fn apply_text(&self, subject: String, text: Option<&str>, html: Option<&str>) {
        let fields = &self.fields;
        if !subject.trim().is_empty() {
            self.tab_title.set(Some(subject.trim().to_owned().into()));
            fields.subject.set(subject);
        }
        fields.rich_doc.load_template_body(text, html);
        if self.editor_mode.get_untracked() == EditorMode::Markdown {
            fields.markdown.set(fields.rich_doc.to_markdown());
        }
        self.selection_rev.update(|rev| *rev = rev.wrapping_add(1));
    }

    /// Takes the body and files of a filled template. A template without
    /// recipients or subject leaves those of the draft: a reply still goes to
    /// the person it answers.
    fn apply(&self, draft: Draft) {
        let fields = &self.fields;
        let mut recipients = RecipientLists {
            to: draft.to,
            cc: draft.cc,
            bcc: draft.bcc,
        };
        recipients.dedup();
        let addressed = [&recipients.to, &recipients.cc, &recipients.bcc]
            .into_iter()
            .any(|people| !people.is_empty());
        batch(|| {
            if addressed {
                fields.show_cc.set(!recipients.cc.is_empty());
                fields.show_bcc.set(!recipients.bcc.is_empty());
                fields.to_chips.set(recipients.to);
                fields.cc_chips.set(recipients.cc);
                fields.bcc_chips.set(recipients.bcc);
                for input in [fields.to_input, fields.cc_input, fields.bcc_input] {
                    input.set(String::new());
                }
            }
            self.apply_text(draft.subject, draft.text.as_deref(), draft.html.as_deref());
            if !draft.attachments.is_empty()
                || fields.attachments.with_untracked(|files| {
                    files
                        .iter()
                        .any(|file| file.origin == AttachmentOrigin::Added)
                })
            {
                fields.attachments.update(|files| {
                    files.retain(|file| file.origin != AttachmentOrigin::Added);
                    files.extend(draft.attachments.into_iter().map(|attachment| {
                        let id = fields.next_attachment_id.with(|next| {
                            let id = *next;
                            *next = next.wrapping_add(1);
                            id
                        });
                        AttachedFile {
                            id,
                            origin: AttachmentOrigin::Added,
                            attachment,
                            lease: None,
                            source_address: None,
                        }
                    }));
                });
            }
            (self.mark_dirty)();
        });
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Panel {
    Browse,
    Save,
    Rename(TemplateId),
    Fill(TemplateId),
    Office(office::Kind),
    Preview(office::Kind),
}

/// What is typed into the forms, by where it belongs.
#[derive(PartialEq, Eq, Hash)]
enum Typed {
    /// The name of a new template, or the new name of one.
    Name(Option<TemplateId>),
    Value(TemplateId, String),
    Office(office::Kind, &'static str),
}

impl Typed {
    fn is_of(&self, panel: Panel) -> bool {
        match (self, panel) {
            (Self::Name(None), Panel::Save) => true,
            (Self::Office(kind, _), Panel::Office(shown)) => *kind == shown,
            (Self::Name(Some(id)), Panel::Rename(shown))
            | (Self::Value(id, _), Panel::Fill(shown)) => *id == shown,
            _ => false,
        }
    }
}

#[derive(Clone, Copy)]
struct Dialog<E: 'static> {
    context: Stored<Context<E>>,
    sender: Stored<super::ComposeSender>,
    /// Lives as long as the dialog. The buttons that start a task may go
    /// while it runs, as those of a deleted template do.
    owner: Owner,
    open: Signal<bool>,
    panel: Signal<Panel>,
    busy: Signal<bool>,
    entries: Signal<Option<Vec<Template>>>,
    selected: Signal<Option<TemplateId>>,
    typed: Stored<HashMap<Typed, Signal<String>>>,
    issue: Signal<Option<Error>>,
}

#[derive(Clone, PartialEq)]
enum Error {
    Message(Message),
    Compose(Issue),
    Label(&'static str),
}

impl Error {
    fn text(&self) -> SharedString {
        match self {
            Self::Message(Message::Conflict) => nsh_core::t!("compose.templates.name_taken").into(),
            Self::Message(message) => message.text().into(),
            Self::Compose(issue) => issue.text(),
            Self::Label(key) => nsh_core::t!(*key).into(),
        }
    }
}

pub(super) fn dialog(
    open: Signal<bool>,
    context: Context<impl Fn() + Copy + 'static>,
) -> impl IntoElement {
    let context = stored(context);
    when(open, move || {
        let dialog = Dialog {
            context,
            sender: stored(context.with(|ctx| ctx.fields.sender.get_untracked())),
            owner: Owner::current(),
            open,
            panel: signal(Panel::Browse),
            busy: signal(false),
            entries: signal(None),
            selected: signal(None),
            typed: stored(HashMap::new()),
            issue: signal(None),
        };
        let store = context.with(|context| context.store);
        store.notifications().defer_sync();
        let subscription = store.subscribe_events(move |event| {
            if let Event::TemplatesChanged(templates) = event {
                dialog.entries.set(Some(templates.clone()));
            }
        });
        cleanup(move || store.unsubscribe_event(subscription));
        dialog.load();
        dialog.render()
    })
}

impl<E: Fn() + Copy + 'static> Dialog<E> {
    fn store(self) -> Store {
        self.context.with(|context| context.store)
    }

    /// A confirmation sheet or a template read can outlive the mailbox
    /// the writer reviewed. Leave the draft untouched if it did.
    fn check_sender(self) -> bool {
        if !self.owner.is_live() {
            return false;
        }
        let current = self.context.with(|ctx| ctx.fields.sender.get_untracked());
        if self.sender.with(|sender| *sender == current) && self.store().sender_current(&current) {
            return true;
        }
        self.busy.set(false);
        self.issue
            .set(Some(Error::Label("compose.mailbox.changed")));
        false
    }

    fn spawn(self, task: impl Future<Output = ()> + 'static) {
        self.owner.run(|| {
            spawn(task);
        });
    }

    fn load(self) {
        self.issue.set(None);
        self.spawn(async move {
            let result = self.store().templates().await;
            if self.entries.with_untracked(Option::is_none) {
                match result {
                    Ok(templates) => self.entries.set(Some(templates)),
                    Err(error) => self.issue.set(Some(Error::Message(error))),
                }
            }
        });
    }

    fn show(self, panel: Panel) {
        self.issue.set(None);
        self.panel.set(panel);
    }

    /// What a form holds for `key`: what was typed before the person stepped
    /// back, or `initial`.
    fn typed(self, key: Typed, initial: impl FnOnce() -> String) -> Signal<String> {
        if let Some(value) = self.typed.with(|typed| typed.get(&key).copied()) {
            return value;
        }
        let value = self.owner.run(|| signal(initial()));
        self.typed.with(|typed| {
            typed.insert(key, value);
        });
        value
    }

    /// Goes back to the list from a form that was saved or canceled, whose
    /// text is of no more use.
    fn finish(self) {
        let panel = self.panel.get_untracked();
        self.show(Panel::Browse);
        self.typed
            .with(|typed| typed.retain(|key, _| !key.is_of(panel)));
    }

    /// Goes back to the list from a form, which keeps what was typed, and
    /// closes the dialog from there.
    fn close(self) {
        if self.busy.get_untracked() {
            return;
        }
        match self.panel.get_untracked() {
            Panel::Browse => self.open.set(false),
            Panel::Preview(kind) => self.show(Panel::Office(kind)),
            _ => self.show(Panel::Browse),
        }
    }

    fn render(self) -> impl IntoElement {
        let title = move || match self.panel.get() {
            Panel::Office(kind) => tr(kind.name())(),
            Panel::Preview(_) => tr("office.forms.preview")(),
            _ => tr("compose.templates.title")(),
        };
        let placement = if ui::is_compact() {
            ModalPlacement::Fill
        } else {
            ModalPlacement::Center
        };
        let close = move || self.close();
        ui::modal(
            title,
            px(680.0),
            placement,
            close,
            view()
                .when(placement == ModalPlacement::Fill, |body| body.flex_1())
                // A form's footer has Cancel; the list's has no such button.
                .child(ui::dialog_title_when(
                    title,
                    move || self.panel.get() != Panel::Browse,
                    close,
                ))
                .child(dynamic(move || {
                    let panel = self.panel.get();
                    untracked(move || match panel {
                        Panel::Browse => self.browse().into_element(),
                        Panel::Save => self.name_form(None).into_element(),
                        Panel::Rename(id) => self.name_form(Some(id)).into_element(),
                        Panel::Fill(id) => self.fill_form(id).into_element(),
                        Panel::Office(kind) => self.office_fields(kind).into_element(),
                        Panel::Preview(kind) => self.office_preview(kind).into_element(),
                    })
                }))
                .child(when(
                    move || self.issue.get().is_some(),
                    move || {
                        ui::dialog_body().child(ui::inline_error(move || {
                            self.issue
                                .with(|issue| issue.as_ref().map(Error::text).unwrap_or_default())
                        }))
                    },
                )),
        )
    }

    fn browse(self) -> impl IntoElement {
        let loaded = computed(move || self.entries.with(Option::is_some));
        let selected = self.selected;
        let selection = move || {
            selected.get().filter(|id| {
                self.entries.with(|entries| {
                    entries
                        .as_ref()
                        .is_some_and(|entries| entries.iter().any(|item| item.id == *id))
                })
            })
        };
        view()
            .min_h(px(0.0))
            .child(self.office_choices())
            .child(
                when(
                    move || !loaded.get(),
                    move || {
                        ui::dialog_body().child(
                            when(
                                move || self.issue.get().is_some(),
                                move || {
                                    ui::sized_button(
                                        Variant::Outline,
                                        ButtonSize::Md,
                                        tr("common.retry"),
                                    )
                                    .on_press(move || self.load())
                                },
                            )
                            .otherwise(|| ui::loading_state("compose.templates.loading")),
                        )
                    },
                )
                .otherwise(move || {
                    let entries = self.entries;
                    let rows = move || {
                        list(
                            move || entries.with(|entries| entries.as_ref().map_or(0, Vec::len)),
                            move |at| {
                                let id = move || {
                                    entries.with(|items| Some(items.as_ref()?.get(at.index())?.id))
                                };
                                let name = move || {
                                    entries.with(|items| {
                                        items
                                            .as_ref()
                                            .and_then(|items| items.get(at.index()))
                                            .map(|item| item.name.clone())
                                            .unwrap_or_default()
                                    })
                                };
                                let subtitle = move || {
                                    entries.with(|items| {
                                        items
                                            .as_ref()
                                            .and_then(|items| items.get(at.index()))
                                            .map(|item| item.draft.subject.clone())
                                            .unwrap_or_default()
                                    })
                                };
                                view().px_3().child(ui::composer::recipient_choice_row(
                                    name,
                                    subtitle,
                                    move || id().is_some_and(|id| selected.get() == Some(id)),
                                    move || self.busy.get(),
                                    move || selected.set(untracked(id)),
                                ))
                            },
                        )
                        .keys(move || {
                            entries.with(|items| {
                                items
                                    .as_ref()
                                    .map(|items| {
                                        items.iter().map(|item| item.id.get()).collect::<Vec<_>>()
                                    })
                                    .unwrap_or_default()
                            })
                        })
                        .estimated_item_size(px(48.0))
                        .h(move || px((window().height.0 * 0.38).clamp(120.0, 310.0)))
                    };
                    when(
                        move || entries.with(|entries| entries.as_ref().is_some_and(Vec::is_empty)),
                        || {
                            ui::dialog_body().child(ui::empty_state(
                                "compose.templates.empty",
                                "compose.templates.empty_hint",
                            ))
                        },
                    )
                    .otherwise(rows)
                }),
            )
            .child(
                ui::dialog_footer(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap_2()
                        .child(
                            ui::sized_button(
                                Variant::Outline,
                                ButtonSize::Md,
                                tr("compose.templates.save_as"),
                            )
                            .disabled(self.busy)
                            .on_press(move || self.show(Panel::Save)),
                        )
                        .child(when(
                            move || selection().is_some(),
                            move || {
                                let action =
                                    move |label: &'static str, run: fn(Self, TemplateId)| {
                                        ui::sized_button(Variant::Ghost, ButtonSize::Md, tr(label))
                                            .disabled(self.busy)
                                            .on_press(move || {
                                                if let Some(id) = selected.get_untracked() {
                                                    run(self, id);
                                                }
                                            })
                                    };
                                [
                                    action("compose.templates.rename", |dialog, id| {
                                        dialog.show(Panel::Rename(id));
                                    }),
                                    action("compose.templates.update", |dialog, id| {
                                        dialog.manage(id, true);
                                    }),
                                    action("compose.templates.delete", |dialog, id| {
                                        dialog.manage(id, false);
                                    }),
                                ]
                            },
                        )),
                )
                .child(
                    ui::sized_button(
                        Variant::Primary,
                        ButtonSize::Md,
                        tr("compose.templates.use"),
                    )
                    .disabled(move || self.busy.get() || selection().is_none())
                    .on_press(move || {
                        let Some(id) = selected.get_untracked() else {
                            return;
                        };
                        let variables =
                            self.with_template(id, |template| placeholders(&template.draft));
                        match variables {
                            Some(variables) if variables.is_empty() => {
                                self.apply(id, BTreeMap::new());
                            }
                            Some(_) => self.show(Panel::Fill(id)),
                            None => self.issue.set(Some(Error::Message(Message::NotFound))),
                        }
                    }),
                ),
            )
    }

    fn with_template<R>(self, id: TemplateId, f: impl FnOnce(&Template) -> R) -> Option<R> {
        self.entries
            .with_untracked(|entries| entries.as_ref()?.iter().find(|entry| entry.id == id).map(f))
    }

    fn name_form(self, rename: Option<TemplateId>) -> impl IntoElement {
        let name = self.typed(Typed::Name(rename), || {
            rename
                .and_then(|id| self.with_template(id, |entry| entry.name.clone()))
                .unwrap_or_default()
        });
        let save = move || {
            if self.busy.get_untracked() || (rename.is_none() && !self.check_sender()) {
                return;
            }
            let name = name.get_untracked();
            if name.trim().is_empty() {
                self.issue
                    .set(Some(Error::Label("compose.templates.name_required")));
                return;
            }
            let draft = match rename {
                Some(id) => self
                    .with_template(id, |entry| entry.draft.clone())
                    .ok_or(Error::Message(Message::NotFound)),
                None => self
                    .context
                    .with(|context| context.template_draft())
                    .map_err(Error::Compose),
            };
            let draft = match draft {
                Ok(draft) => draft,
                Err(error) => {
                    self.issue.set(Some(error));
                    return;
                }
            };
            self.busy.set(true);
            self.issue.set(None);
            let store = self.store();
            self.spawn(async move {
                let result = store.save_template(rename, name, draft).await;
                self.busy.set(false);
                match result {
                    Ok(()) => self.finish(),
                    Err(error) => self.issue.set(Some(Error::Message(error))),
                }
            });
        };
        view()
            .child(
                ui::dialog_body()
                    .gap_3()
                    .child(
                        ui::text_field("compose.templates.name", name)
                            .auto_focus()
                            .on_submit(save)
                            .on_edit(move || self.issue.set(None))
                            .disabled(move || self.busy.get()),
                    )
                    .child(
                        rename
                            .is_none()
                            .then(|| ui::note(tr("compose.templates.save_hint"))),
                    ),
            )
            .child(self.form_footer("compose.templates.save", save))
    }

    fn form_footer(self, action: &'static str, run: impl Fn() + 'static) -> impl IntoElement {
        ui::dialog_footer(
            view()
                .flex_row()
                .flex_wrap()
                .justify_end()
                .flex_1()
                .gap_2()
                .child(
                    ui::sized_button(Variant::Outline, ButtonSize::Md, tr("common.cancel"))
                        .disabled(self.busy)
                        .on_press(move || self.finish()),
                )
                .child(
                    ui::sized_button(Variant::Primary, ButtonSize::Md, tr(action))
                        .busy(self.busy)
                        .disabled(self.busy)
                        .on_press(run),
                ),
        )
    }

    fn manage(self, id: TemplateId, update: bool) {
        let Some(name) = self.with_template(id, |entry| entry.name.clone()) else {
            return;
        };
        let (title, hint, confirm) = if update {
            (
                "compose.templates.update_title",
                "compose.templates.update_hint",
                "compose.templates.update_confirm",
            )
        } else {
            (
                "compose.templates.delete_title",
                "compose.templates.delete_hint",
                "compose.templates.delete_confirm",
            )
        };
        let store = self.store();
        self.busy.set(true);
        self.issue.set(None);
        self.spawn(async move {
            let result = match ui::confirm_destructive(
                nsh_core::t!(title, name = name),
                hint,
                confirm,
            )
            .await
            {
                Ok(true) if update && !self.check_sender() => return,
                Ok(true) if update => match self.context.with(|context| context.template_draft()) {
                    Ok(draft) => store
                        .save_template(Some(id), name, draft)
                        .await
                        .map_err(Error::Message),
                    Err(issue) => Err(Error::Compose(issue)),
                },
                Ok(true) => store.remove_template(id).await.map_err(Error::Message),
                Ok(false) => Ok(()),
                Err(error) => Err(Error::Message(error)),
            };
            self.busy.set(false);
            if let Err(error) = result {
                self.issue.set(Some(error));
            }
        });
    }

    fn fill_form(self, id: TemplateId) -> impl IntoElement {
        let fields = self
            .with_template(id, |entry| placeholders(&entry.draft))
            .unwrap_or_default()
            .into_iter()
            .map(|name| {
                let value = self.typed(Typed::Value(id, name.clone()), String::new);
                (name, value)
            })
            .collect::<Vec<_>>();
        let submit = fields.clone();
        view()
            .min_h(px(0.0))
            .child(
                scroll().max_h(move || px(window().height.0 * 0.5)).child(
                    ui::dialog_body()
                        .gap_2()
                        .child(ui::note(tr("compose.templates.values_hint")))
                        .children(fields.into_iter().map(|(name, value)| {
                            let label = SharedString::from(name);
                            ui::composer::placeholder_row(
                                label.clone(),
                                ui::inline_header_input(
                                    value,
                                    "compose.templates.value",
                                    None,
                                    move || self.busy.get(),
                                    move |next| value.set(next),
                                    || {},
                                )
                                .label(move || label.clone()),
                            )
                            .border_b(px(1.0))
                            .border_color(move || nsh_base::theme().border)
                        })),
                ),
            )
            .child(self.form_footer("compose.templates.apply", move || {
                let values = submit
                    .iter()
                    .filter_map(|(name, value)| {
                        let text = value.get_untracked();
                        (!text.is_empty()).then(|| (name.clone(), text))
                    })
                    .collect();
                self.apply(id, values);
            }))
    }

    fn apply(self, id: TemplateId, values: BTreeMap<String, String>) {
        if self.busy.get_untracked() || !self.check_sender() {
            return;
        }
        self.busy.set(true);
        self.issue.set(None);
        let store = self.store();
        self.spawn(async move {
            let replace = self.context.with(|context| context.has_draft_content());
            if replace {
                match ui::confirm_destructive(
                    nsh_core::t!("compose.templates.replace_title"),
                    "compose.templates.replace_hint",
                    "compose.templates.replace_confirm",
                )
                .await
                {
                    Ok(true) => {}
                    Ok(false) => {
                        self.busy.set(false);
                        return;
                    }
                    Err(error) => {
                        self.busy.set(false);
                        self.issue.set(Some(Error::Message(error)));
                        return;
                    }
                }
            }
            if !self.check_sender() {
                return;
            }
            let request = self.context.with(|context| {
                let sender = context.fields.sender.get_untracked();
                TemplateRequest {
                    template: id,
                    expected_template: None,
                    account: sender.account,
                    compose: context.compose,
                    identity: Some(sender.identity),
                    values,
                }
            });
            let result = store.template_draft(request).await;
            if !self.check_sender() {
                return;
            }
            self.busy.set(false);
            match result {
                Ok(draft) => {
                    self.context.with(|context| context.apply(draft));
                    self.open.set(false);
                }
                Err(error) => self.issue.set(Some(Error::Message(error))),
            }
        });
    }
}

pub(super) fn placeholders(draft: &TemplateDraft) -> BTreeSet<String> {
    field_names(
        [
            Some(draft.subject.as_str()),
            draft.text.as_deref(),
            draft.html.as_deref(),
        ]
        .into_iter()
        .flatten(),
    )
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// Same names as the engine's template expansion. The last opening pair
/// before a closing pair wins when the preceding text is not a name. Walk
/// each group only once, including long strings of unmatched opening braces.
pub(super) fn field_names<'a>(fields: impl IntoIterator<Item = &'a str>) -> BTreeSet<&'a str> {
    let mut names = BTreeSet::new();
    for field in fields {
        let mut rest = field;
        while let Some((_, after_open)) = rest.split_once("{{") {
            let Some((inner, after)) = after_open.split_once("}}") else {
                break;
            };
            let name = inner.split("{{").last().unwrap_or_default().trim();
            if !name.is_empty()
                && name
                    .chars()
                    .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.'))
            {
                names.insert(name);
            }
            rest = after;
        }
    }
    names
}
