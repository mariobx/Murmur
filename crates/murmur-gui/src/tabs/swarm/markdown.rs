#![forbid(unsafe_code)]

//! Native chat Markdown shared by ACP and live vendor conversations.
//!
//! Anything else stays as it was written, and so does everything that may not be Markdown, such as
//! the stars in `src/**/*.rs`. Requests are never shown this way.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use super::*;
mod links;
mod selection;
mod table;

const INDENT: f32 = 14.0;
// Rust Glass sets lines at 1.28 em. Add leading and word spacing in layout only,
// so copying, caret positions and link targets keep their original byte offsets.
const LEADING_EM: f32 = 0.18;
const WORD_GAP_EM: f32 = 0.06;

#[derive(Debug, Clone, PartialEq)]
enum Block {
    Line { indent: usize, marker: String, heading: usize, spans: Vec<Span> },
    Code(String, String),
    Table(Vec<Vec<Vec<Span>>>),
    Rule,
    Gap,
}

#[derive(Debug, Clone, PartialEq)]
struct Span {
    text: String,
    look: Look,
    link: Option<Rc<str>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Look {
    Plain,
    Bold,
    Emphasis,
    Code,
}

fn parse(text: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut lines = text.trim_end().lines().peekable();
    while let Some(line) = lines.next() {
        let body = line.trim_start_matches(' ');
        let spaces = line.len() - body.len();
        let delimiter = if body.starts_with('~') { '~' } else { '`' };
        let fence = body.len() - body.trim_start_matches(delimiter).len();
        // A line such as ```x``` is code within a line.
        if fence >= 3 && !body[fence..].contains(delimiter) {
            let mut code = Vec::new();
            // While a reply is still arriving, the end may be missing.
            for line in lines.by_ref() {
                let end = line.trim();
                if end.len() >= fence && end.bytes().all(|b| b == delimiter as u8) {
                    break;
                }
                let indent = line.len() - line.trim_start_matches(' ').len();
                code.push(&line[indent.min(spaces)..]);
            }
            let language = body[fence..].split_whitespace().next()
                .filter(|s| s.chars().count() <= 18).unwrap_or("Code");
            blocks.push(Block::Code(language.into(), code.join("\n")));
            continue;
        }
        let trimmed = body.trim_end();
        if trimmed.contains('|') && let Some(rows) = table::parse_table(trimmed, &mut lines) {
            blocks.push(Block::Table(rows));
        } else if trimmed.is_empty() {
            blocks.push(Block::Gap);
        } else if trimmed.len() >= 3 && ["-", "*", "_"].iter().any(|c| trimmed.replace(c, "").is_empty()) {
            blocks.push(Block::Rule);
        } else {
            let hashes = trimmed.len() - trimmed.trim_start_matches('#').len();
            let heading = (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ');
            let (marker, rest) = if heading { ("", &trimmed[hashes..]) } else { split_marker(trimmed) };
            let (marker, rest) = match marker {
                "-" | "*" | "+" => {
                    if let Some(text) = rest.strip_prefix("[ ] ") { ("[ ]", text) }
                    else if let Some(text) = rest.strip_prefix("[x] ").or_else(|| rest.strip_prefix("[X] ")) { ("[x]", text) }
                    else { ("•", rest) }
                }
                _ => (marker, rest),
            };
            let heading = if heading { hashes } else { 0 };
            let mut spans = Vec::new();
            add_spans(rest.trim_start(), Look::Plain, &mut spans);
            let indent = (spaces / 2).min(5);
            blocks.push(Block::Line { indent, marker: marker.into(), heading, spans });
        }
    }
    blocks
}

/// Splits `- text` or `1. text` into the marker and the text.
fn split_marker(line: &str) -> (&str, &str) {
    if let Some((marker, rest)) = line.split_once(' ') {
        let number = marker.strip_suffix(['.', ')']).unwrap_or_default();
        let numbered = (1..=4).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit());
        if numbered || matches!(marker, "-" | "*" | "+" | ">") {
            return (marker, rest);
        }
    }
    ("", line)
}

fn add_spans(text: &str, look: Look, spans: &mut Vec<Span>) {
    fn add(spans: &mut Vec<Span>, text: &str, look: Look) {
        if !text.is_empty() {
            spans.push(Span { text: text.into(), look, link: None });
        }
    }
    let (mut start, mut at) = (0, 0);
    while at < text.len() {
        let rest = &text[at..];
        if let Some((code, len)) = code_span(rest) {
            add(spans, &text[start..at], look);
            add(spans, code, Look::Code);
            at += len;
        } else if let Some((link, len)) = links::parse_link(text, at) {
            add(spans, &text[start..at], look);
            spans.push(link);
            at += len;
        } else if look == Look::Plain && let Some(len) = bold_span(text, at) {
            add(spans, &text[start..at], look);
            add_spans(&text[at + 2..at + len - 2], Look::Bold, spans);
            at += len;
        } else if look == Look::Plain && let Some(len) = emphasis(text, at) {
            add(spans, &text[start..at], look);
            add_spans(&text[at + 1..at + len - 1], Look::Emphasis, spans);
            at += len;
        } else {
            let ticks = rest.len() - rest.trim_start_matches('`').len();
            at += ticks.max(rest.chars().next().map_or(1, char::len_utf8));
            continue;
        }
        start = at;
    }
    add(spans, &text[start..], look);
}

// Avoid consuming shell globs, identifiers or unfinished delimiters in streaming text.
fn emphasis(text: &str, at: usize) -> Option<usize> {
    let mark = text[at..].chars().next()?;
    if !matches!(mark, '*' | '_') || text[..at].ends_with(|c:char| c.is_alphanumeric() || "*/_\\".contains(c)) {
        return None;
    }
    let (inner, after) = text[at+1..].split_once(mark)?;
    (!inner.is_empty() && inner.trim() == inner && !inner.starts_with(['.', '/'])
        && !inner.ends_with('/') && !after.starts_with(|c:char| c.is_alphanumeric() || "*/_".contains(c)))
        .then_some(inner.len() + 2)
}

/// The code at the start of `text`, and the length with its backticks.
fn code_span(text: &str) -> Option<(&str, usize)> {
    let ticks = text.len() - text.trim_start_matches('`').len();
    if ticks == 0 {
        return None;
    }
    let mut at = ticks;
    loop {
        at += text[at..].find('`')?;
        let run = text[at..].len() - text[at..].trim_start_matches('`').len();
        if run == ticks {
            let code = &text[ticks..at];
            // One space on both sides only separates the code from its backticks.
            let bare = code.strip_prefix(' ').and_then(|code| code.strip_suffix(' '));
            return Some((bare.filter(|code| !code.trim().is_empty()).unwrap_or(code), at + run));
        }
        at += run;
    }
}

/// The length of the bold text that starts at `at`, with its stars.
fn bold_span(text: &str, at: usize) -> Option<usize> {
    let inner = text[at..].strip_prefix("**")?;
    let before = text[..at].chars().next_back();
    let opens = before.is_none_or(|c| c.is_whitespace() || "([{\"'“‘:|-–—>".contains(c))
        && !inner.starts_with(|c: char| c.is_whitespace() || matches!(c, '*' | '/' | '.'));
    if !opens {
        return None;
    }
    let mut end = 0;
    while end < inner.len() {
        let rest = &inner[end..];
        if let Some((_, len)) = code_span(rest) {
            end += len;
        } else if let Some(after) = rest.strip_prefix("**")
            && !inner[..end].ends_with(|c: char| c.is_whitespace() || c == '/')
            && !after.starts_with(|c: char| c.is_alphanumeric() || matches!(c, '/' | '*'))
        {
            return Some(end + 4);
        } else {
            end += rest.chars().next().map_or(1, char::len_utf8);
        }
    }
    None
}

/// Text at its place, relative to the start of the lines it belongs to.
#[derive(Clone)]
struct Piece {
    at: Vec2,
    text: std::ops::Range<usize>,
    layout: Rc<TextLayout>,
    color: Color,
    link: Option<Rc<str>>,
}

#[derive(Clone)]
enum Part {
    Lines { pieces: Vec<Piece>, rules: Vec<f32>, height: f32 },
    Code(String, std::ops::Range<usize>),
}

/// Pieces point into one copyable string. Soft wraps add no characters.
struct Document {
    parts: Vec<Part>,
    text: String,
}

/// Preserve literal tool output, including shell syntax, while allowing selection.
pub(super) fn draw_plain(ui: &mut Ui, text: &str, style: TextStyle, color: Color) {
    let id = ui.next_id().with("literal");
    let doc = ui.ctx.try_get::<Rc<Document>>(id).filter(|doc| doc.text == text).unwrap_or_else(|| {
        let doc = Rc::new(Document { parts: vec![], text: text.into() });
        ui.ctx.set(id, Rc::clone(&doc));
        doc
    });
    let mut selection = selection::Frame::new(ui, id.with("select"), &doc);
    literal(ui, &doc.text, 0..text.len(), style, color, &mut selection);
    selection.finish(ui, &doc);
}

fn literal(
    ui: &mut Ui,
    text: &str,
    range: std::ops::Range<usize>,
    style: TextStyle,
    color: Color,
    selection: &mut selection::Frame,
) {
    let width = ui.available_width().max(1.0);
    let style = style.wrap(width);
    let response = ui.styled_text(text, style, color);
    selection.area(ui, Rect::from_min_size(response.rect.min, vec2(width, response.rect.height())));
    if selection.tracking() {
        selection.piece(range, response.rect.min, ui.layout_text(text, &style));
    }
}

pub(super) fn draw_markdown(ui: &mut Ui, text: &str, size: f32, color: Color) {
    let width = ui.available_width();
    let id = ui.next_id().with("markdown");
    let mut hasher = std::hash::DefaultHasher::new();
    ui.ctx.pixels_per_point.to_bits().hash(&mut hasher);
    (text, size.to_bits(), width.to_bits(), [color.r, color.g, color.b, color.a].map(f32::to_bits)).hash(&mut hasher);
    let key = hasher.finish();
    let known = ui.ctx.try_get::<(u64, Rc<Document>)>(id).filter(|known| known.0 == key);
    let doc = known.map(|known| known.1).unwrap_or_else(|| {
        let parts = Rc::new(place(ui, &parse(text), size, color, width));
        ui.ctx.set(id, (key, Rc::clone(&parts)));
        parts
    });
    let mut selection = selection::Frame::new(ui, id.with("select"), &doc);
    for part in &doc.parts {
        match part {
            Part::Code(language, code) => draw_recessed_card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.styled_text(language, TextStyle::new(11.0).mono(), SWARM_TOOL_INK);
                    if swarm_hud_button(ui, "Copy", None, 54.0, !code.is_empty(), false) {
                        ui.ctx.copy_text(&doc.text[code.clone()]);
                    }
                });
                literal(
                    ui, &doc.text[code.clone()], code.clone(),
                    TextStyle::new(size - 0.5).mono(), SWARM_OUTPUT_INK, &mut selection,
                );
            }),
            Part::Lines { pieces, rules, height } => {
                let area = ui.allocate(vec2(width, *height));
                selection.area(ui, area);
                for piece in pieces {
                    let at = area.min + piece.at;
                    let layout = &piece.layout;
                    // Keep link IDs stable and track all runs during selection, even offscreen.
                    if piece.link.is_none() && !selection.tracking()
                        && (at.y + layout.size.y < ui.clip.min.y || at.y > ui.clip.max.y)
                    {
                        continue;
                    }
                    let ink = if let Some(target) = &piece.link {
                        let text = &doc.text[piece.text.clone()];
                        links::draw(ui, Rect::from_min_size(at, layout.size), target, text, &mut selection)
                    } else { piece.color };
                    ui.painter().text(at, layout, ink);
                    if selection.tracking() {
                        selection.piece(piece.text.clone(), at, Rc::clone(layout));
                    }
                }
                for y in rules {
                    let rule = Rect::from_min_size(area.min + vec2(0.0, *y), vec2(width, 1.0));
                    ui.painter().fill(rule, 0.0, BORDER_SUBTLE);
                }
                let id = ui.next_id();
                if let Some(node) = ui.access(id, rust_glass::accessibility::Role::Label, area) {
                    if let (Some(first), Some(last)) = (pieces.first(), pieces.last()) {
                        node.label(&doc.text[first.text.start..last.text.end]);
                    }
                }
            }
        }
    }
    selection.finish(ui, &doc);
}

