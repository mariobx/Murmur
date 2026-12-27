//! Pipe tables use the same inline formatting and link handling as prose.
use super::*;

const MAX_COLUMNS: usize = 12;

/// Skip escaped pipes and whole inline code spans when finding cell boundaries.
fn cells(line: &str) -> Option<Vec<&str>> {
    let line = line.trim();
    if !line.contains('|') {
        return None;
    }
    let mut rest = line.strip_prefix('|').unwrap_or(line);
    let mut cells = Vec::new();
    let mut start = rest;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('|') {
            cells.push(start[..start.len() - rest.len()].trim());
            if cells.len() > MAX_COLUMNS {
                return None;
            }
            rest = after;
            start = rest;
        } else if let Some(after) = rest.strip_prefix("\\|") {
            rest = after;
        } else if let Some((_, len)) = code_span(rest) {
            rest = &rest[len..];
        } else {
            rest = &rest[rest.chars().next()?.len_utf8()..];
        }
    }
    if !start.is_empty() {
        cells.push(start.trim());
    }
    (2..=MAX_COLUMNS).contains(&cells.len()).then_some(cells)
}

fn row(cells: Vec<&str>) -> Vec<Vec<Span>> {
    cells.into_iter().map(|cell| {
        let mut spans = Vec::new();
        add_spans(&cell.replace("\\|", "|"), Look::Plain, &mut spans);
        spans
    }).collect()
}

pub(super) fn parse_table(
    first: &str,
    lines: &mut std::iter::Peekable<std::str::Lines<'_>>,
) -> Option<Vec<Vec<Vec<Span>>>> {
    let header = cells(first)?;
    let columns = header.len();
    let delimiter = cells(lines.peek()?)?;
    if delimiter.len() != columns || !delimiter.iter().all(|cell| {
        let body = cell.strip_prefix(':').unwrap_or(cell);
        let dashes = body.strip_suffix(':').unwrap_or(body);
        !dashes.is_empty() && dashes.bytes().all(|b| b == b'-')
    }) {
        return None;
    }
    lines.next();
    let mut rows = vec![row(header)];
    while let Some(next) = lines.peek().and_then(|line| cells(line)) {
        if next.len() != columns {
            break;
        }
        rows.push(row(next));
        lines.next();
    }
    Some(rows)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn place_table(
    ui: &mut Ui,
    rows: &[Vec<Vec<Span>>],
    size: f32,
    color: Color,
    width: f32,
    y: &mut f32,
    pieces: &mut Vec<Piece>,
    rules: &mut Vec<f32>,
    text: &mut String,
) {
    let Some(header) = rows.first().filter(|h| !h.is_empty()) else { return };
    let base = TextStyle::new(size);
    let gap = size * 0.75;
    // Wide tables fold into the same grid for each row, including the header.
    let across = (((width + gap) / (size * 3.5 + gap)) as usize).clamp(1, header.len());
    let cell_width = ((width + gap) / across as f32 - gap).max(1.0);
    for (index, row) in rows.iter().enumerate() {
        let looks = |look| match look {
            Look::Code => (base.mono(), SWARM_TOOL_INK),
            Look::Bold => (base.weight(Weight::Semibold), TEXT_PRIMARY),
            _ if index == 0 => (base.weight(Weight::Semibold), TEXT_PRIMARY),
            Look::Emphasis => (base.weight(Weight::Medium), SWARM_THINK_INK),
            Look::Plain => (base, color),
        };
        *y += 4.0;
        if index > 0 { text.push('\n'); }
        for (band_index, band) in row.chunks(across).enumerate() {
            let mut height = size;
            for (col, spans) in band.iter().enumerate() {
                if band_index > 0 || col > 0 { text.push('\t'); }
                let origin = vec2(col as f32 * (cell_width + gap), *y);
                height = height.max(place_line(ui, spans, looks, origin, cell_width, pieces, text));
            }
            *y += height + 2.0;
        }
        rules.push(*y);
        *y += 3.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_formatting_and_pipes_stay_in_cells() {
        let mut lines = "| :--- | ---: |\n| **ok** | `a|b` |\nx\\|y | z\nnext".lines().peekable();
        let rows = parse_table("Status | Value", &mut lines).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1][0][0].look, Look::Bold);
        assert_eq!(rows[1][1][0].look, Look::Code);
        assert_eq!(rows[1][1][0].text, "a|b");
        assert_eq!(rows[2][0][0].text, "x|y");
        assert_eq!(lines.next(), Some("next"));
    }

    #[test]
    fn invalid_or_streaming_table_keeps_following_text() {
        for delimiter in ["--", "--|x", "---|---|---", "a|b", ":|---"] {
            let mut lines = delimiter.lines().peekable();
            assert!(parse_table("a|b", &mut lines).is_none());
            assert_eq!(lines.next(), Some(delimiter));
        }
        assert!(cells(&"| column ".repeat(MAX_COLUMNS + 1)).is_none());
        let mut lines = "---|---\n|a||\nextra|cells|here".lines().peekable();
        let rows = parse_table("a|b", &mut lines).unwrap();
        assert!(rows[1][1].is_empty());
        assert_eq!(lines.next(), Some("extra|cells|here"));
    }

    #[test]
    fn wraps_cells_inside_narrow_and_wide_panels() {
        let mut lines = "---|---|---\nfirst|a very long cell with **bold** text|last".lines().peekable();
        let rows = parse_table("A|B|C", &mut lines).unwrap();
        let mut ctx = Context::new();
        ctx.begin_frame(vec2(400.0, 400.0), 1.0, 0.0, &[]);
        region(&mut ctx, "table", rect(0.0, 0.0, 400.0, 400.0), |ui| {
            for width in [72.0, 130.0, 320.0] {
                let (mut y, mut pieces, mut rules) = (0.0, vec![], vec![]);
                let mut text = String::new();
                place_table(ui, &rows, 12.0, TEXT_PRIMARY, width, &mut y, &mut pieces, &mut rules, &mut text);
                assert_eq!(rules.len(), 2);
                assert!(pieces.iter().any(|piece| &text[piece.text.clone()] == "last"));
                for piece in pieces {
                    let size = ui.layout_text(&text[piece.text.clone()], &piece.style).size;
                    assert!(piece.at.x + size.x <= width + 0.5);
                    assert!(piece.at.y + size.y <= y + 0.5);
                }
            }
        });
        ctx.end_frame();
    }
}
