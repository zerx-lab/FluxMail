//! Sorting messages into the parts of a split inbox
//! ([`MailCategory`]).
//!
//! The rules are data ([`SOCIAL_DOMAINS`], [`AUTOMATED_LOCAL_PARTS`], the
//! Gmail `CATEGORY_*` keywords). A storage may keep the category it gets from
//! [`Traits::category`] with the message; a change of the rules then has to
//! sort what is stored again.

use fluxmail_proto::{MailCategory, MessageSummary};

use crate::NewMessage;

/// Domains of social networks. A sender whose address domain is one of
/// these (or a subdomain of one) is [`MailCategory::Social`].
pub const SOCIAL_DOMAINS: &[&str] = &[
    "facebook.com",
    "facebookmail.com",
    "linkedin.com",
    "x.com",
    "twitter.com",
    "instagram.com",
    "pinterest.com",
    "reddit.com",
    "redditmail.com",
    "tiktok.com",
    "weibo.com",
    "weibo.cn",
    "douban.com",
    "zhihu.com",
    "xiaohongshu.com",
    "bilibili.com",
    "youtube.com",
    "snapchat.com",
    "discord.com",
    "threads.net",
    "tumblr.com",
    "vk.com",
    "whatsapp.com",
    "telegram.org",
];

/// Sender local parts of automated mail: notifications, alerts and system
/// messages. Matched exactly after removing a `+tag` subaddress, and by
/// [`AUTOMATED_LOCAL_PREFIXES`] for senders that add a suffix.
pub const AUTOMATED_LOCAL_PARTS: &[&str] = &[
    "noreply",
    "no-reply",
    "no_reply",
    "donotreply",
    "do-not-reply",
    "do_not_reply",
    "notifications",
    "notification",
    "notify",
    "alerts",
    "alert",
    "mailer-daemon",
    "mailer",
    "postmaster",
    "system",
    "service",
    "services",
    "bounces",
    "bounce",
    "autoreply",
    "auto-reply",
    "automated",
    "mailbot",
    "daemon",
];

/// Prefixes of automated local parts that add a suffix (`noreply-billing`,
/// `notifications+tag` after the subaddress is removed).
pub const AUTOMATED_LOCAL_PREFIXES: &[&str] = &[
    "noreply",
    "no-reply",
    "no_reply",
    "donotreply",
    "do-not-reply",
    "do_not_reply",
    "notification",
    "notify",
    "mailer-daemon",
    "postmaster",
];

/// Gmail's own category labels, in the order they decide the category.
pub const GMAIL_CATEGORY_KEYWORDS: &[(&str, MailCategory)] = &[
    ("CATEGORY_PERSONAL", MailCategory::Primary),
    ("CATEGORY_SOCIAL", MailCategory::Social),
    ("CATEGORY_PROMOTIONS", MailCategory::Promotions),
    ("CATEGORY_UPDATES", MailCategory::Updates),
    ("CATEGORY_FORUMS", MailCategory::Forums),
];

/// What of a message decides its category.
#[derive(Debug, Clone, Copy, Default)]
pub struct Traits<'a> {
    pub keywords: &'a [String],
    /// The sender's address.
    pub address: Option<&'a str>,
    pub focused: Option<bool>,
    /// Whether the message says how to unsubscribe.
    pub unsubscribes: bool,
    pub list_id: Option<&'a str>,
}

impl<'a> From<&'a MessageSummary> for Traits<'a> {
    fn from(message: &'a MessageSummary) -> Self {
        Self {
            keywords: &message.keywords,
            address: message.from.as_ref().map(|from| from.address.as_str()),
            focused: message.focused,
            unsubscribes: message.unsubscribe_hint.is_some(),
            list_id: message.list_id.as_deref(),
        }
    }
}

impl<'a> From<&'a NewMessage> for Traits<'a> {
    fn from(message: &'a NewMessage) -> Self {
        Self {
            keywords: &message.keywords,
            address: message.from.as_ref().map(|from| from.address.as_str()),
            focused: message.focused,
            unsubscribes: message.unsubscribe_hint.is_some(),
            list_id: message.list_id.as_deref(),
        }
    }
}

/// The part of a split inbox `message` belongs to, see [`Traits::category`].
pub fn classify(message: &MessageSummary) -> MailCategory {
    Traits::from(message).category()
}

impl Traits<'_> {
    /// The part of a split inbox a message with these traits belongs to.
    ///
    /// A Gmail `CATEGORY_*` keyword wins over everything; a message Outlook's
    /// Focused Inbox files under Focused (`focused == Some(true)`) is
    /// [`MailCategory::Primary`]. Then a social network sender is
    /// [`MailCategory::Social`], an automated sender is
    /// [`MailCategory::Updates`], an unsubscribe hint is
    /// [`MailCategory::Promotions`], a mailing list id is
    /// [`MailCategory::Forums`], and the rest is [`MailCategory::Primary`], with
    /// Outlook's Other tab (`focused == Some(false)`) turning `Primary` into
    /// [`MailCategory::Updates`].
    pub fn category(&self) -> MailCategory {
        for &(keyword, category) in GMAIL_CATEGORY_KEYWORDS {
            if self
                .keywords
                .iter()
                .any(|held| held.eq_ignore_ascii_case(keyword))
            {
                return category;
            }
        }
        if self.focused == Some(true) {
            return MailCategory::Primary;
        }
        if let Some(address) = self.address {
            if is_social_address(address) {
                return MailCategory::Social;
            }
            if is_automated_address(address) {
                return MailCategory::Updates;
            }
        }
        if self.unsubscribes {
            return MailCategory::Promotions;
        }
        if self.list_id.is_some_and(|list| !list.trim().is_empty()) {
            return MailCategory::Forums;
        }
        if self.focused == Some(false) {
            MailCategory::Updates
        } else {
            MailCategory::Primary
        }
    }
}

