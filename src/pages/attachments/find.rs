//! Search is explicit, local and transient. It has no effect on the
//! catalog's search terms, filters or selection until the user applies it.
use super::{Center, Selection};
use crate::{
    attachment_actions::TextMatch,
    i18n::tr,
    mail_security::{clean_invisible_text, sanitize_filename},
    store::Message,
    ui::{self, ButtonSize, Icon, Variant},
};
use fluxmail_proto::{ArchivedId, AttachmentRef, LocalAttachmentPreview};
use nsh_core::prelude::*;
use std::rc::Rc;

const MAX_TERM: usize = 96;
const CHANGED: &str = "attachments.find.changed";

#[derive(Clone, PartialEq, Eq)]
struct Row {
    source: AttachmentRef,
    name: String,
    context: String,
    result: TextMatch,
}

impl Row {
    fn detail(&self) -> String {
        match &self.result {
            TextMatch::Hit(text) => text.clone(),
            TextMatch::Miss => nsh_core::t!("attachments.find.miss"),
            TextMatch::NoText => nsh_core::t!("attachments.find.no_text"),
            TextMatch::Protected => nsh_core::t!("attachments.find.protected"),
            TextMatch::NotLocal => nsh_core::t!("attachments.find.unavailable"),
            TextMatch::Limit => nsh_core::t!("attachments.find.large"),
        }
    }
}

#[derive(Clone, Copy)]
struct Search {
    center: Center,
    owner: Owner,
    initial: Stored<Selection>,
    input: Signal<String>,
    request: Signal<Option<(u64, String)>>,
    done: Signal<usize>,
    issue: Signal<Option<Message>>,
}

impl Search {
    fn changed(self) -> bool {
        self.center
            .display
            .with(|d| self.initial.with(|initial| initial != &d.choices.selection))
    }

    fn submit(self) {
        let term = clean_invisible_text(&self.input.get_untracked());
        let term = term.trim();
        if !term.chars().any(|c| !c.is_control() && !c.is_whitespace())
            || term.chars().count() > MAX_TERM
        {
            self.issue
                .set(Some(Message::Label("attachments.find.invalid")));
            return;
        }
        batch(|| {
            self.issue.set(None);
            self.done.set(0);
            self.request.update(|request| {
                let next = request.as_ref().map_or(1, |(id, _)| id.wrapping_add(1));
                *request = Some((next, term.to_owned()));
            });
        });
    }

    async fn run(self, term: String) -> Result<Rc<Vec<Row>>, Message> {
        let center = self.center;
        let Some(((files, 0), messages)) = center.gather_local().await else {
            return Err(Message::Label(CHANGED));
        };
        if files.len() > LocalAttachmentPreview::MAX_FILES
            || files.len() != self.initial.with(|s| s.count)
        {
            return Err(Message::Label(CHANGED));
        }
        let mut remaining = LocalAttachmentPreview::BATCH_BYTES;
        let mut rows = Vec::with_capacity(files.len());
        for siblings in files.chunk_by(|a, b| a.0 == b.0 && a.1 == b.1) {
            if !self.owner.is_live() || untracked(|| self.changed()) {
                return Err(Message::Label(CHANGED));
            }
            let (id, generation, _) = siblings.first().ok_or(Message::Label(CHANGED))?;
            let message = messages.get(id).ok_or(Message::Label(CHANGED))?;
            let address = center.store.folder_account_address(message.account);
            let date = crate::pages::records::date_text(message.date);
            let context = format!(
                "{date} · {address} · {}",
                clean_invisible_text(&message.subject)
            );
            let inputs = center
                .actions
                .local_text_sources(
                    *id,
                    *generation,
                    siblings.iter().map(|(_, _, file)| file),
                    &mut remaining,
                )
                .await?;
            for ((_, _, file), input) in siblings.iter().zip(inputs) {
                if !self.owner.is_live() || untracked(|| self.changed()) {
                    return Err(Message::Label(CHANGED));
                }
                let source = AttachmentRef {
                    message: *id,
                    generation: *generation,
                    part: file.part.clone(),
                };
                let name = sanitize_filename(
                    file.name.as_deref(),
                    &nsh_core::t!("mail.reader.attachment_unnamed"),
                )
                .name;
                let result = match input {
                    Err(skipped) => skipped,
                    Ok(bytes) => {
                        center
                            .actions
                            .find_local_text(source.clone(), file.clone(), &term, bytes)
                            .await?
                    }
                };
                rows.push(Row {
                    source,
                    name,
                    context: context.clone(),
                    result,
                });
                self.done.try_set(rows.len());
            }
        }
        let files = rows
            .iter()
            .filter(|row| ArchivedId::of(row.source.message).is_none())
            .map(|row| row.source.clone())
            .collect::<Vec<_>>();
        if !files.is_empty() && !center.store.attachment_selection_current(files).await? {
            return Err(Message::Label(CHANGED));
        }
        rows.sort_by_key(|row| match row.result {
            TextMatch::Hit(_) => 0,
            TextMatch::Miss => 2,
            _ => 1,
        });
        Ok(Rc::new(rows))
    }

    fn apply(self, rows: &[Row]) {
        if untracked(|| self.changed()) {
            return;
        }
        let mut selection = self.initial.with(|s| s.clone());
        for row in rows {
            if !matches!(row.result, TextMatch::Hit(_)) {
                selection.take(row.source.message, row.source.generation, &row.source.part);
            }
        }
        if selection.count > 0 {
            self.center.display.update(|d| d.set_selection(selection));
            self.center.finding.set(false);
        }
    }
}

