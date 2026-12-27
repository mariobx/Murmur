//! The owner's local view of live Thisbe grants. Heartbeats keep a card
//! visible, but only actual inference events create routes or sparks.
use super::*;
use murmur_core::swarm::{LendingPeer, LendingSnapshot, LendingState, PeerAccess, is_thisbe_peer};
use std::sync::Arc;

const RECONNECT_AFTER: u64 = 90;
const OFFLINE_AFTER: u64 = 150;

#[derive(Debug, Default, Clone)]
pub(super) struct Presence {
    snapshot: Option<Arc<LendingSnapshot>>,
    pub(super) connected: HashMap<String, usize>,
    interrupted: bool,
    now: u64,
}

impl Presence {
    pub(super) fn peer(&self, key: &str) -> Option<&LendingPeer> {
        self.snapshot.as_ref()?.peers.get(*self.connected.get(key)?)
    }

    pub(super) fn ended(&self, key: &str) -> bool {
        self.snapshot.is_some() && is_thisbe_peer(key) && !self.connected.contains_key(key)
    }

    pub(super) fn reconnecting(&self, peer: &LendingPeer) -> bool {
        self.interrupted || self.now.saturating_sub(peer.last_seen) >= RECONNECT_AFTER
    }

    pub(super) fn capacity(&self, key: &str) -> Option<PeerAccess> {
        let peer = self.peer(key)?;
        let models = peer
            .grants
            .iter()
            .filter(|g| g.state == LendingState::Ready)
            .map(|g| g.model.as_str())
            .collect::<HashSet<_>>()
            .len();
        Some(PeerAccess {
            nodes: u16::from(models > 0),
            models: models.try_into().ok()?,
        })
    }
}

impl SwarmGraph {
    pub(super) fn sync_lending(&mut self, live: &LiveDataState, now: u64) {
        let interrupted = !live.connected || live.lending_interrupted;
        let same = match (&self.presence.snapshot, &live.lending) {
            (None, None) => return,
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            _ => false,
        };
        if same && self.presence.now == now && self.presence.interrupted == interrupted {
            return;
        }
        self.presence.now = now;
        self.presence.interrupted = interrupted;
        self.presence.snapshot = live.lending.clone();
        self.presence.connected.clear();
        let Some(snapshot) = &live.lending else {
            // The user switched daemons, signed out, or reverted to an older daemon.
            self.orchestrators.retain(|key, _| !is_thisbe_peer(key));
            return;
        };
        for (i, peer) in snapshot.peers.iter().enumerate() {
            if peer.grants.is_empty()
                || peer.connected_at == 0
                || peer.connected_at > peer.last_seen
                || !matches!(now.checked_sub(peer.last_seen), Some(age) if age < OFFLINE_AFTER)
            {
                continue;
            }
            let name = format!("Thisbe · {}", peer.person);
            let key = Self::normalize_orch_key(&name);
            self.presence.connected.insert(key.clone(), i);
            self.orchestrators
                .entry(key)
                .or_insert_with(|| SwarmOrchestratorState {
                    name,
                    updated_at_ms: (peer.last_seen as i64).saturating_mul(1000),
                    ..Default::default()
                });
        }
    }

    pub(super) fn core_status(
        &self,
        key: &str,
        raw: &str,
        active: usize,
        mode: SwarmMode,
        playing: bool,
    ) -> (&'static str, Color, bool) {
        if mode != SwarmMode::Live || !is_thisbe_peer(key) {
            return orchestrator_status_presentation(raw, active, mode, playing);
        }
        if active > 0 {
            return ("WORKING", DOT_OK, true);
        }
        let Some(peer) = self.presence.peer(key) else {
            return if self.presence.ended(key) {
                ("DISCONNECTED", DOT_IDLE, false)
            } else {
                ("IDLE", DOT_IDLE, false)
            };
        };
        if self.presence.reconnecting(peer) {
            ("RECONNECTING", DOT_WARN, false)
        } else if peer.grants.iter().all(|g| g.state == LendingState::Paused) {
            ("PAUSED", SEMANTIC_AMBER, false)
        } else if peer.grants.iter().all(|g| g.state != LendingState::Ready) {
            ("UNAVAILABLE", DOT_IDLE, false)
        } else {
            ("CONNECTED", SEMANTIC_TEAL, false)
        }
    }
}

