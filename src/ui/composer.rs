//! Rich-text & Markdown composer primitives built on `nsh_base::rich_editor`
//! and `nsh_base::text_view`, plus styled recipient/attachment chips and
//! header rows for the mail compose tab.

use std::collections::BTreeMap;

use nsh_base::{
    button, input,
    rich_editor::{
        commands::{helpers, tiptap},
        extensions::{history, starter},
        formats::{DocFormat, MarkdownFormat, PlainTextFormat, doc_to_html},
        model::{Attrs, Node},
        state::{EditorState, EditorStateConfig},
        view::{
            EditorSession, NodeViews, RichEditorChange, RichEditorClasses, RichEditorSelection,
            rich_editor,
        },
    },
    text_view, theme,
};
use nsh_core::prelude::*;
use serde_json::Value;

use super::{
    button::{ButtonSize, sized_icon_button},
    icon::{Icon, IconSize, icon},
    motion::INSTANT_MS,
    tokens::{HAIRLINE, RING_WIDTH, small_radius},
    tooltip::tip,
};
use crate::i18n::tr;

/// Formatting commands exposed on the compose rich-text toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FormatAction {
    Undo,
    Redo,
    Heading1,
    Heading2,
    Bold,
    Italic,
    Underline,
    Strike,
    InlineCode,
    BulletList,
    OrderedList,
    Blockquote,
    HorizontalRule,
    ClearFormat,
}

/// Live ProseMirror/Tiptap document session shared between the compose page
/// and the native `RichEditor` view.
#[derive(Clone)]
pub(crate) struct RichDocSession {
    session: EditorSession,
}

impl PartialEq for RichDocSession {
    fn eq(&self, other: &Self) -> bool {
        self.session == other.session
    }
}

