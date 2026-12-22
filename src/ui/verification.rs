//! The two copy affordances share the same lifetime, clipboard feedback and
//! deadline check. They never inspect the raw or translated message.

use std::time::Duration;

use fluxmail_proto::VerificationCode;
use nsh_base::theme;
use nsh_core::{element::set_clipboard_text, prelude::*};

use super::{
    Icon,
    button::{CopyFeedback, CopyState, feedback_icon_button},
    motion::{FAST_MS, fade_in},
};
use crate::i18n::tr;

#[derive(Clone, Copy)]
pub(super) struct CodeCopy {
    code: Stored<String>,
    expires_at: Option<i64>,
    feedback: CopyFeedback<()>,
}

fn remaining(seconds: i64) -> Option<Duration> {
    let deadline = jiff::Timestamp::from_second(seconds).ok()?.as_millisecond();
    let now = jiff::SignedDuration::try_from_secs_f64(nsh_core::time::unix_ms() / 1000.0).ok()?;
    let now = jiff::Timestamp::from_duration(now).ok()?.as_millisecond();
    let millis = u64::try_from(deadline.checked_sub(now)?).ok()?;
    (millis > 0).then(|| Duration::from_millis(millis))
}

impl CodeCopy {
    pub(super) fn label(self) -> String {
        match self.feedback.state(()) {
            CopyState::Idle => nsh_core::t!("mail.reader.copy_verification_code"),
            CopyState::Copied => nsh_core::t!("common.copied"),
            CopyState::Failed => nsh_core::t!("common.copy_failed"),
        }
    }

    pub(super) fn glyph(self) -> Icon {
        match self.feedback.state(()) {
            CopyState::Idle => Icon::Copy,
            CopyState::Copied => Icon::Check,
            CopyState::Failed => Icon::CircleAlert,
        }
    }

    pub(super) fn copy(self) {
        if self.expires_at.is_some_and(|at| remaining(at).is_none()) {
            return;
        }
        let text = self.code.with(|value| value.clone());
        let done = self.feedback.begin(());
        spawn(async move {
            done(CopyState::from_clipboard_write(
                set_clipboard_text(text).await,
            ));
        });
    }
}

pub(super) fn while_valid<E: IntoElement + 'static>(
    code: VerificationCode,
    render: impl Fn(CodeCopy) -> E + 'static,
) -> impl IntoElement {
    let valid = signal(true);
    if let Some(at) = code.expires_at {
        if let Some(delay) = remaining(at) {
            set_timeout(delay, move || valid.set(false));
        } else {
            valid.set(false);
        }
    }
    let action = CodeCopy {
        code: stored(code.code),
        expires_at: code.expires_at,
        feedback: CopyFeedback::new(),
    };
    when(valid, move || render(action))
}

pub(super) fn card(code: VerificationCode, narrow: Signal<bool>) -> impl IntoElement {
    while_valid(code, move |action| {
        let value = action.code.with(|value| SharedString::from(value.clone()));
        view()
            .test_id("reader-verification-code")
            .flex_row()
            .items_center()
            .gap_x_2()
            .px_2()
            .py_1()
            .rounded(move || theme().radius)
            .bg(move || theme().muted)
            .when(!reduce_motion(), |card| {
                card.bind_motion(&motion().entering(fade_in(FAST_MS)))
            })
            .child(when(
                move || !narrow.get(),
                || {
                    text(tr("mail.reader.verification_code"))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().muted_foreground)
                },
            ))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        text(value.clone())
                            .label(value)
                            .font_family("monospace")
                            .text_xl()
                            .style_when(narrow, |s| s.text_base())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(move || theme().foreground),
                    )
                    .child(
                        feedback_icon_button(move || action.glyph(), move || action.label())
                            .test_id("reader-copy-verification-code")
                            .on_press(move || action.copy()),
                    ),
            )
    })
}

