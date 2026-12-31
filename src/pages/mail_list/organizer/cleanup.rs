//! Temporary limits narrow the existing protected review. Applying them
//! never selects a row or deletes anything.
use super::{Center, Filter};
use crate::{
    i18n::tr,
    ui::{self, Variant},
};
use fluxmail_proto::{CleanupCriteria, CleanupFilter};
use nsh_core::prelude::*;

const MB: u32 = 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(super) struct Limits {
    megabytes: Option<u32>,
    days: Option<u32>,
    files: bool,
    lists: bool,
}

impl Limits {
    fn from_preset(filter: Filter) -> Self {
        let mut initial = Self::default();
        match filter {
            Filter::Custom(limits) => return limits,
            Filter::Large => initial.megabytes = Some(5),
            Filter::Old => initial.days = Some(365),
            Filter::Files => initial.files = true,
            Filter::Lists => initial.lists = true,
            _ => {}
        }
        initial
    }

    pub(super) fn filter(self, now: i64) -> CleanupFilter {
        CleanupFilter::Matching(CleanupCriteria {
            minimum_bytes: self.megabytes.map(|mb| mb.saturating_mul(MB)),
            before: self
                .days
                .map(|days| now.saturating_sub(i64::from(days) * 86_400)),
            with_files: self.files,
            subscriptions: self.lists,
        })
    }

    pub(super) fn summary(self) -> String {
        let mut parts = Vec::new();
        if let Some(mb) = self.megabytes {
            parts.push(nsh_core::t!("organizer.cleanup.size", count = mb));
        }
        if let Some(days) = self.days {
            parts.push(if days == 1 {
                nsh_core::t!("organizer.cleanup.age_one")
            } else {
                nsh_core::t!("organizer.cleanup.age", count = days)
            });
        }
        if self.files {
            parts.push(nsh_core::t!("mail.smart.attachments"));
        }
        if self.lists {
            parts.push(nsh_core::t!("organizer.subscriptions"));
        }
        parts.join(" · ")
    }
}

fn number(value: &str, max: u32, error: &'static str) -> Result<Option<u32>, &'static str> {
    let text = value.trim();
    if text.is_empty() {
        return Ok(None);
    }
    text.parse::<u32>()
        .ok()
        .filter(|n| (1..=max).contains(n))
        .map(Some)
        .ok_or(error)
}

pub(super) fn dialog(state: Center) -> impl IntoElement {
    when(
        move || state.customizing.get(),
        move || untracked(|| form(state)),
    )
}

fn form(state: Center) -> impl IntoElement {
    let limits = Limits::from_preset(state.filter.get_untracked());
    let field = |n: Option<u32>| signal(n.map(|x| x.to_string()).unwrap_or_default());
    let size = field(limits.megabytes);
    let age = field(limits.days);
    let files = signal(limits.files);
    let lists = signal(limits.lists);
    let issue = signal(None::<&'static str>);
    let close = move || state.customizing.set(false);
    let parse = move || {
        let limits = Limits {
            megabytes: number(&size.get(), u32::MAX / MB, "organizer.cleanup.invalid_size")?,
            days: number(&age.get(), 36_500, "organizer.cleanup.invalid_age")?,
            files: files.get(),
            lists: lists.get(),
        };
        if limits == Limits::default() {
            return Err("organizer.cleanup.missing");
        }
        Ok(limits)
    };
    let apply = move || {
        if state.busy.get_untracked() {
            return;
        }
        match untracked(parse) {
            Ok(limits) => batch(|| {
                state.filter.set(Filter::Custom(limits));
                state.search();
                close();
            }),
            Err(key) => issue.set(Some(key)),
        }
    };
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .child(ui::dialog_title(tr("organizer.cleanup.title"), close))
        .child(
            scroll()
                .style_when(ui::is_compact, |s| s.flex_1().min_h(px(0.0)))
                .style_when(|| !ui::is_compact(), |s| s.max_h(px(440.0)))
                .child(
                    ui::dialog_body()
                        .gap_3()
                        .child(ui::note(tr("organizer.cleanup.hint")))
                        .child(
                            ui::form()
                                .row(
                                    ui::text_field("organizer.cleanup.minimum", size)
                                        .inline()
                                        .auto_focus()
                                        .on_edit(move || issue.set(None))
                                        .on_submit(apply),
                                )
                                .row(
                                    ui::text_field("organizer.cleanup.older", age)
                                        .inline()
                                        .on_edit(move || issue.set(None))
                                        .on_submit(apply),
                                )
                                .row(ui::switch_row(
                                    "organizer.cleanup.files",
                                    None,
                                    move || files.get(),
                                    move |v| {
                                        files.set(v);
                                        issue.set(None);
                                    },
                                ))
                                .row(ui::switch_row(
                                    "organizer.cleanup.lists",
                                    None,
                                    move || lists.get(),
                                    move |v| {
                                        lists.set(v);
                                        issue.set(None);
                                    },
                                ))
                                .footer(tr("organizer.storage.hint")),
                        )
                        .child(dynamic(move || {
                            issue
                                .get()
                                .map(|key| ui::inline_error(tr(key)).into_element())
                        })),
                ),
        )
        .child(ui::dialog_footer(
            view()
                .flex_row()
                .flex_1()
                .justify_end()
                .gap_2()
                .child(ui::button(Variant::Outline, tr("common.cancel")).on_press(close))
                .child(ui::button(Variant::Primary, tr("organizer.cleanup.apply")).on_press(apply)),
        ));
    ui::modal(
        tr("organizer.cleanup.title"),
        ui::FORM_DIALOG_WIDTH,
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_limits_reject_incomplete_values_and_do_not_round_down() {
        for invalid in ["0", "-1", "1.2", "4096", "4294967296000"] {
            assert!(number(invalid, u32::MAX / MB, "bad").is_err());
        }
        assert_eq!(number("  ", 1, "bad"), Ok(None));
        assert_eq!(number(" 4095 ", u32::MAX / MB, "bad"), Ok(Some(4095)));
        let limits = Limits {
            megabytes: Some(10),
            days: Some(90),
            files: true,
            lists: true,
        };
        let filter = limits.filter(10_000_000).criteria();
        assert_eq!(filter.minimum_bytes, Some(10 * MB));
        assert_eq!(filter.before, Some(2_224_000));
        assert!(filter.with_files && filter.subscriptions);
    }
}
