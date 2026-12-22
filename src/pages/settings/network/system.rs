//! What "follow system" follows now: the proxy that was found and where, or
//! why connections are direct.

use std::rc::Rc;

use fluxmail_proto::{
    ProxyKind, SystemProxy, SystemProxyEntry, SystemProxyProblem, SystemProxySource,
};
use nsh_core::{prelude::*, t};

use super::Task;
use crate::{
    i18n::tr,
    store::Store,
    ui::{
        self, ButtonSize, Icon, Variant,
        reader::security::{Tone, fine_print, notice, notice_actions},
    },
};

/// The texts for what was found.
struct Summary {
    tone: Tone,
    title: String,
    details: Vec<String>,
    /// Whether a proxy entered by hand is the way out.
    offers_custom: bool,
}

impl Summary {
    fn of(found: &SystemProxy) -> Self {
        let Some((used, others)) = found.proxies.split_first() else {
            return Self::without_proxy(found);
        };
        let mut details = vec![match found.source {
            SystemProxySource::Environment => t!("network.system.from_environment"),
            SystemProxySource::Settings | SystemProxySource::None => {
                t!("network.system.from_settings")
            }
        }];
        if found.script_ignored {
            details.push(t!("network.system.script_beside"));
        }
        // The same address for several protocols is one proxy to a person.
        let unused: Vec<String> = others
            .iter()
            .filter(|other| (&other.host, other.port) != (&used.host, used.port))
            .map(name)
            .collect();
        if !unused.is_empty() {
            details.push(t!("network.system.unused", list = unused.join(", ")));
        }
        if !found.exceptions.is_empty() {
            details.push(t!(
                "network.system.exceptions",
                list = found.exceptions.join(", ")
            ));
        }
        Self {
            tone: Tone::Quiet,
            title: t!("network.system.used", proxy = name(used)),
            details,
            offers_custom: false,
        }
    }

    /// Connections are direct, or fail over an unusable variable.
    fn without_proxy(found: &SystemProxy) -> Self {
        let (tone, title, detail) = match &found.problem {
            Some(SystemProxyProblem::UnusableVariable(variable)) => (
                Tone::Alert,
                t!("network.system.unusable", variable = variable.as_str()),
                Some(t!("network.system.unusable_detail")),
            ),
            Some(SystemProxyProblem::Unreadable) => (
                Tone::Alert,
                t!("network.system.unreadable"),
                Some(t!("network.system.enter_proxy")),
            ),
            Some(SystemProxyProblem::Unsupported) => (
                Tone::Quiet,
                t!("network.system.unsupported"),
                Some(t!("network.system.enter_proxy")),
            ),
            None if found.script_ignored => (
                Tone::Alert,
                t!("network.system.script"),
                Some(t!("network.system.enter_proxy")),
            ),
            None => (
                Tone::Quiet,
                t!("network.system.none"),
                found
                    .detection_ignored
                    .then(|| t!("network.system.detection")),
            ),
        };
        Self {
            tone,
            title,
            details: detail.into_iter().collect(),
            offers_custom: found.problem.is_some() || found.script_ignored,
        }
    }
}

fn name(proxy: &SystemProxyEntry) -> String {
    let kind = match proxy.kind {
        ProxyKind::Socks5 => t!("network.proxy.kind.socks5"),
        ProxyKind::HttpConnect => t!("network.proxy.kind.http"),
        ProxyKind::Https => t!("network.proxy.kind.https"),
        ProxyKind::Socks4 => t!("network.proxy.kind.socks4"),
    };
    if proxy.host.contains(':') {
        format!("{kind} [{}]:{}", proxy.host, proxy.port)
    } else {
        format!("{kind} {}:{}", proxy.host, proxy.port)
    }
}

/// Reads the system's proxy when it appears and shows what was found;
/// `customize` leads to a proxy entered by hand.
pub(super) fn status(store: Store, customize: impl Fn() + 'static) -> impl IntoElement {
    let customize = Rc::new(customize);
    let reading = Task::new(store);
    let found = signal(None::<SystemProxy>);
    let read = move || {
        reading.run(store.system_proxy(), move |answer| found.set(Some(answer)));
    };
    read();
    let again = move || {
        ui::sized_button(
            Variant::Ghost,
            ButtonSize::Sm,
            tr("network.system.check_again"),
        )
        .busy(move || reading.busy())
        .disabled(move || reading.busy())
        .on_press(read)
    };
    view()
        .gap_2()
        .child(dynamic(move || {
            let summary = found.with(|found| found.as_ref().map(Summary::of))?;
            let customize = Rc::clone(&customize);
            let actions = notice_actions()
                .when(summary.offers_custom, move |row| {
                    row.child(
                        ui::sized_button(
                            Variant::Outline,
                            ButtonSize::Sm,
                            tr("network.system.use_custom"),
                        )
                        .on_press(move || customize()),
                    )
                })
                .child(again());
            Some(
                notice(
                    summary.tone,
                    match summary.tone {
                        Tone::Quiet => Icon::Globe,
                        Tone::Alert => Icon::ShieldAlert,
                    },
                    SharedString::from(summary.title),
                    view().gap_0p5().children(
                        summary
                            .details
                            .into_iter()
                            .map(|detail| fine_print(SharedString::from(detail))),
                    ),
                    actions,
                )
                .test_id("system-proxy")
                .into_element(),
            )
        }))
        .child(when(
            move || found.with(Option::is_none) && reading.busy(),
            || ui::note(tr("network.system.reading")),
        ))
        .child(reading.error_line())
        .child(when(
            move || found.with(Option::is_none) && reading.error.with(Option::is_some),
            move || view().flex_row().child(again()),
        ))
}