impl RichDocSession {
    /// Creates a new rich-text session with Tiptap's starter kit (headings,
    /// lists, quotes, code blocks, links, history, and Markdown input rules).
    pub(crate) fn new(initial_text: Option<&str>) -> Self {
        let schema = starter::schema();
        let doc = initial_text
            .filter(|text| !text.is_empty())
            .and_then(|text| PlainTextFormat::default().parse(&schema, text).ok());
        let mut cfg = EditorStateConfig::new(schema.clone()).plugins(starter::plugins(&schema));
        if let Some(doc) = doc {
            cfg = cfg.doc(doc);
        }
        let state = EditorState::create(cfg).unwrap_or_else(|_| {
            let empty_config =
                EditorStateConfig::new(schema.clone()).plugins(starter::plugins(&schema));
            #[expect(
                clippy::expect_used,
                reason = "starter schema's empty top node is statically valid"
            )]
            EditorState::create(empty_config).expect("empty starter editor state is valid")
        });
        Self {
            session: EditorSession::new(state, NodeViews::default()),
        }
    }

    /// Current document as HTML.
    pub(crate) fn to_html(&self) -> String {
        doc_to_html(self.session.state().doc())
    }

    /// Current document as plain text.
    pub(crate) fn to_plain_text(&self) -> String {
        PlainTextFormat::default()
            .serialize(self.session.state().doc())
            .unwrap_or_default()
    }

    /// Current document as CommonMark / GFM Markdown.
    pub(crate) fn to_markdown(&self) -> String {
        MarkdownFormat::default()
            .serialize(self.session.state().doc())
            .unwrap_or_else(|_| self.to_plain_text())
    }

    /// Replaces the document by parsing `markdown` into the starter schema.
    pub(crate) fn load_markdown(&self, markdown: &str) {
        let schema = starter::schema();
        let parsed = if markdown.trim().is_empty() {
            None
        } else {
            MarkdownFormat::default()
                .parse(&schema, markdown)
                .ok()
                .or_else(|| PlainTextFormat::default().parse(&schema, markdown).ok())
        };
        let mut cfg = EditorStateConfig::new(schema.clone()).plugins(starter::plugins(&schema));
        if let Some(doc) = parsed {
            cfg = cfg.doc(doc);
        }
        if let Ok(state) = EditorState::create(cfg) {
            self.session.update_state(state);
        }
    }

    /// Whether the document has no visible text content.
    pub(crate) fn is_empty(&self) -> bool {
        self.to_plain_text().trim().is_empty()
    }

    /// Runs a toolbar formatting command on the live selection.
    pub(crate) fn apply(&self, action: FormatAction) {
        let schema = self.session.state().schema().clone();
        let cmd: Option<nsh_base::rich_editor::commands::BoxCommand> = match action {
            FormatAction::Undo => Some(nsh_base::rich_editor::commands::command(history::undo)),
            FormatAction::Redo => Some(nsh_base::rich_editor::commands::command(history::redo)),
            FormatAction::Bold => schema
                .mark_type("bold")
                .map(|ty| tiptap::toggle_mark(ty.clone(), Attrs::new(), false)),
            FormatAction::Italic => schema
                .mark_type("italic")
                .map(|ty| tiptap::toggle_mark(ty.clone(), Attrs::new(), false)),
            FormatAction::Underline => schema
                .mark_type("underline")
                .map(|ty| tiptap::toggle_mark(ty.clone(), Attrs::new(), false)),
            FormatAction::Strike => schema
                .mark_type("strike")
                .map(|ty| tiptap::toggle_mark(ty.clone(), Attrs::new(), false)),
            FormatAction::InlineCode => schema
                .mark_type("code")
                .map(|ty| tiptap::toggle_mark(ty.clone(), Attrs::new(), false)),
            FormatAction::Heading1 => heading_command(&schema, 1),
            FormatAction::Heading2 => heading_command(&schema, 2),
            FormatAction::BulletList => list_command(&schema, "bulletList"),
            FormatAction::OrderedList => list_command(&schema, "orderedList"),
            FormatAction::Blockquote => schema
                .node_type("blockquote")
                .map(|ty| tiptap::toggle_wrap(ty.clone(), Attrs::new())),
            FormatAction::HorizontalRule => schema.node_type("horizontalRule").map(|ty| {
                let ty = ty.clone();
                nsh_base::rich_editor::commands::command(move |state, dispatch| {
                    let Ok(node) = ty.create(
                        Some(Attrs::new()),
                        nsh_base::rich_editor::model::Fragment::empty(),
                        Vec::new(),
                    ) else {
                        return false;
                    };
                    if let Some(dispatch) = dispatch {
                        let mut tr = state.tr();
                        tr.replace_selection_with(node, false);
                        dispatch(tr);
                    }
                    true
                })
            }),
            FormatAction::ClearFormat => {
                Some(nsh_base::rich_editor::commands::chain_commands(vec![
                    tiptap::unset_all_marks(),
                    tiptap::clear_nodes(),
                ]))
            }
        };
        if let Some(cmd) = cmd {
            self.session.run(&cmd);
        }
    }

    /// Whether `action` is currently active at the selection.
    pub(crate) fn is_active(&self, action: FormatAction) -> bool {
        let state = self.session.state();
        match action {
            FormatAction::Bold => helpers::is_active(&state, Some("bold"), &Attrs::new()),
            FormatAction::Italic => helpers::is_active(&state, Some("italic"), &Attrs::new()),
            FormatAction::Underline => helpers::is_active(&state, Some("underline"), &Attrs::new()),
            FormatAction::Strike => helpers::is_active(&state, Some("strike"), &Attrs::new()),
            FormatAction::InlineCode => helpers::is_active(&state, Some("code"), &Attrs::new()),
            FormatAction::Heading1 => {
                let mut attrs = Attrs::new();
                attrs.insert("level".into(), Value::from(1));
                helpers::is_active(&state, Some("heading"), &attrs)
            }
            FormatAction::Heading2 => {
                let mut attrs = Attrs::new();
                attrs.insert("level".into(), Value::from(2));
                helpers::is_active(&state, Some("heading"), &attrs)
            }
            FormatAction::BulletList => {
                helpers::is_active(&state, Some("bulletList"), &Attrs::new())
            }
            FormatAction::OrderedList => {
                helpers::is_active(&state, Some("orderedList"), &Attrs::new())
            }
            FormatAction::Blockquote => {
                helpers::is_active(&state, Some("blockquote"), &Attrs::new())
            }
            FormatAction::Undo
            | FormatAction::Redo
            | FormatAction::HorizontalRule
            | FormatAction::ClearFormat => false,
        }
    }
}

fn heading_command(
    schema: &nsh_base::rich_editor::model::Schema,
    level: u8,
) -> Option<nsh_base::rich_editor::commands::BoxCommand> {
    let heading = schema.node_type("heading")?.clone();
    let paragraph = schema.node_type("paragraph")?.clone();
    let mut attrs = Attrs::new();
    attrs.insert("level".into(), Value::from(level));
    Some(tiptap::toggle_node(heading, paragraph, attrs))
}

