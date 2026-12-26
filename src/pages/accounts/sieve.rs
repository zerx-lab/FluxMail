//! The filter scripts (Sieve) an account's server runs on incoming mail, for
//! people who write their own.
//!
//! A server takes a script's text, whether it runs and its name one at a
//! time, and other apps change the same scripts. So a change first reads the
//! scripts again and stops when they are not as the editor last saw them,
//! and each step that succeeds counts as seen: trying again goes on from
//! there.

use fluxmail_proto::{Account, SieveScript};
use nsh_base::{Editor, EditorApi, EditorDiagnostic, EditorPosition, EditorRange, editor, theme};
use nsh_core::prelude::*;

use super::{
    guard::{Guard, error_line},
    shell::{server_view, tool_dialog},
};
use crate::{
    i18n::tr,
    store::{Message, SieveList, SieveRefusal, Store},
    ui::{self, Icon, Variant},
};

/// How the scripts FluxMail writes from the filter rules begin.
const OWN_HEADER: &str = "# FluxMail rules";

/// Whether FluxMail wrote `script` from the account's filter rules.
fn holds_rules(script: &SieveScript) -> bool {
    script.content.trim_start().starts_with(OWN_HEADER)
}

/// What the editor last saw on the server.
#[derive(Debug, Clone, Default, PartialEq)]
struct Seen {
    /// The script being edited; `None` while the server has none.
    script: Option<SieveScript>,
    /// The name of the script the server ran.
    running: Option<String>,
}

impl Seen {
    fn of(script: Option<SieveScript>, scripts: &[SieveScript]) -> Self {
        Self {
            script,
            running: scripts
                .iter()
                .find(|script| script.active)
                .map(|script| script.name.clone()),
        }
    }
}

/// How the scripts of the server compare with what the editor last saw.
#[derive(Debug, PartialEq)]
enum Found {
    /// Nothing the change would undo: the scripts as they are now.
    Same(Seen),
    /// Somebody else changed them.
    Changed(Seen),
    /// Another script has the name.
    Taken,
}

/// Compares `scripts` with `seen` before `next` is stored. What already is
/// as `next` wants it is no conflict: an earlier try got that far without
/// hearing back.
fn compare(seen: &Seen, scripts: &[SieveScript], next: &SieveScript) -> Found {
    let called = |name: &str| scripts.iter().find(|script| script.name == name);
    let stored = |script: &&SieveScript| script.content == next.content;
    let now = match &seen.script {
        None => match called(&next.name) {
            Some(script) if !stored(&script) => return Found::Taken,
            found => found,
        },
        Some(old) => {
            let found = called(&old.name).or_else(|| called(&next.name).filter(stored));
            let Some(now) = found else {
                return Found::Changed(Seen::of(None, scripts));
            };
            if now.name != next.name && called(&next.name).is_some() {
                return Found::Taken;
            }
            let text = now.content == old.content || stored(&now);
            let runs = now.active == old.active || now.active == next.active;
            if !text || !runs {
                return Found::Changed(Seen::of(Some(now.clone()), scripts));
            }
            Some(now)
        }
    };
    let current = Seen::of(now.cloned(), scripts);
    // Starting this script stops the one that runs: it has to be the one
    // the person knew about.
    let starts = next.active && now.is_none_or(|script| !script.active);
    if starts && current.running.is_some() && current.running != seen.running {
        return Found::Changed(current);
    }
    Found::Same(current)
}

/// A part of a save that is done although a later one failed.
#[derive(Clone, Copy, PartialEq)]
enum Step {
    Content,
    Started,
    Stopped,
}

impl Step {
    fn label(self) -> &'static str {
        match self {
            Self::Content => "accounts.sieve.done_content",
            Self::Started => "accounts.sieve.done_started",
            Self::Stopped => "accounts.sieve.done_stopped",
        }
    }
}

/// What the person asked for when the scripts turned out to have changed.
#[derive(Clone, Copy, PartialEq)]
enum Action {
    Save,
    Delete,
}

#[derive(Clone, PartialEq)]
struct Conflict {
    action: Action,
    /// What differs, in words.
    text: &'static str,
    now: Seen,
}

