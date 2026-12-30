//! How the browser's answer reaches a sign-in: through the listener, or as an
//! address the host app caught or the person pasted.

use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{AuthError, AuthErrorKind, Interrupt};

use crate::error::invalid;
use crate::loopback::{Arrival, Loopback};
use crate::redirect::{self, NoCode};

/// The one answer a sign-in waits for.
pub(crate) struct WayBack {
    loopback: Loopback,
    /// What ties the answer to this sign-in.
    state: String,
    /// The answer was received: there is no more to wait for.
    finished: bool,
}

impl WayBack {
    pub(crate) fn new(loopback: Loopback, state: String) -> Self {
        Self {
            loopback,
            state,
            finished: false,
        }
    }

    /// Fails when the sign-in was cancelled or is over.
    fn ensure_open(&self) -> Result<(), AuthError> {
        if self.loopback.cancelled() {
            return Err(cancelled());
        }
        if self.finished {
            return Err(invalid("this sign-in is already over"));
        }
        Ok(())
    }

    fn finish(&mut self) {
        self.finished = true;
        self.loopback.close();
    }

    /// The code the browser brings within `timeout`.
    pub(crate) fn wait(&mut self, timeout: Duration) -> Result<String, AuthError> {
        self.ensure_open()?;
        match self.loopback.wait(timeout) {
            Arrival::Cancelled => Err(cancelled()),
            Arrival::TimedOut => Err(AuthError::new(
                AuthErrorKind::TimedOut,
                "timed out waiting for the browser to return to the app",
            )),
            Arrival::Answer(answer) => {
                // The listener ended with its answer; nothing else will come.
                self.finished = true;
                answer
            }
        }
    }

    /// The code in the address the browser was sent to.
    pub(crate) fn complete(&mut self, redirect_url: &str) -> Result<String, AuthError> {
        self.ensure_open()?;
        let query = redirect::query_of(redirect_url.trim())
            .ok_or_else(|| invalid("the redirect address carries no query"))?;
        match redirect::authorization_code(query, &self.state) {
            Ok(code) => {
                self.finish();
                Ok(code)
            }
            // The right address may still be pasted, or reach the listener.
            Err(NoCode::Unrelated(error)) => Err(error),
            Err(NoCode::Refused(error)) => {
                self.finish();
                Err(error)
            }
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        !self.finished && !self.loopback.cancelled()
    }

    pub(crate) fn interrupter(&self) -> Arc<dyn Interrupt> {
        self.loopback.interrupter()
    }
}

fn cancelled() -> AuthError {
    AuthError::new(AuthErrorKind::Denied, "the sign-in was cancelled")
}
