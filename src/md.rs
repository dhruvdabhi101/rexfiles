//! Lays out Markdown for reading: wrapped prose, headings, lists, tables, code.
use crate::data::{clean, highlight};
use pulldown_cmark::{Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use std::path::PathBuf;

/// Longer lines than this are tiring to read, so wide panes get a margin instead.
const MEASURE: usize = 100;
const DIM: Style = Style::new().fg(Color::DarkGray);

type Text = Vec<(String, Style)>;

/// Something whose lines are indented or marked: a list item, a quote.
struct Container {
    first: Option<Span<'static>>,
    rest: Span<'static>,
}

struct Table {
    align: Vec<Alignment>,
    rows: Vec<Vec<Text>>,
}

struct Md {
    w: usize,
    surface: Option<Color>,
    out: Vec<Line<'static>>,
    text: Text,
    styles: Vec<Style>,
    boxes: Vec<Container>,
    lists: Vec<Option<u64>>,
    /// A blank line is due before the next block.
    gap: bool,
    code: Option<(String, String)>,
    html: Option<String>,
    table: Option<Table>,
    meta: bool,
}

/// Renders `src` for a pane `w` cells wide. `surface` is the shade behind code.
pub fn render(src: &str, w: usize, surface: Option<Color>) -> Vec<Line<'static>> {
    let mut m = Md {
        w: w.clamp(1, MEASURE),
        surface,
        out: vec![],
        text: vec![],
        styles: vec![Style::new()],
        boxes: vec![],
        lists: vec![],
        gap: false,
        code: None,
        html: None,
        table: None,
        meta: false,
    };
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_GFM
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    for e in Parser::new_ext(src, opts) {
        m.event(e);
    }
    m.flush();
    m.out
}

fn cells(s: &str) -> usize {
    Span::raw(s).width()
}

fn plain(t: &Text) -> String {
    t.iter().map(|s| s.0.as_str()).collect()
}

/// Breaks styled text into lines at spaces, or mid-word when a word is too long.
fn wrap(text: &Text, w: usize) -> Vec<Text> {
    let w = w.max(1);
    let mut out: Vec<Text> = vec![];
    let mut line: Vec<(char, Style, usize)> = vec![];
    let mut n = 0;
    let emit = |line: &[(char, Style, usize)], out: &mut Vec<Text>| {
        let end = line.iter().rposition(|c| c.0 != ' ').map_or(0, |i| i + 1);
        let mut t: Text = vec![];
        for (c, st, _) in &line[..end] {
            match t.last_mut() {
                Some((s, last)) if last == st => s.push(*c),
                _ => t.push((c.to_string(), *st)),
            }
        }
        out.push(t);
    };
    for (s, st) in text {
        for c in s.chars() {
            if c == '\n' {
                emit(&line, &mut out);
                line.clear();
                n = 0;
                continue;
            }
            let cw = if c.is_ascii() { 1 } else { cells(c.encode_utf8(&mut [0; 4])) };
            if n + cw > w {
                if c == ' ' {
                    // The space that would overflow is the break itself.
                    emit(&line, &mut out);
                    line.clear();
                    n = 0;
                    continue;
                }
                let at = line.iter().rposition(|c| c.0 == ' ').map_or(line.len(), |i| i + 1);
                let rest = line.split_off(at);
                emit(&line, &mut out);
                line = rest;
                n = line.iter().map(|c| c.2).sum();
            }
            line.push((c, *st, cw));
            n += cw;
        }
    }
    if !line.is_empty() || out.is_empty() {
        emit(&line, &mut out);
    }
    out
}

/// Text of an HTML fragment, without tags and comments.
fn strip_html(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = if rest.starts_with("<!--") { rest.find("-->").map(|e| e + 3) } else { rest.find('>').map(|e| e + 1) };
        let Some(end) = end else { return out };
        let tag = &rest[..end];
        if tag.to_lowercase().starts_with("<br") {
            out.push('\n');
        } else if tag.to_lowercase().starts_with("<img") {
            let alt = tag.split_once("alt=\"").and_then(|a| a.1.split('"').next()).unwrap_or("");
            out.push_str(&image_label(alt));
        }
        rest = &rest[end..];
    }
    out + rest
}

fn image_label(alt: &str) -> String {
    if alt.is_empty() { "[image]".into() } else { format!("[image: {alt}]") }
}