fn place(ui: &mut Ui, blocks: &[Block], size: f32, color: Color, width: f32) -> Document {
    let mut parts = Vec::new();
    let mut text = String::new();
    let (mut pieces, mut rules, mut y) = (Vec::new(), Vec::new(), 0.0);
    // Adjacent block margins collapse. A blank line around a heading should
    // not double its spacing, or add padding above the first line.
    let mut margin: f32 = 0.0;
    for (i, block) in blocks.iter().enumerate() {
        if i > 0 { text.push('\n'); }
        if !matches!(block, Block::Gap) {
            let heading = matches!(block, Block::Line { heading: 1.., .. });
            if y > 0.0 {
                y += if heading { margin.max(size * 0.75) } else { margin };
            }
            margin = if heading { size * 0.22 } else { 0.0 };
        }
        match block {
            Block::Gap => margin = margin.max(size * 0.55),
            Block::Rule => {
                rules.push(y + 4.0);
                y += 9.0;
            }
            Block::Table(rows) => table::place_table(ui, rows, size, color, width, &mut y, &mut pieces, &mut rules, &mut text),
            Block::Code(language, code) => {
                if y > 0.0 {
                    let (pieces, rules) = (std::mem::take(&mut pieces), std::mem::take(&mut rules));
                    parts.push(Part::Lines { pieces, rules, height: std::mem::take(&mut y) });
                }
                let start = text.len();
                text.push_str(code);
                parts.push(Part::Code(language.clone(), start..text.len()));
            }
            Block::Line { indent, marker, heading, spans } => {
                let mut x = (*indent as f32 * INDENT).min(width * 0.3);
                let base = TextStyle::new(size + match heading { 0 => 0.0, 1 => 5.0, 2 => 3.0, _ => 1.5 });
                if !marker.is_empty() {
                    let start = text.len();
                    text.push_str(if marker == ">" { "│" } else { marker });
                    let layout = ui.layout_text(&text[start..], &base);
                    let at = vec2(x, y);
                    x += INDENT.max(layout.size.x + 6.0);
                    pieces.push(Piece { at, text: start..text.len(), layout, color: if marker == ">" { SEMANTIC_TEAL } else { TEXT_SECONDARY }, link: None });
                    text.push(' ');
                }
                let looks = |look| match look {
                    Look::Code => (base.mono(), SWARM_TOOL_INK),
                    Look::Bold => (base.weight(Weight::Semibold), TEXT_PRIMARY),
                    Look::Emphasis => (base.weight(Weight::Medium), SWARM_THINK_INK),
                    Look::Plain if *heading > 0 => (base.weight(Weight::Semibold), TEXT_PRIMARY),
                    Look::Plain if marker == ">" => (base, TEXT_SECONDARY),
                    Look::Plain => (base, color),
                };
                y += place_line(ui, spans, looks, vec2(x, y), (width - x).max(1.0), &mut pieces, &mut text);
            }
        }
    }
    if y > 0.0 {
        parts.push(Part::Lines { pieces, rules, height: y });
    }
    Document { parts, text }
}

