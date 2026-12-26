//! Prints the message as the reader shows it.
//!
//! NSH has no print API. The message becomes one self-contained page that the
//! system's browser opens and prints. The page holds the sanitized message
//! only: no script of the sender's runs, its own images are inlined, and
//! remote images load only where the reader loads them too. It lives among
//! the [`private_files`] and is removed once the browser has read it. What
//! was decrypted goes there only once the person agreed.

use std::{collections::HashMap, path::PathBuf, rc::Rc, sync::Arc};

use base64::{Engine, engine::general_purpose::STANDARD};
use fluxmail_proto::{MessageId, PartId};
use nsh_base::alert_dialog;
use nsh_core::{element::open_path, prelude::*};
use sha2::{Digest, Sha256};

use super::{BodyHandle, Envelope, TranslatedMessage, addresses};
use crate::{
    attachment_actions::{AttachmentActions, reader_generation},
    mail_security::{CID_SCHEME, PreparedHtml, decode_cid_request_part},
    private_files::{self, Purpose},
    store::{Message, Store},
};

/// The only script of the page; its policy names it by hash.
const SCRIPT: &str = "addEventListener(\"load\",()=>print())";

/// Whether this device can print: a phone has no browser that prints a file
/// handed to it, and the web build has no files.
pub(super) fn can_print() -> bool {
    is_desktop() && !cfg!(target_arch = "wasm32")
}

/// What the reader shows, and how it prints.
#[derive(Clone, Copy)]
pub(super) struct Printing {
    pub(super) store: Store,
    pub(super) id: MessageId,
    pub(super) body: BodyHandle,
    pub(super) envelope: Memo<Option<Envelope>>,
    pub(super) prepared_html: Memo<Option<Rc<PreparedHtml>>>,
    pub(super) shows_html: Memo<bool>,
    /// The page shown may load remote content.
    pub(super) shows_remote: Memo<bool>,
    pub(super) translated: Signal<Option<Rc<TranslatedMessage>>>,
    pub(super) show_translated: Signal<bool>,
    pub(super) actions: AttachmentActions,
    pub(super) working: Signal<bool>,
}

impl Printing {
    pub(super) fn ready(self) -> bool {
        can_print()
            && !self.working.get()
            && !self.body.loading()
            && self.body.with_error(|error| error.is_none())
            && self.body.with(|body| {
                body.is_some_and(|body| {
                    body.id == self.id && (body.text.is_some() || body.safe_html.is_some())
                })
            })
    }

    pub(super) fn start(self) {
        let Some(page) = untracked(|| self.ready().then(|| self.page()).flatten()) else {
            return;
        };
        let Self {
            store, id, working, ..
        } = self;
        let decrypted = untracked(|| {
            self.body.with(|body| {
                body.and_then(|body| body.security.as_ref())
                    .is_some_and(|security| security.decrypted)
            })
        });
        working.set(true);
        store.run_operation(async move {
            // Bind uncached fetches before a potentially long confirmation.
            let generation = if matches!(&page.content, Content::Html { images, .. } if !images.is_empty()) {
                reader_generation(store, id).await
            } else {
                None
            };
            if decrypted {
                match confirm_plaintext().await {
                    Ok(true) => {}
                    Ok(false) => {
                        working.try_set(false);
                        return;
                    }
                    Err(error) => {
                        working.try_set(false);
                        store.report("mail.reader.print.failed", error);
                        return;
                    }
                }
            }
            let opened = page.open(store, id, generation).await;
            working.try_set(false);
            match opened {
                Ok(path) => {
                    // The browser has read the page by then.
                    timer(private_files::PRINT_LIFETIME).await;
                    private_files::discard(path).await;
                }
                Err(error) => store.report("mail.reader.print.failed", error),
            }
        });
    }