impl Md {
    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or_default()
    }
    fn push_style(&mut self, f: impl Fn(Style) -> Style) {
        self.styles.push(f(self.style()));
    }
    fn width(&self) -> usize {
        let used: usize = self.boxes.iter().map(|b| b.rest.width()).sum();
        self.w.saturating_sub(used).max(8)
    }
    fn line(&mut self, spans: Vec<Span<'static>>) {
        let mut l: Vec<Span> =
            self.boxes.iter_mut().map(|b| b.first.take().unwrap_or_else(|| b.rest.clone())).collect();
        l.extend(spans);
        self.out.push(Line::from(l));
    }
    fn block(&mut self) {
        self.flush();
        if std::mem::take(&mut self.gap) {
            self.line(vec![]);
        }
    }
    fn flush(&mut self) {
        let t = std::mem::take(&mut self.text);
        if !plain(&t).trim().is_empty() {
            for l in wrap(&t, self.width()) {
                self.line(l.into_iter().map(|(s, st)| Span::styled(s, st)).collect());
            }
        }
    }
    fn add(&mut self, s: &str, st: Style) {
        // Entities can decode to control characters, so clean what the parser returns.
        self.text.push((clean(s), st));
    }

    fn event(&mut self, e: Event) {
        match e {
            Event::Start(t) => self.start(t),
            Event::End(t) => self.end(t),
            Event::Text(s) => {
                if let Some((_, body)) = &mut self.code {
                    body.push_str(&s);
                } else {
                    let st = if self.meta { DIM } else { self.style() };
                    self.add(&s, st);
                }
            }
            Event::Code(s) => {
                let mut st = self.style().fg(Color::Yellow);
                if let Some(c) = self.surface {
                    st = st.bg(c);
                }
                self.add(&s, st);
            }
            Event::SoftBreak => self.add(" ", self.style()),
            Event::HardBreak => self.add("\n", self.style()),
            Event::Rule => {
                self.block();
                let w = self.width();
                self.line(vec![Span::styled("─".repeat(w), DIM)]);
                self.gap = true;
            }
            Event::TaskListMarker(done) => {
                let (s, c) = if done { ("☑ ", Color::Green) } else { ("☐ ", Color::DarkGray) };
                // The box takes the bullet's place.
                if let Some(b) = self.boxes.last_mut()
                    && b.first.is_some()
                {
                    let pad = " ".repeat(b.rest.width().saturating_sub(2));
                    b.first = Some(Span::styled(format!("{pad}{s}"), Style::new().fg(c)));
                } else {
                    self.add(s, Style::new().fg(c));
                }
            }
            Event::Html(s) => {
                if let Some(h) = &mut self.html {
                    h.push_str(&s);
                }
            }
            Event::InlineHtml(s) => {
                let s = strip_html(&s);
                self.add(&s, self.style());
            }
            Event::FootnoteReference(s) => self.add(&format!("[{s}]"), Style::new().fg(Color::Cyan)),
            Event::InlineMath(s) | Event::DisplayMath(s) => self.add(&s, self.style()),
        }
    }

    fn start(&mut self, t: Tag) {
        match t {
            Tag::Paragraph => self.block(),
            Tag::Heading { level, .. } => {
                self.block();
                let c = match level {
                    HeadingLevel::H1 | HeadingLevel::H2 => Color::Cyan,
                    HeadingLevel::H3 => Color::Blue,
                    _ => Color::Reset,
                };
                self.push_style(|s| s.fg(c).add_modifier(Modifier::BOLD));
            }
            Tag::BlockQuote(kind) => {
                self.block();
                let (c, label) = match kind {
                    Some(BlockQuoteKind::Note) => (Color::Blue, "Note"),
                    Some(BlockQuoteKind::Tip) => (Color::Green, "Tip"),
                    Some(BlockQuoteKind::Important) => (Color::Magenta, "Important"),
                    Some(BlockQuoteKind::Warning) => (Color::Yellow, "Warning"),
                    Some(BlockQuoteKind::Caution) => (Color::Red, "Caution"),
                    None => (Color::DarkGray, ""),
                };
                self.boxes.push(Container { first: None, rest: Span::styled("▌ ", Style::new().fg(c)) });
                if !label.is_empty() {
                    self.line(vec![Span::styled(label, Style::new().fg(c).add_modifier(Modifier::BOLD))]);
                }
            }
            Tag::CodeBlock(kind) => {
                self.block();
                let lang = match kind {
                    CodeBlockKind::Fenced(s) => {
                        clean(s.split([',', ' ', '{']).next().unwrap_or("")).to_lowercase()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((lang, String::new()));
            }
            Tag::HtmlBlock => {
                self.flush();
                self.html = Some(String::new());
            }
            Tag::List(n) => {
                self.flush();
                if self.lists.is_empty() {
                    self.block();
                }
                self.lists.push(n);
            }
            Tag::Item => {
                self.block();
                let depth = self.lists.len();
                let mark = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{:>2}. ", *n - 1)
                    }
                    _ => format!("  {} ", ["•", "◦", "▪"][(depth.max(1) - 1) % 3]),
                };
                let rest = Span::raw(" ".repeat(cells(&mark)));
                let first = Some(Span::styled(mark, Style::new().fg(Color::Cyan)));
                self.boxes.push(Container { first, rest });
            }
            Tag::FootnoteDefinition(s) => {
                self.block();
                let first = Some(Span::styled(clean(&format!("[{s}] ")), Style::new().fg(Color::Cyan)));
                self.boxes.push(Container { first, rest: Span::raw("    ") });
            }
            Tag::Table(align) => {
                self.block();
                self.table = Some(Table { align, rows: vec![] });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.rows.push(vec![]);
                }
            }
            Tag::Emphasis => self.push_style(|s| s.add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(|s| s.add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => self.push_style(|s| s.add_modifier(Modifier::CROSSED_OUT)),
            Tag::Link { .. } => {
                self.push_style(|s| s.fg(Color::Blue).add_modifier(Modifier::UNDERLINED))
            }
            Tag::Image { .. } => {
                self.push_style(|s| s.fg(Color::Magenta));
                self.add("[image: ", self.style());
            }
            Tag::MetadataBlock(_) => self.meta = true,
            _ => {}
        }
    }

    fn end(&mut self, t: TagEnd) {
        match t {
            TagEnd::Paragraph => {
                self.flush();
                self.gap = true;
            }
            TagEnd::Heading(level) => {
                self.flush();
                self.styles.pop();
                let w = self.width();
                match level {
                    HeadingLevel::H1 => self.line(vec![Span::styled("━".repeat(w), Style::new().fg(Color::Cyan))]),
                    HeadingLevel::H2 => self.line(vec![Span::styled("─".repeat(w), DIM)]),
                    _ => {}
                }
                self.gap = true;
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.boxes.pop();
                self.gap = true;
            }
            TagEnd::CodeBlock => {
                if let Some((lang, body)) = self.code.take() {
                    self.code_block(&lang, &body);
                }
                self.gap = true;
            }
            TagEnd::HtmlBlock => {
                let s = strip_html(&self.html.take().unwrap_or_default());
                let lines: Vec<&str> = s.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
                if !lines.is_empty() {
                    self.block();
                    self.add(&lines.join("\n"), Style::new());
                    self.flush();
                    self.gap = true;
                }
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
                self.gap = self.lists.is_empty();
            }
            TagEnd::Item => {
                self.flush();
                // An empty item still shows its bullet.
                if self.boxes.last().is_some_and(|b| b.first.is_some()) {
                    self.line(vec![]);
                }
                self.boxes.pop();
            }
            TagEnd::FootnoteDefinition => {
                self.flush();
                self.boxes.pop();
                self.gap = true;
            }
            TagEnd::TableCell => {
                let t = std::mem::take(&mut self.text);
                if let Some(r) = self.table.as_mut().and_then(|t| t.rows.last_mut()) {
                    r.push(t);
                }
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.draw_table(t);
                }
                self.gap = true;
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link => {
                self.styles.pop();
            }
            TagEnd::Image => {
                self.add("]", self.style());
                self.styles.pop();
            }
            TagEnd::MetadataBlock(_) => {
                for (s, _) in std::mem::take(&mut self.text) {
                    for l in wrap(&vec![(s.trim_end().to_string(), DIM)], self.width()) {
                        self.line(l.into_iter().map(|(s, st)| Span::styled(s, st)).collect());
                    }
                }
                self.meta = false;
                self.gap = true;
            }
            _ => {}
        }
    }

    fn code_block(&mut self, lang: &str, body: &str) {
        let w = self.width();
        let bg = self.surface.map_or(Style::new(), |c| Style::new().bg(c));
        let body = clean(body.trim_end_matches('\n'));
        let ext = match lang {
            "typescript" => "ts",
            "javascript" => "js",
            "rust" => "rs",
            "python" => "py",
            "shell" | "bash" | "zsh" | "console" => "sh",
            "powershell" => "ps1",
            "markdown" => "md",
            "csharp" => "cs",
            "golang" => "go",
            "ruby" => "rb",
            "kotlin" => "kt",
            l => l,
        };
        // Without a language, guessing colours would only mislead.
        let name = PathBuf::from(format!("block.{ext}"));
        let lines = highlight(&name, &body, false);
        let edge = |s: String| Span::styled(s, bg);
        let pad = w.saturating_sub(cells(lang) + 1);
        self.line(vec![edge(" ".repeat(pad)), Span::styled(format!("{lang} "), bg.patch(DIM))]);
        for l in lines {
            let text: Text = l.into_iter().map(|(c, s)| (s, bg.fg(c))).collect();
            // Code breaks at the edge, not at spaces, so indentation still reads true.
            for part in chop(&text, w.saturating_sub(4)) {
                let used: usize = part.iter().map(|s| cells(&s.0)).sum();
                let mut v = vec![edge("  ".into())];
                v.extend(part.into_iter().map(|(s, st)| Span::styled(s, st)));
                v.push(edge(" ".repeat(w.saturating_sub(used + 2))));
                self.line(v);
            }
        }
        if self.surface.is_some() {
            self.line(vec![edge(" ".repeat(w))]);
        }
    }

    /// A table with too many columns for the pane: each row becomes a list of its cells.
    fn draw_cards(&mut self, t: Table) {
        let w = self.width();
        let mut rows = t.rows.into_iter();
        let head = rows.next().unwrap_or_default();
        self.line(vec![Span::styled("─".repeat(w), DIM)]);
        for r in rows {
            for (h, c) in head.iter().zip(r) {
                if plain(&c).trim().is_empty() {
                    continue;
                }
                let name = plain(h);
                if !name.trim().is_empty() {
                    let st = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
                    self.text.push((format!("{name}: "), st));
                }
                self.text.extend(c);
                self.flush();
            }
            self.line(vec![Span::styled("─".repeat(w), DIM)]);
        }
    }

    fn draw_table(&mut self, t: Table) {
        let n = t.align.len();
        if n == 0 {
            return;
        }
        let mut widths = vec![1usize; n];
        for r in &t.rows {
            for (i, c) in r.iter().enumerate().take(n) {
                let longest = plain(c).lines().map(cells).max().unwrap_or(0);
                widths[i] = widths[i].max(longest);
            }
        }
        // Take room from the widest column until the table fits.
        let room = self.width().saturating_sub(3 * n + 1);
        while widths.iter().sum::<usize>() > room {
            let Some(big) = widths.iter_mut().max() else { break };
            if *big <= 6 {
                break;
            }
            *big -= 1;
        }
        if widths.iter().sum::<usize>() > room {
            return self.draw_cards(t);
        }
        let rule = |l: &str, m: &str, r: &str| {
            let mid: Vec<String> = widths.iter().map(|w| "─".repeat(w + 2)).collect();
            vec![Span::styled(format!("{l}{}{r}", mid.join(m)), DIM)]
        };
        let rows: Vec<Vec<Vec<Text>>> = t
            .rows
            .iter()
            .enumerate()
            .map(|(ri, r)| {
                (0..n)
                    .map(|i| {
                        let mut c = r.get(i).cloned().unwrap_or_default();
                        if ri == 0 {
                            c.iter_mut().for_each(|s| s.1 = s.1.add_modifier(Modifier::BOLD));
                        }
                        wrap(&c, widths[i])
                    })
                    .collect()
            })
            .collect();
        // Rows that wrap need a line between them to stay apart.
        let tall = rows.iter().skip(1).any(|r| r.iter().any(|c| c.len() > 1));
        self.line(rule("╭", "┬", "╮"));
        for (ri, r) in rows.iter().enumerate() {
            if ri == 1 || (ri > 1 && tall) {
                self.line(rule("├", "┼", "┤"));
            }
            for k in 0..r.iter().map(Vec::len).max().unwrap_or(1) {
                let mut v = vec![Span::styled("│", DIM)];
                for (i, c) in r.iter().enumerate() {
                    let part = c.get(k).cloned().unwrap_or_default();
                    let free = widths[i].saturating_sub(part.iter().map(|s| cells(&s.0)).sum());
                    let left = match t.align[i] {
                        Alignment::Right => free,
                        Alignment::Center => free / 2,
                        _ => 0,
                    };
                    v.push(Span::raw(" ".repeat(left + 1)));
                    v.extend(part.into_iter().map(|(s, st)| Span::styled(s, st)));
                    v.push(Span::raw(" ".repeat(free - left + 1)));
                    v.push(Span::styled("│", DIM));
                }
                self.line(v);
            }
        }
        self.line(rule("╰", "┴", "╯"));
    }
}

