//! Rich-text & Markdown composer primitives built on `nsh_base::rich_editor`
//! and `nsh_base::text_view`, plus styled recipient/attachment chips and
//! header rows for the mail compose tab.

use std::collections::BTreeMap;

use nsh_base::{
    ButtonElement, button, input, popover as base_popover,
    rich_editor::{
        commands::{helpers, tiptap},
        extensions::{history, starter},
        formats::{DocFormat, HtmlFormat, MarkdownFormat, PlainTextFormat, doc_to_html},
        model::{Attrs, Node},
        state::{EditorState, EditorStateConfig, Selection},
        view::{
            EditorSession, NodeViews, RichEditorChange, RichEditorClasses, RichEditorSelection,
            rich_editor,
        },
    },
    text_view, theme,
};
use nsh_core::{
    element::{Input, LayoutCurve, LayoutTransition, StyleRefinement},
    prelude::*,
};
use serde_json::Value;

use super::{
    button::{ButtonSize, sized_icon_button},
    glass::{Edge, Host, Weight, material},
    icon::{Icon, IconSize, icon},
    layout::is_compact,
    motion::{BASE_MS, INSTANT_MS, popup_away, popup_motion, settle},
    tokens::{
        HAIRLINE, RING_WIDTH, control_height, row_height, small_radius, strip_button,
        touch_slop_across,
    },
    tooltip::tip,
};
use crate::i18n::tr;

/// The color a message is written on: on a phone the dialog around it, as
/// one sheet of paper, the reader's paper elsewhere (tracked).
pub(crate) fn writing_surface() -> AdaptiveColor {
    if is_compact() {
        theme().popover
    } else {
        theme().card
    }
}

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
            // The writer goes on where the text they brought along ends.
            cfg = cfg.selection(Selection::at_end(&doc)).doc(doc);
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

    /// Whether the editor keeps all that `html` shows: its schema has no
    /// tables, and an image it cannot read is dropped.
    pub(crate) fn holds(html: &str) -> bool {
        let html = html.to_ascii_lowercase();
        let images = |html: &str| html.matches("<img").count();
        !html.contains("<table")
            && HtmlFormat::default()
                .parse(&starter::schema(), &html)
                .is_ok_and(|doc| images(&doc_to_html(&doc)) == images(&html))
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
        self.replace_document(schema, parsed);
    }

    /// Loads the template into the editor, retaining formatting supported by the schema.
    pub(crate) fn load_template_body(&self, text: Option<&str>, html: Option<&str>) {
        let schema = starter::schema();
        let parsed = html
            .filter(|html| !html.is_empty())
            .and_then(|html| HtmlFormat::default().parse(&schema, html).ok())
            .or_else(|| {
                text.filter(|text| !text.is_empty())
                    .and_then(|text| PlainTextFormat::default().parse(&schema, text).ok())
            });
        self.replace_document(schema, parsed);
    }

    fn replace_document(&self, schema: nsh_base::rich_editor::model::Schema, parsed: Option<Node>) {
        let mut cfg = EditorStateConfig::new(schema.clone()).plugins(starter::plugins(&schema));
        if let Some(doc) = parsed {
            cfg = cfg.doc(doc);
        }
        if let Ok(state) = EditorState::create(cfg) {
            self.session.update_state(state);
        }
    }

    /// Whether the document still has the starter schema's single empty paragraph.
    pub(crate) fn is_empty(&self) -> bool {
        let state = self.session.state();
        match state.doc().content().children() {
            [] => true,
            [paragraph] => paragraph.ty().name() == "paragraph" && paragraph.child_count() == 0,
            _ => false,
        }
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

/// The least height of a body that flows in its composer's scroll view:
/// room to press and a few lines to read, under any keyboard.
const FLOW_MIN_HEIGHT: Points = px(160.0);

/// The room the platforms keep above and below a focused field they scroll
/// clear of the keyboard.
const FOCUS_MARGIN: Points = px(12.0);

/// How a message body takes its height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum BodyHeight {
    /// It fills its pane and scrolls its own text.
    Pane,
    /// It lies in the composer's scroll view, whose visible height is given,
    /// after the rows above it.
    Flow(Signal<Points>),
}