    /// Captured before anything waits: the reader may move on.
    fn page(self) -> Option<Page> {
        let (title, fields) = self.envelope.with(|envelope| {
            let envelope = envelope.as_ref()?;
            let fields = [
                ("mail.reader.from", addresses(envelope.sender.iter())),
                ("mail.reader.to", addresses(envelope.to.iter())),
                ("mail.reader.cc", addresses(envelope.cc.iter())),
                ("mail.reader.print.date", envelope.date.clone()),
            ]
            .into_iter()
            .filter_map(|(key, value)| value.map(|value| (nsh_core::t!(key), value)))
            .collect();
            let title = envelope
                .subject
                .clone()
                .unwrap_or_else(|| nsh_core::t!("mail.no_subject").into());
            Some((title, fields))
        })?;
        let content = if self.shows_html.get() {
            let prepared = self.prepared_html.get()?;
            Content::Html {
                images: self.images(&prepared),
                prepared,
                remote: self.shows_remote.get(),
            }
        } else {
            let translated = self
                .show_translated
                .get()
                .then(|| {
                    self.translated
                        .with(|translated| translated.as_ref()?.plain.clone())
                })
                .flatten();
            Content::Text(
                translated
                    .or_else(|| {
                        self.body
                            .with(|body| body?.text.as_ref().map(ToString::to_string))
                    })
                    .unwrap_or_default(),
            )
        };
        Some(Page {
            title,
            fields,
            content,
        })
    }

    /// The parts the message shows as images, with those read already.
    fn images(self, prepared: &PreparedHtml) -> Vec<Image> {
        self.body.with(|body| {
            body.into_iter()
                .flat_map(|body| &body.attachments)
                .filter(|part| {
                    prepared.referenced_parts.contains(&part.part.0)
                        && is_image_type(&part.mime_type)
                })
                .map(|part| Image {
                    part: part.part.clone(),
                    mime: part.mime_type.clone(),
                    bytes: self.actions.cached(self.id, &part.part),
                })
                .collect()
        })
    }
}

/// Asks before readable text of an encrypted message goes to a file and to
/// another app.
async fn confirm_plaintext() -> Result<bool, Message> {
    let result = alert_dialog()
        .title(nsh_core::t!("mail.reader.print.decrypted_title"))
        .description(nsh_core::t!("mail.reader.print.decrypted_hint"))
        .cancel("cancel", nsh_core::t!("common.cancel"))
        .action("print", nsh_core::t!("mail.reader.print.decrypted_confirm"))
        .show()
        .await
        .map_err(|error| Message::Internal(error.to_string()))?;
    Ok(result.action.as_deref() == Some("print"))
}

struct Image {
    part: PartId,
    mime: String,
    bytes: Option<(u64, Arc<Vec<u8>>)>,
}

enum Content {
    Html {
        prepared: Rc<PreparedHtml>,
        images: Vec<Image>,
        /// The reader shows the message's remote images.
        remote: bool,
    },
    Text(String),
}

struct Page {
    title: SharedString,
    fields: Vec<(String, SharedString)>,
    content: Content,
}

impl Page {
    /// Hands the page to the browser and says where it lies.
    async fn open(
        self,
        store: Store,
        id: MessageId,
        generation: Option<u64>,
    ) -> Result<PathBuf, Message> {
        let (content, remote) = match self.content {
            Content::Html {
                prepared,
                images,
                remote,
            } => {
                let mut inlined = HashMap::with_capacity(images.len());
                for image in images {
                    let bytes = match image.bytes {
                        Some((stamp, bytes)) if Some(stamp) == generation => Ok(bytes),
                        // Its part may name another file by now.
                        Some(_) => {
                            log::warn!("an image of an earlier copy is missing from the print");
                            continue;
                        }
                        None => store
                            .attachment(id, image.part.clone(), generation, None)
                            .await
                            .map(Arc::new),
                    };
                    match bytes {
                        Ok(bytes) => {
                            let uri = format!(
                                "data:{};base64,{}",
                                image.mime,
                                STANDARD.encode(bytes.as_slice())
                            );
                            inlined.insert(image.part.0, uri);
                        }
                        // The preview shows the gap; the text still prints.
                        Err(error) => {
                            log::warn!("an image is missing from the print: {}", error.text());
                        }
                    }
                }
                (inline_images(prepared.message(), &inlined), remote)
            }
            Content::Text(text) => (
                format!("<div class=\"fluxmail-text\">{}</div>", escape(&text)),
                false,
            ),
        };
        let document = document(&self.title, &self.fields, &content, remote);
        let path = private_files::write(
            Purpose::Print,
            "message.html".to_owned(),
            Arc::new(document.into_bytes()),
        )
        .await?;
        match open_path(path.clone()).await {
            Ok(()) => Ok(path),
            Err(error) => {
                private_files::discard(path).await;
                Err(Message::Unavailable(error))
            }
        }
    }
}

