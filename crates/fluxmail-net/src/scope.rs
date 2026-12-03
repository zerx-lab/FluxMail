//! Which account the connections of the current thread belong to.
//!
//! An account's proxy overrides the global one, but a connector opens a
//! connection from a host name and a port alone. The engine therefore
//! names the account on the thread that works for it ([`Scope`]), and
//! [`Network`](crate::Network) reads the name when it routes a connection.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::Arc;

thread_local! {
    static CURRENT: RefCell<Vec<Arc<str>>> = const { RefCell::new(Vec::new()) };
}

/// The thread's connections belong to `key` until this is dropped. Scopes
/// nest; the innermost wins.
///
/// The guard belongs to the thread that made it.
#[must_use = "the scope ends when the guard is dropped"]
pub struct Scope {
    not_send: PhantomData<*const ()>,
}

impl Scope {
    pub(crate) fn enter(key: &str) -> Self {
        CURRENT.with_borrow_mut(|stack| stack.push(Arc::from(key)));
        Self {
            not_send: PhantomData,
        }
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        CURRENT.with_borrow_mut(|stack| drop(stack.pop()));
    }
}

/// The key of the innermost scope of this thread.
pub(crate) fn current() -> Option<Arc<str>> {
    CURRENT.with_borrow(|stack| stack.last().cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_nest_and_end_with_their_guard() {
        assert_eq!(current(), None);
        let outer = Scope::enter("1");
        assert_eq!(current().as_deref(), Some("1"));
        {
            let _inner = Scope::enter("2");
            assert_eq!(current().as_deref(), Some("2"));
        }
        assert_eq!(current().as_deref(), Some("1"));
        drop(outer);
        assert_eq!(current(), None);
    }

    #[test]
    fn a_scope_does_not_leak_to_other_threads() {
        let _scope = Scope::enter("1");
        let seen = std::thread::spawn(current).join().unwrap();
        assert_eq!(seen, None);
    }
}
