//! Account-scoped reads and writes for filter rules and automatic replies.

use fluxmail_proto::{AccountId, Command, Query, Response, Rule, RuleSet, Vacation};

use super::{Message, Store};

impl Store {
    pub(crate) async fn filter_rules(self, account: AccountId) -> Result<RuleSet, Message> {
        match self.request(Query::Rules { account }).await? {
            Response::Rules(rules) => Ok(rules),
            _ => Err(Message::Label("rules.load_failed")),
        }
    }

    pub(crate) async fn automatic_reply(self, account: AccountId) -> Result<Vacation, Message> {
        match self.request(Query::Vacation { account }).await? {
            Response::Vacation(vacation) => Ok(vacation),
            _ => Err(Message::Label("rules.reply.load_failed")),
        }
    }

    /// SetRules replaces the whole modelled list. Refuse a stale draft before
    /// sending it. The engine independently guards active third-party scripts
    /// and preserves provider rules it cannot model.
    pub(crate) async fn save_filter_rules(
        self,
        account: AccountId,
        original: &RuleSet,
        rules: Vec<Rule>,
    ) -> Result<RuleSet, Message> {
        let current = self.filter_rules(account).await?;
        if !current.editable {
            return Err(Message::Label("rules.read_only"));
        }
        if current != *original {
            return Err(Message::Label("rules.conflict"));
        }
        self.send(Command::SetRules { account, rules }).await?;
        self.filter_rules(account)
            .await
            .map_err(|_| Message::Label("rules.refresh_failed"))
    }

    pub(crate) async fn save_automatic_reply(
        self,
        account: AccountId,
        original: &Vacation,
        vacation: Vacation,
    ) -> Result<Vacation, Message> {
        if self.automatic_reply(account).await? != *original {
            return Err(Message::Label("rules.conflict"));
        }
        self.send(Command::SetVacation { account, vacation })
            .await?;
        self.automatic_reply(account)
            .await
            .map_err(|_| Message::Label("rules.refresh_failed"))
    }
}