/// Cuts text every `w` cells.
fn chop(t: &Text, w: usize) -> Vec<Text> {
    let w = w.max(1);
    let mut out = vec![vec![]];
    let mut n = 0;
    for (s, st) in t {
        let mut cur = String::new();
        for c in s.chars() {
            let cw = if c.is_ascii() { 1 } else { cells(c.encode_utf8(&mut [0; 4])) };
            if n + cw > w {
                if let Some(l) = out.last_mut() {
                    l.push((std::mem::take(&mut cur), *st));
                }
                out.push(vec![]);
                n = 0;
            }
            cur.push(c);
            n += cw;
        }
        if let Some(l) = out.last_mut() {
            l.push((cur, *st));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(src: &str, w: usize) -> Vec<String> {
        render(src, w, None).iter().map(|l| l.to_string().trim_end().to_string()).collect()
    }

    #[test]
    fn prose_wraps_at_words_and_joins_soft_breaks() {
        assert_eq!(show("one **two**\nthree four", 10), ["one two", "three four"]);
        assert_eq!(show("abcdefghijkl mn", 10), ["abcdefghij", "kl mn"]);
        assert_eq!(show("a\n\n\n\nb", 10), ["a", "", "b"]);
    }

    #[test]
    fn lists_nest_and_align() {
        let s = "- a long item here\n  - inner\n- [x] done\n- [ ] todo\n\n3. three\n4. four";
        assert_eq!(
            show(s, 16),
            ["  • a long item", "    here", "      ◦ inner", "  ☑ done", "  ☐ todo", "", " 3. three", " 4. four"]
        );
        assert_eq!(show("- a\n\n- b\n\nend", 20), ["  • a", "", "  • b", "", "end"]);
    }

    #[test]
    fn tables_fit_the_width() {
        let s = "| Name | N |\n|:--|--:|\n| a | 10 |\n| some longer words | 2 |";
        assert_eq!(show(s, 40)[..4], [
            "╭───────────────────┬────╮",
            "│ Name              │  N │",
            "├───────────────────┼────┤",
            "│ a                 │ 10 │",
        ]);
        let narrow = show(s, 20);
        assert!(narrow.iter().all(|l| cells(l) <= 20), "{narrow:#?}");
        assert!(narrow.iter().any(|l| l.contains("longer")));
    }

    #[test]
    fn crowded_tables_become_cards_and_front_matter_wraps() {
        let s = "| A | B | C | D |\n|-|-|-|-|\n| first value | second value | | fourth value |";
        let rule = "─".repeat(24);
        assert_eq!(show(s, 24), [&rule, "A: first value", "B: second value", "D: fourth value", &rule]);
        assert_eq!(show("---\ntitle: a long title\n---\n\nhi", 14), ["title: a long", "title", "", "hi"]);
    }

    #[test]
    fn styles_stop_where_the_words_do() {
        let l = render("~~old text~~ and a [link](x) in", 60, None);
        let parts: Vec<_> = l[0].spans.iter().map(|s| (s.content.as_ref(), s.style.add_modifier)).collect();
        let none = Modifier::empty();
        assert_eq!(parts, [
            ("old text", Modifier::CROSSED_OUT),
            (" and a ", none),
            ("link", Modifier::UNDERLINED),
            (" in", none),
        ]);
    }

    #[test]
    fn quotes_code_and_html() {
        assert_eq!(show("> a\n>\n> b", 20), ["▌ a", "▌", "▌ b"]);
        assert_eq!(show("> [!WARNING]\n> hot", 20), ["▌ Warning", "▌ hot"]);
        assert_eq!(show("```\nlet  x\n    y\n```", 20)[1..], ["  let  x", "      y"]);
        assert_eq!(show("<p align=\"center\"><img src=\"x\" alt=\"Logo\"></p>\n\n<!-- hid\nden -->\n\nhi", 20), ["[image: Logo]", "", "hi"]);
    }

    #[test]
    fn never_emits_control_characters_or_overflows() {
        let s = "# T&#27;[31m\n\n`a\u{1b}[2J` &#7;\n\n```sh\n\u{1b}]0;x\u{7}echo 日本語日本語日本語\n```\n- - - x\n\n| a |\n|-|\n| &#27; |";
        for w in [1, 9, 12, 40, 300] {
            for l in render(s, w, None) {
                assert!(!l.to_string().chars().any(char::is_control), "{l}");
                assert!(w < 30 || l.width() <= w.min(MEASURE), "{w}: {l}");
            }
        }
    }
}