fn list_command(
    schema: &nsh_base::rich_editor::model::Schema,
    list_name: &str,
) -> Option<nsh_base::rich_editor::commands::BoxCommand> {
    let list_ty = schema.node_type(list_name)?.clone();
    let item_ty = schema.node_type("listItem")?.clone();
    Some(tiptap::toggle_list(list_ty, item_ty, true, Attrs::new()))
}

/// Converts Markdown text into `(html, plain_text)` using the same starter
/// schema as the rich-text editor.
pub(crate) fn markdown_to_html_and_text(markdown: &str) -> (String, String) {
    let schema = starter::schema();
    let doc: Option<Node> = MarkdownFormat::default().parse(&schema, markdown).ok();
    match doc {
        Some(node) => {
            let html = doc_to_html(&node);
            let text = PlainTextFormat::default()
                .serialize(&node)
                .unwrap_or_else(|_| markdown.to_owned());
            (html, text)
        }
        None => (escape_plain_html(markdown), markdown.to_owned()),
    }
}

/// Wraps plain text as minimal safe HTML.
pub(crate) fn escape_plain_html(entered: &str) -> String {
    let mut html = String::with_capacity(entered.len() + 40);
    html.push_str("<div style=\"white-space: pre-wrap\">");
    for ch in entered.chars() {
        match ch {
            '&' => html.push_str("&amp;"),
            '<' => html.push_str("&lt;"),
            '>' => html.push_str("&gt;"),
            '\n' => html.push_str("<br>"),
            '\r' => {}
            _ => html.push(ch),
        }
    }
    html.push_str("</div>");
    html
}

/// Styled `RichEditor` surface using the app's semantic tokens.
pub(crate) fn rich_text_editor(
    doc: RichDocSession,
    placeholder: impl IntoReactive<SharedString>,
    editable: impl Fn() -> bool + Copy + 'static,
    on_change: impl Fn() + Copy + 'static,
    on_selection: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let mut nodes = BTreeMap::new();
    nodes.insert("paragraph".into(), "text-sm leading-6 mb-2".into());
    nodes.insert(
        "heading[level=1]".into(),
        "text-xl font-semibold leading-8 mb-2 mt-3".into(),
    );
    nodes.insert(
        "heading[level=2]".into(),
        "text-lg font-semibold leading-7 mb-2 mt-2".into(),
    );
    nodes.insert(
        "heading[level=3]".into(),
        "text-base font-semibold leading-6 mb-1 mt-2".into(),
    );
    nodes.insert(
        "blockquote".into(),
        "border-l-2 border-border pl-3 text-muted-foreground my-2".into(),
    );
    nodes.insert(
        "codeBlock".into(),
        "font-mono text-xs bg-muted rounded-md p-3 my-2".into(),
    );
    nodes.insert("bulletList".into(), "pl-5 mb-2".into());
    nodes.insert("orderedList".into(), "pl-5 mb-2".into());
    nodes.insert("listItem".into(), "mb-0.5".into());
    nodes.insert(
        "horizontalRule".into(),
        "border-t border-border my-3".into(),
    );

    let mut marks = BTreeMap::new();
    marks.insert("bold".into(), "font-bold".into());
    marks.insert("italic".into(), "italic".into());
    marks.insert("underline".into(), "underline".into());
    marks.insert("strike".into(), "line-through".into());
    marks.insert(
        "code".into(),
        "font-mono text-xs bg-muted px-1 py-0.5 rounded".into(),
    );
    marks.insert("link".into(), "text-primary underline".into());

    let mut classes = RichEditorClasses::default();
    classes.root = Some(SharedString::from("flex-1 min-h-0 bg-background"));
    classes.content = Some(SharedString::from("px-5 py-4 min-h-full text-foreground"));
    classes.placeholder = Some(SharedString::from("text-muted-foreground"));
    classes.caret = Some(SharedString::from("bg-primary"));
    classes.nodes = Some(nodes);
    classes.marks = Some(marks);

    let placeholder_signal = placeholder.into_reactive();
    rich_editor()
        .flex_1()
        .min_h(px(260.0))
        .editor(Some(doc.session))
        .editable(editable)
        .placeholder(move || Some(placeholder_signal.get()))
        .accessibility_label(move || Some(SharedString::from(nsh_core::t!("compose.body"))))
        .classes(classes)
        .on_change(move |_: &RichEditorChange| on_change())
        .on_selection_change(move |_: &RichEditorSelection| on_selection())
}

