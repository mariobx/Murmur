//! Links are inert until clicked. Always show the canonical target on hover.
use super::*;

fn web_url(raw: &str) -> Option<Rc<str>> {
    if !raw.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://"))
        && !raw.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) {
        return None;
    }
    if raw.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '"' | '<' | '>')) {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    (url.has_host() && url.username().is_empty() && url.password().is_none()).then(|| Rc::from(url.as_str()))
}

/// Keep balanced parentheses in the URL, leaving trailing prose outside.
fn end(text: &str) -> usize {
    let mut depth = 0;
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 => return i,
            ')' => depth -= 1,
            _ => {}
        }
    }
    text.len()
}

pub(super) fn parse_link(text: &str, at: usize) -> Option<(Span, usize)> {
    let rest = &text[at..];
    let (label, url, len) = match rest.as_bytes().first()? {
        b'[' if !text[..at].ends_with(['!', '\\']) => {
            let (label, tail) = rest[1..].split_once("](")?;
            if label.trim().is_empty() || label.contains('[') { return None; }
            let n = end(tail);
            if n == tail.len() { return None; }
            (label, &tail[..n], label.len() + n + 4)
        }
        b'<' => {
            let (url, _) = rest[1..].split_once('>')?;
            (url, url, url.len() + 2)
        }
        b'h' | b'H' if at == 0 || text[..at].ends_with(|c:char| c.is_whitespace() || "(['\"".contains(c)) => {
            if text[..at].ends_with("](") || !rest.get(..4)?.eq_ignore_ascii_case("http") { return None; }
            let token = rest.split(|c:char| c.is_whitespace() || "<>\"'".contains(c)).next()?;
            let url = token[..end(token)].trim_end_matches(['.', ',', ';', ':', '!', '?', ']', '}']);
            (url, url, url.len())
        }
        _ => return None,
    };
    let link = web_url(url)?;
    Some((Span { text:label.into(), look:Look::Plain, link:Some(link) }, len))
}

pub(super) fn draw(ui: &mut Ui, rect: Rect, target: &str, label: &str, selection: &mut selection::Frame) -> Color {
    link_widget(ui, rect, target, label, selection, crate::platform::open_url)
}

fn link_widget(ui: &mut Ui, rect: Rect, target: &str, label: &str, selection: &mut selection::Frame, open: impl FnOnce(&str) -> bool) -> Color {
    let id = ui.next_id().with(target);
    let response = ui.interact(id, rect, Sense::Click).on_hover_text(ui, target);
    if let Some(node) = ui.access(id, rust_glass::accessibility::Role::Link, rect) {
        node.label(format!("{label} ({target})"));
    }
    let ink = if response.hovered {
        ui.ctx.cursor = Cursor::Pointer;
        TEXT_PRIMARY
    } else {
        SEMANTIC_TEAL
    };
    let line = Rect::from_min_size(vec2(rect.min.x, rect.max.y - 1.0), vec2(rect.width(), 1.0));
    ui.painter().fill(line, 0.0, ink.alpha(0.65));
    selection.watch(&response);
    if selection.link_click(&response) {
        open(target);
    }
    ink
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_only_opens_once_on_click() {
        use rust_glass::input::Event;
        let mut ctx = Context::new();
        let mut opened = Vec::new();
        let url = "https://example.com/guide";
        for (i, input) in [vec![], vec![Event::PointerMoved(vec2(20., 12.))], vec![Event::PointerDown], vec![Event::PointerUp], vec![]].iter().enumerate() {
            ctx.begin_frame(vec2(200., 80.), 1., i as f64 * 0.1, input);
            region(&mut ctx, "links", rect(0., 0., 200., 80.), |ui| {
                let doc = Rc::new(Document { parts: vec![], text: "guide".into() });
                let mut selection = selection::Frame::new(ui, Id::new("select"), &doc);
                link_widget(ui, rect(10., 5., 70., 20.), url, "guide", &mut selection, |link| {
                    opened.push(link.to_owned());
                    true
                });
            });
            ctx.end_frame();
            assert_eq!(opened.len(), usize::from(i >= 3));
        }
        assert_eq!(opened, [url]);
    }

    #[test]
    fn dragging_on_a_link_never_opens_it_even_when_released_on_the_same_word() {
        use rust_glass::input::Event;
        let mut ctx = Context::new();
        let doc = Rc::new(Document { parts: vec![], text: "guide".into() });
        for (i, event) in [
            Event::PointerMoved(vec2(20., 12.)),
            Event::PointerDown,
            Event::PointerMoved(vec2(46., 12.)),
            Event::PointerMoved(vec2(20., 12.)),
            Event::PointerUp,
        ].into_iter().enumerate() {
            ctx.begin_frame(vec2(200., 80.), 1., 1. + i as f64 * 0.1, &[event]);
            region(&mut ctx, "links", rect(0., 0., 200., 80.), |ui| {
                let mut selection = selection::Frame::new(ui, Id::new("select"), &doc);
                let rect = rect(10., 5., 70., 20.);
                selection.area(ui, rect);
                link_widget(ui, rect, "https://example.org", "guide", &mut selection, |_| {
                    panic!("drag opened a link")
                });
                selection.piece(0..5, rect.min, ui.layout_text(&doc.text, &TextStyle::new(12.)));
                selection.finish(ui, &doc);
            });
            ctx.end_frame();
        }
    }

    #[test]
    fn only_explicit_web_destinations() {
        for unsafe_url in ["javascript:alert(1)", "data:text/plain,hi", "file:///etc/passwd",
            "https://", "//host", "http://user:pass@host", "http://user@host",
            "https://example.org/a\nb", "https://example.org\\@x", "example.com/docs"] {
            assert!(web_url(unsafe_url).is_none());
        }
    }

    #[test]
    fn clickable_text_preserves_balanced_urls_and_punctuation() {
        let url = "https://en.wikipedia.org/wiki/Rust_(programming_language)?v=1#top";
        for text in [format!("[read more]({url})."), format!("<{url}>."), format!("{url}.")] {
            let (span, n) = parse_link(&text, 0).unwrap();
            assert_eq!(span.link.as_deref(), Some(url));
            assert_eq!(&text[n..], ".");
            assert_eq!(span.text, if text.starts_with('[') { "read more" } else { url });
        }
    }

    #[test]
    fn no_links_in_code_images_or_incomplete_targets() {
        for text in ["![alt](https://example.org)", "[label](https://example.org", "[x](file:///tmp/x)", "`https://example.org`"] {
            let mut spans = vec![];
            add_spans(text, Look::Plain, &mut spans);
            assert!(spans.iter().all(|s| s.link.is_none()), "{text}");
        }
    }
}