#[cfg(test)]
mod tests {
    use nsh_core::{
        Size,
        element::desktop::window as app_window,
        platform::{Idiom, Languages, Locale, Os},
    };
    use nsh_engine::{EngineConfig, Root};
    use nsh_testing::Headless;

    use super::*;

    #[component]
    fn CodeFixture() -> impl IntoElement {
        if is_desktop() {
            app_window().id("main").content(code_content).into_element()
        } else {
            code_content().into_element()
        }
    }

    fn code_content() -> impl IntoElement {
        let selected = signal("");
        let privacy = crate::ui::reader::remote_content_banner(
            2,
            1,
            0,
            || false,
            true,
            true,
            move || selected.set("inspect"),
            move || selected.set("once"),
            move || selected.set("always"),
        );
        view()
            .flex_1()
            .child(text(move || SharedString::from(selected.get())))
            .child(crate::ui::reader::notice_row(
                Some(privacy.into_element()),
                Some(VerificationCode {
                    code: "01aB23X9".into(),
                    expires_at: None,
                }),
            ))
    }

    #[test]
    fn longest_code_and_copy_stay_together_in_a_narrow_reader() {
        for (width, os, locale, name) in [
            (560.0, Os::MacOs, "zh-Hans-CN", "复制验证码"),
            (200.0, Os::Android, "en-US", "Copy verification code"),
        ] {
            let mut config = EngineConfig {
                viewport: Size::new(px(width), px(200.0)),
                ..EngineConfig::new(
                    Root::of::<CodeFixture>().translations(crate::i18n::translations()),
                )
            };
            config.environment.os = os;
            if os == Os::MacOs {
                config.environment.idiom = Idiom::Desktop;
            }
            config.environment.locale = Locale::parse(locale).unwrap();
            config.environment.locale_settings.languages = Languages::parse([locale]).unwrap();
            let mut app = Headless::start(config).unwrap();
            let copy = format!("role:button[{name}]");
            app.wait_for(&copy).unwrap();
            let screen = app.screen();
            let strip = screen
                .layout("id:reader-verification-code")
                .unwrap()
                .unwrap()
                .bounds;
            let code = screen.layout("text:01aB23X9").unwrap().unwrap().bounds;
            let button = screen.layout(&copy).unwrap().unwrap().bounds;
            assert_eq!(strip.origin.x + strip.size.width, px(width));
            let privacy = screen
                .layout("id:reader-privacy-bar")
                .unwrap()
                .unwrap()
                .bounds;
            assert!(privacy.origin.x + privacy.size.width <= strip.origin.x);
            assert_eq!(privacy.origin.y, strip.origin.y);
            assert_eq!(privacy.size.height, strip.size.height);
            assert!(code.origin.x + code.size.width <= button.origin.x);
            assert!(button.origin.x + button.size.width <= strip.origin.x + strip.size.width);
            assert!((code.center().y.0 - button.center().y.0).abs() < 1.0);
            if os == Os::MacOs {
                assert!(strip.size.width < px(width / 2.0));
                assert!(strip.size.height <= px(44.0));
                for (label, result) in [
                    ("查看源内容", "inspect"),
                    ("仅本次显示", "once"),
                    ("始终允许", "always"),
                ] {
                    let selector = format!("role:button[{label}]");
                    let action = app.screen().layout(&selector).unwrap().unwrap().bounds;
                    assert!(action.origin.x >= privacy.origin.x);
                    assert!(
                        action.origin.x + action.size.width
                            <= privacy.origin.x + privacy.size.width
                    );
                    app.press(&selector).unwrap();
                    app.wait_for(result).unwrap();
                }
                app.press(&copy).unwrap();
                app.wait_for("role:button[已复制]").unwrap();
                assert_eq!(app.screen().clipboard(), Some("01aB23X9"));
            } else {
                assert!(button.size.width >= px(48.0) && button.size.height >= px(48.0));
            }
        }
    }
}