/// Live Markdown preview surface built on `nsh_base::text_view`.
pub(crate) fn markdown_preview(markdown: impl Fn() -> String + 'static) -> impl IntoElement {
    scroll().flex_1().child(
        view().px_5().py_4().child(
            text_view()
                .markdown(move || Some(SharedString::from(markdown())))
                .selectable(true),
        ),
    )
}

/// Multiline Markdown source editor surface.
pub(crate) fn markdown_source_editor(
    value: Signal<String>,
    placeholder: impl IntoReactive<SharedString>,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_edit: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let placeholder = placeholder.into_reactive();
    input()
        .flex_1()
        .min_h(px(220.0))
        .label(tr("compose.body"))
        .multiline(true)
        .value(move || value.get())
        .placeholder(move || placeholder.get().to_string())
        .disabled(disabled)
        .px_5()
        .py_4()
        .text_sm()
        .font_family("monospace")
        .bg(move || theme().background)
        .text_color(move || theme().foreground)
        .on_change(move |next: &str| {
            value.set(next.to_owned());
            on_edit();
        })
}

/// Formatting toolbar for the rich-text compose mode.
pub(crate) fn format_toolbar(
    doc: RichDocSession,
    selection_rev: Signal<u64>,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let item = |action: FormatAction, glyph: Icon, label_key: &'static str| {
        let doc_bg = doc.clone();
        let doc_fg = doc.clone();
        let doc_apply = doc.clone();
        let label = tr(label_key);
        button()
            .flex_row()
            .items_center()
            .justify_center()
            .size(px(26.0))
            .rounded(small_radius)
            .bg(move || {
                selection_rev.get();
                if doc_bg.is_active(action) {
                    theme().secondary
                } else {
                    theme().background.opacity(0.0)
                }
            })
            .hover(|s| s.bg(move || theme().secondary))
            .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
            .transition_colors()
            .duration(INSTANT_MS)
            .disabled(disabled)
            .accessibility_label(move || Some(SharedString::from(nsh_core::t!(label_key))))
            .tooltip(tip(label, Placement::Bottom))
            .on_press(move || {
                doc_apply.apply(action);
                selection_rev.update(|r| *r = r.wrapping_add(1));
            })
            .child(icon(glyph, IconSize::Sm).text_color(move || {
                selection_rev.get();
                if doc_fg.is_active(action) {
                    theme().primary
                } else {
                    theme().foreground.opacity(0.75)
                }
            }))
    };

    let sep = || {
        view()
            .w(HAIRLINE)
            .h(px(14.0))
            .mx_1()
            .bg(move || theme().border)
    };

    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_0p5()
        .px_4()
        .py_1p5()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().sidebar)
        .child(item(FormatAction::Undo, Icon::Undo, "compose.format.undo"))
        .child(item(FormatAction::Redo, Icon::Redo, "compose.format.redo"))
        .child(sep())
        .child(item(
            FormatAction::Heading1,
            Icon::Heading1,
            "compose.format.h1",
        ))
        .child(item(
            FormatAction::Heading2,
            Icon::Heading2,
            "compose.format.h2",
        ))
        .child(sep())
        .child(item(FormatAction::Bold, Icon::Bold, "compose.format.bold"))
        .child(item(
            FormatAction::Italic,
            Icon::Italic,
            "compose.format.italic",
        ))
        .child(item(
            FormatAction::Underline,
            Icon::Underline,
            "compose.format.underline",
        ))
        .child(item(
            FormatAction::Strike,
            Icon::Strikethrough,
            "compose.format.strike",
        ))
        .child(item(
            FormatAction::InlineCode,
            Icon::Code,
            "compose.format.code",
        ))
        .child(sep())
        .child(item(
            FormatAction::BulletList,
            Icon::List,
            "compose.format.bullet_list",
        ))
        .child(item(
            FormatAction::OrderedList,
            Icon::ListOrdered,
            "compose.format.ordered_list",
        ))
        .child(item(
            FormatAction::Blockquote,
            Icon::Quote,
            "compose.format.quote",
        ))
        .child(item(
            FormatAction::HorizontalRule,
            Icon::Minus,
            "compose.format.hr",
        ))
        .child(sep())
        .child(item(
            FormatAction::ClearFormat,
            Icon::Eraser,
            "compose.format.clear",
        ))
}

