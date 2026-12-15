use fluxmail_proto::{MailboxColor, MailboxId};
use nsh_core::prelude::*;

use super::Panel;
use crate::{
    i18n::tr,
    store::Message,
    ui::{self, theme},
};

const PRESETS: [(&str, &str); 5] = [
    ("folder-red", "mailbox.manage.color_red"),
    ("folder-orange", "mailbox.manage.color_orange"),
    ("folder-green", "mailbox.manage.color_green"),
    ("folder-blue", "mailbox.manage.color_blue"),
    ("folder-purple", "mailbox.manage.color_purple"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Custom,
    Default,
    Preset(&'static str),
}

fn preset(color: &MailboxColor) -> Option<&'static str> {
    PRESETS
        .iter()
        .find_map(|&(token, _)| theme::folder_color_matches(token, color).then_some(token))
}

pub(in crate::pages::mail) fn indicator(color: Option<&MailboxColor>) -> Option<AdaptiveColor> {
    let color = color?;
    preset(color).and_then(theme::folder_swatch).or_else(|| {
        color
            .background
            .parse::<nsh_core::Hsla>()
            .ok()
            .map(Into::into)
    })
}

pub(super) fn editor(panel: Panel, id: MailboxId) -> impl IntoElement {
    let color = panel
        .store
        .managed_folder(id)
        .and_then(|folder| folder.color);
    let current = color.as_ref().map_or(Choice::Default, |color| {
        preset(color).map_or(Choice::Custom, Choice::Preset)
    });
    let selected = signal(current);
    let issue = signal(None::<Message>);
    let mut options = Vec::with_capacity(PRESETS.len() + 2);
    if current == Choice::Custom {
        let custom = ui::option(Choice::Custom, "mailbox.manage.color_custom");
        options.push(if let Some(swatch) = indicator(color.as_ref()) {
            custom.swatch(swatch)
        } else {
            custom
        });
    }
    options.push(ui::option(Choice::Default, "mailbox.manage.color_default"));
    options.extend(PRESETS.iter().map(|&(token, label)| {
        let option = ui::option(Choice::Preset(token), label);
        if let Some(swatch) = theme::folder_swatch(token) {
            option.swatch(swatch)
        } else {
            option
        }
    }));
    let submit = move || {
        let color = match selected.get_untracked() {
            Choice::Custom => return,
            Choice::Default => None,
            Choice::Preset(token) => {
                let Some(color) = theme::folder_color_value(token) else {
                    issue.set(Some(Message::MailOperation));
                    return;
                };
                Some(color)
            }
        };
        panel.save(issue, panel.store.color_folder(id, color));
    };
    panel.editor(
        ui::dialog_body()
            .gap_3()
            .child(ui::note(move || panel.folder_name(id)))
            .child(
                ui::choice(
                    "mailbox.manage.color_title",
                    options,
                    move || selected.get(),
                    move |next| {
                        selected.set(next);
                        issue.set(None);
                    },
                )
                .auto_focus()
                .disabled(move || panel.busy.get()),
            )
            .child(ui::note(tr("mailbox.manage.color_help"))),
        issue,
        "mailbox.manage.color_save",
        move || selected.get() == current || selected.get() == Choice::Custom,
        submit,
    )
}
