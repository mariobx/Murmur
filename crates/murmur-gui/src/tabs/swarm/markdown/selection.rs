//! Read-only selection across the laid-out runs of one message.
use super::*;
use std::ops::Range;

#[derive(Clone)]
struct Selection {
    doc: Rc<Document>,
    anchor: usize,
    cursor: usize,
    dragged: bool,
}

struct Run {
    range: Range<usize>,
    at: Vec2,
    layout: Rc<TextLayout>,
}

pub(super) struct Frame {
    id: Id,
    saved: Option<Selection>,
    focused: bool,
    pressed: bool,
    dragging: bool,
    moved: bool,
    runs: Vec<Run>,
}

impl Frame {
    pub(super) fn new(ui: &mut Ui, id: Id, doc: &Rc<Document>) -> Self {
        let saved = ui.ctx.try_get::<Option<Selection>>(id).flatten().filter(|s| {
            // Resizing or receiving more text does not disturb a selection.
            Rc::ptr_eq(&s.doc, doc) || doc.text.starts_with(&s.doc.text)
        });
        let input = &ui.ctx.input;
        let moved = (input.down || input.released) && input.pointer.is_some_and(|p| (p - input.press_origin).length() > 4.0);
        Self { id, saved, focused: false, pressed: false, dragging: false, moved, runs: Vec::new() }
    }

    pub(super) fn area(&mut self, ui: &mut Ui, rect: Rect) {
        let response = ui.interact(self.id, rect, Sense::Drag);
        if response.hovered { ui.ctx.cursor = Cursor::Text; }
        self.focused |= response.focused;
        self.watch(&response);
    }

    /// Links keep their normal click behavior, but a drag can start on a link.
    pub(super) fn watch(&mut self, response: &Response) {
        self.pressed |= response.pressed;
        self.dragging |= response.held || response.released;
    }

    pub(super) fn link_click(&self, response: &Response) -> bool {
        response.clicked() && (!response.released
            || !(self.moved || self.saved.as_ref().is_some_and(|s| s.dragged)))
    }

    pub(super) fn tracking(&self) -> bool {
        self.focused || self.pressed
    }

    pub(super) fn piece(&mut self, range: Range<usize>, at: Vec2, layout: Rc<TextLayout>) {
        self.runs.push(Run { range, at, layout });
    }

    /// Pick the closest word on the pointer's row, even in a margin or a word gap.
    fn hit(&self, p: Vec2) -> usize {
        let distance = |run: &Run| {
            let pos = p - run.at;
            let size = run.layout.size;
            let dy = (-pos.y).max(pos.y - size.y).max(0.0);
            let dx = (-pos.x).max(pos.x - size.x).max(0.0);
            (dy, dx)
        };
        let nearest = self.runs.iter().min_by(|a, b| {
            let (ay, ax) = distance(a);
            let (by, bx) = distance(b);
            ay.total_cmp(&by).then_with(|| ax.total_cmp(&bx))
        });
        let Some(run) = nearest else { return 0 };
        let pos = p - run.at;
        if pos.y < 0.0 { return run.range.start; }
        if pos.y > run.layout.size.y { return run.range.end; }
        run.range.start + run.layout.hit(pos).min(run.range.len())
    }

    pub(super) fn finish(self, ui: &mut Ui, doc: &Rc<Document>) {
        if ui.ctx.is_hidden() { return; }
        if !self.tracking() {
            if self.saved.is_some() { ui.ctx.set(self.id, None::<Selection>); }
            return;
        }
        if self.pressed { ui.ctx.set_focus(Some(self.id)); }
        ui.ctx.focusable(self.id);
        let input = &ui.ctx.input;
        let mut selected = if self.pressed {
            let byte = self.hit(input.press_origin);
            let (anchor, cursor) = if input.double_clicked {
                word(&doc.text, byte)
            } else if input.modifiers.shift {
                (self.saved.as_ref().map_or(byte, |s| s.anchor), byte)
            } else {
                (byte, byte)
            };
            Selection { doc: Rc::clone(doc), anchor, cursor, dragged: false }
        } else if let Some(old) = self.saved.as_ref() {
            old.clone()
        } else {
            ui.ctx.set_focus(None);
            return;
        };
        if self.dragging && (self.moved || selected.dragged)
            && let Some(p) = input.pointer
        {
            selected.dragged = true;
            selected.cursor = self.hit(p);
            ui.ctx.cursor = Cursor::Text;
        }
        for &(key, mods) in &input.keys {
            if mods.command || mods.ctrl {
                match key {
                    Key::Char('a') => {
                        selected.anchor = 0;
                        selected.cursor = doc.text.len();
                    }
                    Key::Char('c') if selected.anchor != selected.cursor => {
                        let range = selected.range();
                        ui.ctx.copy_text(&doc.text[range]);
                        break;
                    }
                    _ => {}
                }
            }
        }
        let range = selected.range();
        if !range.is_empty() {
            let mut previous = None;
            for run in self.runs {
                run.highlight(ui, &range, &mut previous);
            }
        }
        selected.doc = Rc::clone(doc);
        ui.ctx.set(self.id, Some(selected));
    }
}

