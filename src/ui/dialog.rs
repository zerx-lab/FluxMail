//! Confirming a consequential action.

use nsh_base::alert_dialog;

/// Asks whether to go on with a destructive action, in the platform's alert.
/// `title` names the object and the decision; `consequence` says what it
/// changes; `action` is the specific result ("Remove"), never "OK". Resolves
/// to `true` only for that action: Cancel, Escape and a closed dialog are all
/// `false`.
pub(crate) async fn confirm_destructive(
    title: String,
    consequence: &'static str,
    action: &'static str,
) -> bool {
    alert_dialog()
        .title(title)
        .description(consequence)
        .cancel("cancel", "Cancel")
        .destructive("confirm", action)
        .show()
        .await
        .is_ok_and(|result| result.action.as_deref() == Some("confirm"))
}