/// Styled `RichEditor` surface using the app's semantic tokens. One that
/// flows is as tall as its text: it reveals its caret in the scroll view
/// around it. With `auto_focus` it takes the keyboard as it appears.
pub(crate) fn rich_text_editor(
    doc: RichDocSession,
    height: BodyHeight,
    auto_focus: bool,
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
    // The page around it draws the color it is written on.
    if matches!(height, BodyHeight::Pane) {
        classes.root = Some("flex-1 min-h-0".into());
    }
    classes.content = Some(SharedString::from("px-5 py-4 min-h-full text-foreground"));
    classes.placeholder = Some(SharedString::from("text-muted-foreground"));
    classes.caret = Some(SharedString::from("bg-primary"));
    classes.nodes = Some(nodes);
    classes.marks = Some(marks);

    let placeholder_signal = placeholder.into_reactive();
    let editor = match height {
        BodyHeight::Pane => rich_editor().flex_1().min_h(px(260.0)),
        BodyHeight::Flow(_) => rich_editor().flex_auto().min_h(FLOW_MIN_HEIGHT),
    };
    editor
        .editor(Some(doc.session))
        .auto_focus(auto_focus)
        .editable(editable)
        .placeholder(move || Some(placeholder_signal.get()))
        .accessibility_label(move || Some(SharedString::from(nsh_core::t!("compose.body"))))
        .classes(classes)
        .on_change(move |_: &RichEditorChange| on_change())
        .on_selection_change(move |_: &RichEditorSelection| on_selection())
}

/// Live Markdown preview surface built on `nsh_base::text_view`.
pub(crate) fn markdown_preview(
    height: BodyHeight,
    markdown: impl Fn() -> String + 'static,
) -> AnyElement {
    let preview = view().px_5().py_4().child(
        text_view()
            .markdown(move || Some(SharedString::from(markdown())))
            .selectable(true),
    );
    match height {
        BodyHeight::Pane => scroll().flex_1().child(preview).into_element(),
        BodyHeight::Flow(_) => preview.into_element(),
    }
}

/// Multiline Markdown source editor surface. The platform keeps the caret of
/// a native field in view only inside the field, so one that flows stops
/// growing at the visible height and scrolls its text from there.
pub(crate) fn markdown_source_editor(
    value: Signal<String>,
    height: BodyHeight,
    placeholder: impl IntoReactive<SharedString>,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_edit: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let placeholder = placeholder.into_reactive();
    let field = match height {
        BodyHeight::Pane => input().flex_1().min_h(px(220.0)),
        BodyHeight::Flow(visible) => input()
            .flex_auto()
            .min_h(FLOW_MIN_HEIGHT)
            .max_h(move || (visible.get() - FOCUS_MARGIN * 2.0).max(FLOW_MIN_HEIGHT)),
    };
    field
        .label(tr("compose.body"))
        .multiline(true)
        .value(move || value.get())
        .placeholder(move || placeholder.get().to_string())
        .disabled(disabled)
        .px_5()
        .py_4()
        .text_sm()
        .font_family("monospace")
        .bg(writing_surface)
        .text_color(move || theme().foreground)
        .on_change(move |next: &str| {
            value.set(next.to_owned());
            on_edit();
        })
}

/// A square of the format bar, with a pointer.
const FORMAT_BUTTON: Points = px(26.0);

