//! Computers that share their models with projects here. Display only, and nothing without a sharing service.
use std::collections::{BTreeMap, BTreeSet};

use murmur_core::swarm::BorrowedModel;

use super::*;

struct Machine<'a> {
    name: &'a str,
    /// Each model once, and whether any project can use it now.
    models: BTreeMap<&'a str, bool>,
    projects: BTreeSet<&'a str>,
}

fn machines(offers: &[BorrowedModel]) -> Vec<Machine<'_>> {
    let mut found: BTreeMap<&str, Machine<'_>> = BTreeMap::new();
    for offer in offers {
        let machine = found.entry(&offer.machine).or_insert_with(|| Machine {
            name: &offer.machine,
            models: BTreeMap::new(),
            projects: BTreeSet::new(),
        });
        *machine.models.entry(&offer.model).or_default() |= offer.available;
        machine.projects.insert(&offer.project);
    }
    found.into_values().collect()
}

impl Machine<'_> {
    fn status(&self, interrupted: bool) -> (String, Color, bool) {
        if interrupted {
            return ("Unconfirmed".into(), DOT_WARN, false);
        }
        match self.models.values().filter(|ready| **ready).count() {
            0 => ("Not available".into(), DOT_IDLE, false),
            1 => ("Online · 1 model".into(), DOT_OK, true),
            n => (format!("Online · {n} models"), DOT_OK, true),
        }
    }

    fn tip(&self) -> String {
        let mut lines: Vec<String> = self.models.iter().take(8)
            .map(|(model, ready)| {
                let note = if *ready { "" } else { " (not available)" };
                format!("{}{note}", truncate_chars(model, 56))
            })
            .collect();
        if self.models.len() > 8 {
            lines.push(format!("and {} more", self.models.len() - 8));
        }
        lines.join("\n")
    }
}

pub(super) fn show(ui: &mut Ui, live: &LiveDataState) {
    let Some(lending) = live.lending.as_deref().filter(|l| !l.offers.is_empty()) else {
        return;
    };
    ui.space(6.0);
    draw_rfc_divider(ui);
    ui.space(4.0);
    ui.styled_text(
        "Shared computers",
        TextStyle::new(11.5).weight(Weight::Semibold),
        TEXT_MUTED,
    );
    for (idx, machine) in machines(&lending.offers).iter().enumerate() {
        let row = ui.allocate(vec2(ui.available_width(), 44.0));
        let (status, dot, strong) = machine.status(live.lending_interrupted);
        let status = ui.layout_text(&status, &TextStyle::new(10.0).weight(Weight::Medium).mono());
        let name = ui.layout_text(
            &truncate_chars(machine.name, 26),
            &TextStyle::new(12.0).weight(Weight::Semibold),
        );
        let projects = machine.projects.iter().copied().collect::<Vec<_>>().join(", ");
        let chars = ((row.width() - 24.0) / 6.4).max(8.0) as usize;
        let projects = ui.layout_text(
            &truncate_chars(&format!("For {projects}"), chars),
            &TextStyle::new(10.5).mono(),
        );
        let hover = ui.interact(ui.make_id(("shared_machine", idx)), row, Sense::Hover);
        if hover.hovered {
            let _ = hover.on_hover_text(ui, &machine.tip());
        }
        let mut p = ui.painter();
        let (top, bottom) = (row.min.y + 13.0, row.min.y + 32.0);
        p.fill(
            Rect::from_center_size(vec2(row.min.x + 8.0, top), Vec2::splat(6.5)),
            Corner::Capsule,
            dot,
        );
        let color = if strong { TEXT_PRIMARY } else { TEXT_SECONDARY };
        p.text(vec2(row.min.x + 19.0, top - name.size.y * 0.5), &name, color);
        p.text(vec2(row.min.x + 19.0, bottom - projects.size.y * 0.5), &projects, TEXT_MUTED);
        let width = status.size.x + 24.0;
        let pill = Rect::from_min_size(vec2(row.max.x - width, top - 10.0), vec2(width, 20.0));
        draw_rfc_pill_at(&mut p, pill, &status, Some(dot), strong);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(machine: &str, model: &str, project: &str, available: bool) -> BorrowedModel {
        BorrowedModel {
            machine: machine.into(),
            model: model.into(),
            project: project.into(),
            available,
        }
    }

    #[test]
    fn a_model_offered_for_two_projects_counts_once() {
        let offers = [
            offer("laptop", "coder", "app", true),
            offer("laptop", "coder", "site", false),
            offer("laptop", "writer", "site", true),
            offer("Alex", "coder", "app", false),
        ];
        let found = machines(&offers);
        assert_eq!(found.iter().map(|m| m.name).collect::<Vec<_>>(), ["Alex", "laptop"]);
        assert_eq!(found[0].status(false), ("Not available".into(), DOT_IDLE, false));
        assert_eq!(found[1].status(false), ("Online · 2 models".into(), DOT_OK, true));
        assert_eq!(found[1].projects.iter().copied().collect::<Vec<_>>(), ["app", "site"]);
        assert_eq!(found[0].tip(), "coder (not available)");
        // Old information must not look current.
        assert_eq!(found[1].status(true), ("Unconfirmed".into(), DOT_WARN, false));
    }
}
