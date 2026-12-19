//! Tags: the labels a person gives messages, and which of them a message
//! shows. Tags held on the server under a tag's name count as that tag too.

use fluxmail_proto::{Command, KeywordHue, MessageId, MessageSummary, Tag, TagId};

use super::{Message, Store};

impl Store {
    /// Every tag, in the engine's order (tracked where read).
    pub(crate) fn tags(self) -> Vec<Tag> {
        self.tags.get()
    }

    /// The tag with `id`, if it still exists (tracked where read).
    pub(crate) fn tag(self, id: TagId) -> Option<Tag> {
        self.tags
            .with(|tags| tags.iter().find(|tag| tag.id == id).cloned())
    }

    /// The tags a message shows: its local tags and every tag whose name
    /// matches one of its server keywords, ignoring case.
    pub(crate) fn message_tags(self, message: &MessageSummary) -> Vec<Tag> {
        self.tags.with(|tags| {
            tags.iter()
                .filter(|tag| message.tags.contains(&tag.id) || keyword_matches(message, &tag.name))
                .cloned()
                .collect()
        })
    }

    /// Creates a tag. The engine answers with [`Event::TagsChanged`].
    pub(crate) async fn add_tag(self, name: String, color: KeywordHue) -> Result<(), Message> {
        self.send_tag(Command::AddTag { name, color }).await
    }

    /// Renames or recolors a tag.
    pub(crate) async fn update_tag(
        self,
        id: TagId,
        name: String,
        color: KeywordHue,
    ) -> Result<(), Message> {
        self.send_tag(Command::UpdateTag { id, name, color }).await
    }

    /// Removes a tag from every message.
    pub(crate) async fn remove_tag(self, id: TagId) -> Result<(), Message> {
        self.send(Command::RemoveTag { id }).await
    }

    /// Remembers the messages a "new tag…" menu is about to tag.
    pub(crate) fn set_pending_tag_messages(self, messages: Vec<MessageSummary>) {
        self.pending_tag_messages
            .set(messages.into_iter().map(|message| message.id).collect());
    }

    /// Takes the messages a new tag should be put on, once.
    pub(crate) fn take_pending_tag_messages(self) -> Vec<MessageId> {
        self.pending_tag_messages.with(|messages| messages.clone())
    }

    /// Forgets the pending messages when the new tag editor closes.
    pub(crate) fn clear_pending_tag_messages(self) {
        self.pending_tag_messages.set(Vec::new());
    }

    /// Puts the newly created tag named `name` on `messages`, as soon as the
    /// engine's tag list carries it.
    pub(crate) fn remember_new_tag(self, name: String, messages: Vec<MessageId>) {
        if messages.is_empty() {
            return;
        }
        if let Some(id) = self.tags.with(|tags| {
            tags.iter()
                .find(|tag| tag.name.eq_ignore_ascii_case(&name))
                .map(|tag| tag.id)
        }) {
            self.run_operation(async move {
                if let Err(error) = self.set_tags(messages, vec![id], Vec::new()).await {
                    self.report("notifications.tags", error);
                }
            });
        } else {
            let mut pending = self.new_tag_memberships.get();
            pending.push((name, messages));
            self.new_tag_memberships.set(pending);
        }
    }

    /// Applies pending new-tag assignments once `Event::TagsChanged` names
    /// their tag.
    pub(super) fn apply_new_tag_memberships(self) {
        let pending = self.new_tag_memberships.with(|pending| pending.clone());
        if pending.is_empty() {
            return;
        }
        let mut deferred = Vec::new();
        for (name, messages) in pending {
            if let Some(id) = self.tags.with(|tags| {
                tags.iter()
                    .find(|tag| tag.name.eq_ignore_ascii_case(&name))
                    .map(|tag| tag.id)
            }) {
                self.run_operation(async move {
                    if let Err(error) = self.set_tags(messages, vec![id], Vec::new()).await {
                        self.report("notifications.tags", error);
                    }
                });
            } else {
                deferred.push((name, messages));
            }
        }
        self.new_tag_memberships.set(deferred);
    }

    /// Adds and removes tags on messages in one command.
    /// Adds and removes tags on messages in one command.
    pub(crate) async fn set_tags(
        self,
        messages: Vec<MessageId>,
        add: Vec<TagId>,
        remove: Vec<TagId>,
    ) -> Result<(), Message> {
        self.send(Command::SetTags {
            messages,
            add,
            remove,
        })
        .await
    }

    async fn send_tag(self, command: Command) -> Result<(), Message> {
        self.send(command).await.map_err(|error| match error {
            Message::Conflict => Message::Label("mail.tag.name_taken"),
            other => other,
        })
    }
}

fn keyword_matches(message: &MessageSummary, name: &str) -> bool {
    message
        .keywords
        .iter()
        .any(|keyword| keyword.eq_ignore_ascii_case(name))
}
