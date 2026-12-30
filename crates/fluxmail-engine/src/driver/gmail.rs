//! Gmail accounts: the Gmail API, and, when the account names a Cloud
//! Pub/Sub subscription, push through it.

use fluxmail_proto::{AccountId, GmailPubSub, GmailSettings, ServerSettings};

use super::credentials;
use super::store::StoreDriver;
use super::{Driver, Listen, Placement};
use crate::idle::IdleStop;
use crate::shared::{Control, Ctx, Shared};
use crate::{
    AddressBookSession, Error, IdleOutcome, Login, PubSub, RemoteErrorKind, StoreSession,
    TokenPurpose,
};

/// Opens the account's worker session. The worker syncs over the mail
/// grant; only the listener, which pulls the subscription, needs the
/// Pub/Sub permission, so that an account whose grant lacks it still syncs.
pub(super) fn connect(
    ctx: &Ctx<'_>,
    settings: &GmailSettings,
    address: &str,
) -> Result<Box<dyn Driver>, Error> {
    let session = open(ctx.shared, ctx.account, address, settings)?;
    let listen: Option<Listen> = settings.pubsub.as_ref().map(|_| listen as Listen);
    Ok(Box::new(StoreDriver::new(
        session,
        Placement::Direct,
        listen,
    )))
}

/// Checks the Pub/Sub names, and which credential is kept, before sign-in.
pub(super) fn validate<'a>(
    settings: &GmailSettings,
    secret: Option<&'a str>,
) -> Result<Option<&'a str>, Error> {
    if let Some(pubsub) = &settings.pubsub {
        check_names(pubsub)?;
    }
    credentials::kept(&GmailSettings::AUTH, secret)
}

/// Proves the Google grant works before the settings are stored.
pub(super) fn verify(
    shared: &Shared,
    account: AccountId,
    settings: &GmailSettings,
    address: &str,
) -> Result<(), Error> {
    open(shared, account, address, settings)?.close();
    Ok(())
}

/// Opens the account's Google contacts (the People API) with the Google
/// mail grant. A grant made before FluxMail asked for contacts lacks their
/// permission: Google refuses it there, and only the contacts fail.
pub(super) fn address_book(
    shared: &Shared,
    account: AccountId,
) -> Result<Box<dyn AddressBookSession>, Error> {
    let address = shared
        .lock()?
        .account(account)?
        .ok_or(Error::AccountNotFound(account))?
        .address;
    let secret = credentials::resolve_for(
        shared,
        account,
        &GmailSettings::AUTH,
        None,
        TokenPurpose::Mail,
    )?;
    let login = Login {
        username: address.as_str(),
        credential: secret.credential(),
    };
    Ok(shared.gmail.address_book("", &login)?)
}

/// Opens a Gmail session with the Google mail grant and the expected account
/// address. Where `settings` name a subscription the session can push.
pub(crate) fn open(
    shared: &Shared,
    account: AccountId,
    address: &str,
    settings: &GmailSettings,
) -> Result<Box<dyn StoreSession>, Error> {
    open_for(shared, account, address, settings, TokenPurpose::Mail)
}

fn open_for(
    shared: &Shared,
    account: AccountId,
    address: &str,
    settings: &GmailSettings,
    purpose: TokenPurpose,
) -> Result<Box<dyn StoreSession>, Error> {
    let auth = GmailSettings::AUTH;
    let (session, _) = credentials::sign_in_for(shared, account, &auth, purpose, |credential| {
        let login = Login {
            username: address,
            credential,
        };
        match &settings.pubsub {
            Some(pubsub) => shared.gmail.connect_pubsub(
                "",
                &login,
                &PubSub {
                    topic: &pubsub.topic,
                    subscription: &pubsub.subscription,
                },
            ),
            None => shared.gmail.connect("", &login),
        }
    })?;
    Ok(session)
}

