use fluxmail_proto::{
    Account, AccountId, Auth, EmailAddress, JmapSettings, ServerSettings, TaskFilter,
};
use jiff::{civil::Date, tz::TimeZone};

use super::{
    mailbox, selected_mailbox,
    tasks::{Bounds, Group, admits},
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
fn a_task_due_this_second_leaves_later_today_for_overdue() {
    let bounds = Bounds::of(Date::constant(2026, 3, 9), &TimeZone::UTC).unwrap();
    let now = Date::constant(2026, 3, 9)
        .at(12, 0, 0, 0)
        .to_zoned_datetime(TimeZone::UTC)
        .unwrap()
        .timestamp()
        .as_second();
    let holds = |group, due| admits(bounds.filter(group, now).unwrap(), due);
    for (due, later, overdue) in [(now, false, true), (now + 1, true, false)] {
        assert_eq!(holds(Group::Day, due), later, "{due}");
        assert_eq!(holds(Group::Late, due), overdue, "{due}");
    }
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
    let first = mailbox(&account("press"), 0);
    let other = mailbox(&account("support"), 0);
    assert_eq!(first.account, other.account);
    assert_eq!(first.label, "ada@example.org");
    assert!(first.key != other.key);
    let returned = mailbox(&account("press"), 2);
    assert!(first.key.mailbox == returned.key.mailbox);
    let unrelated = mailbox(
        &Account {
            id: AccountId::new(37),
            address: EmailAddress::parse("unrelated@example.org").unwrap(),
            ..account("sales")
        },
        0,
    );
    for current in [other, returned] {
        let visible = [current.clone(), unrelated.clone()];
        assert!(matches!(
            selected_mailbox(&visible, Some(&first.key)),
            Err("calendar.team.daily.changed")
        ));
        assert!(selected_mailbox(&visible, None).unwrap().is_none());
        assert!(selected_mailbox(&visible, Some(&current.key)).unwrap() == Some(current));
    }
}