fn document(title: &str, fields: &[(String, SharedString)], content: &str, remote: bool) -> String {
    let images = if remote { "data: https:" } else { "data:" };
    let script = STANDARD.encode(Sha256::digest(SCRIPT));
    let title = escape(title);
    let fields: String = fields
        .iter()
        .map(|(name, value)| format!("<dt>{}</dt><dd>{}</dd>", escape(name), escape(value)))
        .collect();
    format!(
        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src {images}; style-src 'unsafe-inline'; script-src 'sha256-{script}'; form-action 'none'; base-uri 'none'">
<meta name="referrer" content="no-referrer">
<title>{title}</title>
<style>
body {{ margin: 24px; background: white; color: black; font: 14px/1.5 system-ui, sans-serif; }}
.fluxmail-head {{ margin-bottom: 20px; padding-bottom: 12px; border-bottom: 1px solid silver; }}
.fluxmail-head h1 {{ margin: 0 0 8px; font-size: 20px; line-height: 1.3; }}
.fluxmail-head dl {{ display: grid; grid-template-columns: max-content 1fr; gap: 2px 12px; margin: 0; font-size: 12px; }}
.fluxmail-head dt {{ color: dimgray; }}
.fluxmail-head dd {{ margin: 0; overflow-wrap: anywhere; }}
.fluxmail-text {{ white-space: pre-wrap; overflow-wrap: anywhere; }}
.fluxmail-message {{ overflow: hidden; isolation: isolate; }}
.fluxmail-message * {{ position: static !important; }}
.fluxmail-message img {{ max-width: 100%; }}
.fluxmail-message img[src="{blocked}"]:not([height]) {{ display: none; }}
fluxmail-html, fluxmail-body {{ display: block; }}
@page {{ margin: 16mm; }}
@media print {{ body {{ margin: 0; }} }}
</style>
</head>
<body>
<header class="fluxmail-head"><h1>{title}</h1><dl>{fields}</dl></header>
<main class="fluxmail-message">{content}</main>
<script>{SCRIPT}</script>
</body>
</html>"#,
        blocked = fluxmail_proto::BLOCKED_IMAGE_SRC,
    )
}

/// Replaces the addresses of the message's own parts by the parts. One that
/// is missing keeps its address, which the page's policy never loads.
fn inline_images(html: &str, images: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find(CID_SCHEME) {
        let (before, from) = rest.split_at(at);
        out.push_str(before);
        let end = from
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '>'))
            .unwrap_or(from.len());
        let (url, after) = from.split_at(end);
        let image = decode_cid_request_part(url).and_then(|part| images.get(&part));
        out.push_str(image.map_or(url, String::as_str));
        rest = after;
    }
    out.push_str(rest);
    out
}

/// An image type that is safe inside an attribute.
fn is_image_type(mime: &str) -> bool {
    mime.strip_prefix("image/").is_some_and(|kind| {
        !kind.is_empty()
            && kind
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    })
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_escapes_the_header_and_loads_remote_images_only_when_shown() {
        let fields = [("From".to_owned(), SharedString::from("\"A\" <a@b.example>"))];
        let blocked = document("<script>x</script>", &fields, "<p>Hi</p>", false);
        assert!(blocked.contains("<h1>&lt;script&gt;x&lt;/script&gt;</h1>"));
        assert!(blocked.contains("&quot;A&quot; &lt;a@b.example&gt;"));
        assert!(blocked.contains("img-src data:; "));
        let shown = document("Hi", &fields, "", true);
        assert!(shown.contains("img-src data: https:; "));
        // Nothing the sender styles is drawn outside the message's own box.
        assert!(shown.contains(".fluxmail-message { overflow: hidden; isolation: isolate; }"));
    }

    #[test]
    fn only_the_parts_at_hand_replace_their_addresses() {
        let images = HashMap::from([("1".to_owned(), "data:image/png;base64,AA==".to_owned())]);
        assert_eq!(
            inline_images(
                "<img src=\"fluxmail-cid://part/1\"><img src=\"fluxmail-cid://part/1.2\">",
                &images
            ),
            "<img src=\"data:image/png;base64,AA==\"><img src=\"fluxmail-cid://part/1.2\">"
        );
    }
}
