//! Confirming a consequential action.

use nsh_base::alert_dialog;

/// Asks whether to go on with a destructive action, in the platform's alert.
/// `title` is the translated question that names the object and the decision;
/// `consequence` is the key of the text that says what it changes; `action`
/// is the key of the specific result ("Remove"), never "OK". The texts are
/// read once, as the dialog opens. Resolves to `true` only for that action:
/// Cancel, Escape and a closed dialog are all `false`.
pub(crate) async fn confirm_destructive(
    title: String,
    consequence: &'static str,
    action: &'static str,
) -> bool {
    alert_dialog()
        .title(title)
        .description(nsh_core::t!(consequence))
        .cancel("cancel", nsh_core::t!("common.cancel"))
        .destructive("confirm", nsh_core::t!(action))
        .show()
        .await
        .is_ok_and(|result| result.action.as_deref() == Some("confirm"))
}