pub(super) fn dialog(center: Center, picker: bool) -> impl IntoElement {
    ui::defer_form_sync();
    let search = Search {
        center,
        owner: Owner::current(),
        initial: stored(
            center
                .display
                .with_untracked(|d| d.choices.selection.clone()),
        ),
        input: signal(String::new()),
        request: signal(None),
        done: signal(0),
        issue: signal(None),
    };
    let count = search.initial.with(|s| s.count);
    let over = count > LocalAttachmentPreview::MAX_FILES;
    let reader = resource(
        move || {
            (!over && !search.changed())
                .then(|| search.request.get())
                .flatten()
        },
        move |(_, term), _| search.run(term),
    );
    let close = move || center.finding.set(false);
    let reset = move || {
        search.issue.set(None);
        search.request.set(None);
    };
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 610.0))),
        )
        .child(ui::dialog_title_when(
            tr("attachments.find.title"),
            // The footer comes with the results.
            move || {
                !search.changed()
                    && search.issue.get().is_none()
                    && reader.error().is_none()
                    && search.request.with(Option::is_some)
                    && !reader.loading()
                    && reader.get().is_some()
            },
            close,
        ))
        .child(
            view()
                .px_4()
                .pb_2()
                .gap_2()
                .child(ui::note(move || {
                    if over {
                        nsh_core::t!(
                            "attachments.find.limit",
                            count = LocalAttachmentPreview::MAX_FILES
                        )
                    } else {
                        nsh_core::t!("attachments.find.hint", count = count)
                    }
                }))
                .child((!over).then(|| {
                    view()
                        .flex_row()
                        .items_end()
                        .gap_2()
                        .child(
                            view().flex_1().min_w(px(0.0)).child(
                                ui::text_field("attachments.find.term", search.input)
                                    .auto_focus()
                                    .on_submit(move || search.submit())
                                    .on_edit(reset),
                            ),
                        )
                        .child(dynamic(move || {
                            if reader.loading() {
                                ui::button(Variant::Outline, tr("attachments.find.stop"))
                                    .on_press(reset)
                                    .into_element()
                            } else {
                                ui::button(Variant::Primary, tr("attachments.find.submit"))
                                    .disabled(move || {
                                        search.changed()
                                            || search.input.with(|s| s.trim().is_empty())
                                    })
                                    .on_press(move || search.submit())
                                    .into_element()
                            }
                        }))
                })),
        )
        .child(dynamic(move || {
            let note = |key| view().px_4().py_2().child(ui::note(tr(key))).into_element();
            if over {
                return view().into_element();
            }
            if search.changed() {
                return note(CHANGED);
            }
            if let Some(issue) = search.issue.get().or_else(|| reader.error()) {
                return view()
                    .px_4()
                    .py_2()
                    .child(ui::inline_error(move || issue.text()))
                    .into_element();
            }
            if search.request.with(Option::is_none) {
                return note("attachments.find.scope");
            }
            if reader.loading() {
                return view()
                    .px_4()
                    .py_2()
                    .child(ui::caption(move || {
                        nsh_core::t!(
                            "attachments.find.progress",
                            done = search.done.get(),
                            count = count
                        )
                    }))
                    .into_element();
            }
            if let Some(rows) = reader.get() {
                return untracked(|| results(search, rows, picker).into_element());
            }
            view().into_element()
        }));
    ui::modal(
        tr("attachments.find.title"),
        px(640.0),
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}

fn results(search: Search, rows: Rc<Vec<Row>>, picker: bool) -> impl IntoElement {
    let count = rows.len();
    let hits = rows
        .iter()
        .filter(|row| matches!(row.result, TextMatch::Hit(_)))
        .count();
    let skipped = rows
        .iter()
        .filter(|row| !matches!(row.result, TextMatch::Hit(_) | TextMatch::Miss))
        .count();
    let rows = stored(rows);
    let close = move || search.center.finding.set(false);
    let list = nsh_core::element::list(
        move || count,
        move |at| {
            let row = computed(move || rows.with(|files| files.get(at.index()).cloned()));
            let name = move || row.get().map(|file| file.name).unwrap_or_default();
            let context = move || row.get().map(|file| file.context).unwrap_or_default();
            let detail = move || row.with(|r| r.as_ref().map(Row::detail).unwrap_or_default());
            view()
                .px_4()
                .py_2()
                .gap_2()
                .flex_row()
                .items_center()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap_0p5()
                        .child(ui::group_heading(name).truncate())
                        .child(ui::caption(detail).truncate())
                        .child(ui::caption(context).truncate()),
                )
                .child((!picker).then(|| {
                    ui::sized_icon_button(ButtonSize::Sm, Icon::MailOpen, move || {
                        nsh_core::t!("attachments.find.original", name = name())
                    })
                    .on_press(move || {
                        if let Some(file) = row.get_untracked() {
                            close();
                            search
                                .center
                                .handle(super::Action::Original(file.source.message));
                        }
                    })
                }))
        },
    )
    .keys(move || {
        rows.with(|files| {
            files
                .iter()
                .map(|file| file.source.clone())
                .collect::<Vec<_>>()
        })
    })
    .estimated_item_size(px(82.0))
    .test_id("attachment-find-rows")
    .flex_1()
    .min_h(px(0.0));
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(view().px_4().py_2().child(ui::note(move || {
            nsh_core::t!(
                "attachments.find.summary",
                hits = hits,
                checked = count - skipped,
                skipped = skipped
            )
        })))
        .child(list)
        .child(ui::dialog_footer(
            view()
                .flex_1()
                .flex_row()
                .flex_wrap()
                .justify_end()
                .gap_2()
                .child(ui::button(Variant::Outline, tr("common.close")).on_press(close))
                .child((hits > 0 && hits < count).then(|| {
                    ui::button(Variant::Primary, tr("attachments.find.only"))
                        .on_press(move || rows.with(|rows| search.apply(rows)))
                })),
        ))
}
