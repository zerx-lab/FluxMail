//! A delegated mailbox can have the same From address and identity as
//! the last one. Only an explicit pick can move an existing draft to it.

use fluxmail_proto::ServerSettings;

use crate::{
    mail_security::clean_invisible_text,
    store::{ComposeSender, Message, Store},
    ui,
};

const CHANGED: Message = Message::Label("compose.mailbox.changed");

/// Keep server-supplied ids on their own line and out of the message.
/// Never show the login name, service URL or authentication details.
fn mailbox(settings: &ServerSettings) -> Option<String> {
    match settings {
        ServerSettings::Graph(server) => server
            .mailbox
            .as_ref()
            .map(|address| nsh_core::t!("compose.mailbox.shared", address = address.as_str())),
        ServerSettings::Jmap(server) => Some(match &server.account_id {
            Some(id) => {
                let id = clean_invisible_text(id).replace(char::is_control, " ");
                nsh_core::t!("compose.mailbox.jmap", id = id)
            }
            None => nsh_core::t!("compose.mailbox.primary"),
        }),
        _ => None,
    }
}

async fn confirm(
    store: Store,
    next: &ComposeSender,
    attachments: usize,
    sources: Option<&str>,
) -> Result<bool, Message> {
    if !store.sender_current(next) {
        return Err(CHANGED);
    }
    let account = store
        .accounts()
        .into_iter()
        .find(|a| a.id == next.account)
        .ok_or(CHANGED)?;
    let mut lines = vec![nsh_core::t!(
        "compose.mailbox.target",
        sender = next.address.clone(),
        account = account.address.as_str()
    )];
    if let Some(name) = account.settings.as_ref().and_then(mailbox) {
        lines.push(name);
    }
    lines.push(nsh_core::t!(
        "compose.mailbox.preserve",
        count = attachments
    ));
    if let Some(sources) = sources {
        lines.push(nsh_core::t!("compose.mailbox.sources", sources = sources));
    }
    if !ui::confirm_text(
        nsh_core::t!("compose.mailbox.title"),
        lines.join("\n"),
        "compose.mailbox.use",
    )
    .await?
    {
        return Ok(false);
    }
    // The confirmation may have outlived either the mailbox or the alias.
    if !store.compose_senders().await?.contains(next) {
        return Err(CHANGED);
    }
    Ok(true)
}

pub(super) async fn rebind(
    store: Store,
    next: &ComposeSender,
    attachments: usize,
    sources: Option<&str>,
) -> bool {
    match confirm(store, next, attachments, sources).await {
        Ok(confirmed) => confirmed,
        Err(error) => {
            store.report("compose.sender_refresh_failed", error);
            false
        }
    }
}
