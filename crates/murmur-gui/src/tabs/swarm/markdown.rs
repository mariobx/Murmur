#![forbid(unsafe_code)]

//! Shows what an agent says, which is Markdown: bold, code, headings, lists and code blocks.
//!
//! Anything else stays as it was written, and so does everything that may not be Markdown, such as
//! the stars in `src/**/*.rs`. Requests are never shown this way.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use super::*;

const INDENT: f32 = 14.0;

#[derive(Debug, Clone, PartialEq)]
enum Block {
    Line { indent: usize, marker: String, heading: bool, spans: Vec<Span> },
    Code(String),
    Rule,
    Gap,
}

#[derive(Debug, Clone, PartialEq)]
struct Span {
    text: String,
    look: Look,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Look {
    Plain,
    Bold,
    Code,
}

fn parse(text: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut lines = text.trim_end().lines();
    while let Some(line) = lines.next() {
        let body = line.trim_start_matches(' ');
        let spaces = line.len() - body.len();
        let fence = body.len() - body.trim_start_matches('`').len();
        // A line such as ```x``` is code within a line.
        if fence >= 3 && !body[fence..].contains('`') {
            let mut code = Vec::new();
            // While a reply is still arriving, the end may be missing.
            for line in lines.by_ref() {
                let end = line.trim();
                if end.len() >= fence && end.bytes().all(|b| b == b'`') {
                    break;
                }
                let indent = line.len() - line.trim_start_matches(' ').len();
                code.push(&line[indent.min(spaces)..]);
            }
            blocks.push(Block::Code(code.join("\n")));
            continue;
        }
        let trimmed = body.trim_end();
        if trimmed.is_empty() {
            blocks.push(Block::Gap);
        } else if trimmed.len() >= 3 && ["-", "*", "_"].iter().any(|c| trimmed.replace(c, "").is_empty()) {
            blocks.push(Block::Rule);
        } else {
            let hashes = trimmed.len() - trimmed.trim_start_matches('#').len();
            let heading = (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ');
            let (marker, rest) = if heading { ("", &trimmed[hashes..]) } else { split_marker(trimmed) };
            let marker = if matches!(marker, "-" | "*" | "+") { "•" } else { marker };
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
        if numbered || matches!(marker, "-" | "*" | "+") {
            return (marker, rest);
        }
    }
    ("", line)
}

fn add_spans(text: &str, look: Look, spans: &mut Vec<Span>) {
    let mut add = |text: &str, look| {
        if !text.is_empty() {
            spans.push(Span { text: text.into(), look });
        }
    };
    let (mut start, mut at) = (0, 0);
    while at < text.len() {
        let rest = &text[at..];
        if let Some((code, len)) = code_span(rest) {
            add(&text[start..at], look);
            add(code, Look::Code);
            at += len;
            start = at;
        } else if look == Look::Plain
            && let Some(len) = bold_span(text, at)
        {
            add(&text[start..at], look);
            let mut inner = Vec::new();
            add_spans(&text[at + 2..at + len - 2], Look::Bold, &mut inner);
            for span in inner {
                add(&span.text, span.look);
            }
            at += len;
            start = at;
        } else {
            // A run of backticks that does not end is plain text as a whole.
            let ticks = rest.len() - rest.trim_start_matches('`').len();
            at += ticks.max(rest.chars().next().map_or(1, char::len_utf8));
        }
    }
    add(&text[start..], look);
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
    text: String,
    style: TextStyle,
    color: Color,
}

#[derive(Clone)]
enum Part {
    Lines { pieces: Vec<Piece>, rules: Vec<f32>, height: f32 },
    Code(String),
}

pub(super) fn draw_markdown(ui: &mut Ui, text: &str, size: f32, color: Color) {
    let width = ui.available_width();
    let id = ui.next_id().with("markdown");
    let mut hasher = std::hash::DefaultHasher::new();
    (text, size.to_bits(), width.to_bits()).hash(&mut hasher);
    let key = hasher.finish();
    let known = ui.ctx.try_get::<(u64, Rc<Vec<Part>>)>(id).filter(|known| known.0 == key);
    let parts = known.map(|known| known.1).unwrap_or_else(|| {
        let parts = Rc::new(place(ui, &parse(text), size, color, width));
        ui.ctx.set(id, (key, Rc::clone(&parts)));
        parts
    });
    for part in parts.iter() {
        match part {
            Part::Code(code) => draw_recessed_card(ui, |ui| {
                ui.styled_text(code, TextStyle::new(size - 1.0).mono(), SWARM_OUTPUT_INK);
            }),
            Part::Lines { pieces, rules, height } => {
                let area = ui.allocate(vec2(width, *height));
                for piece in pieces {
                    let layout = ui.layout_text(&piece.text, &piece.style);
                    ui.painter().text(area.min + piece.at, &layout, piece.color);
                }
                for y in rules {
                    let rule = Rect::from_min_size(area.min + vec2(0.0, *y), vec2(width, 1.0));
                    ui.painter().fill(rule, 0.0, BORDER_SUBTLE);
                }
                let id = ui.next_id();
                if let Some(node) = ui.access(id, rust_glass::accessibility::Role::Label, area) {
                    let words: Vec<_> = pieces.iter().map(|piece| piece.text.as_str()).collect();
                    node.label(words.join(" "));
                }
            }
        }
    }
}

fn place(ui: &mut Ui, blocks: &[Block], size: f32, color: Color, width: f32) -> Vec<Part> {
    let mut parts = Vec::new();
    let (mut pieces, mut rules, mut y) = (Vec::new(), Vec::new(), 0.0);
    for block in blocks {
        match block {
            Block::Gap => y += if y > 0.0 { size * 0.6 } else { 0.0 },
            Block::Rule => {
                rules.push(y + 4.0);
                y += 9.0;
            }
            Block::Code(code) => {
                if y > 0.0 {
                    let (pieces, rules) = (std::mem::take(&mut pieces), std::mem::take(&mut rules));
                    parts.push(Part::Lines { pieces, rules, height: std::mem::take(&mut y) });
                }
                parts.push(Part::Code(code.clone()));
            }
            Block::Line { indent, marker, heading, spans } => {
                let mut x = *indent as f32 * INDENT;
                let base = TextStyle::new(if *heading { size + 1.5 } else { size });
                if !marker.is_empty() {
                    let marker_w = ui.layout_text(marker, &base).size.x;
                    let (at, text) = (vec2(x, y), marker.clone());
                    pieces.push(Piece { at, text, style: base, color: TEXT_SECONDARY });
                    x += INDENT.max(marker_w + 6.0);
                }
                let looks = |look| match look {
                    Look::Code => (base.mono(), SWARM_TOOL_INK),
                    Look::Bold => (base.weight(Weight::Semibold), TEXT_PRIMARY),
                    Look::Plain if *heading => (base.weight(Weight::Semibold), TEXT_PRIMARY),
                    Look::Plain => (base, color),
                };
                y += place_line(ui, spans, looks, vec2(x, y), (width - x).max(40.0), &mut pieces);
            }
        }
    }
    if y > 0.0 {
        parts.push(Part::Lines { pieces, rules, height: y });
    }
    parts
}

/// Places one line of the source, wrapped at `width`. Returns its height.
fn place_line(
    ui: &mut Ui,
    spans: &[Span],
    looks: impl Fn(Look) -> (TextStyle, Color),
    start: Vec2,
    width: f32,
    pieces: &mut Vec<Piece>,
) -> f32 {
    // The library can wrap text of one kind itself.
    if let [Span { text, look }] = spans {
        let (style, color) = looks(*look);
        let style = style.wrap(width);
        let height = ui.layout_text(text, &style).size.y;
        pieces.push(Piece { at: start, text: text.clone(), style, color });
        return height;
    }
    // Words are kept whole, also if only a part of one is bold.
    let mut words: Vec<Vec<(&str, Look)>> = vec![Vec::new()];
    for span in spans {
        for (i, word) in span.text.split([' ', '\t']).enumerate() {
            if i > 0 {
                words.push(Vec::new());
            }
            if let Some(last) = words.last_mut().filter(|_| !word.is_empty()) {
                last.push((word, span.look));
            }
        }
    }
    let plain = looks(Look::Plain).0;
    let space = ui.layout_text("a a", &plain).size.x - ui.layout_text("aa", &plain).size.x;
    let row_h = ui.layout_text("a", &plain).size.y;
    let (mut x, mut y) = (0.0, 0.0);
    for word in words.iter().filter(|word| !word.is_empty()) {
        let measure = |ui: &mut Ui, (text, look): &(&str, Look)| ui.layout_text(text, &looks(*look).0).size.x;
        let word_w: f32 = word.iter().map(|part| measure(ui, part)).sum();
        if x > 0.0 && x + word_w > width {
            (x, y) = (0.0, y + row_h);
        }
        for part in word {
            let (style, color) = looks(part.1);
            let w = measure(ui, part);
            let at = start + vec2(x, y);
            if word_w > width {
                // Too long for any row, such as a path: it gets rows of its own.
                let style = style.wrap(width);
                let height = ui.layout_text(part.0, &style).size.y;
                pieces.push(Piece { at: start + vec2(0.0, y), text: part.0.into(), style, color });
                y += height;
                x = 0.0;
            } else {
                pieces.push(Piece { at, text: part.0.into(), style, color });
                x += w;
            }
        }
        x += if x > 0.0 { space } else { 0.0 };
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
            Look::Bold => format!("<{}>", span.text),
            Look::Code => format!("[{}]", span.text),
        };
        spans.into_iter().map(show).collect()
    }

    #[test]
    fn bold_and_code_are_found() {
        for (text, shown) in [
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
            "**open", "`open", "``open` x", "****", "__init__", "f(**kwargs, **more)", "*one*", "[a](b)",
            "C:\\*x", "",
        ] {
            assert_eq!(inline(text), text);
        }
    }

    #[test]
    fn lines_become_blocks() {
        let line = |indent, marker: &str, heading, text: &str| {
            let spans = vec![Span { text: text.into(), look: Look::Plain }];
            Block::Line { indent, marker: marker.into(), heading, spans }
        };
        let text = "# Title\n\n- one\n  1. two\n#no\n-no\n---\n```rust\nfn a() {\n    **b**\n}\n```\nend\n";
        let blocks = [
            line(0, "", true, "Title"),
            Block::Gap,
            line(0, "•", false, "one"),
            line(1, "1.", false, "two"),
            line(0, "", false, "#no"),
            line(0, "", false, "-no"),
            Block::Rule,
            Block::Code("fn a() {\n    **b**\n}".into()),
            line(0, "", false, "end"),
        ];
        assert_eq!(parse(text), blocks);
        // Still arriving, and longer fences around shorter ones.
        assert_eq!(parse("```\na"), [Block::Code("a".into())]);
        assert_eq!(parse("````\n```\na\n```\n````"), [Block::Code("```\na\n```".into())]);
        assert_eq!(parse("  ```\n  a\n    b\n  ```"), [Block::Code("a\n  b".into())]);
    }

    #[test]
    fn nothing_is_lost_or_drawn_outside() {
        let long = "x".repeat(300);
        let text = format!("- A **bold word** and `some code` in a line that is long enough to wrap **twice**, {long} end.");
        let mut ctx = Context::new();
        ctx.begin_frame(vec2(400.0, 400.0), 1.0, 0.0, &[]);
        region(&mut ctx, "page", rect(0.0, 0.0, 400.0, 400.0), |ui| {
            let parts = place(ui, &parse(&text), 12.0, TEXT_PRIMARY, 200.0);
            let [Part::Lines { pieces, height, .. }] = &parts[..] else { panic!() };
            let words: Vec<_> = pieces.iter().flat_map(|piece| piece.text.split(' ')).collect();
            let expected = text.replace("- ", "• ").replace("**", "").replace('`', "").replace("twice,", "twice ,");
            assert_eq!(words.join(" "), expected);
            let mut last = vec2(-1.0, 0.0);
            for piece in pieces {
                let size = ui.layout_text(&piece.text, &piece.style).size;
                assert!(piece.at.x + size.x <= 200.5 && piece.at.y + size.y <= height + 0.5, "{}", piece.text);
                assert!(piece.at.y > last.y || piece.at.x > last.x, "{} is on top of another", piece.text);
                last = piece.at;
            }
        });
        ctx.end_frame();
    }
}