/// Formatting toolbar for the rich-text compose mode.
pub(crate) fn format_toolbar(
    doc: RichDocSession,
    selection_rev: Signal<u64>,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let item = |action: FormatAction, glyph: Icon, label_key: &'static str| {
        let doc_state = doc.clone();
        let doc_apply = doc.clone();
        let label = tr(label_key);
        // Whether the format holds where the selection is. Every selection
        // change bumps `selection_rev`, which is what makes this rerun.
        let active = computed(move || {
            selection_rev.get();
            doc_state.is_active(action)
        });
        button()
            .flex_row()
            .items_center()
            .justify_center()
            .size(strip_button(FORMAT_BUTTON))
            .hit_slop(touch_slop_across(strip_button(FORMAT_BUTTON)))
            .rounded(small_radius)
            .selected(move || active.get())
            // A format that is on keeps a tint of the accent, under the
            // pointer too: a hover wash alone would read as one more hover.
            .bg(move || {
                if active.get() {
                    theme().primary.opacity(0.12)
                } else {
                    theme().background.opacity(0.0)
                }
            })
            .hover(move |s| {
                s.bg(move || {
                    if active.get() {
                        theme().primary.opacity(0.16)
                    } else {
                        theme().secondary
                    }
                })
            })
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
                if active.get() {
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

    let band = view()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().sidebar);
    let row = view()
        .flex_row()
        .items_center()
        .gap_0p5()
        .px_4()
        .py_1p5()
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
            "compose.format.blockquote",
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
        ));
    if is_desktop() {
        band.child(row.flex_wrap())
    } else {
        // One line that scrolls sideways where fingers press: a second line
        // of formats would take the height the message needs. In a compact
        // window the keyboard stays up under a press on a format.
        band.child(
            scroll()
                .horizontal()
                .keyboard_taps(move || {
                    if is_compact() {
                        KeyboardTaps::Handled
                    } else {
                        KeyboardTaps::Never
                    }
                })
                .child(row),
        )
    }
}

/// The widest a recipient chip runs (label, gap, padding, and remove button),
/// so a long name or address never bloats the chip while short chips hug their
/// text.
const CHIP_MAX_WIDTH: Points = px(260.0);

/// A compact recipient chip. The opening control and remove button are
/// siblings so a press on one cannot activate the other.
pub(crate) fn recipient_chip(
    label: SharedString,
    detail: SharedString,
    content: impl IntoElement,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_remove: impl Fn() + 'static,
) -> impl IntoElement {
    let remove_name = label.clone();
    view()
        .flex_row()
        .items_center()
        .gap_1()
        .max_w(CHIP_MAX_WIDTH)
        .flex_shrink(1.0)
        .ps_2()
        .pe_1()
        .py_0p5()
        .rounded_full()
        .bg(move || theme().secondary)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .tooltip(tip(move || detail.to_string(), Placement::Bottom))
        .child(view().min_w(px(0.0)).flex_shrink(1.0).child(content))
        .child(
            sized_icon_button(ButtonSize::Inset, Icon::Close, move || {
                nsh_core::t!("compose.remove_recipient", name = remove_name)
            })
            .flex_shrink(0.0)
            .disabled(disabled)
            .on_press(on_remove),
        )
}

fn recipient_chip_label(label: SharedString) -> Text {
    text(label)
        .flex_shrink(1.0)
        .min_w(px(0.0))
        .truncate()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(move || theme().foreground)
}

/// The label opens the anchored person card while the chip's X removes it.
pub(crate) fn recipient_chip_trigger(
    label: SharedString,
    detail: SharedString,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let trigger = button()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .self_stretch()
        .rounded_full()
        .hover(|s| s.bg(move || theme().accent.opacity(0.75)))
        .active(|s| s.bg(move || theme().accent))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .accessibility_label(detail)
        .disabled(disabled)
        .child(recipient_chip_label(label));
    settle(trigger, reduce_motion())
}

pub(crate) fn animate_recipient_chips(row: ElementRef) {
    if !reduce_motion() {
        row.animate_layout(LayoutTransition::new(LayoutCurve::EaseInEaseOut, BASE_MS));
    }
}

pub(crate) fn recipient_picker_button(
    label: impl Fn() -> String + Clone + 'static,
) -> ButtonElement {
    sized_icon_button(ButtonSize::Sm, Icon::Contacts, label)
}

/// One row of a list to pick a single thing from: the picked one has a
/// checkmark, in a slot every row reserves. Disabled rows still describe what
/// is unavailable.
pub(crate) fn recipient_choice_row(
    title: impl Fn() -> String + 'static,
    detail: impl Fn() -> String + 'static,
    selected: impl Fn() -> bool + 'static,
    disabled: impl Fn() -> bool + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    pick_row(false, title, detail, selected, disabled, on_press)
}

