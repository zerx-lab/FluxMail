//! A mouse drag across the rows selects the files it touches.

use std::collections::HashSet;

use nsh_core::prelude::*;

use super::Center;
use crate::ui::{
    BandRows,
    attachments::{Place, Row, Rows},
};

#[derive(Clone, Copy)]
pub(super) struct Band {
    center: Center,
    /// The rows still answer an earlier search: none is chosen from them.
    stale: Memo<bool>,
    picker: bool,
}

impl Band {
    pub(super) fn new(center: Center, stale: Memo<bool>, picker: bool) -> Self {
        Self {
            center,
            stale,
            picker,
        }
    }
}

impl BandRows for Band {
    type Id = Place;

    fn id_at(self, index: usize) -> Option<Place> {
        self.center
            .display
            .with_untracked(|d| d.get(index).map(Row::place))
    }

    fn busy(self) -> bool {
        self.stale.get_untracked()
    }

    fn base(self, additive: bool) -> HashSet<Place> {
        // In the picker a click adds to what is checked, and so does a band.
        if additive || self.picker {
            self.center
                .display
                .with_untracked(|d| d.choices.selection.places().collect())
        } else {
            HashSet::new()
        }
    }

    fn select(self, places: HashSet<Place>, anchor: Option<Place>) {
        self.center.pending.set(None);
        self.center.display.update(|d| {
            let selection = d.banded(&places);
            d.choices.anchor.clone_from(&anchor);
            d.set_selection(selection);
        });
        // As after a click, the arrows go on from where it started.
        if !self.picker
            && let Some(place) = anchor
        {
            self.center.cursor.focus(place);
        }
    }
}
