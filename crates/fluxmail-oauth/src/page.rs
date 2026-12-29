//! What the browser shows once it is back from the provider.
//!
//! Each page is self-contained: an external resource could leak the
//! redirect's code through a referrer, and the listener is gone by the time
//! the browser would ask it for an icon. Nothing from the request is ever on
//! a page.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

const MARK: &str = include_str!("../../../assets/icon/mark.svg");

/// The colors are those of the app's `theme.json`.
const STYLE: &str = "\
:root{color-scheme:light dark;--background:#F5F6F8;--foreground:#17181C;\
--muted:#5B5F69;--success:#137638;--destructive:#BB243B}\
@media(prefers-color-scheme:dark){:root{--background:#0E0F12;--foreground:#F2F2F4;\
--muted:#AAAAB4;--success:#4ADE80;--destructive:#FF8592}}\
body{margin:0;min-height:100vh;min-height:100dvh;display:grid;place-items:center;\
background:var(--background);color:var(--foreground);\
font:1rem/1.6 system-ui,sans-serif;text-align:center}\
main{box-sizing:border-box;width:100%;max-width:28rem;padding:2rem 1.5rem 12vh}\
svg{display:block;width:100%;height:100%}\
.mark{position:relative;width:4.5rem;height:4.5rem;margin:0 auto 1.75rem}\
.badge{position:absolute;right:-.5rem;bottom:-.5rem;width:1.75rem;height:1.75rem;\
border:.25rem solid var(--background);border-radius:50%;\
background:var(--background)}\
.done{color:var(--success)}.failed{color:var(--destructive)}\
.badge path{fill:none;stroke:var(--background);stroke-width:2.25;\
stroke-linecap:round;stroke-linejoin:round}\
h1{margin:0;font-size:1.5rem;line-height:1.3;font-weight:600;text-wrap:balance}\
p{margin:.5rem 0 0;color:var(--muted);text-wrap:pretty}";

#[derive(Clone, Copy)]
pub(crate) enum Page {
    /// The provider sent an authorization code. The app still has to redeem
    /// it, so the page does not claim that the account works.
    Authorized,
    /// The provider sent an error instead.
    Refused,
    /// The request is not the answer to the sign-in that waits.
    Unrelated,
}

impl Page {
    pub(crate) fn html(self, chinese: bool) -> String {
        let (title, text) = self.words(chinese);
        let lang = if chinese { "zh-CN" } else { "en" };
        let badge = match self {
            Self::Authorized => badge("done", "M6 10.5l2.75 2.75L14 7.5"),
            Self::Refused => badge("failed", "M7 7l6 6M13 7l-6 6"),
            Self::Unrelated => String::new(),
        };
        let icon = STANDARD.encode(MARK);
        format!(
            "<!doctype html><html lang=\"{lang}\"><head><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
             <meta name=\"color-scheme\" content=\"light dark\"><title>{title} - FluxMail</title>\
             <link rel=\"icon\" type=\"image/svg+xml\" href=\"data:image/svg+xml;base64,{icon}\">\
             <style>{STYLE}</style></head><body><main>\
             <div class=\"mark\" aria-hidden=\"true\">{MARK}{badge}</div>\
             <h1>{title}</h1><p>{text}</p></main></body></html>"
        )
    }

    fn words(self, chinese: bool) -> (&'static str, &'static str) {
        match (self, chinese) {
            (Self::Authorized, true) => ("授权已完成", "可以关闭此页面，回到刚才的应用。"),
            (Self::Authorized, false) => (
                "Authorization complete",
                "You can close this window and go back to the app.",
            ),
            (Self::Refused, true) => ("登录未完成", "可以关闭此页面，回到刚才的应用重试。"),
            (Self::Refused, false) => (
                "Sign-in did not complete",
                "You can close this window and try again in the app.",
            ),
            (Self::Unrelated, true) => (
                "此页面不属于当前登录",
                "请在最近打开的登录页面中继续，或回到应用重新登录。",
            ),
            (Self::Unrelated, false) => (
                "This page is not part of the current sign-in",
                "Continue on the sign-in page opened last, or start again in the app.",
            ),
        }
    }
}

fn badge(class: &str, path: &str) -> String {
    format!(
        "<div class=\"badge {class}\"><svg viewBox=\"0 0 20 20\">\
         <circle cx=\"10\" cy=\"10\" r=\"10\" fill=\"currentColor\"/><path d=\"{path}\"/></svg></div>"
    )
}

/// Whether the browser that sent `head` prefers Chinese.
pub(crate) fn prefers_chinese(head: &str) -> bool {
    head.lines()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("accept-language"))
        .is_some_and(|(_, languages)| languages.trim_start().starts_with("zh"))
}