impl Conflict {
    fn new(action: Action, seen: &Seen, now: Seen) -> Self {
        let text = match (&seen.script, &now.script) {
            (Some(_), None) => "accounts.sieve.gone",
            (Some(old), Some(script)) if old.content != script.content => {
                "accounts.sieve.text_changed"
            }
            _ => "accounts.sieve.run_changed",
        };
        Self { action, text, now }
    }
}

/// Why a change ended early.
enum Halt {
    /// Somebody else changed the scripts.
    Changed(Conflict),
    /// The server refused `step` (what failed, in words; `None` when
    /// nothing was changed).
    Refused {
        step: Option<&'static str>,
        refusal: SieveRefusal,
    },
}

impl Halt {
    fn at(step: &'static str) -> impl FnOnce(Message) -> Self {
        move |message| Self::Refused {
            step: Some(step),
            refusal: message.into(),
        }
    }
}

impl<T: Into<SieveRefusal>> From<T> for Halt {
    fn from(refusal: T) -> Self {
        Self::Refused {
            step: None,
            refusal: refusal.into(),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    List,
    /// Counts the editors opened, so that each starts afresh.
    Edit(u32),
}

#[derive(Clone, Copy)]
struct Panel {
    store: Store,
    scripts: SieveList,
    mode: Signal<Mode>,
    opened: Stored<u32>,
    /// What the editor compares the server with.
    seen: Signal<Seen>,
    /// The name the last script was stored under, for the server's warnings.
    stored_as: Signal<Option<String>>,
    dirty: Signal<bool>,
    busy: Signal<bool>,
    error: Signal<Option<Message>>,
    /// The line (from 1) the server stopped at.
    line: Signal<Option<usize>>,
    /// What a save that failed got done, and what failed.
    done: Signal<Vec<Step>>,
    failed: Signal<Option<&'static str>>,
    conflict: Signal<Option<Conflict>>,
}

impl Panel {
    fn clear_outcome(self) {
        self.error.set(None);
        self.line.set(None);
        self.failed.set(None);
        self.conflict.set(None);
    }

    fn show_list(self) {
        batch(|| {
            self.clear_outcome();
            self.done.set(Vec::new());
            self.dirty.set(false);
            self.mode.set(Mode::List);
        });
    }

    fn open(self, seen: Seen) {
        let count = self.opened.get().wrapping_add(1);
        self.opened.replace(count);
        batch(|| {
            self.clear_outcome();
            self.done.set(Vec::new());
            self.dirty.set(false);
            self.seen.set(seen);
            self.mode.set(Mode::Edit(count));
        });
    }

    fn edited(self) {
        batch(|| {
            self.dirty.set(true);
            self.done.set(Vec::new());
            self.clear_outcome();
        });
    }

    /// Runs a change, then shows the list; `Ok(false)` was called off.
    /// `refused` runs when the server named the line it stopped at.
    fn change(
        self,
        change: impl Future<Output = Result<bool, Halt>> + 'static,
        refused: impl FnOnce(usize) + 'static,
    ) {
        if self.busy.get_untracked() {
            return;
        }
        batch(|| {
            self.busy.set(true);
            self.clear_outcome();
        });
        self.store.run_operation(async move {
            let result = change.await;
            let open = self.busy.try_set(false);
            match result {
                Ok(true) if open => self.show_list(),
                Ok(_) => {}
                Err(Halt::Changed(conflict)) if open => self.conflict.set(Some(conflict)),
                Err(Halt::Changed(conflict)) => self
                    .store
                    .report("notifications.sieve", Message::Label(conflict.text)),
                Err(Halt::Refused { step, refusal }) if open => {
                    batch(|| {
                        self.failed.set(step);
                        self.error.set(Some(refusal.message));
                        self.line.set(refusal.line);
                    });
                    if let Some(line) = refusal.line {
                        refused(line);
                    }
                }
                Err(Halt::Refused { refusal, .. }) => {
                    self.store.report("notifications.sieve", refusal.message);
                }
            }
        });
    }

    /// Notes what a step did, for the next try and for the person.
    fn did(self, step: Step, seen: &Seen) {
        self.seen.try_set(seen.clone());
        if let Some(mut done) = self.done.try_get()
            && !done.contains(&step)
        {
            done.push(step);
            self.done.set(done);
        }
    }

    /// Stores `next` over what the editor last saw: its text first, so that
    /// the server checks it before anything else changes.
    async fn store_script(self, seen: Seen, next: SieveScript) -> Result<bool, Halt> {
        let scripts = self.scripts.current().await?;
        let mut now = match compare(&seen, &scripts, &next) {
            Found::Same(now) => now,
            Found::Changed(now) => {
                return Err(Halt::Changed(Conflict::new(Action::Save, &seen, now)));
            }
            Found::Taken => return Err(Message::Label("accounts.sieve.name_taken").into()),
        };
        self.seen.try_set(now.clone());
        let mut script = now.script.clone().unwrap_or_else(|| SieveScript {
            name: next.name.clone(),
            active: false,
            content: String::new(),
        });
        if now.script.is_none() || script.content != next.content {
            self.stored_as.try_set(Some(script.name.clone()));
            self.scripts
                .put(script.name.clone(), next.content.clone())
                .await?;
            script.content = next.content;
            now.script = Some(script.clone());
            self.did(Step::Content, &now);
        }
        if next.active != script.active {
            let step = if next.active {
                self.scripts
                    .start(script.name.clone())
                    .await
                    .map_err(Halt::at("accounts.sieve.start_failed"))?;
                now.running = Some(script.name.clone());
                Step::Started
            } else {
                self.scripts
                    .stop(&script.name)
                    .await
                    .map_err(Halt::at("accounts.sieve.stop_failed"))?;
                now.running = None;
                Step::Stopped
            };
            script.active = next.active;
            now.script = Some(script.clone());
            self.did(step, &now);
        }
        if next.name != script.name {
            self.scripts
                .rename(script.name, next.name)
                .await
                .map_err(Halt::at("accounts.sieve.rename_failed"))?;
        }
        Ok(true)
    }

    /// Deletes the script the editor last saw. Servers refuse to delete the
    /// one they run, so it is stopped first, and started again when it could
    /// not be deleted.
    async fn delete_script(self, seen: Seen) -> Result<bool, Halt> {
        let Some(old) = &seen.script else {
            return Ok(true);
        };
        let scripts = self.scripts.current().await?;
        let Some(now) = scripts.iter().find(|script| script.name == old.name) else {
            return Ok(true);
        };
        if now != old {
            let now = Seen::of(Some(now.clone()), &scripts);
            return Err(Halt::Changed(Conflict::new(Action::Delete, &seen, now)));
        }
        let name = old.name.clone();
        if old.active {
            self.scripts
                .stop(&name)
                .await
                .map_err(Halt::at("accounts.sieve.stop_failed"))?;
        }
        let Err(message) = self.scripts.delete(name.clone()).await else {
            return Ok(true);
        };
        let step = if !old.active {
            "accounts.sieve.delete_failed"
        } else if self.scripts.start(name).await.is_ok() {
            "accounts.sieve.delete_failed_running"
        } else {
            self.seen.try_set(Seen {
                script: Some(SieveScript {
                    active: false,
                    ..old.clone()
                }),
                running: None,
            });
            "accounts.sieve.delete_failed_stopped"
        };
        Err(Halt::at(step)(message))
    }
}

pub(super) fn sieve_dialog(
    store: Store,
    account: ReadSignal<Account>,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let error = signal(None);
    let panel = Panel {
        store,
        scripts: SieveList::watch(store, account.with_untracked(|account| account.id)),
        mode: signal(Mode::List),
        opened: stored(0),
        seen: signal(Seen::default()),
        stored_as: signal(None),
        dirty: signal(false),
        busy: signal(false),
        error,
        line: signal(None),
        done: signal(Vec::new()),
        failed: signal(None),
        conflict: signal(None),
    };
    let guard = Guard::new(error);
    guard.hold(move || panel.dirty.get(), move || panel.busy.get());
    // Escape and the close button step back to the list first.
    let dismiss = move || {
        if panel.busy.get_untracked() {
            return;
        }
        let nested = panel.mode.get_untracked() != Mode::List;
        guard.leave(panel.dirty.get_untracked(), move || {
            if nested {
                panel.show_list();
            } else {
                close();
            }
        });
    };
    let body = ui::dialog_body().gap_4().child(dynamic(move || {
        ui::cross_fade(match panel.mode.get() {
            Mode::List => list(panel).into_element(),
            Mode::Edit(_) => edit(panel, panel.seen.get_untracked()).into_element(),
        })
    }));
    let footer = ui::dialog_footer(
        view().flex_1().gap_2().child(error_line(error)).child(
            view().flex_row().justify_end().child(
                ui::button(Variant::Ghost, move || {
                    if panel.mode.get() == Mode::List {
                        nsh_core::t!("common.close")
                    } else {
                        nsh_core::t!("nav.back")
                    }
                })
                .disabled(move || panel.busy.get())
                .on_press(dismiss),
            ),
        ),
    );
    tool_dialog(
        tr("accounts.sieve.title"),
        ui::DIALOG_WIDTH,
        dismiss,
        body,
        footer,
    )
}

fn list(panel: Panel) -> impl IntoElement {
    view()
        .gap_4()
        .child(ui::note(tr("accounts.sieve.hint")))
        .child(server_view(
            move || panel.scripts.read(Clone::clone),
            "accounts.sieve.loading",
            "accounts.sieve.failed",
            move || panel.scripts.reload(),
            move |scripts| {
                let none = scripts.is_empty();
                let one_runs = scripts.iter().any(|script| script.active);
                let fresh = Seen::of(None, &scripts);
                let mut rows = Vec::with_capacity(scripts.len() * 2);
                for script in &scripts {
                    if !rows.is_empty() {
                        rows.push(ui::row_divider().into_element());
                    }
                    let seen = Seen::of(Some(script.clone()), &scripts);
                    rows.push(script_row(panel, script, seen).into_element());
                }
                view()
                    .gap_3()
                    .child(when(
                        move || !none && panel.scripts.blocks_rules(),
                        move || {
                            ui::note(tr(if one_runs {
                                "accounts.sieve.blocks_rules"
                            } else {
                                "accounts.sieve.blocks_rules_idle"
                            }))
                        },
                    ))
                    .child(none.then(|| ui::note(tr("accounts.sieve.empty"))))
                    .child((!none).then(|| ui::group(view().children(rows))))
                    .child(
                        ui::icon_label_button(
                            Variant::Outline,
                            Icon::Plus,
                            tr("accounts.sieve.add"),
                        )
                        .self_start()
                        .on_press(move || panel.open(fresh.clone())),
                    )
            },
        ))
        .child(dynamic(move || {
            let warnings = panel.scripts.warnings(&panel.stored_as.get()?);
            (!warnings.is_empty()).then(|| {
                let warnings = warnings.join("\n");
                ui::cross_fade(ui::note(move || {
                    nsh_core::t!("accounts.sieve.warnings", warnings = &warnings)
                }))
            })
        }))
}

fn script_row(panel: Panel, script: &SieveScript, seen: Seen) -> impl IntoElement {
    let name = script.name.clone();
    let active = script.active;
    let label = move || {
        if active {
            nsh_core::t!("accounts.sieve.running", name = &name)
        } else {
            name.clone()
        }
    };
    ui::nav_row(Icon::Code, label).on_press(move || panel.open(seen.clone()))
}

/// What the server's refusal marks in `source`: the whole line it names.
fn marks(source: &str, line: Option<usize>, message: Option<String>) -> Vec<EditorDiagnostic> {
    let (Some(line), Some(message)) = (line, message) else {
        return Vec::new();
    };
    let Some(text) = source.lines().nth(line - 1) else {
        return Vec::new();
    };
    let row = u32::try_from(line - 1).unwrap_or(u32::MAX);
    let end = u32::try_from(text.encode_utf16().count()).unwrap_or(u32::MAX);
    let mut mark = EditorDiagnostic::default();
    mark.range = EditorRange::new(EditorPosition::new(row, 0), EditorPosition::new(row, end));
    mark.message = message.into();
    vec![mark]
}

/// What a save that failed got done before, and what it failed at.
fn outcome(panel: Panel) -> impl IntoElement {
    dynamic(move || {
        let failed = panel.failed.get()?;
        let lines = panel
            .done
            .get()
            .into_iter()
            .map(Step::label)
            .chain([failed])
            .map(|line| ui::note(tr(line)).into_element())
            .collect::<Vec<_>>();
        Some(ui::cross_fade(view().gap_1().children(lines)))
    })
}

/// Lets the person choose between the server's scripts and their own.
fn conflict_view(panel: Panel, save: impl Fn() + Copy + 'static) -> impl IntoElement {
    dynamic(move || {
        let Conflict { action, text, now } = panel.conflict.get()?;
        let gone = now.script.is_none();
        let theirs = now.clone();
        let take = move || {
            if theirs.script.is_some() {
                panel.open(theirs.clone());
            } else {
                panel.show_list();
            }
        };
        let go_on = move || {
            panel.seen.set(now.clone());
            match action {
                Action::Save => save(),
                Action::Delete => panel.change(panel.delete_script(now.clone()), |_| {}),
            }
        };
        Some(ui::cross_fade(
            view().gap_2().child(ui::inline_error(tr(text))).child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        ui::button(
                            Variant::Outline,
                            tr(if gone {
                                "accounts.sieve.drop_mine"
                            } else {
                                "accounts.sieve.take_theirs"
                            }),
                        )
                        .on_press(take),
                    )
                    .child(
                        ui::button(
                            Variant::Danger,
                            tr(match action {
                                Action::Save => "accounts.sieve.keep_mine",
                                Action::Delete => "accounts.sieve.delete_anyway",
                            }),
                        )
                        .on_press(go_on),
                    ),
            ),
        ))
    })
}

