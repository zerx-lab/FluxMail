//! Where the person left the mail window's columns on this device: the
//! widths they dragged the sidebar and the message list to. Kept in NSH's
//! storage (`nsh_core::storage`) beside the preferences, never in the mail
//! engine. The window's own size, place and mode NSH keeps itself
//! (`restore_bounds` on the window).

use nsh_core::{prelude::*, storage::Storage};
use serde::{Deserialize, Serialize};

/// The storage key of the saved widths (JSON).
const KEY: &str = "fluxmail.columns";

/// The widths of the columns before the reading pane, in points: `None`
/// for one the person has not resized, which opens at the app's default.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ColumnWidths {
    pub(crate) sidebar: Option<f32>,
    pub(crate) list: Option<f32>,
}

impl ColumnWidths {
    /// The same widths without the ones no column can take (a hand-edited
    /// or damaged file): those open at the default again.
    fn sanitized(self) -> Self {
        let usable = |width: Option<f32>| width.filter(|w| w.is_finite() && *w > 0.0);
        Self {
            sidebar: usable(self.sidebar),
            list: usable(self.list),
        }
    }
}

/// A `Copy` handle to the saved column widths. The mail window loads it
/// when it opens and is its only owner.
#[derive(Clone, Copy)]
pub(crate) struct ColumnLayout {
    widths: Signal<ColumnWidths>,
}

impl ColumnLayout {
    /// The saved widths, or none where nothing (or nothing readable) is
    /// saved.
    pub(crate) fn load() -> Self {
        let saved = Storage::get_item(KEY)
            .and_then(|json| {
                serde_json::from_str::<ColumnWidths>(&json)
                    .inspect_err(|error| log::warn!("column widths: {error}; using the defaults"))
                    .ok()
            })
            .unwrap_or_default();
        Self {
            widths: signal(saved.sanitized()),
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
        let saved: ColumnWidths = serde_json::from_str(r#"{"sidebar":-4,"list":0}"#).unwrap();
        assert_eq!(saved.sanitized(), ColumnWidths::default());
        let saved: ColumnWidths = serde_json::from_str(r#"{"sidebar":280.5}"#).unwrap();
        assert_eq!(
            saved.sanitized(),
            ColumnWidths {
                sidebar: Some(280.5),
                list: None
            }
        );
    }
}
