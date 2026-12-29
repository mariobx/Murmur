//! The owner's local view of live Thisbe grants. Heartbeats keep a card
//! visible, but only actual inference events create routes or sparks.
use super::*;
use murmur_core::swarm::{LendingPeer, LendingSnapshot, LendingState, PeerAccess, is_thisbe_peer};
use std::borrow::Cow;
use std::sync::Arc;

const RECONNECT_AFTER: u64 = 90;
const OFFLINE_AFTER: u64 = 150;
const PRIVATE_EXIT_SECS: f32 = 8.0;

fn private_worker(id: &str, node: &str, task: Option<&str>, owner: &str) -> bool {
    id.starts_with("private-") && node == "local" && task == Some("peer") && is_thisbe_peer(owner)
}

pub(super) fn is_private_worker(run: &SwarmRun) -> bool {
    private_worker(
        &run.request_id,
        &run.node,
        run.task_type.as_deref(),
        &run.orchestrator,
    )
}

pub(super) fn worker_exit(run: Option<&SwarmRun>, phase: SwarmPhase) -> (f32, f32) {
    if phase == SwarmPhase::Error {
        (LIVE_ERROR_HOLD_SECS, LIVE_ERROR_EXIT_SECS)
    } else if run.is_some_and(is_private_worker) {
        let fade = LIVE_EXIT_FADE_SECS - LIVE_EXIT_HOLD_SECS;
        (PRIVATE_EXIT_SECS - fade, PRIVATE_EXIT_SECS)
    } else {
        (LIVE_EXIT_HOLD_SECS, LIVE_EXIT_FADE_SECS)
    }
}

// Retain only the fields shown in the inspector. A snapshot of a finished
// request must never create a route, spark, or active worker.
#[derive(Clone, Debug)]
struct PeerRequest<'a> {
    model: Cow<'a, str>,
    started_ms: i64,
    ended_ms: Option<i64>,
    phase: SwarmPhase,
}

impl PeerRequest<'_> {
    fn current(&self, connected: u64, now: u64) -> bool {
        let Ok(start) = u64::try_from(self.started_ms) else {
            return false;
        };
        if !(connected..=now).contains(&(start / 1000)) {
            return false;
        }
        match self.ended_ms {
            Some(end) => {
                self.phase.is_terminal() && end >= self.started_ms && end as u64 / 1000 <= now
            }
            None => !self.phase.is_terminal(),
        }
    }

    fn label(&self, now: u64) -> String {
        let Some(end) = self.ended_ms else {
            let duration = elapsed(now.saturating_sub(self.started_ms as u64 / 1000));
            return format!("Running for {duration}");
        };
        let outcome = if self.phase == SwarmPhase::Error {
            "Failed"
        } else {
            "Completed"
        };
        let age = elapsed(now.saturating_sub(end as u64 / 1000));
        let ms = end - self.started_ms;
        let duration = if ms < 1000 {
            format!("{ms} ms")
        } else {
            elapsed(ms as u64 / 1000)
        };
        format!("{outcome} {age} ago · {duration}")
    }
}

#[derive(Debug, Default, Clone)]
pub(super) struct Presence {
    snapshot: Option<Arc<LendingSnapshot>>,
    pub(super) connected: HashMap<String, usize>,
    finished: HashMap<String, Vec<PeerRequest<'static>>>,
    interrupted: bool,
    now: u64,
}

impl Presence {
    pub(super) fn hydrate_finished(&mut self, summaries: &[SwarmRunSummary]) {
        self.finished.clear();
        for s in summaries {
            if s.phase.is_terminal()
                && private_worker(&s.request_id, &s.node, s.task_type.as_deref(), &s.orchestrator)
            {
                self.finished
                    .entry(SwarmGraph::normalize_orch_key(&s.orchestrator))
                    .or_default()
                    .push(PeerRequest {
                        model: Cow::Owned(s.model.clone()),
                        started_ms: s.started_at_ms,
                        ended_ms: s.ended_at_ms,
                        phase: s.phase,
                    });
            }
        }
    }