/// One row of a list to pick any number from: it has a box, empty until the
/// row is picked, so the list reads as one that takes several.
pub(crate) fn recipient_check_row(
    title: impl Fn() -> String + 'static,
    detail: impl Fn() -> String + 'static,
    selected: impl Fn() -> bool + 'static,
    disabled: impl Fn() -> bool + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    pick_row(true, title, detail, selected, disabled, on_press)
}

/// The box of a row that is picked by pressing it, drawn as the lists'
/// checkboxes are: the platforms mark picked rows with a disc on touch.
fn check_mark(
    checked: impl Fn() -> bool + Copy + 'static,
    dimmed: impl Fn() -> bool + 'static,
) -> View {
    let (side, round) = if is_desktop() {
        (px(16.0), false)
    } else {
        (px(22.0), true)
    };
    let mark = view()
        .test_id("check-mark")
        .size(side)
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(move || {
            if checked() {
                theme().primary
            } else {
                theme().input
            }
        })
        .bg(move || {
            if checked() {
                theme().primary
            } else {
                theme().card
            }
        })
        .opacity(move || if dimmed() { 0.5_f32 } else { 1.0_f32 })
        .accessibility_elements_hidden(true)
        .child(when(checked, || {
            icon(Icon::Check, IconSize::Sm).text_color(move || theme().primary_foreground)
        }));
    if round {
        mark.rounded_full()
    } else {
        mark.rounded_sm()
    }
}

fn pick_row(
    many: bool,
    title: impl Fn() -> String + 'static,
    detail: impl Fn() -> String + 'static,
    selected: impl Fn() -> bool + 'static,
    disabled: impl Fn() -> bool + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let title_value = computed(title);
    let detail_value = computed(detail);
    let selection = computed(selected);
    let unavailable = computed(disabled);
    let title = move || title_value.get();
    let detail = move || detail_value.get();
    let selected = move || selection.get();
    let disabled = move || unavailable.get();
    let mark = if many {
        check_mark(selected, move || disabled() && !selected()).into_element()
    } else {
        icon(Icon::Check, IconSize::Sm)
            .text_color(move || theme().primary)
            .opacity(move || if selected() { 1.0_f32 } else { 0.0_f32 })
            .accessibility_elements_hidden(true)
            .into_element()
    };
    let row = button()
        .flex_row()
        .items_center()
        .justify_start()
        .gap_3()
        .min_h(row_height())
        .px_2p5()
        .py_1p5()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent.opacity(0.65)))
        .active(|s| s.bg(move || theme().accent.opacity(0.8)))
        .selected_style(|s| s.bg(move || theme().accent))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .accessibility_label(move || {
            let title = title();
            let detail = detail();
            Some(SharedString::from(if detail.is_empty() {
                title
            } else {
                format!("{title}, {detail}")
            }))
        })
        .selected(selected)
        .disabled(disabled)
        .on_press(on_press)
        .child(mark)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .child(
                    text(title)
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || {
                            if disabled() {
                                theme().muted_foreground
                            } else {
                                theme().foreground
                            }
                        }),
                )
                .child(when(
                    move || !detail().is_empty(),
                    move || {
                        text(detail)
                            .text_xs()
                            .text_color(move || theme().muted_foreground)
                    },
                )),
        );
    settle(row, reduce_motion())
}

/// Bounds of the floating recipient autocomplete popover anchored to the input.
const SUGGESTION_MIN_WIDTH: Points = px(260.0);
const SUGGESTION_MAX_WIDTH: Points = px(360.0);

