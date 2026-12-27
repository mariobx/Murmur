//! Live chat selection for the GUI.
//!
//! A `Picker` keeps a sticky choice per `(folder, harness)` key. An explicit
//! `select` always wins and persists (including an explicit "New" = `None`).
//! `choose` honors a pinned choice even if the id has fallen out of the
//! candidate list, and only auto-pins a sole candidate when it arrives as the
//! first complete (non-empty) list for that key — it never silently migrates
//! to a different thread.

use std::collections::HashMap;

#[derive(Default, Clone)]
struct Pin {
    /// Pinned id; `None` with `pinned == true` means an explicit "New".
    choice: Option<String>,
    /// Whether the user explicitly pinned (via `select`) or we auto-pinned.
    pinned: bool,
    /// Whether a complete (non-empty) list has already been seen for this key.
    seen_list: bool,
}

#[derive(Default, Clone)]
pub struct Picker {
    pins: HashMap<(String, String), Pin>,
}

impl Picker {
    pub fn starting_new(&self, folder: &str, harness: &str) -> bool {
        self.pins.get(&(folder.into(), harness.into()))
            .is_some_and(|pin| pin.pinned && pin.choice.is_none())
    }

    /// Explicitly pin a choice for a key. `None` means an explicit "New",
    /// which stays "New" until the user selects something else.
    pub fn select(&mut self, folder: &str, harness: &str, id: Option<String>) {
        let pin = self.pins.entry((folder.to_string(), harness.to_string())).or_default();
        pin.choice = id;
        pin.pinned = true;
    }

    /// Resolve the current pick for a key against the live `candidates`.
    ///
    /// - If a choice is pinned, return it as-is: a pinned id is returned even
    ///   if it has disappeared from `candidates` (never silently switch), and
    ///   an explicit "New" keeps returning `None`.
    /// - Otherwise, if this is the first complete (non-empty) list for the key
    ///   and it contains exactly one candidate, auto-select and pin it.
    /// - Otherwise return `None` (no pick yet).
    pub fn choose(&mut self, folder: &str, harness: &str, candidates: &[String]) -> Option<String> {
        let pin = self.pins.entry((folder.to_string(), harness.to_string())).or_default();

        if pin.pinned {
            return pin.choice.clone();
        }
        if candidates.is_empty() {
            return None;
        }
        if !pin.seen_list {
            pin.seen_list = true;
            if candidates.len() == 1 {
                pin.choice = Some(candidates[0].clone());
                pin.pinned = true;
                return pin.choice.clone();
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn auto_pins_sole_candidate_on_first_complete_list() {
        let mut p = Picker::default();
        assert_eq!(
            p.choose("f", "h", &ids(&["t1"])),
            Some("t1".to_string())
        );
        // Stays pinned even when the list changes.
        assert_eq!(
            p.choose("f", "h", &ids(&["t1", "t2"])),
            Some("t1".to_string())
        );
    }

    #[test]
    fn empty_first_list_does_not_count_as_complete() {
        let mut p = Picker::default();
        assert_eq!(p.choose("f", "h", &[]), None);
        assert_eq!(
            p.choose("f", "h", &ids(&["t1"])),
            Some("t1".to_string())
        );
    }

    #[test]
    fn no_auto_pin_when_first_list_has_multiple() {
        let mut p = Picker::default();
        assert_eq!(p.choose("f", "h", &ids(&["t1", "t2"])), None);
        // Narrowed to one later: not the first complete list, so no auto-pin.
        assert_eq!(p.choose("f", "h", &ids(&["t1"])), None);
    }

    #[test]
    fn disappeared_pin_is_kept_not_replaced() {
        let mut p = Picker::default();
        p.select("f", "h", Some("t1".to_string()));
        assert_eq!(p.choose("f", "h", &ids(&["t2", "t3"])), Some("t1".to_string()));
        // Sole new candidate must NOT silently take over.
        assert_eq!(p.choose("f", "h", &ids(&["t2"])), Some("t1".to_string()));
    }

    #[test]
    fn explicit_new_stays_new() {
        let mut p = Picker::default();
        p.select("f", "h", None);
        assert_eq!(p.choose("f", "h", &ids(&["t1"])), None);
        assert_eq!(p.choose("g", "h", &ids(&["t2"])).as_deref(), Some("t2"));
    }
}
