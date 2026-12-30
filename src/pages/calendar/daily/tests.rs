use fluxmail_proto::{
    Account, AccountId, Auth, EmailAddress, JmapSettings, ServerSettings, TaskFilter,
};
use jiff::{civil::Date, tz::TimeZone};

use super::{
    mailbox,
    tasks::{Bounds, Group},
};

#[test]
fn a_day_plan_uses_local_midnights_and_exclusive_deadline_filters() {
    let zone = TimeZone::get("America/New_York").unwrap();
    for (date, hours) in [
        (Date::constant(2026, 3, 8), 23),
        (Date::constant(2026, 11, 1), 25),
    ] {
        let bounds = Bounds::of(date, &zone).unwrap();
        let first = date
            .at(0, 0, 0, 0)
            .to_zoned_datetime(zone.clone())
            .unwrap()
            .timestamp()
            .as_second();
        let last = first + hours * 3600 - 1;
        for now in [first - 1, last + 1] {
            assert_eq!(
                bounds.filter(Group::Day, now),
                Some(TaskFilter::DueWithin {
                    after: first - 1,
                    through: last,
                })
            );
            assert_eq!(bounds.filter(Group::Late, now), None);
        }
        for now in [first, first + 3600, first + 7200, last] {
            assert_eq!(
                bounds.filter(Group::Day, now),
                Some(TaskFilter::DueWithin {
                    after: now,
                    through: last,
                })
            );
            assert_eq!(
                bounds.filter(Group::Late, now),
                Some(TaskFilter::DueBy(now))
            );
        }
    }
    let apia = TimeZone::get("Pacific/Apia").unwrap();
    assert!(Bounds::of(Date::constant(2011, 12, 30), &apia).is_none());
}

#[test]
fn a_day_plan_mailbox_key_tracks_the_delegated_mailbox_behind_one_sign_in() {
    let account = |id: &str| Account {
        id: AccountId::new(4),
        address: EmailAddress::parse("ada@example.org").unwrap(),
        display_name: "Ada".into(),
        settings: Some(ServerSettings::Jmap(JmapSettings {
            session_url: "https://mail.example.org/session".into(),
            username: "private-login".into(),
            account_id: Some(id.into()),
            auth: Auth::Password,
        })),
        sync_interval_secs: None,
    };
    let first = mailbox(&account("press"));
    let other = mailbox(&account("support"));
    assert_eq!(first.account, other.account);
    assert_eq!(first.label, "ada@example.org");
    assert!(first.key != other.key);
}