    pub(super) fn withdrawn_worker(&self, run: &SwarmRun) -> bool {
        if self.snapshot.is_none() || !is_private_worker(run) {
            return false;
        }
        let key = SwarmGraph::normalize_orch_key(&run.orchestrator);
        self.peer(&key).is_none_or(|peer| {
            run.started_at_ms < 0 || run.started_at_ms as u64 / 1000 < peer.connected_at
        })
    }

    fn activity<'a>(
        &'a self,
        peer: &LendingPeer,
        runs: &[&'a SwarmRun],
    ) -> Option<PeerRequest<'a>> {
        let key = SwarmGraph::normalize_orch_key(&format!("Thisbe · {}", peer.person));
        let latest = self.finished.get(&key).into_iter().flatten()
            .filter(|r| r.current(peer.connected_at, self.now))
            .max_by_key(|r| r.ended_ms);
        runs.iter()
            .copied()
            .filter(|run| is_private_worker(run) && run.orchestrator.trim().eq_ignore_ascii_case(&key))
            .map(|run| PeerRequest {
                model: Cow::Borrowed(&run.model),
                started_ms: run.started_at_ms,
                ended_ms: run.ended_at_ms,
                phase: run.phase,
            })
            .filter(|r| r.current(peer.connected_at, self.now))
            .chain(latest.map(|r| PeerRequest {
                model: Cow::Borrowed(r.model.as_ref()),
                started_ms: r.started_ms,
                ended_ms: r.ended_ms,
                phase: r.phase,
            }))
            .max_by_key(|r| (r.ended_ms.is_none(), r.ended_ms.unwrap_or(r.started_ms)))
    }

    pub(super) fn peer(&self, key: &str) -> Option<&LendingPeer> {
        self.snapshot.as_ref()?.peers.get(*self.connected.get(key)?)
    }

    pub(super) fn ended(&self, key: &str) -> bool {
        self.snapshot.is_some() && is_thisbe_peer(key) && !self.connected.contains_key(key)
    }

    pub(super) fn reconnecting(&self, peer: &LendingPeer) -> bool {
        self.interrupted || self.now.saturating_sub(peer.last_seen) >= RECONNECT_AFTER
    }

    pub(super) fn incoming(&self, key: &str) -> Option<PeerAccess> {
        let peer = self.peer(key)?;
        if peer.borrowed.is_empty() || self.interrupted {
            return None;
        }
        // A model offered in two projects on the same machine is still one endpoint.
        let ready = peer.borrowed.iter().filter(|offer| offer.available);
        let nodes = ready.clone().map(|o| &o.machine).collect::<HashSet<_>>();
        let models = ready.map(|o| (&o.machine, &o.model)).collect::<HashSet<_>>();
        Some(PeerAccess {
            nodes: nodes.len().try_into().ok()?,
            models: models.len().try_into().ok()?,
        })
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
            self.presence.finished.clear();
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
    let activity = presence.activity(peer, runs);
    ui.space(10.0);
    draw_recessed_card(ui, |ui| {
        let duration = elapsed(now.saturating_sub(peer.connected_at));
        ui.styled_text(
            &format!("Session {duration}"),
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
        if let Some(request) = activity.as_ref() {
            ui.styled_text(
                &request.model,
                TextStyle::new(11.0).mono().wrap(ui.available_width()),
                TEXT_PRIMARY,
            );
            ui.styled_text(
                &request.label(now),
                TextStyle::new(11.0).wrap(ui.available_width()),
                if request.phase == SwarmPhase::Error {
                    DOT_BAD
                } else {
                    SEMANTIC_TEAL
                },
            );
            ui.styled_text(
                "Prompt and reply hidden in Swarm",
                TextStyle::new(10.0).wrap(ui.available_width()),
                TEXT_MUTED,
            );
        } else {
            ui.styled_text("No recent requests", TextStyle::new(11.0), TEXT_SECONDARY);
        }
        if !peer.borrowed.is_empty() {
            ui.space(8.0);
            ui.styled_text(
                "SHARED WITH YOU",
                TextStyle::new(9.5).weight(Weight::Semibold).mono(),
                TEXT_MUTED,
            );
            let mut previous = "";
            for offer in &peer.borrowed {
                if previous != offer.machine {
                    ui.space(6.0);
                    ui.styled_text(
                        &offer.machine,
                        TextStyle::new(11.0).weight(Weight::Semibold).wrap(ui.available_width()),
                        TEXT_PRIMARY,
                    );
                    previous = &offer.machine;
                }
                let (label, color) = if presence.interrupted {
                    ("Last known", TEXT_MUTED)
                } else if offer.available {
                    ("Ready", SEMANTIC_TEAL)
                } else {
                    ("Unavailable", TEXT_MUTED)
                };
                ui.styled_text(
                    &format!("{} · {} · {label}", offer.model, offer.project),
                    TextStyle::new(10.5).wrap(ui.available_width()),
                    color,
                );
            }
        }
        ui.space(8.0);
        ui.styled_text(
            "YOU SHARE",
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
                    borrowed: Vec::new(),
                }],
                ..Default::default()
            })),
            ..Default::default()
        }
    }

    fn status(graph: &SwarmGraph) -> &'static str {
        graph
            .core_status(KEY, "active", 0, SwarmMode::Live, false)
            .0
    }

    fn summary(id: &str, start: i64, end: Option<i64>) -> SwarmRunSummary {
        serde_json::from_value(serde_json::json!({
            "request_id": id, "orchestrator": "Thisbe · Alex", "node": "local",
            "model": "a", "asked_model": "a", "backend": "unsloth", "task_type": "peer",
            "phase": if end.is_some() { "done" } else { "prompting" },
            "started_at_ms": start, "ended_at_ms": end,
        }))
        .unwrap()
    }

    fn activity(graph: &SwarmGraph) -> Option<PeerRequest<'_>> {
        let runs = graph.runs.values().collect::<Vec<_>>();
        graph.presence.activity(graph.presence.peer(KEY)?, &runs)
    }

    #[test]
    fn hydrated_peer_history_is_metadata_only_and_session_scoped() {
        let mut canvas = SwarmCanvasState::default();
        let graph = &mut canvas.live_graph;
        let mut data = live(LendingState::Ready);
        let mut failure = summary("private-1", 900_000, Some(900_300));
        failure.phase = SwarmPhase::Error;
        failure.model = "b".into();
        let mut borrower = summary("private-2", 950_000, Some(960_000));
        borrower.node = "Thisbe".into();
        let mut unrelated = summary("private-3", 950_000, Some(960_000));
        unrelated.task_type = None;
        let mut other = summary("private-4", 950_000, Some(960_000));
        other.orchestrator = "Thisbe · Jordan".into();
        graph.hydrate_from_summaries(&[
            failure, borrower, unrelated, other,
            summary("peer:private-5", 950_000, Some(960_000)),
            summary("private-old", 799_999, Some(970_000)),
            summary("private-future", 950_000, Some(1_001_000)),
            summary("private-reversed", 970_000, Some(960_000)),
        ], None);
        graph.sync_lending(&data, 1000);
        let request = activity(graph).unwrap();
        assert_eq!(request.model, "b");
        assert_eq!(request.label(1000), "Failed 1m ago · 300 ms");
        assert!(graph.pods.is_empty() && graph.petals.is_empty() && graph.runs.is_empty());
        assert!(graph.wire_anims.is_empty() && graph.core_pulses.is_empty());
        Arc::make_mut(data.lending.as_mut().unwrap()).peers[0].connected_at = 990;
        graph.sync_lending(&data, 1000);
        assert!(activity(graph).is_none());
    }

    fn completed_worker() -> SwarmCanvasState {
        let mut canvas = SwarmCanvasState::default();
        let graph = &mut canvas.live_graph;
        graph.sync_lending(&live(LendingState::Ready), 1000);
        let active = summary("private-live", 993_000, None);
        let mut latest = summary("private-latest", 994_000, Some(995_000));
        latest.model = "b".into();
        graph.hydrate_from_summaries(&[active.clone(), latest], None);
        let request = activity(graph).unwrap();
        assert_eq!(request.model, "a");
        assert_eq!(request.label(1000), "Running for 7s");
        let complete: SwarmEvent = serde_json::from_value(serde_json::json!({
            "kind": "complete", "request_id": "private-live", "ts_ms": 996_000,
            "node": "local", "model": "a", "ok": true,
        }))
        .unwrap();
        graph.ingest_event(&complete, None);
        graph.hydrate_from_summaries(&[active], None);
        assert_eq!(activity(graph).unwrap().label(1000), "Completed 4s ago · 3s");
        assert_eq!(graph.runs["private-live"].phase, SwarmPhase::Done);
        canvas
    }

    #[test]
    fn completed_worker_lingers_without_reactivating_and_then_expires() {
        let mut canvas = completed_worker();
        for _ in 0..60 {
            canvas.tick(0.1, None);
        }
        assert_eq!(canvas.live_graph.pods.len(), 1);
        assert_eq!(status(&canvas.live_graph), "CONNECTED");
        for _ in 0..22 {
            canvas.tick(0.1, None);
        }
        assert!(canvas.live_graph.pods.is_empty());
        assert_eq!(activity(&canvas.live_graph).unwrap().model, "a");
    }

    #[test]
    fn withdrawal_clears_a_lingering_worker_even_if_selected() {
        let mut canvas = completed_worker();
        let pod = canvas.live_graph.pods.keys().next().unwrap().clone();
        canvas.selection = Some(SwarmSelection::Pod(pod));
        let mut data = live(LendingState::Ready);
        data.lending = Some(Arc::new(LendingSnapshot::default()));
        canvas.live_graph.sync_lending(&data, 1001);
        canvas.tick(0.05, None);
        assert!(canvas.live_graph.pods.is_empty() && canvas.selection.is_none());
        assert!(activity(&canvas.live_graph).is_none());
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
        let mut canvas = SwarmCanvasState {
            selection: Some(SwarmSelection::Core(KEY.into())),
            focused_core_key: Some(KEY.into()),
            ..Default::default()
        };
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
    fn two_way_counts_keep_machine_and_project_boundaries() {
        let mut data = live(LendingState::Ready);
        let peer = &mut Arc::make_mut(data.lending.as_mut().unwrap()).peers[0];
        for (machine, model, project, available) in [
            ("laptop", "a", "work", true), ("laptop", "b", "work", true),
            ("laptop", "c", "work", true), ("laptop", "d", "work", true),
            ("desktop", "a", "work", true), ("desktop", "a", "other", true),
            ("offline", "e", "work", false),
        ] {
            peer.borrowed.push(murmur_core::swarm::BorrowedModel {
                machine: machine.into(), model: model.into(), project: project.into(), available,
            });
        }
        let mut canvas = SwarmCanvasState::default();
        let graph = &mut canvas.live_graph;
        graph.sync_lending(&data, 1000);
        assert_eq!(graph.presence.incoming(KEY), Some(PeerAccess { nodes: 2, models: 5 }));
        assert_eq!(graph.presence.capacity(KEY), Some(PeerAccess { nodes: 1, models: 2 }));
        data.lending_interrupted = true;
        graph.sync_lending(&data, 1001);
        assert_eq!(graph.presence.incoming(KEY), None);
        graph.sync_lending(&live(LendingState::Ready), 1002);
        assert_eq!(graph.presence.incoming(KEY), None);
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