/// Floating autocomplete popover anchored to a recipient input (`anchor`),
/// sharing the app's popover surface and grow-from-trigger motion.
pub(crate) fn recipient_suggestions_popover(
    anchor: ElementRef,
    open: impl Fn() -> bool + 'static,
    on_dismiss: impl Fn() + 'static,
    content: impl IntoElement + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let material = material(Host::Popup);
    base_popover()
        .anchor(anchor)
        .open(open)
        .placement(Placement::Bottom)
        .align(Align::Start)
        .offset(px(4.0))
        .margin(px(8.0))
        .close_on_escape(true)
        .close_on_press_outside(true)
        .on_cancel(on_dismiss)
        .popup_macos(move || material.popup_macos())
        .popup_windows(move || material.popup_windows())
        .popup_style(move |s: StyleRefinement| {
            let s = s
                .min_w(SUGGESTION_MIN_WIDTH)
                .max_w(SUGGESTION_MAX_WIDTH)
                .p_1()
                .gap(HAIRLINE)
                .rounded(move || theme().radius)
                .border_curve(BorderCurve::Continuous);
            popup_motion(
                material.raise(s, Weight::Panel, Edge::All, || theme().popover),
                reduced,
            )
        })
        .popup_starting_style(move |s: StyleRefinement| popup_away(s, true, Align::Start))
        .popup_ending_style(move |s: StyleRefinement| popup_away(s, true, Align::Start))
        .child(
            view()
                .role(AccessibilityRole::Listbox)
                .gap(HAIRLINE)
                .child(content),
        )
}

/// A suggestion with an independent action to hide it from future results.
pub(crate) fn recipient_suggestion_option(
    name: impl Fn() -> Option<SharedString> + Copy + 'static,
    address: impl Fn() -> SharedString + Copy + 'static,
    selected: impl Fn() -> bool + Copy + 'static,
    on_pick: impl Fn() + 'static,
    on_hide: Option<impl Fn() + 'static>,
) -> impl IntoElement {
    let row = button()
        .flex_1()
        .min_w(px(0.0))
        .min_h(row_height())
        .px_2p5()
        .py_1()
        .flex_row()
        .items_center()
        .justify_start()
        .gap_1p5()
        .rounded(small_radius)
        .bg(move || {
            if selected() {
                theme().accent
            } else {
                theme().popover.opacity(0.0)
            }
        })
        .hover(|s| s.bg(move || theme().accent.opacity(0.65)))
        .active(|s| s.bg(move || theme().accent.opacity(0.8)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .role(AccessibilityRole::Option)
        .accessibility_label(move || {
            Some(match name() {
                Some(display) => SharedString::from(format!("{display} <{}>", address())),
                None => address(),
            })
        })
        .selected(selected)
        .on_press(on_pick)
        .child(when(
            move || name().is_some(),
            move || {
                text(move || name().unwrap_or_default())
                    .max_w(px(140.0))
                    .flex_shrink(0.0)
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().foreground)
            },
        ))
        .child(
            text(move || {
                let address = address();
                if name().is_some() {
                    SharedString::from(format!("<{address}>"))
                } else {
                    address
                }
            })
            .flex_1()
            .min_w(px(0.0))
            .truncate()
            .text_xs()
            .text_color(move || {
                if name().is_some() {
                    theme().muted_foreground
                } else {
                    theme().foreground
                }
            }),
        );
    let reduced = reduce_motion();
    view()
        .flex_row()
        .items_center()
        .gap_1()
        .child(row.when(!reduced, |b| b.transition().duration(INSTANT_MS).ease_out()))
        .child(on_hide.map(|hide| {
            sized_icon_button(ButtonSize::Sm, Icon::Close, move || {
                nsh_core::t!("compose.hide_suggestion", address = address())
            })
            .flex_shrink(0.0)
            .tooltip(tip(
                tr("compose.hide_suggestion_tooltip"),
                Placement::Bottom,
            ))
            .on_press(hide)
        }))
}

/// Compact attachment chip: file name and size open its preview, beside an
/// optional remove button.
pub(crate) fn attachment_chip(
    name: SharedString,
    size_label: SharedString,
    removable: bool,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_preview: impl Fn() + 'static,
    on_remove: impl Fn() + 'static,
) -> impl IntoElement {
    let remove_name = name.clone();
    let preview_name = name.clone();
    let file = button()
        .flex_row()
        .items_center()
        .gap_1p5()
        .px_1p5()
        .py_0p5()
        .rounded(small_radius)
        .hit_slop(touch_slop_across(px(20.0)))
        .hover(|s| s.bg(move || theme().accent.opacity(0.75)))
        .active(|s| s.bg(move || theme().accent))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .accessibility_label(move || {
            Some(SharedString::from(nsh_core::t!(
                "mail.reader.attachment_preview",
                name = preview_name
            )))
        })
        .on_press(on_preview)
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
        );
    view()
        .flex_row()
        .items_center()
        .gap_0p5()
        .px_1()
        .py_0p5()
        .rounded(small_radius)
        .bg(move || theme().secondary.opacity(0.75))
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .child(settle(file, reduce_motion()))
        .child(removable.then(|| {
            sized_icon_button(ButtonSize::Inset, Icon::Close, move || {
                nsh_core::t!("compose.remove_attachment", name = remove_name)
            })
            .disabled(disabled)
            .on_press(on_remove)
        }))
}

