//! Markdown parser that converts pulldown-cmark events to structured `ContentBlock`s.

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};

use crate::theme::MdTheme;
use crate::types::{ContentBlock, ListItem, TaskListItem};

/// State for tracking list nesting during parsing.
struct ListContext {
    _ordered: bool,
    start: u32,
    items: Vec<ListItem>,
    /// Text captured in the parent item before this (nested) list started;
    /// re-attached to the parent item when the nested list ends (review M-28).
    pending_text: Vec<Line<'static>>,
}

/// Markdown renderer that converts pulldown-cmark events to structured content blocks.
#[expect(
    missing_debug_implementations,
    reason = "theme is a trait object without a Debug bound"
)]
pub struct MarkdownRenderer<'a> {
    pub theme: &'a dyn MdTheme,
}

impl<'a> MarkdownRenderer<'a> {
    pub fn new(theme: &'a dyn MdTheme) -> Self {
        Self { theme }
    }

    /// Parse markdown text and return structured content blocks.
    #[must_use]
    pub fn render(&self, markdown: &str) -> Vec<ContentBlock> {
        let mut options = Options::empty();
        options.insert(Options::ENABLE_STRIKETHROUGH);
        options.insert(Options::ENABLE_TABLES);
        options.insert(Options::ENABLE_FOOTNOTES);
        options.insert(Options::ENABLE_TASKLISTS);

        // Normalize Unicode bullets to ASCII so pulldown-cmark recognizes lists.
        let normalized = Self::normalize_list_markers(markdown);
        let parser = Parser::new_ext(&normalized, options);
        self.events_to_blocks(parser)
    }

