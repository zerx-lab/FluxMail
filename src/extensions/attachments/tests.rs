use super::*;
use crate::extensions::{ExtensionId, ensure_extensions};
use nsh_base::button;
use nsh_core::{Size, element::Root};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;
use std::time::Duration;

fn center(id: i64, busy: Signal<bool>, calls: Signal<usize>) -> AnyElement {
    let account = Some(AccountId::new(id));
    attachment_toolbar(
        computed(move || account),
        move || {
            Some(AttachmentFilter {
                account,
                query: format!("report-{id}"),
                ..Default::default()
            })
        },
        computed(move || calls.get() + 1),
        computed(move || u64::try_from(calls.get() + 1).unwrap() * 512),
        computed(move || busy.get()),
        move || calls.update(|count| *count += 1),
    )
}

#[component]
fn ToolbarHost() -> impl IntoElement {
    let extensions = ensure_extensions();
    let busy = signal(false);
    let open = signal(true);
    let first = signal(0);
    let second = signal(0);
    let retained = stored(Vec::<AttachmentContext>::new());
    let refused = signal(false);
    let revoked = signal(0);
    let id = ExtensionId::new("test.center");
    let token = extensions.register_slot(SlotId::AttachmentToolbar, id, 0, move || {
        let Some(context) = use_attachment_context() else {
            return text("Picker isolated").into_element();
        };
        let account = untracked(|| context.snapshot().unwrap().scope.unwrap());
        let nest = retained.with(|handles| {
            // Nest at most once, even if a broken picker inherits this context.
            let nest = account == AccountId::new(1) && handles.len() < 2;
            handles.push(context);
            nest
        });
        view()
            .child(text(move || {
                let state = context.snapshot().unwrap();
                format!(
                    "{} {} {} {} {}",
                    state.scope.unwrap(),
                    state.filter.unwrap().query,
                    state.selected,
                    state.selected_bytes,
                    state.busy,
                )
            }))
            .child(
                button()
                    .child(text(format!("Refresh {account}")))
                    .on_press(move || refused.set(!context.request_refresh())),
            )
            .child(nest.then(picker_toolbar))
            .into_element()
    });
    cleanup(move || drop(token));
    view()
        .flex_col()
        .child(dynamic(move || open.get().then(|| center(1, busy, first))))
        .child(center(2, busy, second))
        .child(text(move || {
            format!("Calls {} {}", first.get(), second.get())
        }))
        .child(text(move || format!("Refused {}", refused.get())))
        .child(
            button()
                .child(text("Toggle busy"))
                .on_press(move || busy.update(|value| *value = !*value)),
        )
        .child(
            button()
                .child(text("Close first"))
                .on_press(move || open.set(false)),
        )
        .child(button().child(text("Replace")).on_press(move || {
            extensions
                .register_slot(SlotId::AttachmentToolbar, id, 0, || text("Replacement"))
                .leak();
        }))
        .child(button().child(text("Check handles")).on_press(move || {
            revoked.set(retained.with(|handles| {
                handles
                    .iter()
                    .filter(|handle| handle.snapshot().is_none() && !handle.request_refresh())
                    .count()
            }));
        }))
        .child(text(move || format!("Revoked {}", revoked.get())))
}

#[test]
fn mounted_contributions_follow_only_their_center_and_expire_on_removal() {
    let dir = tempfile::tempdir().unwrap();
    let config = EngineConfig {
        viewport: Size::new(px(800.0), px(800.0)),
        data_dir: Some(dir.path().to_owned()),
        ..EngineConfig::new(crate::configure_root(Root::of::<ToolbarHost>()))
    };
    let mut app = Headless::start(config).unwrap();
    app.wait_for("Picker isolated").unwrap();
    app.wait_for("1 report-1 1 512 false").unwrap();
    app.wait_for("2 report-2 1 512 false").unwrap();
    app.press("Refresh 1").unwrap();
    app.wait_for("1 report-1 2 1024 false").unwrap();
    app.wait_for("Calls 1 0").unwrap();
    app.press("Toggle busy").unwrap();
    app.wait_for("2 report-2 1 512 true").unwrap();
    app.press("Refresh 2").unwrap();
    app.wait_for("Refused true").unwrap();
    assert!(app.shows("Calls 1 0"));
    app.press("Toggle busy").unwrap();
    app.wait_for("2 report-2 1 512 false").unwrap();

    app.press("Close first").unwrap();
    app.wait_for_gone("Refresh 1", Duration::from_secs(5))
        .unwrap();
    app.press("Check handles").unwrap();
    app.wait_for("Revoked 1").unwrap();
    assert!(app.shows("Refresh 2"));
    app.press("Replace").unwrap();
    app.wait_for("Replacement").unwrap();
    app.press("Check handles").unwrap();
    app.wait_for("Revoked 2").unwrap();
    assert!(app.shows("Calls 1 0"));
}