/// Places one line of the source, wrapped at `width`. Returns its height.
fn place_line(
    ui: &mut Ui,
    spans: &[Span],
    looks: impl Fn(Look) -> (TextStyle, Color),
    start: Vec2,
    width: f32,
    pieces: &mut Vec<Piece>,
    plain_text: &mut String,
) -> f32 {
    let start_byte = plain_text.len();
    for span in spans { plain_text.push_str(&span.text); }
    let plain = looks(Look::Plain).0;
    let leading = plain.size * LEADING_EM;
    // Preserve native shaping for bidirectional prose, code and unbroken text.
    if let [Span { text, look, link: None }] = spans
        && (*look == Look::Code || !text.contains(' ') || text.contains('\t')
            || text.contains(|c| matches!(c, '\u{0590}'..='\u{08ff}' | '\u{200f}' | '\u{202b}' | '\u{202e}' | '\u{2067}')))
    {
        let (style, color) = looks(*look);
        let layout = ui.layout_text(text, &style.wrap(width));
        let height = layout.size.y + leading;
        pieces.push(Piece { at: start, text: start_byte..plain_text.len(), layout, color, link: None });
        return height;
    }

    let space = ui.layout_text("a a", &plain).size.x - ui.layout_text("aa", &plain).size.x
        + plain.size * WORD_GAP_EM;
    let row_h = ui.layout_text("a", &plain).size.y + leading;
    let (mut x, mut y) = (0.0, 0.0);
    let mut offset = start_byte;
    // Keep adjacent styles within one word together. Build its runs directly
    // in the document, avoiding a temporary allocation and second layout per word.
    let mut first = pieces.len();
    let mut word_w = 0.0;
    for span in spans {
        let (style, color) = looks(span.look);
        let advance = if style.mono { ui.layout_text("a", &style).size.x } else { space };
        for token in span.text.split_inclusive([' ', '\t']) {
            let part = token.strip_suffix([' ', '\t']).unwrap_or(token);
            if !part.is_empty() {
                let mut layout = ui.layout_text(part, &style);
                word_w += layout.size.x;
                // Rust Glass handles glyph wrapping within long paths and URLs.
                if layout.size.x > width {
                    layout = ui.layout_text(part, &style.wrap(width));
                }
                pieces.push(Piece {
                    at: start, text: offset..offset + part.len(), layout, color, link: span.link.clone(),
                });
            }
            offset += token.len();
            if part.len() == token.len() && offset < plain_text.len() {
                continue;
            }
            if x > 0.0 && x + word_w > width {
                (x, y) = (0.0, y + row_h);
            }
            for piece in &mut pieces[first..] {
                piece.at = start + vec2(x, y);
                if word_w > width {
                    y += piece.layout.size.y + leading;
                } else {
                    x += piece.layout.size.x;
                }
            }
            if x > 0.0 {
                x += if token.ends_with('\t') { advance * 4.0 } else { advance };
            }
            first = pieces.len();
            word_w = 0.0;
        }
    }
    if x > 0.0 { y + row_h } else { y }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bold text is marked with <>, code with [].
    fn inline(text: &str) -> String {
        let mut spans = Vec::new();
        add_spans(text, Look::Plain, &mut spans);
        let show = |span: Span| match span.look {
            Look::Plain => span.text,
            Look::Emphasis => format!("~{}~", span.text),
            Look::Bold => format!("<{}>", span.text),
            Look::Code => format!("[{}]", span.text),
        };
        spans.into_iter().map(show).collect()
    }

    #[test]
    fn bold_and_code_are_found() {
        for (text, shown) in [
            ("*one* _two_", "~one~ ~two~"),
            ("You picked **blue**.", "You picked <blue>."),
            ("**a** and **b c**", "<a> and <b c>"),
            ("(**a**): `x`", "(<a>): [x]"),
            ("**run `ls` now**", "<run >[ls]< now>"),
            ("`` a`b `` é `**x**`", "[a`b] é [**x**]"),
            ("**größer** → `ü`", "<größer> → [ü]"),
        ] {
            assert_eq!(inline(text), shown);
        }
    }

    #[test]
    fn what_may_not_be_markdown_is_kept() {
        for text in [
            "src/**/*.rs and lib/**/*.rs", "**/*.rs, **/*.toml", "2 ** 3 ** 4", "a**b**c", "*.rs,*.toml",
            "**open", "`open", "``open` x", "****", "__init__", "f(**kwargs, **more)", "[a](b)",
            "C:\\*x", "",
        ] {
            assert_eq!(inline(text), text);
        }
    }

    #[test]
    fn lines_become_blocks() {
        let line = |indent, marker: &str, heading, text: &str| {
            let spans = vec![Span { text: text.into(), look: Look::Plain, link: None }];
            Block::Line { indent, marker: marker.into(), heading, spans }
        };
        let text = "# Title\n\n- one\n  1. two\n#no\n-no\n---\n```rust\nfn a() {\n    **b**\n}\n```\nend\n";
        let blocks = [
            line(0, "", 1, "Title"),
            Block::Gap,
            line(0, "•", 0, "one"),
            line(1, "1.", 0, "two"),
            line(0, "", 0, "#no"),
            line(0, "", 0, "-no"),
            Block::Rule,
            Block::Code("rust".into(), "fn a() {\n    **b**\n}".into()),
            line(0, "", 0, "end"),
        ];
        assert_eq!(parse(text), blocks);
        // Still arriving, and longer fences around shorter ones.
        assert_eq!(parse("```\na"), [Block::Code("Code".into(), "a".into())]);
        assert_eq!(parse("````\n```\na\n```\n````"), [Block::Code("Code".into(), "```\na\n```".into())]);
        assert_eq!(parse("  ```\n  a\n    b\n  ```"), [Block::Code("Code".into(), "a\n  b".into())]);
    }

    #[test]
    fn plain_and_styled_prose_share_spacing_and_keep_copy_offsets() {
        let mut ctx = Context::new();
        ctx.begin_frame(vec2(400.0, 400.0), 1.0, 0.0, &[]);
        region(&mut ctx, "prose", rect(0.0, 0.0, 400.0, 400.0), |ui| {
            let style = TextStyle::new(14.5);
            let native = ui.layout_text("aa", &style).size;
            let gap = ui.layout_text("a a", &style).size.x - native.x;
            let width = ui.layout_text("Café test", &style).size.x + 8.0;
            for source in ["Café test wrap", "Café **test** [wrap](https://example.org)"] {
                let doc = place(ui, &parse(source), style.size, TEXT_PRIMARY, width);
                assert_eq!(doc.text, "Café test wrap");
                let [Part::Lines { pieces, .. }] = &doc.parts[..] else { panic!() };
                let [first, second, third] = pieces.as_slice() else { panic!() };
                let spacing = second.at.x - first.at.x - first.layout.size.x;
                assert!((spacing - gap - style.size * WORD_GAP_EM).abs() < 0.01);
                assert_eq!(second.at.y, first.at.y);
                assert!(third.at.y > native.y);
                assert_eq!(third.at.x, 0.0);
                assert_eq!(&doc.text[third.text.clone()], "wrap");
                assert_eq!(third.link.is_some(), source.contains('['));
            }
        });
        ctx.end_frame();
    }

    #[test]
    fn heading_margins_collapse_and_code_keeps_monospace_advance() {
        let mut ctx = Context::new();
        ctx.begin_frame(vec2(400.0, 400.0), 1.0, 0.0, &[]);
        region(&mut ctx, "headings", rect(0.0, 0.0, 400.0, 400.0), |ui| {
            let mut tops = Vec::new();
            for separator in ["\n", "\n\n", "\n\n\n"] {
                let source = format!("Start{separator}## Heading\nTry `a  b`");
                let doc = place(ui, &parse(&source), 14.5, TEXT_PRIMARY, 300.0);
                let [Part::Lines { pieces, .. }] = &doc.parts[..] else { panic!() };
                let [start, heading, body, a, b] = pieces.as_slice() else { panic!() };
                assert_eq!(start.at.y, 0.0);
                tops.push(heading.at.y);
                assert!(body.at.y > heading.at.y + heading.layout.size.y);
                let advance = ui.layout_text("a", &TextStyle::new(14.5).mono()).size.x;
                assert!((b.at.x - a.at.x - advance * 3.0).abs() < 0.01);
                assert!(doc.text.ends_with("Try a  b"));
            }
            assert_eq!(tops, vec![tops[0]; 3]);
        });
        ctx.end_frame();
    }

    #[test]
    fn nothing_is_lost_or_drawn_outside() {
        let long = "x".repeat(300);
        let text = format!("- A **bold word** and `some code` in a line that is long enough to wrap **twice**, {long} end.");
        let mut ctx = Context::new();
        ctx.begin_frame(vec2(400.0, 400.0), 1.0, 0.0, &[]);
        region(&mut ctx, "page", rect(0.0, 0.0, 400.0, 400.0), |ui| {
            let doc = place(ui, &parse(&text), 12.0, TEXT_PRIMARY, 200.0);
            let [Part::Lines { pieces, height, .. }] = &doc.parts[..] else { panic!() };
            let words: Vec<_> = pieces.iter().flat_map(|piece| doc.text[piece.text.clone()].split(' ')).collect();
            let expected = text.replace("- ", "• ").replace("**", "").replace('`', "").replace("twice,", "twice ,");
            assert_eq!(words.join(" "), expected);
            let mut last = vec2(-1.0, 0.0);
            for piece in pieces {
                let size = piece.layout.size;
                assert!(piece.at.x + size.x <= 200.5 && piece.at.y + size.y <= height + 0.5, "{}", &doc.text[piece.text.clone()]);
                assert!(piece.at.y > last.y || piece.at.x > last.x, "{} is on top of another", &doc.text[piece.text.clone()]);
                last = piece.at;
            }
        });
        ctx.end_frame();
    }
}