/// Whether the domain of `address` is a social network.
pub fn is_social_address(address: &str) -> bool {
    let Some(domain) = domain_of(address) else {
        return false;
    };
    SOCIAL_DOMAINS
        .iter()
        .any(|social| domain == *social || domain.ends_with(&format!(".{social}")))
}

/// Whether the local part of `address` looks like an automated sender.
pub fn is_automated_address(address: &str) -> bool {
    let Some(local) = local_part_of(address) else {
        return false;
    };
    let local = local
        .split_once('+')
        .map_or(local.as_str(), |(base, _)| base);
    AUTOMATED_LOCAL_PARTS.contains(&local)
        || AUTOMATED_LOCAL_PREFIXES
            .iter()
            .any(|prefix| local.starts_with(prefix))
}

/// The lowercase domain of an address, without a trailing dot.
pub fn domain_of(address: &str) -> Option<String> {
    let address = address.trim().to_ascii_lowercase();
    let (_, domain) = address.rsplit_once('@')?;
    let domain = domain.trim().trim_end_matches('.');
    (!domain.is_empty()).then(|| domain.to_owned())
}

/// The lowercase local part of an address (before any `+tag`).
fn local_part_of(address: &str) -> Option<String> {
    let address = address.trim().to_ascii_lowercase();
    let (local, _) = address.rsplit_once('@')?;
    let local = local.trim();
    (!local.is_empty()).then(|| local.to_owned())
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{
        AccountId, Correspondent, MailboxId, MessageFlags, MessageId, ThreadId, UnsubscribeHint,
    };

    use super::*;

    fn message(from: Option<&str>) -> MessageSummary {
        MessageSummary {
            id: MessageId::new(1),
            account: AccountId::new(1),
            mailbox: MailboxId::new(1),
            thread: ThreadId::new(1),
            subject: String::new(),
            from: from.map(|address| Correspondent {
                name: None,
                address: address.to_owned(),
            }),
            to: Vec::new(),
            cc: Vec::new(),
            date: 0,
            flags: MessageFlags::default(),
            keywords: Vec::new(),
            size: 0,
            has_attachments: None,
            preview: None,
            snoozed_until: None,
            returned_at: None,
            pinned: false,
            set_aside: false,
            muted: false,
            screening: fluxmail_proto::Screening::Clear,
            focused: None,
            priority: None,
            sensitivity: None,
            list_id: None,
            unsubscribe_hint: None,
            follow_up: None,
            tags: Vec::new(),
        }
    }

    #[test]
    fn gmail_categories_win_and_personal_is_primary() {
        let mut summary = message(Some("noreply@facebookmail.com"));
        summary.keywords = vec!["CATEGORY_SOCIAL".to_owned()];
        assert_eq!(classify(&summary), MailCategory::Social);
        summary.keywords = vec!["category_personal".to_owned()];
        assert_eq!(classify(&summary), MailCategory::Primary);
        summary.keywords = vec!["CATEGORY_FORUMS".to_owned()];
        assert_eq!(classify(&summary), MailCategory::Forums);
    }

    #[test]
    fn focused_inbox_overrides() {
        let mut summary = message(Some("noreply@example.org"));
        summary.focused = Some(true);
        assert_eq!(classify(&summary), MailCategory::Primary);
        let mut other = message(Some("ada@example.org"));
        other.focused = Some(false);
        assert_eq!(classify(&other), MailCategory::Updates);
        // Other never makes a social or promotions message primary.
        let mut social = message(Some("friends@facebookmail.com"));
        social.focused = Some(false);
        assert_eq!(classify(&social), MailCategory::Social);
        let mut promo = message(Some("ada@example.org"));
        promo.focused = Some(false);
        promo.unsubscribe_hint = Some(UnsubscribeHint::Mail);
        assert_eq!(classify(&promo), MailCategory::Promotions);
    }

    #[test]
    fn rules_follow_the_documented_order() {
        assert_eq!(
            classify(&message(Some("friend@facebookmail.com"))),
            MailCategory::Social
        );
        assert_eq!(
            classify(&message(Some("friend@notifications.linkedin.com"))),
            MailCategory::Social
        );
        assert_eq!(
            classify(&message(Some("noreply@example.org"))),
            MailCategory::Updates
        );
        assert_eq!(
            classify(&message(Some("alert+prod@example.org"))),
            MailCategory::Updates
        );
        assert_eq!(
            classify(&message(Some("ada@example.org"))),
            MailCategory::Primary
        );

        let mut summary = message(Some("ada@example.org"));
        summary.unsubscribe_hint = Some(UnsubscribeHint::OneClick);
        assert_eq!(classify(&summary), MailCategory::Promotions);

        let mut list = message(Some("ada@example.org"));
        list.list_id = Some("dev.example.org".to_owned());
        assert_eq!(classify(&list), MailCategory::Forums);

        let mut both = message(Some("ada@example.org"));
        both.unsubscribe_hint = Some(UnsubscribeHint::Web);
        both.list_id = Some("dev.example.org".to_owned());
        assert_eq!(classify(&both), MailCategory::Promotions);
    }
}