    /// Normalize Unicode list markers to ASCII so pulldown-cmark recognizes them.
    ///
    /// Fence-aware (review M-27): lines inside fenced code blocks and 4-space
    /// indented code are left untouched — LLM output frequently contains
    /// bullet lists inside code examples, and rewriting those glyphs corrupts
    /// the rendered code.
    #[must_use]
    pub fn normalize_list_markers(md: &str) -> String {
        let mut in_fence = false;
        let mut fence_marker = "";
        md.lines()
            .map(|line| {
                // Toggle fenced code blocks (``` or ~~~, 3+ chars).
                let trimmed = line.trim_start();
                if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                    let marker = if trimmed.starts_with("```") {
                        "```"
                    } else {
                        "~~~"
                    };
                    if !in_fence {
                        in_fence = true;
                        fence_marker = marker;
                    } else if line.starts_with(fence_marker) {
                        in_fence = false;
                    }
                    return line.to_string();
                }
                // Indented code (4+ spaces) is never a list marker.
                if in_fence || line.starts_with("    ") {
                    return line.to_string();
                }

                let leading_ws_len = line.len() - line.trim_start().len();
                let t = line.trim_start();
                if t.starts_with('•')
                    || t.starts_with('◦')
                    || t.starts_with('▪')
                    || t.starts_with('■')
                    || t.starts_with('●')
                    || t.starts_with('○')
                    || t.starts_with('◇')
                    || t.starts_with('▸')
                {
                    let rest = t.chars().skip(1).collect::<String>();
                    let rest = rest.strip_prefix(' ').unwrap_or(&rest);
                    format!("{}- {}", &line[..leading_ws_len], rest)
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn events_to_blocks(&self, parser: Parser) -> Vec<ContentBlock> {
        let mut blocks: Vec<ContentBlock> = Vec::new();

        // Inline state
        let mut current_spans: Vec<Span<'static>> = Vec::new();
        let mut current_lines: Vec<Line<'static>> = Vec::new();
        let mut in_bold = false;
        let mut in_italic = false;
        let mut in_strikethrough = false;
        let mut is_heading = false;
        let mut heading_level: u8 = 0;
        let mut in_link = false;
        let mut link_url = String::new();
        let mut link_text = String::new();
        let mut in_block_quote = false;

        // Block-level state
        let mut in_code_block = false;
        let mut code_block_lang = String::new();
        let mut code_block_content = String::new();

        // Table state
        let mut in_table = false;
        let mut _table_col_count: usize = 0;
        let mut table_headers: Vec<String> = Vec::new();
        let mut table_rows: Vec<Vec<String>> = Vec::new();
        let mut table_current_row: Vec<String> = Vec::new();
        let mut table_current_cell = String::new();
        let mut in_table_cell = false;

        // List state — stack for nesting
        let mut list_stack: Vec<ListContext> = Vec::new();
        let mut in_list = false;

        // Helper: flush current spans to current_lines
        let flush_spans = |spans: &mut Vec<Span<'static>>, lines: &mut Vec<Line<'static>>| {
            if !spans.is_empty() {
                lines.push(Line::from(std::mem::take(spans)));
            }
        };

        // Helper: flush current lines to a paragraph block
        let flush_paragraph = |blocks: &mut Vec<ContentBlock>,
                               lines: &mut Vec<Line<'static>>,
                               heading: bool,
                               level: u8,
                               _theme: &dyn MdTheme| {
            if lines.is_empty() {
                return;
            }
            let text = Text::from(std::mem::take(lines));
            if heading {
                blocks.push(ContentBlock::Heading { level, text });
            } else {
                blocks.push(ContentBlock::Paragraph { text });
            }
        };

        // Helper: get span style for inline formatting
        let get_span_style = |bold: bool,
                              italic: bool,
                              strikethrough: bool,
                              heading: bool,
                              theme: &dyn MdTheme|
         -> Style {
            let mut style = if heading {
                theme.heading_style()
            } else {
                theme.text_style()
            };
            if bold {
                style = style.add_modifier(Modifier::BOLD);
            }
            if italic {
                style = style.add_modifier(Modifier::ITALIC);
            }
            if strikethrough {
                style = style.add_modifier(Modifier::CROSSED_OUT);
                style = style.fg(theme.text_muted_color());
            }
            style
        };

        for event in parser {
            match event {
                // ─── Headings ───
                Event::Start(Tag::Heading { level, .. }) => {
                    flush_spans(&mut current_spans, &mut current_lines);
                    is_heading = true;
                    heading_level = level as u8;
                }
                Event::End(TagEnd::Heading(_)) => {
                    flush_spans(&mut current_spans, &mut current_lines);
                    flush_paragraph(
                        &mut blocks,
                        &mut current_lines,
                        true,
                        heading_level,
                        self.theme,
                    );
                    is_heading = false;
                }

                // ─── Code blocks ───
                Event::Start(Tag::CodeBlock(kind)) => {
                    flush_spans(&mut current_spans, &mut current_lines);
                    flush_paragraph(&mut blocks, &mut current_lines, false, 0, self.theme);
                    in_code_block = true;
                    code_block_content.clear();
                    code_block_lang = match kind {
                        CodeBlockKind::Fenced(lang) => lang.to_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                }
                Event::End(TagEnd::CodeBlock) => {
                    in_code_block = false;
                    blocks.push(ContentBlock::CodeBlock {
                        lang: std::mem::take(&mut code_block_lang),
                        content: std::mem::take(&mut code_block_content),
                    });
                }

                // ─── Lists ───
                Event::Start(Tag::List(start)) => {
                    flush_spans(&mut current_spans, &mut current_lines);
                    if in_list {
                        // Nested list: the text captured so far belongs to the
                        // parent item. Stash it on the PARENT context so it can
                        // be re-attached after the nested list ends (review
                        // M-28) — the parent's End(Item) fires only after the
                        // nested End(List), and by then current_lines has been
                        // consumed by the child items.
                        if let Some(parent) = list_stack.last_mut() {
                            parent
                                .pending_text
                                .extend(std::mem::take(&mut current_lines));
                        }
                    } else {
                        flush_paragraph(&mut blocks, &mut current_lines, false, 0, self.theme);
                    }
                    let ordered = start.is_some();
                    let start_val = start.map(|s| s as u32).unwrap_or(1);
                    list_stack.push(ListContext {
                        _ordered: ordered,
                        start: start_val,
                        items: Vec::new(),
                        pending_text: Vec::new(),
                    });
                    in_list = true;
                }
                Event::End(TagEnd::List(is_ordered)) => {
                    if let Some(ctx) = list_stack.pop() {
                        // Review M-28: text captured between two nested lists
                        // (e.g. "B" in "- A / - sub1 / B / - sub2") was consumed
                        // by the child item's End(Item) before this End(List)
                        // fires. Recover it from the last child that has more
                        // than one line (a single-line child's only line is its
                        // own content, not stray text). The stray text lands in
                        // the child that was open when the text arrived — which
                        // may not be the last child if another list started after.
                        // This must run BEFORE the pending_text re-attach so the
                        // recovered line lands after the parent's own text.
                        if !list_stack.is_empty()
                            && let Some(parent) = list_stack.last_mut()
                            && let Some(last_item) = parent.items.last_mut()
                        {
                            for child in last_item.children.iter_mut().rev() {
                                if child.text.lines.len() > 1 {
                                    let recovered = child.text.lines.pop().unwrap();
                                    last_item.text.lines.push(recovered);
                                    break;
                                }
                            }
                        }
                        // Re-attach text the parent item captured before this
                        // nested list started (review M-28): it belongs to the
                        // parent item, after the nested list's children.
                        // Read from the PARENT ctx's pending_text (still on the
                        // stack), not the child ctx's (which is empty).
                        if let Some(parent) = list_stack.last_mut()
                            && !parent.pending_text.is_empty()
                            && let Some(last_item) = parent.items.last_mut()
                        {
                            last_item
                                .text
                                .lines
                                .extend(std::mem::take(&mut parent.pending_text));
                        }
                        // Filter out empty list items (artifacts of LLM formatting noise)
                        let items: Vec<_> = ctx
                            .items
                            .into_iter()
                            .filter(|item| !item.text.lines.is_empty() || !item.children.is_empty())
                            .collect();
                        if list_stack.is_empty() {
                            // Top-level list ended — push as block
                            if items.is_empty() {
                                in_list = false;
                                continue;
                            }
                            if items.iter().any(Self::item_is_task) {
                                // Any item carries a checkbox → whole list is a task list
                                // (unmarked items render as unchecked, GitHub-style).
                                blocks.push(ContentBlock::TaskList {
                                    items: Self::to_task_items(&items),
                                });
                            } else if is_ordered {
                                blocks.push(ContentBlock::List {
                                    ordered: true,
                                    start: ctx.start,
                                    items,
                                });
                            } else {
                                blocks.push(ContentBlock::List {
                                    ordered: false,
                                    start: 1,
                                    items,
                                });
                            }
                            in_list = false;
                        } else if let Some(last_item) =
                            list_stack.last_mut().and_then(|p| p.items.last_mut())
                        {
                            // Nested list ended — attach children to parent's last item
                            if !items.is_empty() {
                                last_item.children.extend(items);
                            }
                            // Review M-28: text captured between two nested lists
                            // (e.g. "B" in "- A / - sub1 / B / - sub2") was consumed
                            // by the child item's End(Item) before this End(List)
                            // fires. Recover it from the last child that has more
                            // than one line (a single-line child's only line is its
                            // own content, not stray text). The stray text lands in
                            // the child that was open when the text arrived — which
                            // may not be the last child if another list started after.
                            for child in last_item.children.iter_mut().rev() {
                                if child.text.lines.len() > 1 {
                                    let recovered = child.text.lines.pop().unwrap();
                                    last_item.text.lines.push(recovered);
                                    break;
                                }
                            }
                        }
                    }
                }
                Event::Start(Tag::Item) => {
                    flush_spans(&mut current_spans, &mut current_lines);
                    // Start a new list item with empty text
                    if let Some(ctx) = list_stack.last_mut() {
                        ctx.items.push(ListItem {
                            text: Text::from(Vec::new()),
                            children: Vec::new(),
                            checked: None,
                        });
                    }
                }
                Event::End(TagEnd::Item) => {
                    // Flush accumulated text into the current item.
                    // Use extend instead of replace: if the item already has text
                    // (e.g. captured before a nested list started), we append rather
                    // than overwrite with empty current_lines.
                    if let Some(last_item) =
                        list_stack.last_mut().and_then(|ctx| ctx.items.last_mut())
                    {
                        flush_spans(&mut current_spans, &mut current_lines);
                        if !current_lines.is_empty() {
                            last_item
                                .text
                                .lines
                                .extend(std::mem::take(&mut current_lines));
                        }
                    }
                }

                // ─── Task list markers ───
                Event::TaskListMarker(checked) => {
                    // Mark the current item of the innermost list as a task item.
                    if let Some(last_item) =
                        list_stack.last_mut().and_then(|ctx| ctx.items.last_mut())
                    {
                        last_item.checked = Some(checked);
                    }
                }

                // ─── Inline formatting ───
                Event::Start(Tag::Emphasis) => {
                    in_italic = true;
                }
                Event::End(TagEnd::Emphasis) => {
                    in_italic = false;
                }
                Event::Start(Tag::Strong) => {
                    in_bold = true;
                }
                Event::End(TagEnd::Strong) => {
                    in_bold = false;
                }
                Event::Start(Tag::Strikethrough) => {
                    in_strikethrough = true;
                }
                Event::End(TagEnd::Strikethrough) => {
                    in_strikethrough = false;
                }

                Event::Start(Tag::Link { dest_url: url, .. }) => {
                    in_link = true;
                    link_url = url.to_string();
                    link_text.clear();
                }
                Event::End(TagEnd::Link) => {
                    if in_link {
                        in_link = false;
                        let text = if link_text.is_empty() {
                            &link_url
                        } else {
                            &link_text
                        };
                        let span =
                            Span::styled(format!("{text} ({link_url})"), self.theme.link_style());
                        if in_table && in_table_cell {
                            // Link inside a table cell: the label lands in the
                            // cell (review M-29b), not a stray top-level span.
                            table_current_cell.push_str(text);
                        } else {
                            current_spans.push(span);
                        }
                        link_text.clear();
                        link_url.clear();
                    }
                }

                // ─── Block quotes ───
                Event::Start(Tag::BlockQuote(_)) => {
                    flush_spans(&mut current_spans, &mut current_lines);
                    flush_paragraph(&mut blocks, &mut current_lines, false, 0, self.theme);
                    in_block_quote = true;
                }
                Event::End(TagEnd::BlockQuote(_)) => {
                    flush_spans(&mut current_spans, &mut current_lines);
                    if !current_lines.is_empty() {
                        let text = Text::from(std::mem::take(&mut current_lines));
                        blocks.push(ContentBlock::BlockQuote { text });
                    }
                    in_block_quote = false;
                }

                // ─── Tables ───
                Event::Start(Tag::Table(_alignments)) => {
                    flush_spans(&mut current_spans, &mut current_lines);
                    flush_paragraph(&mut blocks, &mut current_lines, false, 0, self.theme);
                    in_table = true;
                    table_headers.clear();
                    table_rows.clear();
                    table_current_row.clear();
                    table_current_cell.clear();
                }
                Event::End(TagEnd::Table) => {
                    // Push any remaining row
                    if !table_current_row.is_empty() {
                        table_rows.push(std::mem::take(&mut table_current_row));
                    }
                    blocks.push(ContentBlock::Table {
                        headers: std::mem::take(&mut table_headers),
                        rows: std::mem::take(&mut table_rows),
                    });
                    in_table = false;
                    _table_col_count = 0;
                }
                Event::End(TagEnd::TableHead) => {
                    table_headers = std::mem::take(&mut table_current_row);
                }
                Event::End(TagEnd::TableRow) => {
                    if !table_current_row.is_empty() {
                        table_rows.push(std::mem::take(&mut table_current_row));
                    }
                }
                Event::Start(Tag::TableCell) => {
                    let was_in_cell = in_table_cell;
                    in_table_cell = true;
                    if was_in_cell {
                        table_current_cell.clear();
                    }
                }
                Event::End(TagEnd::TableCell) => {
                    in_table_cell = false;
                    table_current_row.push(std::mem::take(&mut table_current_cell));
                }

                // ─── Paragraphs ───
                Event::Start(Tag::Paragraph) => {}
                Event::End(TagEnd::Paragraph) => {
                    if in_list {
                        // Inside a list item — text goes to the item, not a separate block
                        // (flushed on End(Item))
                    } else if in_block_quote {
                        // Inside a block quote — flush spans to lines first, then
                        // separate consecutive paragraphs with a blank line so
                        // multi-paragraph quotes keep their structure (review L-49).
                        flush_spans(&mut current_spans, &mut current_lines);
                        // Guard on the last line being non-empty: a trailing
                        // blank Line must not be doubled.
                        let last_is_blank = current_lines
                            .last()
                            .is_some_and(|l| l.spans.iter().all(|s| s.content.is_empty()));
                        if !current_lines.is_empty() && !last_is_blank {
                            current_lines.push(Line::default());
                        }
                    } else {
                        flush_spans(&mut current_spans, &mut current_lines);
                        flush_paragraph(&mut blocks, &mut current_lines, false, 0, self.theme);
                    }
                }

                // ─── Text and Code ───
                Event::Text(text) => {
                    if in_code_block {
                        code_block_content.push_str(&text);
                        continue;
                    }
                    if in_link {
                        link_text.push_str(&text);
                        continue;
                    }
                    if in_table {
                        // In table: go to current cell
                        if in_table_cell {
                            table_current_cell.push_str(&text);
                        }
                        continue;
                    }
                    let style = get_span_style(
                        in_bold,
                        in_italic,
                        in_strikethrough,
                        is_heading,
                        self.theme,
                    );
                    current_spans.push(Span::styled(text.to_string(), style));
                }
                Event::Code(text) => {
                    if in_code_block {
                        code_block_content.push_str(&text);
                        continue;
                    }
                    if in_link {
                        // Code span inside a link (review M-29a): the text is
                        // part of the link label, not a stray top-level span.
                        link_text.push_str(&text);
                        continue;
                    }
                    if in_table && in_table_cell {
                        table_current_cell.push_str(&text);
                        continue;
                    }
                    current_spans.push(Span::styled(
                        text.to_string(),
                        self.theme.inline_code_style(),
                    ));
                }

                // ─── Breaks ───
                Event::SoftBreak => {
                    if !in_code_block {
                        flush_spans(&mut current_spans, &mut current_lines);
                    }
                }
                Event::HardBreak => {
                    if !in_code_block {
                        flush_spans(&mut current_spans, &mut current_lines);
                        current_lines.push(Line::default());
                    }
                }

                // ─── Horizontal rule ───
                Event::Rule => {
                    flush_spans(&mut current_spans, &mut current_lines);
                    flush_paragraph(&mut blocks, &mut current_lines, false, 0, self.theme);
                    blocks.push(ContentBlock::Rule);
                }

                // ─── Footnotes (review L-48) ───
                // ENABLE_FOOTNOTES is on, so these events arrive; without
                // handlers the `[^n]` markers vanished and definitions
                // rendered as unlabelled paragraphs.
                Event::FootnoteReference(id) => {
                    let style = get_span_style(
                        in_bold,
                        in_italic,
                        in_strikethrough,
                        is_heading,
                        self.theme,
                    );
                    current_spans.push(Span::styled(format!("[^{id}]"), style));
                }
                Event::Start(Tag::FootnoteDefinition(id)) => {
                    flush_spans(&mut current_spans, &mut current_lines);
                    flush_paragraph(&mut blocks, &mut current_lines, false, 0, self.theme);
                    // Label the definition paragraph so it is not a stray block.
                    current_spans.push(Span::styled(format!("[^{id}]: "), self.theme.text_style()));
                }
                Event::End(TagEnd::FootnoteDefinition) => {
                    flush_spans(&mut current_spans, &mut current_lines);
                    flush_paragraph(&mut blocks, &mut current_lines, false, 0, self.theme);
                }

                // ─── Task list end ───
                _ => {}
            }
        }

        // Flush any remaining state
        flush_spans(&mut current_spans, &mut current_lines);
        if !current_lines.is_empty() && !in_list {
            flush_paragraph(&mut blocks, &mut current_lines, false, 0, self.theme);
        }

        blocks
    }

    /// True if the item or any descendant carries a task-list checkbox.
    fn item_is_task(item: &ListItem) -> bool {
        item.checked.is_some() || item.children.iter().any(Self::item_is_task)
    }

    /// Flatten a (possibly nested) list into task items; unmarked items are unchecked.
    fn to_task_items(items: &[ListItem]) -> Vec<TaskListItem> {
        let mut out = Vec::new();
        for item in items {
            out.push(TaskListItem {
                checked: item.checked.unwrap_or(false),
                text: item.text.clone(),
            });
            out.extend(Self::to_task_items(&item.children));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    struct TestTheme;
    impl MdTheme for TestTheme {
        fn text_style(&self) -> Style {
            Style::default()
        }
        fn heading_style(&self) -> Style {
            Style::default().add_modifier(Modifier::BOLD)
        }
        fn text_muted_color(&self) -> Color {
            Color::Gray
        }
        fn link_style(&self) -> Style {
            Style::default().fg(Color::Blue)
        }
        fn inline_code_style(&self) -> Style {
            Style::default().fg(Color::Cyan)
        }
        fn list_bullet_style(&self) -> Style {
            Style::default().fg(Color::Green)
        }
        fn code_block_style(&self) -> Style {
            Style::default().bg(Color::Rgb(30, 30, 30))
        }
        fn text_dim_color(&self) -> Color {
            Color::DarkGray
        }
        fn text_muted_style(&self) -> Style {
            Style::default().fg(Color::DarkGray)
        }
    }

    fn render(md: &str) -> Vec<ContentBlock> {
        MarkdownRenderer::new(&TestTheme).render(md)
    }

    fn block_type(b: &ContentBlock) -> &'static str {
        match b {
            ContentBlock::Paragraph { .. } => "Paragraph",
            ContentBlock::Heading { .. } => "Heading",
            ContentBlock::CodeBlock { .. } => "CodeBlock",
            ContentBlock::Table { .. } => "Table",
            ContentBlock::List { .. } => "List",
            ContentBlock::TaskList { .. } => "TaskList",
            ContentBlock::BlockQuote { .. } => "BlockQuote",
            ContentBlock::Rule => "Rule",
        }
    }

    fn text_str(text: &ratatui::text::Text<'_>) -> String {
        let mut result = String::new();
        for line in &text.lines {
            for span in &line.spans {
                result.push_str(span.content.as_ref());
            }
        }
        result
    }

    // ─── Empty / whitespace ───

    #[test]
    fn render_empty_string() {
        assert!(render("").is_empty());
    }

    #[test]
    fn render_whitespace_only() {
        assert!(render("   \n\n   ").is_empty());
    }

    // ─── Paragraphs ───

    #[test]
    fn render_single_paragraph() {
        let blocks = render("Hello world");
        assert_eq!(blocks.len(), 1);
        assert_eq!(block_type(&blocks[0]), "Paragraph");
        if let ContentBlock::Paragraph { text } = &blocks[0] {
            assert_eq!(text_str(text), "Hello world");
        }
    }

    #[test]
    fn render_multiple_paragraphs() {
        let blocks = render("Para one\n\nPara two");
        assert_eq!(blocks.len(), 2);
        assert_eq!(block_type(&blocks[0]), "Paragraph");
        assert_eq!(block_type(&blocks[1]), "Paragraph");
    }

    // ─── Headings ───

    #[test]
    fn render_h1() {
        let blocks = render("# Title");
        assert_eq!(blocks.len(), 1);
        if let ContentBlock::Heading { level, text } = &blocks[0] {
            assert_eq!(*level, 1);
            assert_eq!(text_str(text), "Title");
        } else {
            panic!("Expected Heading");
        }
    }

    #[test]
    fn render_h2() {
        let blocks = render("## Subtitle");
        assert_eq!(blocks.len(), 1);
        if let ContentBlock::Heading { level, text } = &blocks[0] {
            assert_eq!(*level, 2);
            assert_eq!(text_str(text), "Subtitle");
        } else {
            panic!("Expected Heading");
        }
    }

    #[test]
    fn render_h3_through_h6() {
        for (level, prefix) in [(3, "###"), (4, "####"), (5, "#####"), (6, "######")] {
            let blocks = render(&format!("{prefix} Heading {level}"));
            assert_eq!(blocks.len(), 1, "H{level} should produce 1 block");
            if let ContentBlock::Heading { level: l, .. } = &blocks[0] {
                assert_eq!(*l, level, "H{level} level mismatch");
            } else {
                panic!("Expected Heading for H{level}");
            }
        }
    }

    // ─── Code blocks ───

    #[test]
    fn render_fenced_code_with_language() {
        let blocks = render("```rust\nfn main() {}\n```");
        assert_eq!(blocks.len(), 1);
        if let ContentBlock::CodeBlock { lang, content } = &blocks[0] {
            assert_eq!(lang, "rust");
            assert_eq!(content, "fn main() {}\n");
        } else {
            panic!("Expected CodeBlock");
        }
    }

    #[test]
    fn render_indented_code_block() {
        let blocks = render("    fn main() {}\n");
        assert_eq!(blocks.len(), 1);
        if let ContentBlock::CodeBlock { lang, content } = &blocks[0] {
            assert!(lang.is_empty(), "Indented code should have empty lang");
            assert!(content.contains("fn main"));
        } else {
            panic!("Expected CodeBlock");
        }
    }

    #[test]
    fn render_empty_code_block() {
        let blocks = render("```\n```\n");
        assert_eq!(blocks.len(), 1);
        if let ContentBlock::CodeBlock { lang, content } = &blocks[0] {
            assert_eq!(lang, "");
            assert_eq!(content, "");
        } else {
            panic!("Expected CodeBlock");
        }
    }

    #[test]
    fn render_code_block_multiline() {
        let blocks = render("```python\ndef foo():\n    return 42\n```\n");
        if let ContentBlock::CodeBlock { lang, content } = &blocks[0] {
            assert_eq!(lang, "python");
            assert!(content.contains("def foo"));
            assert!(content.contains("return 42"));
        } else {
            panic!("Expected CodeBlock");
        }
    }

    // ─── Inline formatting ───

    #[test]
    fn render_bold_text() {
        let blocks = render("**bold text**");
        if let ContentBlock::Paragraph { text } = &blocks[0] {
            assert_ne!(text.lines, [] as [ratatui::prelude::Line<'_>; 0]);
            let spans = &text.lines[0].spans;
            assert_ne!(spans.as_slice(), []);
            assert!(
                spans[0].style.add_modifier(Modifier::BOLD) == spans[0].style,
                "Should have BOLD modifier"
            );
        } else {
            panic!("Expected Paragraph");
        }
    }

    #[test]
    fn render_italic_text() {
        let blocks = render("*italic text*");
        if let ContentBlock::Paragraph { text } = &blocks[0] {
            assert_ne!(text.lines, [] as [ratatui::prelude::Line<'_>; 0]);
            let spans = &text.lines[0].spans;
            assert_ne!(spans.as_slice(), []);
            assert!(
                spans[0].style.add_modifier(Modifier::ITALIC) == spans[0].style,
                "Should have ITALIC modifier"
            );
        } else {
            panic!("Expected Paragraph");
        }
    }

    #[test]
    fn render_strikethrough_text() {
        let blocks = render("~~deleted~~");
        if let ContentBlock::Paragraph { text } = &blocks[0] {
            let spans = &text.lines[0].spans;
            assert_ne!(spans.as_slice(), []);
            assert!(
                spans[0].style.add_modifier(Modifier::CROSSED_OUT) == spans[0].style,
                "Should have CROSSED_OUT"
            );
            assert_eq!(spans[0].style.fg, Some(Color::Gray));
        } else {
            panic!("Expected Paragraph");
        }
    }

    #[test]
    fn render_bold_italic_combined() {
        let blocks = render("***bold italic***");
        if let ContentBlock::Paragraph { text } = &blocks[0] {
            let spans = &text.lines[0].spans;
            assert_ne!(spans.as_slice(), []);
            let s = spans[0].style;
            assert!(s.add_modifier(Modifier::BOLD) == s, "Should have BOLD");
            assert!(s.add_modifier(Modifier::ITALIC) == s, "Should have ITALIC");
        } else {
            panic!("Expected Paragraph");
        }
    }

    #[test]
    fn render_inline_code() {
        let blocks = render("Use `cargo test`");
        if let ContentBlock::Paragraph { text } = &blocks[0] {
            let spans = &text.lines[0].spans;
            // Should have at least 2 spans: "Use " and "cargo test"
            assert!(
                spans.len() >= 2,
                "Expected at least 2 spans, got {}",
                spans.len()
            );
        } else {
            panic!("Expected Paragraph");
        }
    }

    // ─── Links ───

    #[test]
    fn render_link_with_text() {
        let blocks = render("[click here](https://example.com)");
        if let ContentBlock::Paragraph { text } = &blocks[0] {
            let t = text_str(text);
            assert!(t.contains("click here"));
            assert!(t.contains("https://example.com"));
        } else {
            panic!("Expected Paragraph");
        }
    }

    #[test]
    fn render_link_without_text() {
        let blocks = render("[](https://example.com)");
        if let ContentBlock::Paragraph { text } = &blocks[0] {
            let t = text_str(text);
            // When link_text is empty, uses URL as text
            assert!(t.contains("https://example.com"));
        } else {
            panic!("Expected Paragraph");
        }
    }

    // ─── Block quotes ───

    #[test]
    fn render_blockquote() {
        let blocks = render("> This is a quote\n");
        assert_eq!(blocks.len(), 1);
        assert_eq!(block_type(&blocks[0]), "BlockQuote");
        if let ContentBlock::BlockQuote { text } = &blocks[0] {
            assert_eq!(text_str(text), "This is a quote");
        }
    }

    #[test]
    fn render_blockquote_multiline() {
        let blocks = render("> Line one\n> Line two\n");
        assert_eq!(blocks.len(), 1);
        assert_eq!(block_type(&blocks[0]), "BlockQuote");
    }

    #[test]
    fn render_empty_blockquote() {
        let blocks = render(">");
        assert!(
            blocks.is_empty(),
            "Empty blockquote should produce no blocks"
        );
    }

    // ─── Horizontal rule ───

    #[test]
    fn render_rule() {
        let blocks = render("---");
        assert_eq!(blocks.len(), 1);
        assert_eq!(block_type(&blocks[0]), "Rule");
    }

    #[test]
    fn render_rule_with_asterisks() {
        let blocks = render("***");
        assert_eq!(blocks.len(), 1);
        assert_eq!(block_type(&blocks[0]), "Rule");
    }

    #[test]
    fn render_rule_with_dashes_long() {
        let blocks = render("-----");
        assert_eq!(blocks.len(), 1);
        assert_eq!(block_type(&blocks[0]), "Rule");
    }

    // ─── Mixed document ───

    #[test]
    fn render_mixed_document() {
        let md = "# Title\n\nSome text\n\n```rust\ncode\n```\n\n- item\n\n> quote\n\n---\n";
        let blocks = render(md);
        let types: Vec<_> = blocks.iter().map(block_type).collect();
        assert!(types.contains(&"Heading"));
        assert!(types.contains(&"Paragraph"));
        assert!(types.contains(&"CodeBlock"));
        assert!(types.contains(&"List"));
        assert!(types.contains(&"BlockQuote"));
        assert!(types.contains(&"Rule"));
    }

    // ─── Ordered list with custom start ───

    #[test]
    fn render_ordered_list_custom_start() {
        let blocks = render("3. Three\n4. Four\n5. Five");
        if let Some(ContentBlock::List {
            ordered,
            start,
            items,
        }) = blocks
            .iter()
            .find(|b| matches!(b, ContentBlock::List { .. }))
        {
            assert!(*ordered);
            assert_eq!(*start, 3);
            assert_eq!(items.len(), 3);
        } else {
            panic!("Expected ordered list");
        }
    }

    // ─── Hard break ───

    #[test]
    fn render_hard_break() {
        let blocks = render("Line one  \nLine two");
        if let ContentBlock::Paragraph { text } = &blocks[0] {
            // Hard break (two trailing spaces + newline) adds an extra empty line
            assert!(
                text.lines.len() >= 3,
                "Hard break should add extra line, got {} lines",
                text.lines.len()
            );
        } else {
            panic!("Expected Paragraph");
        }
    }

    // ─── normalize_list_markers ───

    #[test]
    fn normalize_preserves_ascii() {
        let input = "- normal item";
        assert_eq!(MarkdownRenderer::normalize_list_markers(input), input);
    }

    #[test]
    fn normalize_preserves_leading_whitespace() {
        let input = "  • indented";
        let out = MarkdownRenderer::normalize_list_markers(input);
        assert_eq!(out, "  - indented");
    }

    #[test]
    fn normalize_all_bullet_types() {
        let bullets = ['•', '◦', '▪', '■', '●', '○', '◇', '▸'];
        for b in &bullets {
            let input = format!("{b} item");
            let out = MarkdownRenderer::normalize_list_markers(&input);
            assert_eq!(out, "- item", "Bullet {b:?} not normalized");
        }
    }

    #[test]
    fn normalize_bullet_no_space_after() {
        let input = "•item";
        let out = MarkdownRenderer::normalize_list_markers(input);
        assert_eq!(out, "- item");
    }

    // ─── Task lists (M-6) ───

    #[test]
    fn task_list_repro_following_paragraph_not_absorbed() {
        // M-6 repro: the review's exact input. Old code produced a plain
        // List + a bogus TaskList containing the following paragraph.
        let blocks = render("- [ ] task one\n- [x] task two\n\nA paragraph after the list.");
        let types: Vec<_> = blocks.iter().map(block_type).collect();
        assert_eq!(types, vec!["TaskList", "Paragraph"], "got {types:?}");

        if let ContentBlock::TaskList { items } = &blocks[0] {
            assert_eq!(items.len(), 2);
            assert!(!items[0].checked, "task one should be unchecked");
            assert!(items[1].checked, "task two should be checked");
            assert_eq!(text_str(&items[0].text), "task one");
            assert_eq!(text_str(&items[1].text), "task two");
        } else {
            panic!("Expected TaskList, got {:?}", block_type(&blocks[0]));
        }

        if let ContentBlock::Paragraph { text } = &blocks[1] {
            assert_eq!(text_str(text), "A paragraph after the list.");
        } else {
            panic!("Expected Paragraph, got {:?}", block_type(&blocks[1]));
        }
    }

    #[test]
    fn plain_list_not_task_list() {
        // A list without any checkbox markers stays a plain List.
        let blocks = render("- item one\n- item two");
        assert_eq!(blocks.len(), 1);
        assert_eq!(block_type(&blocks[0]), "List");
        if let ContentBlock::List { items, .. } = &blocks[0] {
            assert_eq!(items.len(), 2);
            assert!(items.iter().all(|i| i.checked.is_none()));
        } else {
            panic!("Expected List");
        }
    }

    #[test]
    fn mixed_list_whole_list_is_task_list() {
        // GitHub-style: any checkbox marker makes the whole list a task list;
        // unmarked items render as unchecked.
        let blocks = render("- [x] done\n- plain item");
        assert_eq!(blocks.len(), 1);
        assert_eq!(block_type(&blocks[0]), "TaskList");
        if let ContentBlock::TaskList { items } = &blocks[0] {
            assert_eq!(items.len(), 2);
            assert!(items[0].checked);
            assert!(!items[1].checked, "unmarked item should be unchecked");
            assert_eq!(text_str(&items[1].text), "plain item");
        } else {
            panic!("Expected TaskList");
        }
    }
    #[test]
    fn m27_normalize_skips_fenced_code() {
        // Review M-27: bullet glyphs inside fenced code blocks are preserved.
        let md = "```\n• keep me\n```\n\n• rewrite me";
        let out = MarkdownRenderer::normalize_list_markers(md);
        assert!(
            out.contains("• keep me"),
            "fenced bullet must not be rewritten: {out}"
        );
        assert!(
            out.contains("- rewrite me"),
            "outside bullet must be rewritten: {out}"
        );
    }

    #[test]
    fn m27_normalize_skips_indented_code() {
        // Review M-27: 4-space indented code is never a list marker.
        let md = "    • indented\n\n• top";
        let out = MarkdownRenderer::normalize_list_markers(md);
        assert!(
            out.contains("    • indented"),
            "indented code must not be rewritten: {out}"
        );
        assert!(out.contains("- top"));
    }

    #[test]
    fn m28_nested_list_keeps_text_between_lists() {
        // Review M-28: text between two nested lists must not be lost.
        let blocks = render("- A\n  - sub1\n  B\n  - sub2");
        assert_eq!(blocks.len(), 1);
        if let ContentBlock::List { items, .. } = &blocks[0] {
            assert_eq!(items.len(), 1);
            let all = text_str(&items[0].text);
            assert!(all.contains('A'), "parent text lost: {all}");
            assert!(all.contains('B'), "text between nested lists lost: {all}");
        } else {
            panic!("Expected List");
        }
    }

    #[test]
    fn m29_code_span_inside_link() {
        // Review M-29a: [`cargo`](url) keeps the code text in the link label.
        let blocks = render("[`cargo`](https://example.com)");
        assert_eq!(blocks.len(), 1);
        if let ContentBlock::Paragraph { text } = &blocks[0] {
            let s = text_str(text);
            assert!(s.contains("cargo"), "code text lost from link label: {s}");
            assert!(s.contains("https://example.com"));
            // No stray duplicated "url (url)" artifact.
            assert!(
                !s.contains("(https://example.com) (https://example.com)"),
                "duplicated URL: {s}"
            );
        } else {
            panic!("Expected Paragraph");
        }
    }

    #[test]
    fn m29_link_inside_table_cell() {
        // Review M-29b: a link in a table cell lands in the cell, not outside.
        let blocks = render("| Link |\n| --- |\n| [text](https://example.com) |");
        assert_eq!(blocks.len(), 1);
        if let ContentBlock::Table { rows, .. } = &blocks[0] {
            assert_eq!(rows.len(), 1);
            assert!(
                rows[0][0].contains("text"),
                "link label lost from cell: {}",
                rows[0][0]
            );
        } else {
            panic!("Expected Table");
        }
    }

    #[test]
    fn l48_footnote_reference_and_definition() {
        // Review L-48: [^n] markers render inline; definitions get a label.
        let blocks = render("Text[^1].\n\n[^1]: The note.");
        let all: String = blocks
            .iter()
            .map(|b| match b {
                ContentBlock::Paragraph { text } => text_str(text),
                _ => String::new(),
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all.contains("[^1]"), "footnote reference dropped: {all}");
        assert!(
            all.contains("[^1]: The note."),
            "definition label missing: {all}"
        );
    }

    #[test]
    fn l49_multi_paragraph_block_quote_separated() {
        // Review L-49: paragraphs inside a quote keep separation.
        let blocks = render("> first para\n>\n> second para");
        assert_eq!(blocks.len(), 1);
        if let ContentBlock::BlockQuote { text } = &blocks[0] {
            let has_blank = text.lines.iter().any(|l| l.spans.is_empty());
            assert!(has_blank, "paragraph separation lost in quote");
        } else {
            panic!("Expected BlockQuote");
        }
    }
}