/// Compact recipient chip inside the To / Cc / Bcc field.
pub(crate) fn recipient_chip(
    label: SharedString,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_remove: impl Fn() + 'static,
) -> impl IntoElement {
    let remove_name = label.clone();
    view()
        .flex_row()
        .items_center()
        .gap_1()
        .ps_2()
        .pe_1()
        .py_0p5()
        .rounded_full()
        .bg(move || theme().secondary)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .child(
            text(label)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(
            sized_icon_button(ButtonSize::Xs, Icon::Close, move || {
                nsh_core::t!("compose.remove_recipient", name = remove_name)
            })
            .disabled(disabled)
            .on_press(on_remove),
        )
}

/// Compact attachment chip displaying file name, size, and optional remove button.
pub(crate) fn attachment_chip(
    name: SharedString,
    size_label: SharedString,
    removable: bool,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_remove: impl Fn() + 'static,
) -> impl IntoElement {
    let remove_name = name.clone();
    view()
        .flex_row()
        .items_center()
        .gap_1p5()
        .ps_2p5()
        .pe_1p5()
        .py_1()
        .rounded(small_radius)
        .bg(move || theme().secondary.opacity(0.75))
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .child(icon(Icon::Paperclip, IconSize::Sm).text_color(move || theme().muted_foreground))
        .child(
            text(name)
                .max_w(px(180.0))
                .truncate()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(
            text(size_label)
                .text_xs()
                .text_color(move || theme().muted_foreground),
        )
        .child(removable.then(|| {
            sized_icon_button(ButtonSize::Xs, Icon::Close, move || {
                nsh_core::t!("compose.remove_attachment", name = remove_name)
            })
            .disabled(disabled)
            .on_press(on_remove)
        }))
}

/// Inline borderless text input used inside compose header rows (recipients, subject).
pub(crate) fn inline_header_input(
    value: Signal<String>,
    label_key: &'static str,
    placeholder_key: &'static str,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_change: impl Fn(String) + 'static,
    on_submit: impl Fn() + 'static,
) -> impl IntoElement {
    input()
        .label(tr(label_key))
        .flex_1()
        .min_w(px(140.0))
        .min_h(px(28.0))
        .value(move || value.get())
        .placeholder(move || nsh_core::t!(placeholder_key).to_string())
        .disabled(disabled)
        .text_sm()
        .bg(move || theme().background.opacity(0.0))
        .text_color(move || theme().foreground)
        .on_change(move |next: &str| on_change(next.to_owned()))
        .on_submit(move |_: &str| on_submit())
}

/// Clean horizontal header row (label on the left, field on the right, hairline divider below).
pub(crate) fn compose_header_row(
    label: impl IntoReactive<SharedString>,
    content: impl IntoElement,
    trailing: Option<AnyElement>,
) -> View {
    view()
        .flex_row()
        .items_center()
        .gap_3()
        .px_5()
        .py_1p5()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
        .child(
            text(label)
                .w(px(56.0))
                .flex_shrink(0.0)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().muted_foreground),
        )
        .child(view().flex_1().min_w(px(0.0)).child(content))
        .child(trailing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_converts_to_html_and_plain_text() {
        let (html, text) = markdown_to_html_and_text("# Hello\n\nThis is **bold** and *italic*.");
        assert!(html.contains("<h1>Hello</h1>"), "unexpected html: {html}");
        assert!(
            html.contains("<strong>bold</strong>"),
            "unexpected html: {html}"
        );
        assert!(html.contains("<em>italic</em>"), "unexpected html: {html}");
        assert!(text.contains("Hello"), "unexpected text: {text}");
        assert!(text.contains("bold"), "unexpected text: {text}");
    }

    #[test]
    fn rich_session_round_trips_markdown() {
        let session = RichDocSession::new(None);
        session.load_markdown("## Agenda\n\n- Item 1\n- Item 2");
        let html = session.to_html();
        assert!(html.contains("<h2>Agenda</h2>"), "unexpected html: {html}");
        assert!(html.contains("<ul>"), "unexpected html: {html}");
        let md = session.to_markdown();
        assert!(md.contains("Agenda"), "unexpected md: {md}");
        assert!(md.contains("Item 1"), "unexpected md: {md}");
    }
}
