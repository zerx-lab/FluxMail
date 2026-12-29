//! The codes FluxMail sends by email: the field one is typed in, and the
//! button beside it that has one sent.

use std::time::Duration;

use nsh_core::prelude::*;

use crate::{
    store::{Cloud, CloudFailure, CodeFor},
    ui::{self, Variant},
};

/// How long the service lets the next code to an address wait.
const PAUSE: u32 = 60;

/// The least width of the button, which fits its longest label: the field
/// beside it must not move as the seconds pass.
const SEND_WIDTH: f32 = 124.0;

#[derive(Clone, PartialEq, Eq)]
struct Sent {
    to: String,
    /// The seconds until another can be sent there.
    wait: u32,
}

/// The codes for one purpose. It outlives the dialog that asks for them: one
/// that is opened again still knows of the code that is on its way.
#[derive(Clone, Copy)]
pub(super) struct Codes {
    cloud: Cloud,
    sent: Signal<Option<Sent>>,
    sending: Signal<bool>,
}

impl Codes {
    pub(super) fn new(cloud: Cloud) -> Self {
        let sent = signal(None::<Sent>);
        effect(move || {
            if sent.with(|sent| sent.as_ref().is_some_and(|sent| sent.wait > 0)) {
                spawn(async move {
                    timer(Duration::from_secs(1)).await;
                    sent.update(|sent| {
                        if let Some(sent) = sent {
                            sent.wait = sent.wait.saturating_sub(1);
                        }
                    });
                });
            }
        });
        Self {
            cloud,
            sent,
            sending: signal(false),
        }
    }

    /// Whether one is being sent (tracked).
    pub(super) fn sending(self) -> bool {
        self.sending.get()
    }

    /// How long another one to `address` has to wait, in seconds, or `None`
    /// before the first (tracked).
    pub(super) fn wait(self, address: &str) -> Option<u32> {
        self.sent.with(|sent| {
            sent.as_ref()
                .filter(|sent| sent.to == address)
                .map(|sent| sent.wait)
        })
    }

    pub(super) fn send(
        self,
        what: CodeFor,
        to: String,
        done: impl FnOnce(Result<(), CloudFailure>) + 'static,
    ) {
        if self.sending.get_untracked() {
            return;
        }
        self.sending.set(true);
        self.cloud.send_code(what, move |result| {
            batch(|| {
                self.sending.try_set(false);
                if result.is_ok() {
                    self.sent.try_set(Some(Sent { to, wait: PAUSE }));
                }
                done(result);
            });
        });
    }

    /// The field that takes the code sent to `address` (tracked), and the
    /// button that sends it with `send`.
    pub(super) fn field(
        self,
        label: &'static str,
        code: Signal<String>,
        address: impl Fn() -> String + Copy + 'static,
        send: impl Fn() + 'static,
    ) -> ui::TextField {
        let wait = move || self.wait(&address());
        let button = ui::button(Variant::Outline, move || match wait() {
            None => nsh_core::t!("cloud.code.send"),
            Some(0) => nsh_core::t!("cloud.code.again"),
            Some(seconds) => nsh_core::t!("cloud.code.wait", seconds = seconds),
        })
        .flex_shrink(0.0)
        .min_w(move || px(SEND_WIDTH * font_scale().max(1.0)))
        .busy(move || self.sending())
        .disabled(move || {
            self.cloud.busy() || address().is_empty() || wait().is_some_and(|wait| wait > 0)
        })
        .on_press(send);
        ui::text_field(label, code).digits().beside(button)
    }
}

/// The code as typed or pasted, without spaces.
pub(super) fn typed(code: Signal<String>) -> String {
    code.with_untracked(|code| code.split_whitespace().collect())
}
