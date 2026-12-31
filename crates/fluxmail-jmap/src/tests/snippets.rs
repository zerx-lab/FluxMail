//! Search excerpts: `SearchSnippet/get`.

use fluxmail_proto::SearchCriteria;
use serde_json::json;

use super::connect;
use super::fake::{Fake, Mail};

fn text(needle: &str) -> SearchCriteria {
    SearchCriteria {
        text: Some(needle.to_owned()),
        ..SearchCriteria::default()
    }
}

fn snippet_requests(fake: &Fake) -> Vec<serde_json::Value> {
    fake.api_requests()
        .iter()
        .flat_map(|request| request.calls())
        .filter(|(name, _)| name == "SearchSnippet/get")
        .map(|(_, args)| args)
        .collect()
}

#[test]
fn abandoning_a_jmap_search_skips_later_queries_and_snippets() {
    let fake = Fake::start();
    fake.with(|model| {
        model.config.max_query_limit = Some(1);
        model.config.max_get = 1;
        for subject in ["Invoice A", "Invoice B"] {
            model.add_email(&["Inbox"], Mail::new(subject));
        }
    });
    let mut session = connect(&fake);
    fake.clear_log();
    let queries = || {
        fake.api_requests()
            .iter()
            .flat_map(|request| request.calls())
            .filter(|(name, _)| name == "Email/query")
            .count()
    };
    session
        .search_hits_while(None, &text("invoice"), 10, &|| queries() == 0)
        .unwrap();
    assert_eq!(queries(), 1);
    assert!(snippet_requests(&fake).is_empty());
    session
        .search_hits_while(None, &text("invoice"), 10, &|| {
            snippet_requests(&fake).is_empty()
        })
        .unwrap();
    assert_eq!(snippet_requests(&fake).len(), 1);
    assert_eq!(session.search(None, &text("invoice"), 10).unwrap().len(), 2);
}

#[test]
fn the_servers_marks_come_with_the_hits_escaped_and_ready() {
    let fake = Fake::start();
    let (body_hit, subject_hit, sender_hit) = fake.with(|model| {
        let body = model.add_email(
            &["Inbox"],
            Mail::new("Weekly digest").body("Please pay the invoice <today> & oblige"),
        );
        let subject = model.add_email(
            &["Inbox"],
            Mail::new("Invoice <March> & more").body("nothing else"),
        );
        // Matches only through its sender: nothing to mark.
        let sender = model.add_email(
            &["Inbox"],
            Mail::new("Hello").from("invoice-bot@shop.test").body("Hi"),
        );
        model.add_email(&["Inbox"], Mail::new("Lunch").body("sandwich"));
        (body, subject, sender)
    });
    let mut session = connect(&fake);
    fake.clear_log();
    let hits = session.search_hits(None, &text("invoice"), 10).unwrap();

    let found: Vec<&str> = hits.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(
        found,
        [sender_hit.as_str(), subject_hit.as_str(), body_hit.as_str()]
    );
    // The body's excerpt when it has a match, else the subject's; text the
    // server escaped stays as it sent it, and a hit without a match has none.
    assert_eq!(
        hits.snippets,
        [
            (
                subject_hit.clone(),
                "<mark>Invoice</mark> &lt;March&gt; &amp; more".to_owned()
            ),
            (
                body_hit.clone(),
                "Please pay the <mark>invoice</mark> &lt;today&gt; &amp; oblige".to_owned()
            ),
        ]
    );

    // One request for the excerpts, asked for the hits under the same filter.
    let asked = snippet_requests(&fake);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["filter"], json!({ "text": "invoice" }));
    assert_eq!(
        asked[0]["emailIds"],
        json!([sender_hit, subject_hit, body_hit])
    );
}

#[test]
fn an_excerpt_prefers_the_body_and_marks_every_match() {
    let fake = Fake::start();
    let id = fake.with(|model| {
        model.add_email(
            &["Inbox"],
            Mail::new("Report").body("Report ready. See the report; REPORT attached."),
        )
    });
    let mut session = connect(&fake);
    let hits = session.search_hits(None, &text("report"), 10).unwrap();
    assert_eq!(
        hits.snippets,
        [(
            id,
            "<mark>Report</mark> ready. See the <mark>report</mark>; <mark>REPORT</mark> attached."
                .to_owned()
        )]
    );
}

#[test]
fn a_search_without_text_or_without_hits_asks_for_no_excerpts() {
    let fake = Fake::start();
    fake.with(|model| {
        model.add_email(&["Inbox"], Mail::new("Unread one"));
    });
    let mut session = connect(&fake);
    fake.clear_log();

    let unread = SearchCriteria {
        unread: Some(true),
        ..SearchCriteria::default()
    };
    let hits = session.search_hits(None, &unread, 10).unwrap();
    assert_eq!(hits.items.len(), 1);
    assert!(hits.snippets.is_empty());

    let hits = session.search_hits(None, &text("unicorn"), 10).unwrap();
    assert!(hits.items.is_empty() && hits.snippets.is_empty());
    assert!(snippet_requests(&fake).is_empty());
}

#[test]
fn a_server_that_cannot_make_excerpts_still_answers_the_search() {
    let fake = Fake::start();
    fake.with(|model| {
        model.config.snippets = false;
        model.add_email(&["Inbox"], Mail::new("Invoice"));
    });
    let mut session = connect(&fake);
    fake.clear_log();
    let hits = session.search_hits(None, &text("invoice"), 10).unwrap();
    assert_eq!(hits.items.len(), 1);
    assert!(hits.snippets.is_empty());
    assert_eq!(snippet_requests(&fake).len(), 1);

    // A plain search is the same list.
    let plain = session.search(None, &text("invoice"), 10).unwrap();
    assert_eq!(plain, hits.items);
}

#[test]
fn excerpts_are_asked_for_in_pieces_the_server_allows() {
    let fake = Fake::start();
    fake.with(|model| {
        model.config.max_get = 2;
        for n in 0..5 {
            model.add_email(&["Inbox"], Mail::new(&format!("Invoice {n}")));
        }
    });
    let mut session = connect(&fake);
    fake.clear_log();
    let hits = session.search_hits(None, &text("invoice"), 10).unwrap();
    assert_eq!(hits.items.len(), 5);
    assert_eq!(hits.snippets.len(), 5);
    let sizes: Vec<usize> = snippet_requests(&fake)
        .iter()
        .map(|args| args["emailIds"].as_array().map_or(0, Vec::len))
        .collect();
    assert_eq!(sizes, [2, 2, 1]);
}
