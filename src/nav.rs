//! The navigation stack's state: the pages open over the accounts page,
//! bottom to top. The app shell renders one page per route; the system's
//! back (iOS, Android) pops natively and [`Nav::truncate`] follows it.

use nsh_core::prelude::*;

/// A page that opens over the accounts page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Route {
    Appearance,
}

/// A `Copy` handle to the stack. [`provide_context`] it once, at the root;
/// pages take it with [`use_nav`].
#[derive(Clone, Copy)]
pub(crate) struct Nav {
    routes: Signal<Vec<Route>>,
}

/// The stack the root provided.
#[expect(
    clippy::expect_used,
    reason = "the root component provides the navigation before it builds any page"
)]
pub(crate) fn use_nav() -> Nav {
    use_context::<Nav>().expect("the root component provides the Nav")
}

impl Nav {
    pub(crate) fn new() -> Self {
        Self {
            routes: signal(Vec::new()),
        }
    }

    /// The routes over the first page, bottom to top (tracked).
    pub(crate) fn routes(self) -> Vec<Route> {
        self.routes.get()
    }

    /// Opens `route` on top, unless it is open already: a route is one
    /// page, and a double press must not push it twice.
    pub(crate) fn push(self, route: Route) {
        if self.routes.with_untracked(|routes| routes.contains(&route)) {
            return;
        }
        self.routes.update(|routes| routes.push(route));
    }

    /// Closes the top page.
    pub(crate) fn pop(self) {
        self.routes.update(|routes| {
            routes.pop();
        });
    }

    /// Keeps the bottom `depth` routes: the system popped the rest.
    pub(crate) fn truncate(self, depth: usize) {
        self.routes.update(|routes| routes.truncate(depth));
    }
}