fn edit(panel: Panel, seen: Seen) -> impl IntoElement {
    let start = seen.script.unwrap_or(SieveScript {
        name: String::new(),
        active: false,
        content: String::new(),
    });
    // One edited by hand may still begin like FluxMail's.
    let own = holds_rules(&start) && !(start.active && untracked(|| panel.scripts.blocks_rules()));
    let name = signal(start.name.clone());
    let running = signal(start.active);
    let source = signal(SharedString::from(start.content.clone()));
    let handle = component_ref::<Editor>();
    let save = move || {
        let next = SieveScript {
            name: name.with_untracked(|name| name.trim().to_owned()),
            active: running.get_untracked(),
            content: source.with_untracked(ToString::to_string),
        };
        if next.name.is_empty() {
            panel
                .error
                .set(Some(Message::Label("accounts.sieve.name_missing")));
            return;
        }
        panel.change(
            panel.store_script(panel.seen.get_untracked(), next),
            move |line| {
                if let (Some(api), Ok(row)) = (handle.api::<EditorApi>(), u32::try_from(line - 1)) {
                    api.go_to_line(row);
                    api.focus();
                }
            },
        );
    };
    let remove = move || {
        let seen = panel.seen.get_untracked();
        let Some(script) = &seen.script else { return };
        let title = nsh_core::t!("accounts.sieve.delete_title", name = &script.name);
        panel.change(
            async move {
                let agreed = ui::confirm_destructive(
                    title,
                    "accounts.sieve.delete_hint",
                    "accounts.sieve.delete",
                )
                .await?;
                if agreed {
                    panel.delete_script(seen).await
                } else {
                    Ok(false)
                }
            },
            |_| {},
        );
    };
    let busy = move || panel.busy.get();
    view()
        .gap_4()
        .child(own.then(|| ui::note(tr("accounts.sieve.own_script"))))
        .child(
            ui::text_field("accounts.sieve.name", name)
                .disabled(busy)
                .on_edit(move || panel.edited())
                .on_submit(save),
        )
        .child(
            view()
                .test_id("sieve-editor")
                .h(px(300.0))
                .rounded(move || theme().radius)
                .overflow_hidden()
                .border(ui::HAIRLINE)
                .border_color(move || theme().border)
                .child(
                    editor()
                        .component_ref(&handle)
                        .default_value(SharedString::from(start.content))
                        .soft_wrap(true)
                        .read_only(busy)
                        .diagnostics(move || {
                            source.with(|source| {
                                panel.error.with(|error| {
                                    marks(
                                        source,
                                        panel.line.get(),
                                        error.as_ref().map(Message::text),
                                    )
                                })
                            })
                        })
                        .accessibility_label(move || {
                            Some(SharedString::from(nsh_core::t!("accounts.sieve.source")))
                        })
                        .on_change(move |text: &SharedString| {
                            source.set(text.clone());
                            panel.edited();
                        })
                        .w_full()
                        .h_full(),
                ),
        )
        .child(when(
            move || panel.line.get().is_some(),
            move || {
                ui::note(move || {
                    nsh_core::t!(
                        "accounts.sieve.error_line",
                        line = panel.line.get().unwrap_or_default()
                    )
                })
            },
        ))
        .child(
            ui::switch_row(
                "accounts.sieve.run",
                Some("accounts.sieve.run_hint"),
                move || running.get(),
                move |on| {
                    running.set(on);
                    panel.edited();
                },
            )
            .disabled(busy),
        )
        .child(outcome(panel))
        .child(conflict_view(panel, save))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .gap_2()
                .child(
                    ui::button(Variant::Primary, tr("accounts.sieve.save"))
                        .busy(busy)
                        .disabled(busy)
                        .on_press(save),
                )
                .child(when(
                    move || panel.seen.with(|seen| seen.script.is_some()),
                    move || {
                        ui::icon_label_button(
                            Variant::Danger,
                            Icon::Trash,
                            tr("accounts.sieve.delete"),
                        )
                        .disabled(busy)
                        .on_press(remove)
                    },
                )),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script(name: &str, active: bool, content: &str) -> SieveScript {
        SieveScript {
            name: name.to_owned(),
            active,
            content: content.to_owned(),
        }
    }

    #[test]
    fn a_script_as_last_seen_or_already_as_wanted_is_no_conflict() {
        let old = script("main", false, "keep;");
        let seen = Seen::of(Some(old.clone()), std::slice::from_ref(&old));
        let next = script("mine", true, "stop;");
        let same = |scripts: &[SieveScript]| {
            matches!(compare(&seen, scripts, &next), Found::Same(now)
                if now.script.as_ref() == scripts.first())
        };
        assert!(same(&[old]));
        // Each step of an earlier try, heard back from or not.
        assert!(same(&[script("main", false, "stop;")]));
        assert!(same(&[script("main", true, "stop;")]));
        assert!(same(&[script("mine", true, "stop;")]));
        // A new script whose first upload got through.
        assert!(matches!(
            compare(&Seen::default(), &[script("mine", false, "stop;")], &next),
            Found::Same(Seen {
                script: Some(_),
                ..
            })
        ));
    }

    #[test]
    fn what_somebody_else_changed_is_a_conflict() {
        let old = script("main", false, "keep;");
        let other = |active| script("other", active, "discard;");
        let seen = Seen::of(Some(old.clone()), &[old.clone(), other(false)]);
        let next = script("main", true, "stop;");
        for scripts in [
            vec![script("main", false, "redirect;"), other(false)],
            // Starting this one would now stop one the person never saw run.
            vec![old.clone(), other(true)],
            vec![other(false)],
        ] {
            assert!(
                matches!(compare(&seen, &scripts, &next), Found::Changed(_)),
                "{scripts:?}"
            );
        }
        let renamed = script("other", false, "keep;");
        assert_eq!(compare(&seen, &[old, other(false)], &renamed), Found::Taken);
    }

    #[test]
    fn a_refusal_marks_its_whole_line_in_utf16() {
        let message = || Some("unknown command".to_owned());
        let found = marks("keep;\n# 邮件😀\n", Some(2), message());
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].range,
            EditorRange::new(EditorPosition::new(1, 0), EditorPosition::new(1, 6))
        );
        assert!(marks("keep;", Some(9), message()).is_empty());
    }
}
