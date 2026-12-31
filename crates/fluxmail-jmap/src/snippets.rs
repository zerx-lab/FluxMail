//! Search excerpts: `SearchSnippet/get` (RFC 8621 §5.1).
//!
//! The server marks where the search text hit the subject or the body. Its
//! strings are HTML-escaped with the matches in `<mark>` tags, which is the
//! form [`SearchSnippet`](fluxmail_proto::SearchSnippet) documents, so they
//! pass through unchanged.

use fluxmail_engine::{RemoteError, RemoteItem, SearchHits};
use fluxmail_proto::SearchCriteria;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{Batch, nullable};
use crate::client::JmapSession;

/// A `SearchSnippet` (RFC 8621 §5.1).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnippetDoc {
    email_id: String,
    #[serde(default)]
    subject: Option<String>,
    #[serde(default)]
    preview: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SnippetResult {
    #[serde(default, deserialize_with = "nullable")]
    list: Vec<SnippetDoc>,
}

/// Whether the criteria look for text, which is what a snippet marks.
fn wants_snippets(criteria: &SearchCriteria) -> bool {
    [
        &criteria.text,
        &criteria.from,
        &criteria.to,
        &criteria.subject,
        &criteria.body,
    ]
    .into_iter()
    .any(Option::is_some)
}

/// The excerpt to show: the body's when it has a match, else the subject's.
fn pick(doc: SnippetDoc) -> Option<(String, String)> {
    let marked = |text: &String| text.contains("<mark>");
    let excerpt = doc
        .preview
        .filter(marked)
        .or_else(|| doc.subject.filter(marked))?;
    Some((doc.email_id, excerpt))
}

impl JmapSession {
    /// Like [`search`](Self::search), with the excerpts the server marks.
    /// A server that fails the snippet call still answers the search.
    pub(crate) fn search_hits(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
        waiting: &dyn Fn() -> bool,
    ) -> Result<SearchHits, RemoteError> {
        let items = self.search_while(folder, criteria, limit, waiting)?;
        let snippets = if wants_snippets(criteria) && !items.is_empty() && waiting() {
            let filter = self.search_filter(folder, criteria)?;
            match self.snippets(&filter, &items, waiting) {
                Ok(snippets) => snippets,
                Err(error) => {
                    log::warn!("JMAP: SearchSnippet/get failed, listing without excerpts: {error}");
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        Ok(SearchHits { items, snippets })
    }

    /// The marked excerpts of `items` under `filter`, as `(email id, excerpt)`.
    fn snippets(
        &mut self,
        filter: &Value,
        items: &[RemoteItem],
        waiting: &dyn Fn() -> bool,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        let account = self.account();
        let mut found = Vec::new();
        for ids in items.chunks(self.chunk()) {
            if !waiting() {
                break;
            }
            let ids: Vec<&str> = ids.iter().map(|item| item.id.as_str()).collect();
            let mut batch = Batch::new();
            let get = batch.call(
                "SearchSnippet/get",
                &account,
                json!({ "filter": filter, "emailIds": ids }),
            );
            let reply = self.run(&batch)?;
            let result: SnippetResult = reply.require(&get)?;
            found.extend(result.list.into_iter().filter_map(pick));
        }
        Ok(found)
    }
}
