//! Where the person left the columns and which desktop mail layout they use.
//! Kept in NSH's storage (`nsh_core::storage`) beside the preferences. NSH
//! keeps the window's own bounds through `restore_bounds`.

use nsh_core::{prelude::*, storage::Storage};
use serde::{Deserialize, Serialize};

const KEY: &str = "fluxmail.columns";
const MAIL_LIST_ONLY_KEY: &str = "fluxmail.mailListOnly";

/// The widths of the columns before the reading pane, in points, and the
/// share of a split reading pane its start side takes: `None` for one the
/// person has not resized, which opens at the app's default.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ColumnWidths {
    pub(crate) sidebar: Option<f32>,
    pub(crate) list: Option<f32>,
    pub(crate) split: Option<f32>,
}

impl ColumnWidths {
    /// The same widths without the ones no column can take (a hand-edited
    /// or damaged file): those open at the default again.
    fn sanitized(self) -> Self {
        let usable = |width: Option<f32>| width.filter(|w| w.is_finite() && *w > 0.0);
        Self {
            sidebar: usable(self.sidebar),
            list: usable(self.list),
            split: self
                .split
                .filter(|share| share.is_finite() && *share > 0.0 && *share < 1.0),
        }
    }
}

/// A `Copy` handle to the desktop window's saved widths and mail layout.
#[derive(Clone, Copy)]
pub(crate) struct ColumnLayout {
    widths: Signal<ColumnWidths>,
    mail_list_only: Signal<bool>,
}

impl ColumnLayout {
    /// The saved widths and mail layout. An unset layout opens split.
    pub(crate) fn load() -> Self {
        let saved = Storage::get_item(KEY)
            .and_then(|json| {
                serde_json::from_str::<ColumnWidths>(&json)
                    .inspect_err(|error| log::warn!("column widths: {error}; using the defaults"))
                    .ok()
            })
            .unwrap_or_default();
        let mail_list_only =
            Storage::get_item(MAIL_LIST_ONLY_KEY).is_some_and(|mode| mode == "true");
        Self {
            widths: signal(saved.sanitized()),
            mail_list_only: signal(mail_list_only),
        }
    }

    /// Whether desktop mail shows only its message list beside the sidebar (tracked).
    pub(crate) fn mail_list_only(self) -> bool {
        self.mail_list_only.get()
    }

    pub(crate) fn set_mail_list_only(self, list_only: bool) {
        if self.mail_list_only.get_untracked() == list_only {
            return;
        }
        self.mail_list_only.set(list_only);
        if let Err(error) = Storage::set_item(MAIL_LIST_ONLY_KEY, list_only.to_string()) {
            log::warn!("mail layout: not saved: {error:?}");
        }
    }

    /// The widths (tracked).
    pub(crate) fn widths(self) -> ColumnWidths {
        self.widths.get()
    }

    /// Keeps `widths`, the ones the person left the columns at, unless
    /// they are the ones kept already.
    pub(crate) fn set_widths(self, widths: ColumnWidths) {
        let widths = widths.sanitized();
        if self.widths.with_untracked(|current| *current == widths) {
            return;
        }
        self.widths.set(widths);
        match serde_json::to_string(&widths) {
            Ok(json) => {
                if let Err(error) = Storage::set_item(KEY, json) {
                    log::warn!("column widths: not saved: {error:?}");
                }
            }
            Err(error) => log::warn!("column widths: not saved: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_no_column_can_take_open_at_the_default() {
        let saved: ColumnWidths =
            serde_json::from_str(r#"{"sidebar":-4,"list":0,"split":1.5}"#).unwrap();
        assert_eq!(saved.sanitized(), ColumnWidths::default());
        let saved: ColumnWidths = serde_json::from_str(r#"{"sidebar":280.5,"split":0.4}"#).unwrap();
        assert_eq!(
            saved.sanitized(),
            ColumnWidths {
                sidebar: Some(280.5),
                list: None,
                split: Some(0.4),
            }
        );
    }
}