/// Inline borderless text input used inside compose header rows (recipients,
/// subject). `placeholder_key` is for a hint the row's label does not give
/// (how to add a recipient); a field its label already explains has none.
pub(crate) fn inline_header_input(
    value: Signal<String>,
    label_key: &'static str,
    placeholder_key: Option<&'static str>,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_change: impl Fn(String) + 'static,
    on_submit: impl Fn() + 'static,
) -> Input {
    input()
        .label(tr(label_key))
        .flex_1()
        .min_w(px(140.0))
        .min_h(control_height())
        .value(move || value.get())
        .placeholder(move || {
            placeholder_key
                .map(|key| nsh_core::t!(key).to_string())
                .unwrap_or_default()
        })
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
        .py_1()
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

/// A template's placeholder, named by `label` on one line, and what fills it.
pub(crate) fn placeholder_row(label: SharedString, content: impl IntoElement) -> View {
    view()
        .flex_row()
        .items_center()
        .gap_3()
        .py_1()
        .child(
            text(label)
                .w(px(132.0))
                .flex_shrink(0.0)
                .truncate()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(view().flex_1().min_w(px(0.0)).px_2().child(content))
}

#[cfg(test)]
mod tests {
    use nsh_core::{
        Size,
        element::desktop::window as app_window,
        keymap::When,
        platform::{Idiom, Os},
    };
    use nsh_engine::{EngineConfig, Root};
    use nsh_testing::Headless;

    use super::*;

    fn desktop_headless<C: nsh_core::element::Component<Props = ()>>() -> Headless {
        let mut config = EngineConfig {
            viewport: Size::new(px(1200.0), px(720.0)),
            ..EngineConfig::new(Root::of::<C>().translations(crate::i18n::translations()))
        };
        config.environment.os = Os::MacOs;
        config.environment.idiom = Idiom::Desktop;
        Headless::start(config).unwrap()
    }

    #[component]
    fn ChipLayoutFixture() -> impl IntoElement {
        app_window().id("main").content(|| {
            let input_val = signal(String::new());
            view().w_full().p_4().child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .child(view().test_id("short-chip").child(recipient_chip(
                        SharedString::from("Zerx"),
                        SharedString::from("Zerx <1603852@qq.com>"),
                        recipient_chip_label(SharedString::from("Zerx")),
                        || false,
                        || {},
                    )))
                    .child(view().test_id("long-chip").child(recipient_chip(
                        SharedString::from(
                            "reply+AUVXJ5PIYAIPMMXSBUPYTJ6K4J7L5M2N3O4P5Q6R7S8T9U@reply.github.com",
                        ),
                        SharedString::from(
                            "reply+AUVXJ5PIYAIPMMXSBUPYTJ6K4J7L5M2N3O4P5Q6R7S8T9U@reply.github.com",
                        ),
                        recipient_chip_label(SharedString::from(
                            "reply+AUVXJ5PIYAIPMMXSBUPYTJ6K4J7L5M2N3O4P5Q6R7S8T9U@reply.github.com",
                        )),
                        || false,
                        || {},
                    )))
                    .child(
                        input()
                            .test_id("recipient-input")
                            .flex_1()
                            .min_w(px(140.0))
                            .value(move || input_val.get()),
                    ),
            )
        })
    }

    #[component]
    fn AutocompleteFixture() -> impl IntoElement {
        app_window().id("main").content(|| {
            let input_val = signal(String::new());
            let candidates = signal(Vec::<(Option<&'static str>, &'static str)>::new());
            let selected = signal(0_usize);
            let focused = signal(false);
            let chosen = signal(String::new());
            let anchor = element_ref();

            effect(move || {
                if !focused.get() || candidates.with(Vec::is_empty) {
                    return;
                }
                let opts = KeyOptions {
                    when: When::Always,
                    repeat: true,
                    for_focus: true,
                    ..Default::default()
                };
                let step = move |delta: isize| {
                    let len = candidates.with_untracked(Vec::len);
                    if len == 0 {
                        return;
                    }
                    selected.update(|idx| {
                        let cur = (*idx).min(len - 1);
                        *idx = if delta >= 0 {
                            (cur + 1) % len
                        } else if cur == 0 {
                            len - 1
                        } else {
                            cur - 1
                        };
                    });
                };
                for key in ["down", "ctrl+n"] {
                    on_key_with(key, opts, move |_| step(1));
                }
                for key in ["up", "ctrl+p"] {
                    on_key_with(key, opts, move |_| step(-1));
                }
            });
            view()
                .w_full()
                .p_4()
                .child(
                    input()
                        .test_id("to-input")
                        .element_ref(&anchor)
                        .value(move || input_val.get())
                        .on_focus(move || focused.set(true))
                        .on_blur(move || focused.set(false))
                        .on_change(move |v: &str| {
                            input_val.set(v.to_owned());
                            if v.trim().is_empty() {
                                candidates.set(Vec::new());
                            } else {
                                candidates.set(vec![
                                    (Some("Zerx"), "1603852@qq.com"),
                                    (None, "clown166997982@gmail.com"),
                                    (Some("Alice"), "alice@example.org"),
                                ]);
                            }
                            selected.set(0);
                        })
                        .on_submit(move |_: &str| {
                            if let Some((_, addr)) = candidates
                                .with_untracked(|list| list.get(selected.get_untracked()).copied())
                            {
                                chosen.set(addr.to_owned());
                                candidates.set(Vec::new());
                                anchor.focus();
                            }
                        }),
                )
                .child(recipient_suggestions_popover(
                    anchor,
                    move || !candidates.with(Vec::is_empty),
                    move || candidates.set(Vec::new()),
                    each(
                        move || candidates.get(),
                        |(_, addr): &(Option<&'static str>, &'static str)| *addr,
                        move |item, idx| {
                            let (name, addr) = item.get_untracked();
                            recipient_suggestion_option(
                                move || name.map(SharedString::from),
                                move || SharedString::from(addr),
                                move || selected.get() == idx.get(),
                                move || {
                                    chosen.set(addr.to_owned());
                                    candidates.set(Vec::new());
                                },
                                None::<fn()>,
                            )
                        },
                    ),
                ))
                .child(text(move || format!("chosen:{}", chosen.get())))
        })
    }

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

    #[test]
    fn recipient_chip_hugs_short_labels_and_caps_long_labels_without_empty_tail() {
        let mut app = desktop_headless::<ChipLayoutFixture>();
        app.wait_for("Zerx").unwrap();
        let screen = app.screen();
        let short_chip = screen.layout("id:short-chip").unwrap().unwrap().bounds;
        let long_chip = screen.layout("id:long-chip").unwrap().unwrap().bounds;
        let input_box = screen.layout("id:recipient-input").unwrap().unwrap().bounds;

        assert!(
            short_chip.size.width < px(140.0),
            "short chip should hug its label, got {:?}",
            short_chip.size.width
        );
        assert!(
            long_chip.size.width <= CHIP_MAX_WIDTH + px(0.5),
            "long chip must be capped at {:?}, got {:?}",
            CHIP_MAX_WIDTH,
            long_chip.size.width
        );
        assert!(
            long_chip.size.width > short_chip.size.width,
            "long chip should grow up to its max width"
        );
        // Input must start immediately after the long chip (no hidden blank tail).
        let gap = input_box.origin.x - (long_chip.origin.x + long_chip.size.width);
        assert!(
            gap <= px(10.0),
            "input started too far after long chip: gap={gap:?}, chip={long_chip:?}, input={input_box:?}"
        );
    }

    #[test]
    fn recipient_autocomplete_popover_is_bounded_and_navigates_with_ctrl_np_and_arrows() {
        let mut app = desktop_headless::<AutocompleteFixture>();
        app.wait_for("text:chosen:").unwrap();
        app.type_text("id:to-input", "16").unwrap();
        app.wait_for("<1603852@qq.com>").unwrap();
        let listbox = app.screen().layout("role:listbox").unwrap().unwrap().bounds;
        assert!(
            listbox.size.width <= SUGGESTION_MAX_WIDTH + px(1.0),
            "autocomplete popover must not be full-width on 1200px viewport, got {:?}",
            listbox.size.width
        );

        // Navigate with ctrl+n, down, ctrl+p, up, then commit with Enter.
        // 0 -> ctrl+n -> 1 -> down -> 2 -> ctrl+p -> 1 -> up -> 0 -> ctrl+n -> 1
        app.press_key("ctrl+n").unwrap();
        app.press_key("down").unwrap();
        app.press_key("ctrl+p").unwrap();
        app.press_key("up").unwrap();
        app.press_key("ctrl+n").unwrap();
        app.press_key("enter").unwrap();
        app.wait_for("text:chosen:clown166997982@gmail.com")
            .unwrap();

        // Re-open suggestions and verify Escape dismisses the popover.
        app.type_text("id:to-input", "a").unwrap();
        app.wait_for("<alice@example.org>").unwrap();
        app.press_key("escape").unwrap();
        app.wait_for_gone("<alice@example.org>", std::time::Duration::from_secs(2))
            .unwrap();
    }

    #[component]
    fn BackspaceChipFixture() -> impl IntoElement {
        app_window().id("main").content(|| {
            let chips = signal(vec!["Zerx", "Claude Team"]);
            let input_val = signal(String::new());
            let focused = signal(false);

            effect(move || {
                if !focused.get() || !input_val.with(String::is_empty) || chips.with(Vec::is_empty)
                {
                    return;
                }
                let opts = KeyOptions {
                    when: When::Always,
                    repeat: true,
                    for_focus: true,
                    ..Default::default()
                };
                on_key_with("backspace", opts, move |_| {
                    chips.update(|list| {
                        list.pop();
                    });
                });
            });

            view().w_full().p_4().child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .child(each(
                        move || chips.get(),
                        |name: &&'static str| *name,
                        move |item, _| {
                            let label = SharedString::from(item.get_untracked());
                            recipient_chip(
                                label.clone(),
                                label.clone(),
                                recipient_chip_label(label),
                                || false,
                                || {},
                            )
                        },
                    ))
                    .child(
                        input()
                            .test_id("bs-input")
                            .flex_1()
                            .min_w(px(140.0))
                            .value(move || input_val.get())
                            .on_focus(move || focused.set(true))
                            .on_blur(move || focused.set(false))
                            .on_change(move |v: &str| input_val.set(v.to_owned())),
                    ),
            )
        })
    }

    #[test]
    fn backspace_on_empty_recipient_input_removes_last_chip() {
        let mut app = desktop_headless::<BackspaceChipFixture>();
        app.wait_for("Claude Team").unwrap();

        // Typing a character and pressing Backspace must only clear the input,
        // not delete the last chip.
        app.type_text("id:bs-input", "a").unwrap();
        app.press_key("backspace").unwrap();
        assert!(app.screen().shows("Claude Team"));

        // Pressing Backspace when empty removes the last chip ("Claude Team").
        app.press_key("backspace").unwrap();
        app.wait_for_gone("Claude Team", std::time::Duration::from_secs(2))
            .unwrap();
        assert!(app.screen().shows("Zerx"));

        // Pressing Backspace again removes "Zerx".
        app.press_key("backspace").unwrap();
        app.wait_for_gone("Zerx", std::time::Duration::from_secs(2))
            .unwrap();
    }
}