/// `projects/{project}/{kind}/{name}`, each part one token: what Google
/// Cloud calls a resource's full name.
fn check_names(pubsub: &GmailPubSub) -> Result<(), Error> {
    for (name, kind, label) in [
        (&pubsub.topic, "topics", "topic"),
        (&pubsub.subscription, "subscriptions", "subscription"),
    ] {
        let mut parts = name.split('/');
        let valid = matches!(
            (parts.next(), parts.next(), parts.next(), parts.next(), parts.next()),
            (Some("projects"), Some(project), Some(found), Some(leaf), None)
                if found == kind && token(project) && token(leaf)
        );
        if !valid {
            return Err(Error::InvalidPubSub(format!(
                "the Pub/Sub {label} must be named projects/<project>/{kind}/<{label}>"
            )));
        }
    }
    Ok(())
}

fn token(part: &str) -> bool {
    !part.is_empty()
        && part.chars().all(|ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~' | '%' | '+' | ':')
        })
}

/// Listens on a session of its own, over a grant that carries the Pub/Sub
/// permission, until stopped or the session fails.
fn listen(ctx: &Ctx<'_>, stop: &IdleStop) -> Result<(), Error> {
    let account = ctx
        .lock()?
        .account(ctx.account)?
        .ok_or(Error::AccountNotFound(ctx.account))?;
    let Some(ServerSettings::Gmail(settings)) = &account.settings else {
        return Err(Error::SyncStopped);
    };
    loop {
        if stop.is_stopped() {
            return Ok(());
        }
        let mut session = open_for(
            ctx.shared,
            ctx.account,
            account.address.as_str(),
            settings,
            TokenPurpose::GmailPubSub,
        )?;
        let mut waited = false;
        let result = if session.features().push && stop.attach(session.interrupter()) {
            wait_for_changes(ctx, stop, session.as_mut(), &mut waited)
        } else {
            Ok(())
        };
        stop.detach();
        session.close();
        if stop.is_stopped() {
            return Ok(());
        }
        // An access token lasts an hour, and the session holds the one it
        // was opened with: when it ran out after the session had worked,
        // the grant is fine and a new session gets a fresh token.
        if waited
            && matches!(&result, Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Rejected)
        {
            continue;
        }
        return result;
    }
}

/// Asks the worker for a sync whenever the subscription reports news.
/// `waited` tells whether a wait ended without failing.
fn wait_for_changes(
    ctx: &Ctx<'_>,
    stop: &IdleStop,
    session: &mut dyn StoreSession,
    waited: &mut bool,
) -> Result<(), Error> {
    while !stop.is_stopped() {
        let outcome = session.wait(ctx.shared.options.idle_timeout)?;
        *waited = true;
        if outcome == IdleOutcome::Changed
            && !stop.is_stopped()
            && !ctx.shared.send(ctx.account, Control::Sync)
        {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(topic: &str, subscription: &str) -> GmailSettings {
        GmailSettings {
            pubsub: Some(GmailPubSub {
                topic: topic.to_owned(),
                subscription: subscription.to_owned(),
            }),
        }
    }

    #[test]
    fn full_resource_names_are_accepted() {
        let settings = names(
            "projects/my-project/topics/mail",
            "projects/my-project/subscriptions/pull.1",
        );
        assert_eq!(validate(&settings, None).unwrap(), None);
        assert_eq!(validate(&GmailSettings::default(), None).unwrap(), None);
    }

    #[test]
    fn names_that_are_not_full_resource_names_are_refused() {
        for (topic, subscription) in [
            ("mail", "projects/p/subscriptions/s"),
            ("projects/p/topics/t", "s"),
            // A topic where a subscription belongs, and the reverse.
            ("projects/p/subscriptions/t", "projects/p/subscriptions/s"),
            ("projects/p/topics/t", "projects/p/topics/s"),
            ("projects//topics/t", "projects/p/subscriptions/s"),
            ("projects/p/topics/", "projects/p/subscriptions/s"),
            ("projects/p/topics/t/extra", "projects/p/subscriptions/s"),
            ("projects/p/topics/t u", "projects/p/subscriptions/s"),
            ("projects/p/topics/t?x=1", "projects/p/subscriptions/s"),
            ("projects/p/topics/t", "projects/p/subscriptions/s/../x"),
        ] {
            let error = validate(&names(topic, subscription), None).unwrap_err();
            assert!(
                matches!(error, Error::InvalidPubSub(_)),
                "{topic} {subscription}: {error:?}"
            );
        }
    }
}