impl Selection {
    fn range(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }
}

impl Run {
    fn highlight(&self, ui: &mut Ui, range: &Range<usize>, previous: &mut Option<Rect>) {
        if self.range.start >= range.end || self.range.end <= range.start { return; }
        let first = range.start.saturating_sub(self.range.start);
        let last = range.end.min(self.range.end) - self.range.start;
        let (left, top, h) = self.layout.caret(first);
        let (right, bottom, _) = self.layout.caret(last);
        let mut y = top;
        while y <= bottom + 0.5 && y + self.at.y < ui.clip.max.y && h > 0.0 {
            if y + h + self.at.y > ui.clip.min.y {
                let start = if y == top { left } else { 0.0 };
                let end = if y + 0.5 >= bottom { right } else { self.layout.size.x };
                let mut rect = Rect::from_min_size(self.at + vec2(start.min(end), y), vec2((end - start).abs(), h));
                // Styled words are separate layouts. Highlight their intervening spaces too.
                if let Some(last) = previous
                    && (last.min.y - rect.min.y).abs() < 0.5
                    && (0.0..=h * 0.5).contains(&(rect.min.x - last.max.x))
                {
                    rect.min.x = last.max.x;
                }
                if rect.is_positive() {
                    ui.painter().fill(rect, 1.0, SEMANTIC_BLUE.alpha(0.35));
                    *previous = Some(rect);
                }
            }
            y += h;
        }
    }
}

fn word(text: &str, byte: usize) -> (usize, usize) {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let left = text[..byte].trim_end_matches(is_word).len();
    let right = text.len() - text[byte..].trim_start_matches(is_word).len();
    (left, right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_glass::context::HostCommand;
    use rust_glass::input::{Event, Modifiers};

    fn show(ctx: &mut Context, text: &str, events: &[Event]) -> Option<String> {
        ctx.begin_frame(vec2(400., 600.), 1., ctx.time + 0.1, events);
        region(ctx, "selection", rect(0., 0., 115., 600.), |ui| {
            draw_markdown(ui, text, 12., TEXT_PRIMARY);
        });
        ctx.end_frame();
        ctx.host_commands.drain(..).find_map(|command| match command {
            HostCommand::Copy(text) => Some(text),
            _ => None,
        })
    }

    #[test]
    fn reverse_drag_across_wrapped_text_keeps_logical_lines_and_unicode() {
        let mut ctx = Context::new();
        let text = "Café and **two words**, \u{00fc}ber \u{2192} \u{03bb}\n\nA long line of plain text that wraps.";
        let expected = text.replace("**", "");
        show(&mut ctx, text, &[]);
        show(&mut ctx, text, &[Event::PointerMoved(vec2(2., 5.)), Event::PointerDown]);
        show(&mut ctx, text, &[Event::PointerMoved(vec2(112., 190.)), Event::PointerUp]);
        let ctrl = Modifiers { ctrl: true, ..Default::default() };
        let copy = [Event::Modifiers(ctrl), Event::Key(Key::Char('c'))];
        assert_eq!(show(&mut ctx, text, &copy).as_deref(), Some(expected.as_str()));
        let updated = format!("{text} more");
        assert_eq!(show(&mut ctx, &updated, &copy).as_deref(), Some(expected.as_str()));
        show(&mut ctx, &updated, &[Event::PointerMoved(vec2(112., 7.)), Event::PointerDown]);
        show(&mut ctx, &updated, &[Event::PointerMoved(vec2(0., 7.)), Event::PointerUp]);
        let first = show(&mut ctx, &updated, &copy).unwrap();
        assert!(first.starts_with("Café") && first.len() < expected.len(), "{first}");
        assert_eq!(show(&mut ctx, "Another message", &copy), None);
    }

    #[test]
    fn double_click_then_select_all_and_blur() {
        let mut ctx = Context::new();
        let text = "café is [linked](https://example.org)\n```rs\n  let n = 2;\n```\nA|B\n---|---\nC|D";
        show(&mut ctx, text, &[]);
        for _ in 0..2 {
            show(&mut ctx, text, &[Event::PointerMoved(vec2(10., 6.)), Event::PointerDown]);
            show(&mut ctx, text, &[Event::PointerUp]);
        }
        let command = Modifiers { command: true, ..Default::default() };
        let copy = [Event::Modifiers(command), Event::Key(Key::Char('c'))];
        assert_eq!(show(&mut ctx, text, &copy).as_deref(), Some("café"));
        show(&mut ctx, text, &[Event::Key(Key::Char('a'))]);
        assert_eq!(show(&mut ctx, text, &copy).as_deref(), Some("café is linked\n  let n = 2;\nA\tB\nC\tD"));
        show(&mut ctx, text, &[Event::PointerMoved(vec2(350., 240.)), Event::PointerDown]);
        show(&mut ctx, text, &[Event::PointerUp]);
        assert_eq!(show(&mut ctx, text, &copy), None);
    }
}
