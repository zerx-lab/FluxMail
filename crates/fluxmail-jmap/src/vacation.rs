//! The account's automatic reply: the one `VacationResponse` object an
//! account has (RFC 8621 §8), read with `VacationResponse/get` and changed
//! with `VacationResponse/set`.
//!
//! JMAP has no knob for how many days pass before the same sender gets
//! another reply, or for the address the reply goes out as: the server
//! decides both. A [`Vacation`] that asks for either is refused rather than
//! stored as something it is not.

use fluxmail_engine::{RemoteError, RemoteErrorKind};
use fluxmail_proto::Vacation;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{Batch, GetResult, SetResult, protocol, single, unsupported};
use crate::client::JmapSession;
use crate::email::{format_utc, parse_date};

/// The id of the one `VacationResponse` of an account (RFC 8621 §8).
const SINGLETON: &str = "singleton";

/// The first and the last second `UTCDate` can write (years 0000 to 9999).
const FIRST_SECOND: i64 = -62_167_219_200;
const LAST_SECOND: i64 = 253_402_300_799;

/// A `VacationResponse` as `VacationResponse/get` returns it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VacationDoc {
    #[serde(default)]
    is_enabled: bool,
    #[serde(default)]
    from_date: Option<String>,
    #[serde(default)]
    to_date: Option<String>,
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    text_body: Option<String>,
    #[serde(default)]
    html_body: Option<String>,
}

impl VacationDoc {
    fn into_vacation(self) -> Result<Vacation, RemoteError> {
        let date = |text: Option<String>, what: &str| match text {
            Some(text) => parse_date(&text).map(Some).ok_or_else(|| {
                protocol(format!("malformed {what} of the automatic reply: {text}"))
            }),
            None => Ok(None),
        };
        Ok(Vacation {
            enabled: self.is_enabled,
            subject: self.subject,
            text: self.text_body.unwrap_or_default(),
            html: self.html_body,
            from: date(self.from_date, "fromDate")?,
            until: date(self.to_date, "toDate")?,
            days: None,
            identity: None,
            seconds: None,
            fcc: None,
        })
    }
}

impl JmapSession {
    fn vacation_capability(&self) -> Result<(), RemoteError> {
        if self.session.vacation {
            Ok(())
        } else {
            Err(unsupported(
                "the account has no automatic reply (no vacationresponse capability)",
            ))
        }
    }

    /// The account's automatic reply; the default (off) when the server has
    /// no `VacationResponse` object yet.
    pub(crate) fn vacation(&mut self) -> Result<Vacation, RemoteError> {
        self.vacation_capability()?;
        let account = self.account();
        let mut batch = Batch::new();
        let get = batch.call(
            "VacationResponse/get",
            &account,
            json!({ "ids": [SINGLETON] }),
        );
        let reply = self.run(&batch)?;
        let got: GetResult<VacationDoc> = reply.require(&get)?;
        match got.list.into_iter().next() {
            Some(doc) => doc.into_vacation(),
            None => Ok(Vacation::default()),
        }
    }

    /// Replaces the account's automatic reply with `vacation`.
    pub(crate) fn set_vacation(&mut self, vacation: &Vacation) -> Result<(), RemoteError> {
        self.vacation_capability()?;
        if vacation.days.is_some_and(|days| days != 1) {
            return Err(unsupported(
                "JMAP leaves it to the server how many days pass before the same sender gets another automatic reply",
            ));
        }
        if vacation.identity.is_some() {
            return Err(unsupported(
                "JMAP leaves it to the server which address the automatic reply goes out as",
            ));
        }
        if vacation.seconds.is_some() || vacation.fcc.is_some() {
            return Err(unsupported(
                "JMAP has no waiting period in seconds and no folder for copies of the automatic reply",
            ));
        }
        let patch = json!({
            "isEnabled": vacation.enabled,
            "fromDate": date(vacation.from)?,
            "toDate": date(vacation.until)?,
            "subject": vacation.subject,
            "textBody": Some(&vacation.text).filter(|text| !text.is_empty()),
            "htmlBody": vacation.html,
        });
        let account = self.account();
        let mut batch = Batch::new();
        let set = batch.call(
            "VacationResponse/set",
            &account,
            json!({ "update": single(SINGLETON, patch) }),
        );
        let reply = self.run(&batch)?;
        let result: SetResult = reply.require(&set)?;
        if let Some(error) = result.not_updated.get(SINGLETON) {
            return Err(error.describe("cannot change the automatic reply"));
        }
        if !result.updated.contains_key(SINGLETON) {
            return Err(protocol(
                "the server did not confirm the change of the automatic reply",
            ));
        }
        Ok(())
    }
}

/// `seconds` as a `UTCDate`, or `null` for none.
fn date(seconds: Option<i64>) -> Result<Value, RemoteError> {
    match seconds {
        None => Ok(Value::Null),
        Some(seconds) if (FIRST_SECOND..=LAST_SECOND).contains(&seconds) => {
            Ok(Value::String(format_utc(seconds)))
        }
        Some(seconds) => Err(RemoteError::new(
            RemoteErrorKind::InvalidInput,
            format!("the automatic reply's date {seconds} is outside the years 0000 to 9999"),
        )),
    }
}
