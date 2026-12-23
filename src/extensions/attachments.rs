//! The native toolbar capability stays outside the serializable `SlotContext`.

use std::rc::Rc;

use fluxmail_proto::{AccountId, AttachmentFilter};
use nsh_core::prelude::*;

use super::{SlotContext, SlotId, use_extensions};

/// Read-only metadata from one attachment center, with no file or lease handles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentSnapshot {
    /// `None` searches across accounts.
    pub scope: Option<AccountId>,
    /// `None` while the current search is invalid.
    pub filter: Option<AttachmentFilter>,
    pub selected: usize,
    pub selected_bytes: u64,
    pub busy: bool,
}

pub(super) struct Center {
    scope: Memo<Option<AccountId>>,
    filter: Box<dyn Fn() -> Option<AttachmentFilter>>,
    selected: Memo<usize>,
    bytes: Memo<u64>,
    busy: Memo<bool>,
    refresh: Box<dyn Fn()>,
}

pub(super) type Source = Rc<Center>;

/// A handle for one mounted toolbar contribution. Removing or replacing the
/// contribution revokes it even if the underlying center remains open.
#[derive(Clone, Copy)]
pub struct AttachmentContext(Stored<Source>);

impl AttachmentContext {
    /// Reactively reads the center's metadata. Returns `None` after unmount.
    pub fn snapshot(self) -> Option<AttachmentSnapshot> {
        self.0.try_with(|center| AttachmentSnapshot {
            scope: center.scope.get(),
            filter: (center.filter)(),
            selected: center.selected.get(),
            selected_bytes: center.bytes.get(),
            busy: center.busy.get(),
        })
    }

    /// Dispatches the owning center's refresh action unless busy or unmounted.
    /// `true` means dispatched, not that the asynchronous refresh succeeded.
    pub fn request_refresh(self) -> bool {
        let Some(center) = self.0.try_with(|source| Rc::clone(source)) else {
            return false;
        };
        if untracked(|| center.busy.get()) {
            return false;
        }
        (center.refresh)();
        true
    }
}

#[derive(Clone, Copy)]
struct Toolbar(Option<AttachmentContext>);

/// Call inside a registered [`SlotId::AttachmentToolbar`] renderer. A picker
/// never grants access, even if that picker was opened inside a center slot.
pub fn use_attachment_context() -> Option<AttachmentContext> {
    use_context::<Toolbar>()?.0
}

// Bind to the keyed slot entry's owner, not the page or the registration.
pub(super) fn provide(source: Option<Source>) {
    provide_context(Toolbar(
        source.map(|source| AttachmentContext(stored(source))),
    ));
}

pub(crate) fn attachment_toolbar(
    scope: Memo<Option<AccountId>>,
    filter: impl Fn() -> Option<AttachmentFilter> + 'static,
    selected: Memo<usize>,
    bytes: Memo<u64>,
    busy: Memo<bool>,
    refresh: impl Fn() + 'static,
) -> AnyElement {
    let slot = SlotId::AttachmentToolbar;
    use_extensions().render_scoped_slot(
        slot,
        move || SlotContext::plain(slot.key()),
        Some(Rc::new(Center {
            scope,
            filter: Box::new(filter),
            selected,
            bytes,
            busy,
            refresh: Box::new(refresh),
        })),
    )
}

pub(crate) fn picker_toolbar() -> AnyElement {
    use_extensions().render_slot(SlotId::AttachmentToolbar)
}

#[cfg(test)]
mod tests;