fn elapsed(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        _ => format!("{}h {}m", seconds / 3600, seconds / 60 % 60),
    }
}

pub(super) fn draw_peer_access(
    ui: &mut Ui,
    presence: &Presence,
    peer: &LendingPeer,
    runs: &[&SwarmRun],
) {
    let now = presence.now;
    let last = runs
        .iter()
        .filter_map(|r| r.ended_at_ms)
        .filter_map(|ms| u64::try_from(ms / 1000).ok())
        .filter(|&s| s >= peer.connected_at)
        .max();
    let activity = if runs.iter().any(|r| !r.phase.is_terminal()) {
        "Request in progress".to_string()
    } else if let Some(end) = last {
        format!("Last request {} ago", elapsed(now.saturating_sub(end)))
    } else {
        "No recent requests".to_string()
    };
    ui.space(10.0);
    draw_recessed_card(ui, |ui| {
        let duration = elapsed(now.saturating_sub(peer.connected_at));
        ui.styled_text(
            &format!("Session {duration} · {activity}"),
            TextStyle::new(11.0),
            TEXT_PRIMARY,
        );
        let age = elapsed(now.saturating_sub(peer.last_seen));
        ui.styled_text(
            &format!("Last heartbeat {age} ago"),
            TextStyle::new(10.5),
            TEXT_SECONDARY,
        );
        ui.space(8.0);
        ui.styled_text(
            "SHARED MODELS",
            TextStyle::new(9.5).weight(Weight::Semibold).mono(),
            TEXT_MUTED,
        );
        for grant in &peer.grants {
            let (label, color) = if presence.reconnecting(peer) {
                ("Last known", TEXT_MUTED)
            } else {
                match grant.state {
                    LendingState::Ready => ("Ready", SEMANTIC_TEAL),
                    LendingState::Paused => ("Paused", SEMANTIC_AMBER),
                    LendingState::Unavailable => ("Unavailable", TEXT_MUTED),
                }
            };
            ui.space(5.0);
            ui.styled_text(
                &format!("{} · {label}", grant.project),
                TextStyle::new(10.0).wrap(ui.available_width()),
                color,
            );
            ui.styled_text(
                &grant.model,
                TextStyle::new(11.0).mono().wrap(ui.available_width()),
                TEXT_PRIMARY,
            );
        }
        ui.space(8.0);
        #[cfg(not(target_arch = "wasm32"))]
        if swarm_compact_pill_btn(ui, "Sharing settings", 135.0, false, Some(SEMANTIC_TEAL)) {
            // Thisbe opens its own settings. Its private sign-in link never enters Murmur.
            std::thread::spawn(|| {
                use std::process::{Command, Stdio};
                let _ = Command::new("thisbe")
                    .args(["web", "--settings"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            });
        }
        #[cfg(target_arch = "wasm32")]
        ui.styled_text(
            "Open settings locally with thisbe web --settings",
            TextStyle::new(10.5).wrap(ui.available_width()),
            TEXT_SECONDARY,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmur_core::swarm::LendingGrant;
    const KEY: &str = "thisbe · alex";

    fn live(state: LendingState) -> LiveDataState {
        let grants = [("work", "a"), ("work", "b"), ("other", "b")]
            .into_iter()
            .map(|(project, model)| LendingGrant {
                project: project.into(),
                model: model.into(),
                state,
            })
            .collect();
        LiveDataState {
            connected: true,
            lending: Some(Arc::new(LendingSnapshot {
                peers: vec![LendingPeer {
                    person: "Alex".into(),
                    connected_at: 800,
                    last_seen: 1000,
                    grants,
                }],
            })),
            ..Default::default()
        }
    }

    fn status(graph: &SwarmGraph) -> &'static str {
        graph
            .core_status(KEY, "active", 0, SwarmMode::Live, false)
            .0
    }

    #[test]
    fn presence_is_not_a_dispatch_and_persists_across_idle_decay() {
        let mut canvas = SwarmCanvasState::default();
        let graph = &mut canvas.live_graph;
        graph.upsert_orchestrator(&SwarmOrchestratorState {
            name: "Codex · Work".into(),
            updated_at_ms: 1,
            status: "active".into(),
            active_sessions: vec!["chat".into()],
            ..Default::default()
        });
        graph.sync_lending(&live(LendingState::Ready), 1010);
        assert_eq!(status(graph), "CONNECTED");
        assert_eq!(
            peer_capacity(graph, KEY).unwrap().label(),
            "1 node · 2 models"
        );
        assert!(graph.runs.is_empty() && graph.sparks.is_empty() && graph.core_pulses.is_empty());
        assert!(
            !canvas
                .replay_graph
                .active_cores()
                .iter()
                .any(|(k, _, _)| k == KEY)
        );
        for _ in 0..100 {
            canvas.tick(1.0, None);
        }
        assert!(
            canvas
                .live_graph
                .active_cores()
                .iter()
                .any(|(k, _, _)| k == KEY)
        );
        assert_eq!(canvas.live_graph.core_fade[KEY], 1.0);
    }

    #[test]
    fn reconnect_grace_expires_and_even_a_selected_last_peer_leaves() {
        let mut canvas = SwarmCanvasState::default();
        canvas.selection = Some(SwarmSelection::Core(KEY.into()));
        canvas.focused_core_key = Some(KEY.into());
        let mut data = live(LendingState::Ready);
        for (time, expected) in [
            (1089, "CONNECTED"),
            (1090, "RECONNECTING"),
            (1149, "RECONNECTING"),
        ] {
            canvas.live_graph.sync_lending(&data, time);
            assert_eq!(status(&canvas.live_graph), expected);
        }
        canvas.live_graph.sync_lending(&data, 1150);
        for _ in 0..10 {
            canvas.tick(0.05, None);
        }
        assert!(
            !canvas
                .live_graph
                .active_cores()
                .iter()
                .any(|(k, _, _)| k == KEY)
        );
        assert!(canvas.focused_core_key.is_none() && canvas.selection.is_none());
        Arc::make_mut(data.lending.as_mut().unwrap()).peers[0].last_seen = 1155;
        canvas.live_graph.sync_lending(&data, 1156);
        assert_eq!(status(&canvas.live_graph), "CONNECTED");
    }

    #[test]
    fn pause_transient_failure_and_withdrawal_are_distinct() {
        let mut canvas = SwarmCanvasState::default();
        let graph = &mut canvas.live_graph;
        graph.sync_lending(&live(LendingState::Paused), 1001);
        assert_eq!(status(graph), "PAUSED");
        assert_eq!(
            graph.core_status(KEY, "idle", 1, SwarmMode::Live, false).0,
            "WORKING"
        );
        graph.sync_lending(&live(LendingState::Unavailable), 1002);
        assert_eq!(status(graph), "UNAVAILABLE");
        let mut data = live(LendingState::Ready);
        data.lending_interrupted = true;
        graph.sync_lending(&data, 1003);
        assert_eq!(status(graph), "RECONNECTING");
        data.lending_interrupted = false;
        graph.sync_lending(&data, 1004);
        assert_eq!(status(graph), "CONNECTED");
        data.lending = Some(Arc::new(LendingSnapshot::default()));
        graph.sync_lending(&data, 1004);
        assert!(graph.presence.peer(KEY).is_none());
        for _ in 0..10 {
            canvas.tick(0.05, None);
        }
        assert!(!canvas.live_graph.orchestrators.contains_key(KEY));
    }
}
