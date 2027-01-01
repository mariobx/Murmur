#![forbid(unsafe_code)]

use super::*;

impl SparkKind {
    pub(super) fn ink(self, brand: EndpointBrand, seed: u64, amount: f32) -> Color {
        // Verification and approval signals keep their semantic hue even at the hottest point.
        let limit = match self {
            Self::VerifyPass | Self::VerifyFail => 0.18,
            Self::Permission => 0.28,
            _ => 1.0,
        };
        if amount >= 1.0 && limit == 1.0 && let Some(primary) = brand.vendor_color() {
            return match brand {
                EndpointBrand::Antigravity | EndpointBrand::Gemini | EndpointBrand::Model(BrandIconKey::Gemma) => {
                    GOOGLE_WAVE_COLORS[(seed % 4) as usize]
                }
                EndpointBrand::OpenAi if seed % 2 == 1 => Color::hex(0xA1A1A1),
                _ if seed % 2 == 1 => brand.highlight_color(primary),
                _ => primary,
            };
        }
        brand.action_ink(self.accent_color(), seed, amount.min(limit))
    }

    pub(super) fn label_ink(self, brand: EndpointBrand) -> Color {
        self.ink(brand, self as u64, 0.32)
    }

    fn fan_size(self) -> u64 {
        if self == Self::Tool { 22 } else { 7 }
    }

    pub(super) fn particle_ink(self, brand: EndpointBrand, seed: u64, index: u64) -> Color {
        // Rotate the fan and pick one streak from each sector. Random sampling alone
        // can miss an entire vendor color on the smaller seven-ember strikes.
        let count = self.fan_size();
        let highlights = (count * 3 + 2) / 5;
        let mixed = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let slot = (index % count + (mixed >> 32) % count) % count;
        let sector = slot * highlights / count;
        let first = (sector * count).div_ceil(highlights);
        let last = ((sector + 1) * count).div_ceil(highlights) - 1;
        let chosen = if (mixed >> sector) & 1 == 0 { first } else { last };
        if slot == chosen {
            // Consecutive palette indices guarantee one full Google cycle. The
            // approval and verification caps in ink() still take precedence.
            self.ink(brand, seed.wrapping_add(sector), 1.0)
        } else {
            self.ink(brand, seed.wrapping_add(index), 0.17)
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct SwarmGraph {
    pub(super) presence: presence::Presence,
    pub(super) orchestrator: SwarmOrchestratorState,
    /// Distinct active/recent orchestrators for Elastic Multi-Core rendering.
    pub(super) orchestrators: BTreeMap<String, SwarmOrchestratorState>,
    /// User drag offsets per Orchestrator Core key (`Auto-Arrange` resets to empty).
    pub(super) core_user_offsets: HashMap<String, Vec2>,
    /// Per-Core idle retraction timers (for secondary project Cores).
    pub(super) core_cooldowns: HashMap<String, f32>,
    /// Per-Core smooth fade alpha (`1.0` solid -> `0.0` exited) for true-to-life Core lifecycle.
    pub(super) core_fade: HashMap<String, f32>,
    /// Per-Core quiet seconds with 0 active runs/pods (for honest stale-to-idle decay).
    pub(super) core_quiet_secs: HashMap<String, f32>,
    pub(super) runs: HashMap<String, SwarmRun>,
    pub(super) corr_to_req: HashMap<String, String>,
    pub(super) req_alias: HashMap<String, String>,
    pub(super) pods: BTreeMap<String, EndpointPod>,
    pub(super) petals: BTreeMap<String, SubagentPetal>,
    pub(super) sparks: BTreeMap<String, ToolSpark>,
    pub(super) task_orbs: BTreeMap<String, TaskOrbNode>,
    pub(super) flint_particles: Vec<FlintParticle>,
    pub(super) flint_flashes: Vec<FlintStrikeFlash>,
    // Use the same solved position as the tether, including any overlap displacement.
    pending_strikes: Vec<(String, SparkKind, u64)>,
    pub(super) wire_anims: HashMap<String, WireAnimState>,
    pub(super) node_color_map: HashMap<String, Color>,
    pub(super) fleet_tps_history: VecDeque<f32>,
    pub(super) tps_sample_accum: f32,
    /// Real-event-driven Core dispatch/heartbeat shockwave `(progress 0..1, color)`.
    pub(super) core_pulses: HashMap<String, (f32, Color)>,
    /// Seconds elapsed since last orchestrator pulse or active route (for honest idle decay).
    pub(super) orch_quiet_secs: f32,
    pub(super) next_order_idx: u64,
}

impl Default for SwarmGraph {
    fn default() -> Self {
        Self {
            orchestrator: SwarmOrchestratorState::default(),
            orchestrators: BTreeMap::new(),
            presence: presence::Presence::default(),
            core_user_offsets: HashMap::new(),
            core_cooldowns: HashMap::new(),
            core_fade: HashMap::new(),
            core_quiet_secs: HashMap::new(),
            runs: HashMap::new(),
            corr_to_req: HashMap::new(),
            req_alias: HashMap::new(),
            pods: BTreeMap::new(),
            petals: BTreeMap::new(),
            sparks: BTreeMap::new(),
            task_orbs: BTreeMap::new(),
            flint_particles: Vec::new(),
            flint_flashes: Vec::new(),
            pending_strikes: Vec::new(),
            wire_anims: HashMap::new(),
            node_color_map: HashMap::new(),
            fleet_tps_history: VecDeque::with_capacity(TPS_SPARKLINE_CAP),
            tps_sample_accum: 0.0,
            core_pulses: HashMap::new(),
            orch_quiet_secs: 0.0,
            next_order_idx: 1,
        }
    }
}

impl SwarmGraph {
    pub(super) fn clear(&mut self) {
        self.orchestrators.clear();
        self.presence = presence::Presence::default();
        self.core_user_offsets.clear();
        self.core_cooldowns.clear();
        self.core_fade.clear();
        self.core_quiet_secs.clear();
        self.runs.clear();
        self.corr_to_req.clear();
        self.req_alias.clear();
        self.pods.clear();
        self.petals.clear();
        self.sparks.clear();
        self.task_orbs.clear();
        self.flint_particles.clear();
        self.flint_flashes.clear();
        self.pending_strikes.clear();
        self.wire_anims.clear();
        self.node_color_map.clear();
        self.fleet_tps_history.clear();
        self.tps_sample_accum = 0.0;
        self.core_pulses.clear();
        self.orch_quiet_secs = 0.0;
    }

    pub(super) fn normalize_orch_key(name: &str) -> String {
        let trimmed = name.trim();
        if murmur_core::swarm::is_thisbe_peer(trimmed) {
            return trimmed.to_ascii_lowercase();
        }
        if trimmed.is_empty() {
            "orchestrator".to_string()
        } else {
            let (h, ws) = split_orchestrator_id(trimmed);
            if let Some(w) = ws {
                format!("{} · {}", h.to_ascii_lowercase(), w.to_ascii_lowercase())
            } else {
                h.to_ascii_lowercase()
            }
        }
    }

    /// Resolves a bare harness label (`"Antigravity"`) into an already-tracked workspace Core
    /// (`"Antigravity · FuzzerLLM"` / `"Antigravity · Local-AI-Dash"`) so a 3rd bare harness Core
    /// can NEVER appear alongside workspace-qualified project Cores.
    pub(super) fn resolve_live_orch_name(&self, raw: &str, node: &str, model: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return self.orchestrator.name.clone();
        }
        let (harness, ws) = split_orchestrator_id(trimmed);
        if ws.is_some() {
            return trimmed.to_string();
        }
        let best_ws = self
            .orchestrators
            .values()
            .filter(|o| {
                o.workspace.is_some()
                    && split_orchestrator_id(&o.name)
                        .0
                        .eq_ignore_ascii_case(&harness)
            })
            .max_by_key(|o| {
                let mut active_nm = false;
                let mut active_node = false;
                let mut active_any = false;
                for r in self.runs.values() {
                    if !r.phase.is_terminal() && r.orchestrator.eq_ignore_ascii_case(&o.name) {
                        active_any = true;
                        if !node.is_empty() && r.node.eq_ignore_ascii_case(node) {
                            active_node = true;
                            if !model.is_empty() && r.model.eq_ignore_ascii_case(model) {
                                active_nm = true;
                            }
                        }
                    }
                }
                (
                    active_nm,
                    active_node,
                    active_any,
                    !o.status.eq_ignore_ascii_case("idle"),
                    o.updated_at_ms,
                )
            })
            .map(|o| o.name.clone());
        best_ws.unwrap_or_else(|| trimmed.to_string())
    }

    pub(super) fn upsert_orchestrator(&mut self, incoming: &SwarmOrchestratorState) {
        let raw_clean = incoming.name.trim();
        if raw_clean.is_empty() {
            return;
        }
        let resolved = self.resolve_live_orch_name(raw_clean, "", "");
        let clean = resolved.as_str();
        let key = Self::normalize_orch_key(clean);
        let (_, inferred_ws) = split_orchestrator_id(clean);
        let entry = self
            .orchestrators
            .entry(key.clone())
            .or_insert_with(|| SwarmOrchestratorState {
                name: clean.to_string(),
                workspace: incoming.workspace.clone().or(inferred_ws.clone()),
                ..Default::default()
            });
        entry.name = clean.to_string();
        if incoming.workspace.is_some() {
            entry.workspace = incoming.workspace.clone();
        } else if entry.workspace.is_none() {
            entry.workspace = inferred_ws;
        }
        if incoming.goal.is_some() {
            entry.goal = incoming.goal.clone();
        }
        if !incoming.status.trim().is_empty() {
            entry.status = incoming.status.clone();
        }
        if incoming.active_task.is_some() {
            entry.active_task = incoming.active_task.clone();
        }
        if incoming.detail.is_some() {
            entry.detail = incoming.detail.clone();
        }
        if incoming.status_report.is_some()
            && incoming.status_report_ts_ms >= entry.status_report_ts_ms
        {
            entry.status_report = incoming.status_report.clone();
            entry.status_report_ts_ms = incoming.status_report_ts_ms;
        }
        if incoming.last_prompt.is_some() && incoming.last_prompt_ts_ms >= entry.last_prompt_ts_ms {
            entry.last_prompt = incoming.last_prompt.clone();
            entry.last_prompt_ts_ms = incoming.last_prompt_ts_ms;
        }
        entry.record_pulse_subtitle(
            incoming.updated_at_ms,
            incoming.goal.as_deref(),
            incoming.active_task.as_deref(),
            incoming.detail.as_deref(),
        );
        if let Some(ref sid) = incoming.session_id
            && !sid.trim().is_empty()
        {
            entry.session_id = Some(sid.clone());
            if !entry.active_sessions.iter().any(|s| s == sid) {
                entry.active_sessions.push(sid.clone());
                if entry.active_sessions.len() > 16 {
                    let excess = entry.active_sessions.len() - 16;
                    entry.active_sessions.drain(..excess);
                }
            }
        }
        for sid in &incoming.active_sessions {
            if !sid.trim().is_empty() && !entry.active_sessions.iter().any(|s| s == sid) {
                entry.active_sessions.push(sid.clone());
            }
        }
        if entry.active_sessions.len() > 16 {
            let excess = entry.active_sessions.len() - 16;
            entry.active_sessions.drain(..excess);
        }
        entry.updated_at_ms = entry.updated_at_ms.max(incoming.updated_at_ms);
        let has_ws = entry.workspace.is_some();
        self.core_cooldowns.insert(key.clone(), 0.0);
        self.core_fade.insert(key.clone(), 1.0);
        self.core_quiet_secs.insert(key.clone(), 0.0);

        // When a workspace-qualified Core arrives (e.g. `Antigravity · FuzzerLLM`), ALWAYS
        // dissolve any bare harness Core (`antigravity`) and migrate its runs & sparks cleanly so
        // a 3rd bare `Antigravity` Core can NEVER coexist alongside workspace Cores!
        if has_ws {
            let (harness, _) = split_orchestrator_id(clean);
            let bare_key = harness.to_ascii_lowercase();
            if bare_key != key {
                self.orchestrators.remove(&bare_key);
                self.core_cooldowns.remove(&bare_key);
                self.core_fade.remove(&bare_key);
                self.core_quiet_secs.remove(&bare_key);
                for run in self.runs.values_mut() {
                    if Self::normalize_orch_key(&run.orchestrator) == bare_key {
                        run.orchestrator = clean.to_string();
                    }
                }
                for sp in self.sparks.values_mut() {
                    if matches!(&sp.anchor, SparkAnchor::Core(ck) if ck == &bare_key) {
                        sp.anchor = SparkAnchor::Core(key.clone());
                    }
                }
            }
        }
    }

    /// Computes Elastic Multi-Core positions (including per-Core user drag offsets):
    /// - 0 or 1 active orchestrators -> single centered Core at `(0, 0) + offset`.
    /// - 2 distinct orchestrators -> clean dual horizontal Cores at `(-330, 0)` and `(+330, 0)`.
    /// - 3+ distinct orchestrators -> balanced radial ring of branded Cores.
    pub(super) fn active_cores(&self) -> Vec<(String, Vec2, SwarmOrchestratorState)> {
        let mut by_key: BTreeMap<String, SwarmOrchestratorState> = BTreeMap::new();
        for (k, st) in &self.orchestrators {
            if st.updated_at_ms > 0 {
                by_key.insert(k.clone(), st.clone());
            }
        }
        // Only synthesize fallback Cores for actively in-flight runs (or when no Core exists yet)
        // so terminal completed runs never resurrect a secondary Core that already faded out!
        for run in self.runs.values() {
            if run.phase.is_terminal() && (!by_key.is_empty() || murmur_core::swarm::is_thisbe_peer(&run.orchestrator)) {
                continue;
            }
            let clean = run.orchestrator.trim();
            if !clean.is_empty() {
                let k = Self::normalize_orch_key(clean);
                let (_, ws) = split_orchestrator_id(clean);
                by_key.entry(k).or_insert_with(|| SwarmOrchestratorState {
                    name: clean.to_string(),
                    workspace: ws,
                    status: if run.phase.is_terminal() {
                        "idle".to_string()
                    } else {
                        "active".to_string()
                    },
                    updated_at_ms: run.started_at_ms,
                    ..Default::default()
                });
            }
        }
        if by_key.len() > 1 {
            let has_real_core = by_key.keys().any(|k| {
                !matches!(
                    k.as_str(),
                    "orchestrator" | "local client" | "curl" | "mcp client"
                )
            });
            if has_real_core {
                by_key.retain(|k, _| {
                    !matches!(
                        k.as_str(),
                        "orchestrator" | "local client" | "curl" | "mcp client"
                    )
                });
            }
        }
        let apply_offset = |key: &str, base: Vec2| -> Vec2 {
            base + self
                .core_user_offsets
                .get(key)
                .copied()
                .unwrap_or(Vec2::ZERO)
        };
        if by_key.len() <= 1 {
            let st = by_key
                .into_values()
                .next()
                .unwrap_or_else(|| {
                    if self.presence.ended(&Self::normalize_orch_key(&self.orchestrator.name)) {
                        SwarmOrchestratorState::default()
                    } else {
                        self.orchestrator.clone()
                    }
                });
            let k = Self::normalize_orch_key(&st.name);
            let pos = apply_offset(&k, Vec2::ZERO);
            return vec![(k, pos, st)];
        }
        let items: Vec<(String, SwarmOrchestratorState)> = by_key.into_iter().collect();
        let n = items.len();
        if n == 2 {
            let p0 = apply_offset(&items[0].0, vec2(-330.0, 0.0));
            let p1 = apply_offset(&items[1].0, vec2(330.0, 0.0));
            return vec![
                (items[0].0.clone(), p0, items[0].1.clone()),
                (items[1].0.clone(), p1, items[1].1.clone()),
            ];
        }
        let ring_r = 290.0 + ((n.saturating_sub(3)) as f32 * 56.0).min(180.0);
        items
            .into_iter()
            .enumerate()
            .map(|(i, (k, st))| {
                let ang = -FRAC_PI_2 + i as f32 * (TAU / n as f32);
                let pos = apply_offset(&k, vec2(ang.cos() * ring_r, ang.sin() * ring_r));
                (k, pos, st)
            })
            .collect()
    }

    pub(super) fn core_pos_for_key(&self, target_key: &str) -> Vec2 {
        let cores = self.active_cores();
        cores
            .iter()
            .find(|(k, _, _)| k == target_key)
            .map(|(_, pos, _)| *pos)
            .or_else(|| cores.first().map(|(_, pos, _)| *pos))
            .unwrap_or(Vec2::ZERO)
    }

    pub(super) fn core_pos_for_orchestrator(&self, orch_name: &str) -> Vec2 {
        let target = Self::normalize_orch_key(orch_name);
        self.core_pos_for_key(&target)
    }

    /// Computes a crisp, distinct rim hue for each Core. When 2+ Cores share the same harness
    /// (e.g. `Antigravity · Local-AI-Dash` and `Antigravity · FuzzerLLM`), each project folder
    /// gets its own guaranteed collision-free hue from `DISTINCT_NODE_PALETTE`.
    pub(super) fn core_rim_color(
        &self,
        core_key: &str,
        cores: &[(String, Vec2, SwarmOrchestratorState)],
    ) -> Color {
        let Some((_, _, st)) = cores.iter().find(|(k, _, _)| k == core_key) else {
            return SEMANTIC_TEAL;
        };
        let (harness, _) = split_orchestrator_id(&st.name);
        let h_lower = harness.to_ascii_lowercase();
        let same_harness_keys: Vec<&str> = cores
            .iter()
            .filter(|(_, _, s)| split_orchestrator_id(&s.name).0.eq_ignore_ascii_case(&h_lower))
            .map(|(k, _, _)| k.as_str())
            .collect();
        if same_harness_keys.len() >= 2 {
            let mut used: HashSet<u32> = HashSet::new();
            for sk in same_harness_keys {
                let ws_seed = cores
                    .iter()
                    .find(|(k, _, _)| k == sk)
                    .and_then(|(_, _, s)| {
                        s.workspace
                            .clone()
                            .or_else(|| split_orchestrator_id(&s.name).1)
                    })
                    .unwrap_or_else(|| sk.to_string());
                let start = fnv1a_index(&ws_seed.to_ascii_lowercase(), DISTINCT_NODE_PALETTE.len());
                let chosen = (0..DISTINCT_NODE_PALETTE.len())
                    .map(|off| DISTINCT_NODE_PALETTE[(start + off) % DISTINCT_NODE_PALETTE.len()])
                    .find(|c| !used.contains(&c.to_hex()))
                    .unwrap_or(DISTINCT_NODE_PALETTE[start]);
                used.insert(chosen.to_hex());
                if sk == core_key {
                    return chosen;
                }
            }
        }
        infer_orchestrator_brand(&st.name).1
    }

    /// Returns the distinct owning `(core_key, representative_run_id)` list for an EndpointPod.
    /// When 2+ Project Cores hit the same GPU/model simultaneously, this returns all of them
    /// so Murmur renders ONE shared Endpoint Pod with dual color-coded wires!
    pub(super) fn pod_owning_cores(
        &self,
        pod: &EndpointPod,
        cores: &[(String, Vec2, SwarmOrchestratorState)],
    ) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        let mut seen_cores: HashSet<String> = HashSet::new();
        let resolve_core = |orch: &str| -> Option<String> {
            let k = Self::normalize_orch_key(orch);
            if cores.iter().any(|(ck, _, _)| *ck == k) {
                Some(k)
            } else {
                None
            }
        };

        // Check active runs first so live contention always wins; fall back to primary + recent.
        let mut candidate_rids: Vec<String> = Vec::with_capacity(pod.run_ids.len() + 2);
        candidate_rids.push(pod.primary_run_id.clone());
        for rid in &pod.run_ids {
            if !candidate_rids.contains(rid) {
                candidate_rids.push(rid.clone());
            }
        }
        for pt in self.petals.values() {
            if pt.endpoint_id == pod.id && !candidate_rids.contains(&pt.request_id) {
                candidate_rids.push(pt.request_id.clone());
            }
        }

        let any_active = candidate_rids
            .iter()
            .any(|rid| self.runs.get(rid).is_some_and(|r| !r.phase.is_terminal()));

        for rid in &candidate_rids {
            let Some(run) = self.runs.get(rid) else {
                continue;
            };
            if any_active && run.phase.is_terminal() && rid != &pod.primary_run_id {
                continue;
            }
            let Some(ck) = resolve_core(&run.orchestrator) else {
                continue;
            };
            if seen_cores.insert(ck.clone()) {
                out.push((ck, rid.clone()));
            }
        }
        out
    }

    pub(super) fn alloc_order(&mut self) -> u64 {
        let id = self.next_order_idx;
        self.next_order_idx += 1;
        id
    }

    pub(super) fn ordered_pods(&self) -> Vec<&EndpointPod> {
        let mut list: Vec<&EndpointPod> = self.pods.values().collect();
        list.sort_by_key(|p| p.order_idx);
        list
    }

    pub(super) fn ordered_petals(&self) -> Vec<&SubagentPetal> {
        let mut list: Vec<&SubagentPetal> = self.petals.values().collect();
        list.sort_by_key(|p| p.order_idx);
        list
    }

    pub(super) fn ordered_sparks(&self) -> Vec<&ToolSpark> {
        let mut list: Vec<&ToolSpark> = self.sparks.values().collect();
        list.sort_by_key(|s| s.order_idx);
        list
    }

    pub(super) fn ordered_task_orbs(&self) -> Vec<&TaskOrbNode> {
        let mut list: Vec<&TaskOrbNode> = self.task_orbs.values().collect();
        list.sort_by_key(|t| t.order_idx);
        list
    }

    pub(super) fn resolve_task_orb_anchor(&self, task: &ScheduledTaskRecord) -> TaskOrbAnchor {
        if let Some(parent_id) = task
            .parent_request_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let parent_id = self.req_alias.get(parent_id).map_or(parent_id, String::as_str);
            if self.petals.contains_key(parent_id) {
                return TaskOrbAnchor::Petal(parent_id.to_string());
            }
            if let Some(run) = self.runs.get(parent_id)
                && !run.is_petal
                && self.pods.get(&run.endpoint_id).is_some_and(|p| p.run_ids.contains(&run.request_id))
            {
                return TaskOrbAnchor::Pod(run.endpoint_id.clone());
            }
            if self.pods.contains_key(parent_id) {
                return TaskOrbAnchor::Pod(parent_id.to_string());
            }
            // The worker may have acquired a qualified project name since dispatch.
            if let Some(run) = self.runs.get(parent_id) {
                let owner = Self::normalize_orch_key(&run.orchestrator);
                if self.orchestrators.contains_key(&owner) {
                    return TaskOrbAnchor::Core(owner);
                }
            }
        }
        let core_key = Self::normalize_orch_key(&task.orchestrator);
        if task.parent_request_id.is_some() || self.orchestrators.contains_key(&core_key) {
            return TaskOrbAnchor::Core(core_key);
        }
        // Match by workspace folder basename only (never steal an unrelated project's Core!)
        if let Some(ws_base) = task
            .workspace
            .as_deref()
            .and_then(|w| std::path::Path::new(w).file_name().and_then(|s| s.to_str()))
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            && let Some(matched_key) = self.orchestrators.iter().find_map(|(k, st)| {
                let st_ws = st
                    .workspace
                    .as_deref()
                    .or_else(|| split_orchestrator_id(&st.name).1.as_deref().map(|_| ""))
                    .map(str::to_ascii_lowercase);
                let parsed_ws = split_orchestrator_id(&st.name)
                    .1
                    .map(|w| w.to_ascii_lowercase());
                if st_ws.as_deref() == Some(ws_base.as_str())
                    || parsed_ws.as_deref() == Some(ws_base.as_str())
                {
                    Some(k.clone())
                } else {
                    None
                }
            })
        {
            return TaskOrbAnchor::Core(matched_key);
        }
        // Always stay anchored to this task's OWN rightful orchestrator key!
        TaskOrbAnchor::Core(core_key)
    }

    pub(super) fn task_orb_anchor_pos(&self, anchor: &TaskOrbAnchor) -> Option<Vec2> {
        match anchor {
            TaskOrbAnchor::Core(k) => Some(self.core_pos_for_key(k)),
            TaskOrbAnchor::Pod(id) => self.pods.get(id).map(|p| p.pos),
            TaskOrbAnchor::Petal(id) => self.petals.get(id).map(|p| p.pos),
        }
    }

    pub(super) fn upsert_task_orb(&mut self, task: ScheduledTaskRecord, heartbeat: bool) {
        self.update_task_orb(task, heartbeat, false);
    }

    fn update_task_orb(&mut self, task: ScheduledTaskRecord, heartbeat: bool, reanchor: bool) {
        if task.id.trim().is_empty() {
            return;
        }
        let anchor = self.resolve_task_orb_anchor(&task);
        let is_pulse = heartbeat || task.state == TaskOrbState::Running;
        let is_killed = task.state == TaskOrbState::Killed;

        // If a live Task Card belongs to a rightful Orchestrator Core not yet materialized
        // (e.g. startup hydration or after idle sleep), synthesize its standby Core so it
        // NEVER orphans onto an unrelated project Core like FuzzerLLM.
        if !is_killed
            && let TaskOrbAnchor::Core(ref ck) = anchor
            && !ck.is_empty()
            && !self.orchestrators.contains_key(ck)
        {
            let ws_name = task
                .workspace
                .as_deref()
                .and_then(|w| std::path::Path::new(w).file_name().and_then(|s| s.to_str()))
                .map(ToString::to_string)
                .or_else(|| split_orchestrator_id(&task.orchestrator).1);
            let display_name = if task.orchestrator.trim().is_empty() {
                "Orchestrator".to_string()
            } else {
                task.orchestrator.clone()
            };
            self.orchestrators.insert(
                ck.clone(),
                SwarmOrchestratorState {
                    name: display_name,
                    workspace: ws_name,
                    status: "standby".to_string(),
                    updated_at_ms: task.updated_at_ms,
                    ..Default::default()
                },
            );
            self.core_fade.insert(ck.clone(), 1.0);
        }
        if let Some(existing) = self.task_orbs.get_mut(&task.id) {
            existing.task = task;
            existing.anchor = anchor;
            if reanchor { return; }
            if is_pulse {
                existing.heartbeat_t = 1.0;
                existing.cooldown_elapsed = 0.0;
                existing.fade_t = 1.0;
            } else if !is_killed && !existing.task.state.is_terminal() {
                existing.cooldown_elapsed = 0.0;
                existing.fade_t = 1.0;
            }
            return;
        }
        if is_killed {
            return;
        }
        let order_idx = self.next_order_idx;
        self.next_order_idx += 1;
        let Some(anchor_pos) = self.task_orb_anchor_pos(&anchor) else { return };
        let initial_pos = anchor_pos + vec2(-120.0, 128.0);
        let id = task.id.clone();
        self.task_orbs.insert(
            id,
            TaskOrbNode {
                pending_strike: None,
                task,
                anchor,
                pos: initial_pos,
                target_pos: initial_pos,
                user_offset: Vec2::ZERO,
                spawn_t: 0.0,
                fade_t: 1.0,
                heartbeat_t: if is_pulse { 1.0 } else { 0.0 },
                cooldown_elapsed: 0.0,
                order_idx,
            },
        );
    }

    pub(super) fn sync_tasks(&mut self, tasks: &[ScheduledTaskRecord]) {
        let live_ids: std::collections::HashSet<&str> =
            tasks.iter().map(|t| t.id.as_str()).collect();
        for (id, orb) in &mut self.task_orbs {
            if !live_ids.contains(id.as_str()) {
                // Same short exit as an explicit deletion, even while selected.
                orb.task.state = TaskOrbState::Killed;
                orb.heartbeat_t = 0.0;
            }
        }
        for task in tasks {
            // Do not materialize already-finished ephemeral one-shot commands on GUI open;
            // only update ones already visible on the live canvas or actively running/armed.
            if task.ephemeral_oneshot
                && task.state.is_terminal()
                && !self.task_orbs.contains_key(&task.id)
            {
                continue;
            }
            if self.task_orbs.get(&task.id).is_none_or(|orb| orb.task != *task) {
                self.upsert_task_orb(task.clone(), false);
            }
        }
        self.layout_task_orbs(true);
    }

    pub(super) fn task_orb_anchor_size(&self, anchor: &TaskOrbAnchor) -> Vec2 {
        match anchor {
            TaskOrbAnchor::Core(_) => CORE_SIZE,
            TaskOrbAnchor::Pod(_) => POD_SIZE,
            TaskOrbAnchor::Petal(_) => PETAL_SIZE,
        }
    }

    pub(super) fn layout_task_orbs(&mut self, immediate: bool) {
        self.position_task_orbs(if immediate { 1.0 } else { 0.0 });
    }

    fn position_task_orbs(&mut self, alpha: f32) {
        if self.task_orbs.is_empty() { return; }

        // Hooks and snapshots can arrive in either order. Workers also fade
        // independently of their background tasks, even with no new task event.
        let changes: Vec<_> = self.task_orbs.values().filter_map(|orb| {
            orb.task.parent_request_id.as_ref()?;
            let anchor = self.resolve_task_orb_anchor(&orb.task);
            (orb.anchor != anchor).then(|| orb.task.clone())
        }).collect();
        for task in changes {
            // Reuse the same standby core creation as a fresh task, without
            // turning a layout change into a new command or heartbeat.
            self.update_task_orb(task, false, true);
        }

        // Rectangles are expanded by the task card dimensions, so a point test
        // on its center checks the entire card. Keep the current and destination
        // canvases separate: a moving parent must not change the final layout.
        fn blocked(p: Vec2, boxes: &[Rect]) -> bool {
            boxes.iter().any(|r| {
                p.x > r.min.x && p.x < r.max.x && p.y > r.min.y && p.y < r.max.y
            })
        }

        // On either axis the forbidden positions form a union of intervals.
        // Exit the whole connected interval instead of repeatedly shoving pairs
        // back into each other. Ties prefer a lower row over crossing the parent.
        fn clearance(p: Vec2, boxes: &[Rect]) -> Vec2 {
            if !blocked(p, boxes) { return p; }
            let mut spans = Vec::new();
            let mut best = p;
            let mut distance = f32::INFINITY;
            for vertical in [true, false] {
                spans.clear();
                for r in boxes {
                    if vertical && p.x > r.min.x && p.x < r.max.x {
                        spans.push((r.min.y, r.max.y));
                    } else if !vertical && p.y > r.min.y && p.y < r.max.y {
                        spans.push((r.min.x, r.max.x));
                    }
                }
                spans.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                let axis = if vertical { p.y } else { p.x };
                let (mut lo, mut hi) = spans[0];
                for &(start, end) in &spans[1..] {
                    if start > hi {
                        if hi >= axis { break; }
                        lo = start;
                    }
                    hi = hi.max(end);
                }
                for edge in [hi, lo] {
                    let gap = (edge - axis).abs();
                    if gap < distance {
                        distance = gap;
                        best = if vertical { vec2(p.x, edge) } else { vec2(edge, p.y) };
                    }
                }
            }
            best
        }

        let mut by_anchor: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for orb in self.ordered_task_orbs() {
            let key = match &orb.anchor {
                TaskOrbAnchor::Core(k) => format!("core:{k}"),
                TaskOrbAnchor::Pod(id) => format!("pod:{id}"),
                TaskOrbAnchor::Petal(id) => format!("petal:{id}"),
            };
            by_anchor.entry(key).or_default().push(orb.task.id.clone());
        }

        let mut targets = Vec::new();
        let mut visible = Vec::new();
        let mut reserve = |pos: Vec2, target: Vec2, size: Vec2| {
            targets.push(Rect::from_center_size(target, size + TASK_ORB_SIZE));
            visible.push(Rect::from_center_size(pos, size + TASK_ORB_SIZE));
        };
        for (_, pos, _) in self.active_cores() {
            reserve(pos, pos, CORE_SIZE + vec2(32.0, 32.0));
        }
        for pod in self.pods.values() {
            reserve(pod.pos, pod.target_pos, POD_SIZE + vec2(26.0, 26.0));
        }
        for petal in self.petals.values() {
            reserve(petal.pos, petal.target_pos, PETAL_SIZE + vec2(22.0, 22.0));
        }
        for spark in self.sparks.values() {
            reserve(spark.pos, spark.target_pos, SPARK_SIZE + vec2(16.0, 16.0));
        }

        // 1. Place Task Cards along a clean lower satellite arc beneath their owning Core/Pod/Petal.
        let mut placed = Vec::with_capacity(self.task_orbs.len());
        for (anchor_key, ids) in by_anchor {
            let count = ids.len();
            let (base_pos, drop_y) = if let Some(k) = anchor_key.strip_prefix("core:") {
                (self.core_pos_for_key(k), CORE_SIZE.y * 0.5 + 132.0)
            } else if let Some(id) = anchor_key.strip_prefix("pod:") {
                let Some(pod) = self.pods.get(id) else { continue };
                (pod.target_pos, POD_SIZE.y * 0.5 + 88.0)
            } else if let Some(id) = anchor_key.strip_prefix("petal:") {
                let Some(petal) = self.petals.get(id) else { continue };
                (petal.target_pos, PETAL_SIZE.y * 0.5 + 76.0)
            } else {
                continue;
            };

            let cols = count.clamp(1, 3);
            let step_x = TASK_ORB_SIZE.x + 22.0;
            let step_y = TASK_ORB_SIZE.y + 18.0;
            for (idx, tid) in ids.into_iter().enumerate() {
                let row = idx / cols;
                let col = idx % cols;
                let items_in_row = (count - row * cols).min(cols);
                let offset_i = col as f32 - (items_in_row.saturating_sub(1) as f32) * 0.5;
                let x = base_pos.x + offset_i * step_x;
                // Leave room for the lowest point of the arch on every later row.
                let arch_drop = if row == 0 { offset_i.abs() * 14.0 } else { 14.0 };
                let y = base_pos.y + drop_y + (row as f32) * step_y + arch_drop;
                let offset = self.task_orbs[&tid].user_offset;
                placed.push((tid, vec2(x, y) + offset, offset != Vec2::ZERO));
            }
        }

        // Reserve dragged positions first, followed by every free grid slot.
        // Postponing blocked cards prevents a single collision from shifting
        // the entire column beneath it.
        placed.sort_by_key(|(_, _, pinned)| !*pinned);
        let sibling = TASK_ORB_SIZE * 2.0 + vec2(36.0, 32.0);
        let mut displaced = Vec::new();
        for (index, (_, target, pinned)) in placed.iter_mut().enumerate() {
            if *pinned {
                *target = clearance(*target, &targets);
            } else if blocked(*target, &targets) {
                displaced.push(index);
                continue;
            }
            targets.push(Rect::from_center_size(*target, sibling));
        }
        for index in displaced {
            let target = &mut placed[index].1;
            *target = clearance(*target, &targets);
            targets.push(Rect::from_center_size(*target, sibling));
        }
        for (tid, target, _) in placed {
            let Some(orb) = self.task_orbs.get_mut(&tid) else { continue };
            orb.target_pos = target;
            let next = if alpha >= 1.0 || orb.spawn_t == 0.0 {
                target
            } else {
                orb.pos.lerp(target, alpha)
            };
            // Keep smooth motion whenever the interpolated card fits. If it
            // would cross another card, prefer the destination so a barrier
            // cannot trap it on the wrong side indefinitely.
            orb.pos = if blocked(next, &visible) { clearance(target, &visible) } else { next };
            visible.push(Rect::from_center_size(orb.pos, sibling));
        }
    }

    pub(super) fn resolve_canonical_req_id(&self, request_id: &str, correlation_id: Option<&str>) -> String {
        if let Some(mapped) = self.req_alias.get(request_id) {
            return mapped.clone();
        }
        if let Some(cid) = correlation_id
            && let Some(existing) = self.corr_to_req.get(cid)
        {
            return existing.clone();
        }
        request_id.to_string()
    }

    /// Assigns a guaranteed collision-free color for `(node, model)`:
    /// - Multi-model cloud aggregators (Nous, OpenRouter, Together, Fireworks, Groq, Cerebras)
    ///   and vendor endpoints inherit the **model company's** official signature color so
    ///   `nous/deepseek-r1`, `nous/claude-sonnet-4`, `nous/qwen3-coder`, `nous/llama-4`, etc.
    ///   each pop with their own company's true brand hue AND full-color logo!
    /// - Hardware / remote / custom nodes pick the first unused color from `DISTINCT_NODE_PALETTE`
    ///   so two distinct non-vendor endpoints on screen NEVER collide.
    pub(super) fn assign_endpoint_color(&mut self, node: &str, model: &str, brand: EndpointBrand) -> Color {
        let norm = node.trim().to_ascii_lowercase();
        let key = if norm.is_empty() {
            "local".to_string()
        } else {
            norm
        };
        let is_cloud_aggregator = matches!(
            key.as_str(),
            "nous" | "openrouter" | "together" | "fireworks" | "groq" | "cerebras"
        );
        if is_cloud_aggregator
            && let Some(model_col) = BrandTextureAtlas::infer_model_only(model)
                .and_then(BrandIconKey::signature_color)
        {
            return model_col;
        }
        if let Some(vc) = brand.vendor_color() {
            return vc;
        }
        if let Some(&existing) = self.node_color_map.get(&key) {
            return existing;
        }
        let mut used_hex: HashSet<u32> = self.node_color_map.values().map(|c| c.to_hex()).collect();
        for pod in self.pods.values() {
            used_hex.insert(pod.color.to_hex());
        }
        let start = fnv1a_index(&key, DISTINCT_NODE_PALETTE.len());
        let chosen = (0..DISTINCT_NODE_PALETTE.len())
            .map(|off| DISTINCT_NODE_PALETTE[(start + off) % DISTINCT_NODE_PALETTE.len()])
            .find(|c| !used_hex.contains(&c.to_hex()))
            .unwrap_or(DISTINCT_NODE_PALETTE[start]);
        self.node_color_map.insert(key, chosen);
        chosen
    }

    pub(super) fn lookup_node_color(&self, node: &str, model: &str, backend: BackendKind) -> Color {
        let key = node.trim().to_ascii_lowercase();
        let is_cloud_aggregator = matches!(
            key.as_str(),
            "nous" | "openrouter" | "together" | "fireworks" | "groq" | "cerebras"
        );
        if is_cloud_aggregator
            && let Some(model_col) = BrandTextureAtlas::infer_model_only(model)
                .and_then(BrandIconKey::signature_color)
        {
            return model_col;
        }
        if let Some(&c) = self.node_color_map.get(&key) {
            return c;
        }
        let brand = infer_endpoint_brand(node, model, backend, None, None);
        if let Some(vc) = brand.vendor_color() {
            return vc;
        }
        DISTINCT_NODE_PALETTE[fnv1a_index(&key, DISTINCT_NODE_PALETTE.len())]
    }

    pub(super) fn refresh_pod_brands_from_snapshot(&mut self, snapshot: Option<&DashboardSnapshot>) {
        let Some(snap) = snapshot else {
            return;
        };
        let local_host = snap.host.hostname.as_str();
        let updates: Vec<(String, EndpointBrand)> = self
            .pods
            .values()
            .map(|pod| {
                let remote_url = snap
                    .remote_nodes
                    .iter()
                    .find(|rn| rn.name.eq_ignore_ascii_case(&pod.node))
                    .map(|rn| rn.url.as_str());
                let brand = infer_endpoint_brand(
                    &pod.node,
                    &pod.model,
                    pod.backend,
                    remote_url,
                    Some(local_host),
                );
                (pod.id.clone(), brand)
            })
            .collect();

        for (ep_id, brand) in updates {
            let pod_meta = self
                .pods
                .get(&ep_id)
                .map(|p| (p.node.clone(), p.model.clone(), p.brand));
            if let Some((node, model, old_brand)) = pod_meta
                && old_brand != brand
            {
                let new_col = self.assign_endpoint_color(&node, &model, brand);
                if let Some(pod) = self.pods.get_mut(&ep_id) {
                    pod.brand = brand;
                    pod.color = new_col;
                }
            }
        }
    }

    pub(super) fn spark_color(&self, anchor: &SparkAnchor, kind: SparkKind) -> Color {
        kind.label_ink(self.anchor_brand(anchor))
    }

    fn strike_after_layout(&mut self, id: String, kind: SparkKind, seed: u64) {
        // Bound a single frame of rapid heartbeat updates.
        if self.pending_strikes.len() == 32 { self.pending_strikes.remove(0); }
        self.pending_strikes.push((id, kind, seed));
    }

    fn emit_pending_strikes(&mut self) {
        let mut commands = Vec::new();
        for orb in self.task_orbs.values_mut() {
            let Some(kind) = orb.pending_strike.take() else { continue };
            if orb.task.state == TaskOrbState::Killed { continue; }
            let anchor = match &orb.anchor {
                TaskOrbAnchor::Core(id) => SparkAnchor::Core(id.clone()),
                TaskOrbAnchor::Pod(id) => SparkAnchor::Pod(id.clone()),
                TaskOrbAnchor::Petal(id) => SparkAnchor::Petal(id.clone()),
            };
            commands.push((anchor, orb.pos, kind, orb.order_idx ^ orb.task.updated_at_ms as u64));
        }
        for (anchor, pos, kind, seed) in commands {
            if self.spark_anchor_alive(&anchor) { self.emit_flint_burst(&anchor, pos, kind, seed); }
        }
        if self.pending_strikes.is_empty() { return; }
        let mut pending = std::mem::take(&mut self.pending_strikes);
        for (id, kind, seed) in pending.drain(..) {
            if let Some(sp) = self.sparks.get(&id)
                && self.spark_anchor_alive(&sp.anchor)
            {
                self.emit_flint_burst(&sp.anchor.clone(), sp.pos, kind, seed);
            }
        }
        self.pending_strikes = pending;
    }

    pub(super) fn emit_flint_burst(
        &mut self,
        anchor: &SparkAnchor,
        spark_target: Vec2,
        kind: SparkKind,
        seed: u64,
    ) {
        let anchor_pos = self.spark_anchor_pos(anchor);
        let anchor_size = self.spark_anchor_size(anchor);
        let anchor_radius = match anchor {
            SparkAnchor::Core(_) => CORE_SIZE.x * 0.5,
            SparkAnchor::Pod(_) => 14.0,
            SparkAnchor::Petal(_) => 11.0,
        };
        let (strike_pos, normal) =
            rounded_rect_rim_port(anchor_pos, anchor_size, anchor_radius, spark_target);
        let direction = spark_target - strike_pos;
        let base_ang = direction.y.atan2(direction.x);

        let brand = self.anchor_brand(anchor);

        self.flint_flashes.push(FlintStrikeFlash {
            pos: strike_pos,
            age: 0.0,
            duration: 0.24,
            color: kind.ink(brand, seed, 1.0),
        });
        if self.flint_flashes.len() > 16 {
            let excess = self.flint_flashes.len() - 16;
            self.flint_flashes.drain(..excess);
        }

        // Fan the streaks along the strike normal.
        let count = kind.fan_size();
        let mut h = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xA5A5_5A5A_1234_5678;
        let mut next_unit = || -> f32 {
            h ^= h >> 12;
            h ^= h << 25;
            h ^= h >> 27;
            let v = h.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40;
            (v as f32) / 16_777_216.0
        };

        for i in 0..count {
            let fan_frac = (i as f32 / (count - 1) as f32) - 0.5;
            let jitter = (next_unit() - 0.5) * 0.28;
            let ang = base_ang + fan_frac * 1.95 + jitter;
            let speed = 155.0 + next_unit() * 245.0;
            let vel = vec2(ang.cos(), ang.sin()) * speed;
            let lifetime = 0.50 + next_unit() * 0.55;
            let size = 1.7 + next_unit() * 1.7;
            let start = strike_pos + normal * (1.5 + next_unit() * 4.0);
            self.flint_particles.push(FlintParticle {
                pos: start,
                prev_pos: start - vel * 0.016,
                vel,
                age: 0.0,
                lifetime,
                size,
                accent: kind.particle_ink(brand, seed, i),
                split_done: false,
            });
        }
        if self.flint_particles.len() > 220 {
            let excess = self.flint_particles.len() - 220;
            self.flint_particles.drain(..excess);
        }
    }

    pub(super) fn spawn_or_refresh_spark(
        &mut self,
        anchor: SparkAnchor,
        kind: SparkKind,
        label: String,
        detail: String,
        ts_ms: i64,
    ) {
        let clean_label = truncate_chars(label.trim(), 15);
        if clean_label.is_empty() {
            return;
        }
        // Deduplicate by (anchor, label, kind) so repeated heartbeats refresh cleanly AND re-strike flint!
        let existing_id = self
            .sparks
            .values()
            .find(|s| s.anchor == anchor && s.label == clean_label && s.kind == kind)
            .map(|s| s.id.clone());
        if let Some(eid) = existing_id
            && let Some(sp) = self.sparks.get_mut(&eid)
        {
            sp.detail = detail;
            sp.ts_ms = ts_ms;
            sp.cooldown_elapsed = 0.0;
            sp.fade_t = 1.0;
            let ord = sp.order_idx ^ (ts_ms as u64);
            self.strike_after_layout(eid, kind, ord);
            return;
        }

        let order = self.alloc_order();
        let id = format!("spark-{order}");
        let anchor_pos = self.spark_anchor_pos(&anchor);
        self.strike_after_layout(id.clone(), kind, order ^ (ts_ms as u64));
        self.sparks.insert(
            id.clone(),
            ToolSpark {
                id,
                anchor,
                label: clean_label,
                detail,
                kind,
                ts_ms,
                pos: anchor_pos,
                target_pos: anchor_pos,
                spawn_t: 0.0,
                fade_t: 1.0,
                cooldown_elapsed: 0.0,
                order_idx: order,
            },
        );

        // Keep at most 10 visible sparks at once so the canvas stays razor-clean.
        while self.sparks.len() > 10 {
            if let Some(oldest) = self
                .sparks
                .values()
                .min_by_key(|s| s.order_idx)
                .map(|s| s.id.clone())
            {
                self.sparks.remove(&oldest);
            } else {
                break;
            }
        }
    }

    pub(super) fn spark_anchor_alive(&self, anchor: &SparkAnchor) -> bool {
        match anchor {
            SparkAnchor::Core(core_key) => self.orchestrators.contains_key(core_key),
            SparkAnchor::Pod(ep_id) => self.pods.get(ep_id).is_some_and(|p| p.fade_t > 0.05),
            SparkAnchor::Petal(req_id) => self.petals.get(req_id).is_some_and(|p| p.fade_t > 0.05),
        }
    }

    pub(super) fn spark_anchor_pos(&self, anchor: &SparkAnchor) -> Vec2 {
        match anchor {
            SparkAnchor::Core(core_key) => self.core_pos_for_key(core_key),
            SparkAnchor::Pod(ep_id) => self.pods.get(ep_id).map(|p| p.pos).unwrap_or(Vec2::ZERO),
            SparkAnchor::Petal(req_id) => {
                self.petals.get(req_id).map(|p| p.pos).unwrap_or(Vec2::ZERO)
            }
        }
    }

    pub(super) fn spark_anchor_size(&self, anchor: &SparkAnchor) -> Vec2 {
        match anchor {
            SparkAnchor::Core(_) => CORE_SIZE,
            SparkAnchor::Pod(_) => POD_SIZE,
            SparkAnchor::Petal(_) => PETAL_SIZE,
        }
    }

    pub(super) fn maybe_spawn_pulse_spark(
        &mut self,
        core_key: &str,
        ts_ms: i64,
        active_task: Option<&str>,
        detail: Option<&str>,
    ) {
        let task_str = active_task.unwrap_or("").trim();
        let det_str = detail.unwrap_or("").trim();
        if task_str.is_empty() && det_str.is_empty() {
            return;
        }
        let combined = if task_str.is_empty() {
            det_str.to_string()
        } else if det_str.is_empty() {
            task_str.to_string()
        } else {
            format!("{task_str} — {det_str}")
        };
        let kind = activity_kind(task_str, det_str);
        // A shell hook produces a card and a pulse for the same invocation. Strike the
        // card conduit once, including when its final port is below the orchestrator.
        if matches!(task_str.to_ascii_lowercase().as_str(),
            "bash" | "exec" | "shell" | "terminal" | "exec_command" | "run_command" | "run_shell_command")
            && let Some(orb) = self.task_orbs.values_mut().find(|orb|
                orb.task.action_kind == murmur_core::TaskActionKind::Shell
                && orb.task.last_run_at_ms == Some(ts_ms)
                && Self::normalize_orch_key(&orb.task.orchestrator) == core_key)
        {
            if orb.pending_strike.is_some() { orb.pending_strike = Some(kind); }
            return;
        }
        let lower = combined.to_ascii_lowercase();

        // 1. Verify PASS / FAIL detection (anchors to matching active Pod, or owning Core fallback)
        let is_verify_pass = lower.contains("verify pass")
            || lower.contains("test pass")
            || lower.contains("passed")
            || (lower.contains("attempt") && lower.contains("pass"));
        let is_verify_fail = !is_verify_pass
            && (lower.contains("verify fail")
                || lower.contains("test fail")
                || lower.contains("clippy fail")
                || (lower.contains("attempt") && lower.contains("fail"))
                || lower.contains("failed"));

        if kind == SparkKind::Tool && (is_verify_pass || is_verify_fail) {
            let kind = if is_verify_pass {
                SparkKind::VerifyPass
            } else {
                SparkKind::VerifyFail
            };
            let anchor = self
                .pods
                .values()
                .find(|p| {
                    lower.contains(&p.node.to_ascii_lowercase())
                        || lower.contains(&p.model.to_ascii_lowercase())
                })
                .or_else(|| {
                    self.ordered_pods().into_iter().rev().find(|p| {
                        self.runs.get(&p.primary_run_id).is_some_and(|r| {
                            !r.phase.is_terminal()
                                && Self::normalize_orch_key(&r.orchestrator) == core_key
                        })
                    })
                })
                .map(|p| SparkAnchor::Pod(p.id.clone()))
                .unwrap_or_else(|| SparkAnchor::Core(core_key.to_string()));
            let sym = if is_verify_pass { "✓" } else { "✗" };
            let short = if !task_str.is_empty() {
                truncate_chars(task_str, 13)
            } else {
                truncate_chars(det_str, 13)
            };
            self.spawn_or_refresh_spark(anchor, kind, format!("{sym} {short}"), combined, ts_ms);
            return;
        }

        // 2. Command / tool / verification spark detection.
        //    If the pulse comes from a subagent verification run (e.g. `verify:kimi:k3.1-pro`
        //    from `local-coder`) or explicitly targets an active Pod, anchor the spark directly
        //    to that Pod so Kimi / Claude / Local pods shoot live flint sparks on their own work!
        let matched_pod_anchor = self
            .pods
            .values()
            .find(|p| {
                let n = p.node.to_ascii_lowercase();
                let m = p.model.to_ascii_lowercase();
                lower.contains(&format!("{n}/{m}"))
                    || lower.contains(&format!("{n}:{m}"))
                    || (task_str.to_ascii_lowercase().starts_with("verify:")
                        && (lower.contains(&m) || (!n.is_empty() && lower.contains(&n))))
            })
            .map(|p| SparkAnchor::Pod(p.id.clone()));

        // Ignore purely passive status strings and subagent spawn notifications
        let task_lower = task_str.to_ascii_lowercase();
        let is_passive = task_str.is_empty()
            || matches!(
                task_lower.as_str(),
                "active"
                    | "idle"
                    | "planning"
                    | "thinking"
                    | "done"
                    | "error"
                    | "reasoning next step"
                    | "turn complete"
                    | "session started"
                    | "waiting"
            )
            || task_lower.starts_with("spawned ");
        if is_passive {
            return;
        }

        let is_pod_verify = matched_pod_anchor.is_some()
            && (task_lower.starts_with("verify:") || lower.contains("verifying"));
        let anchor = if is_pod_verify {
            matched_pod_anchor.unwrap_or_else(|| SparkAnchor::Core(core_key.to_string()))
        } else {
            SparkAnchor::Core(core_key.to_string())
        };
        let label = if is_pod_verify {
            let verify_cmd = if lower.contains("esbuild") {
                "⌘ esbuild"
            } else if lower.contains("tsc ") || lower.contains("/tsc") || lower.contains("typecheck") {
                "⌘ tsc"
            } else if lower.contains("vitest") {
                "⌘ vitest"
            } else if lower.contains("jest") {
                "⌘ jest"
            } else if lower.contains("cargo") {
                "⌘ cargo"
            } else if lower.contains("pytest") {
                "⌘ pytest"
            } else if lower.contains("ruff") {
                "⌘ ruff"
            } else {
                "⌘ verify"
            };
            verify_cmd.to_string()
        } else {
            format_tool_spark_label(task_str)
        };
        self.spawn_or_refresh_spark(anchor, kind, label, combined, ts_ms);
    }

    pub(super) fn ingest_event(&mut self, event: &SwarmEvent, snapshot: Option<&DashboardSnapshot>) {
        let now = Instant::now();
        match event {
            SwarmEvent::OrchestratorPulse {
                ts_ms,
                orchestrator,
                goal,
                status,
                active_task,
                detail,
                session_id,
            } => {
                if !orchestrator.trim().is_empty() {
                    self.orchestrator.name = orchestrator.trim().to_string();
                }
                if goal.is_some() {
                    self.orchestrator.goal = goal.clone();
                }
                if !status.trim().is_empty() {
                    self.orchestrator.status = status.trim().to_string();
                }
                if active_task.is_some() {
                    self.orchestrator.active_task = active_task.clone();
                }
                if detail.is_some() {
                    self.orchestrator.detail = detail.clone();
                }
                if session_id.is_some() {
                    self.orchestrator.session_id = session_id.clone();
                }
                self.orchestrator.updated_at_ms = *ts_ms;
                let raw_pulse_orch = if !orchestrator.trim().is_empty() {
                    orchestrator.trim().to_string()
                } else {
                    self.orchestrator.name.clone()
                };
                let pulse_orch_name = self.resolve_live_orch_name(&raw_pulse_orch, "", "");
                self.orchestrator.name = pulse_orch_name.clone();
                let (_, pulse_ws) = split_orchestrator_id(&pulse_orch_name);
                let pulse_state = SwarmOrchestratorState {
                    name: pulse_orch_name.clone(),
                    workspace: pulse_ws,
                    goal: goal.clone(),
                    status: if !status.trim().is_empty() {
                        status.trim().to_string()
                    } else {
                        "active".to_string()
                    },
                    active_task: active_task.clone(),
                    detail: detail.clone(),
                    session_id: session_id.clone(),
                    active_sessions: session_id.clone().into_iter().collect(),
                    updated_at_ms: *ts_ms,
                    ..Default::default()
                };
                let pulse_core_key = Self::normalize_orch_key(&pulse_orch_name);
                self.upsert_orchestrator(&pulse_state);
                self.orch_quiet_secs = 0.0;
                let (_, pulse_col, active) = orchestrator_status_presentation(
                    &self.orchestrator.status,
                    0,
                    SwarmMode::Live,
                    false,
                );
                if active {
                    let brand = infer_orchestrator_brand(&pulse_orch_name).0;
                    self.core_pulses.insert(pulse_core_key.clone(),
                        (0.0, brand.action_ink(pulse_col, *ts_ms as u64, 0.40)));
                }
                self.maybe_spawn_pulse_spark(
                    &pulse_core_key,
                    *ts_ms,
                    active_task.as_deref(),
                    detail.as_deref(),
                );
            }
            SwarmEvent::Dispatch {
                ts_ms,
                request_id,
                correlation_id,
                parent_request_id,
                orchestrator,
                agent_name,
                node,
                backend,
                model,
                asked_model,
                task_type,
                peer_access,
                route_reason,
                attempt,
                prompt_preview,
                system_preview,
                stream,
                trace_id,
                ..
            } => {
                let resolved_dispatch_orch = self.resolve_live_orch_name(
                    if orchestrator.trim().is_empty() {
                        &self.orchestrator.name
                    } else {
                        orchestrator.trim()
                    },
                    node,
                    model,
                );
                if !resolved_dispatch_orch.trim().is_empty() {
                    if !murmur_core::swarm::is_thisbe_peer(&resolved_dispatch_orch)
                        && (self.orchestrator.name == "Orchestrator"
                            || self.orchestrator.updated_at_ms == 0)
                    {
                        self.orchestrator.name = resolved_dispatch_orch.clone();
                    }
                    let d_orch = SwarmOrchestratorState {
                        name: resolved_dispatch_orch.clone(),
                        status: "active".to_string(),
                        updated_at_ms: *ts_ms,
                        ..Default::default()
                    };
                    self.upsert_orchestrator(&d_orch);
                }

                let canon_id =
                    self.resolve_canonical_req_id(request_id, correlation_id.as_deref());
                if canon_id != *request_id {
                    self.req_alias.insert(request_id.clone(), canon_id.clone());
                }
                if let Some(cid) = correlation_id {
                    self.corr_to_req
                        .entry(cid.clone())
                        .or_insert_with(|| canon_id.clone());
                }

                // Follow-up work reuses a native worker ID. A newer dispatch
                // reopens the worker, while replaying its old dispatch must not.
                if task_type.as_deref() == Some("subagent")
                    && self.runs.get(&canon_id).is_some_and(|old|
                        old.phase.is_terminal() && old.ended_at_ms.is_some_and(|end| *ts_ms > end))
                {
                    self.runs.remove(&canon_id);
                    self.petals.remove(&canon_id);
                    self.wire_anims.remove(&canon_id);
                }

                if let Some(existing) = self.runs.get_mut(&canon_id) {
                    if existing.node.eq_ignore_ascii_case("local")
                        && !node.trim().is_empty()
                        && !node.eq_ignore_ascii_case("local")
                    {
                        existing.node = node.trim().to_string();
                    }
                    if existing.prompt_preview.is_empty() && !prompt_preview.is_empty() {
                        existing.prompt_preview = prompt_preview.clone();
                    }
                    if existing.system_preview.is_none() && system_preview.is_some() {
                        existing.system_preview = system_preview.clone();
                    }
                    if existing.trace_id.is_none() && trace_id.is_some() {
                        existing.trace_id = trace_id.clone();
                    }
                    if peer_access.is_some() {
                        existing.peer_access = *peer_access;
                    }
                    if existing.route_reason.is_none() && route_reason.is_some() {
                        existing.route_reason = route_reason.clone();
                    }
                    existing.last_activity = now;
                    return;
                }

                let clean_node = if node.trim().is_empty() {
                    "local".to_string()
                } else {
                    node.trim().to_string()
                };
                let clean_model = if model.trim().is_empty() {
                    "unknown".to_string()
                } else {
                    model.trim().to_string()
                };
                let owner_core_key = Self::normalize_orch_key(&resolved_dispatch_orch);
                let mut ep_id = pod_key_for_core(&owner_core_key, &clean_node, &clean_model);
                // A native worker has its own identity. Sharing a model with
                // another worker does not mean it was spawned by that worker.
                if task_type.as_deref() == Some("subagent") && parent_request_id.is_none() {
                    ep_id.push_str("::worker:");
                    ep_id.push_str(&canon_id);
                }
                let order = self.alloc_order();

                let remote_url = snapshot.and_then(|s| {
                    s.remote_nodes
                        .iter()
                        .find(|rn| rn.name.eq_ignore_ascii_case(&clean_node))
                        .map(|rn| rn.url.as_str())
                });
                let local_host = snapshot.map(|s| s.host.hostname.as_str());
                let brand = infer_endpoint_brand(
                    &clean_node,
                    &clean_model,
                    *backend,
                    remote_url,
                    local_host,
                );
                let assigned_color =
                    self.assign_endpoint_color(&clean_node, &clean_model, brand);
                let pulse = brand.action_ink(assigned_color, *ts_ms as u64, 0.65);
                self.core_pulses.insert(Self::normalize_orch_key(&resolved_dispatch_orch), (0.0, pulse));
                self.orch_quiet_secs = 0.0;

                let resolved_parent = parent_request_id
                    .as_deref()
                    .map(|pid| self.resolve_canonical_req_id(pid, None));

                let parent_anchor: Option<PetalParent> = if let Some(ref pid) = resolved_parent {
                    if self.petals.contains_key(pid) {
                        Some(PetalParent::Petal(pid.clone()))
                    } else if let Some(parent_run) = self.runs.get(pid) {
                        if self.pods.contains_key(&parent_run.endpoint_id) {
                            Some(PetalParent::Pod(parent_run.endpoint_id.clone()))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };

                // Check if endpoint already has ANY live (non-terminal) run -> concurrent Ring 2 petal!
                let pod_has_any_active_run = self.pods.get(&ep_id).is_some_and(|pod| {
                    pod.run_ids
                        .iter()
                        .any(|rid| self.runs.get(rid).is_some_and(|r| !r.phase.is_terminal()))
                        || self.petals.values().any(|pt| {
                            pt.endpoint_id == ep_id
                                && self
                                    .runs
                                    .get(&pt.request_id)
                                    .is_some_and(|r| !r.phase.is_terminal())
                        })
                });

                let spawn_as_petal = parent_anchor.is_some()
                    || (resolved_parent.is_some() && self.pods.contains_key(&ep_id))
                    || pod_has_any_active_run;

                let run = SwarmRun {
                    request_id: canon_id.clone(),
                    correlation_id: correlation_id.clone(),
                    parent_request_id: resolved_parent.clone(),
                    orchestrator: resolved_dispatch_orch,
                    agent_name: agent_name.clone(),
                    node: clean_node.clone(),
                    backend: *backend,
                    model: clean_model.clone(),
                    brand,
                    asked_model: asked_model.clone(),
                    task_type: task_type.clone(),
                    peer_access: *peer_access,
                    route_reason: route_reason.clone(),
                    attempt: *attempt,
                    phase: SwarmPhase::Prompting,
                    started_at_ms: *ts_ms,
                    ended_at_ms: None,
                    prompt_preview: prompt_preview.clone(),
                    system_preview: system_preview.clone(),
                    thinking_buf: String::new(),
                    output_buf: String::new(),
                    tool_buf: String::new(),
                    decode_tps: 0.0,
                    latency_ms: 0.0,
                    ttft_ms: None,
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    reasoning_tokens: 0,
                    private_chunks: 0,
                    streamed_chunks: 0,
                    streamed_bytes_acc: 0.0,
                    reasoning_bytes_acc: 0.0,
                    status_code: 0,
                    error: None,
                    trace_id: trace_id.clone(),
                    endpoint_id: ep_id.clone(),
                    is_petal: spawn_as_petal,
                    order_idx: order,
                    started_instant: now,
                    streaming: *stream,
                    burst: None,
                    last_activity: now,
                };
                self.runs.insert(canon_id.clone(), run);

                if spawn_as_petal {
                    let effective_parent =
                        parent_anchor.unwrap_or_else(|| PetalParent::Pod(ep_id.clone()));

                    let sibling_num = if let Some(pod) = self.pods.get_mut(&ep_id) {
                        if !pod.run_ids.contains(&canon_id) {
                            pod.run_ids.push(canon_id.clone());
                        }
                        pod.cooldown_elapsed = 0.0;
                        pod.fade_t = 1.0;
                        pod.flash_t = 0.75;
                        pod.run_ids.len()
                    } else {
                        self.petals.len() + 2
                    };

                    if let PetalParent::Pod(ref parent_ep) = effective_parent
                        && let Some(parent_pod) = self.pods.get_mut(parent_ep)
                    {
                        parent_pod.cooldown_elapsed = 0.0;
                        parent_pod.fade_t = 1.0;
                    }

                    let parent_pos = match &effective_parent {
                        PetalParent::Pod(pid) => {
                            self.pods.get(pid).map(|p| p.pos).unwrap_or(Vec2::ZERO)
                        }
                        PetalParent::Petal(pid) => {
                            self.petals.get(pid).map(|p| p.pos).unwrap_or(Vec2::ZERO)
                        }
                    };
                    let outward = if parent_pos.length() > 1.0 {
                        parent_pos.normalized()
                    } else {
                        vec2(1.0, 0.0)
                    };
                    let initial_pos = parent_pos + outward * (RING2_OFFSET_RADIUS * 0.65);

                    let badge = agent_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| short_agent_badge(s, 14))
                        .unwrap_or_else(|| format!("#{sibling_num}"));

                    self.petals.insert(
                        canon_id.clone(),
                        SubagentPetal {
                            request_id: canon_id.clone(),
                            endpoint_id: ep_id,
                            parent: effective_parent,
                            badge_label: badge,
                            order_idx: order,
                            pos: initial_pos,
                            target_pos: initial_pos,
                            user_offset: Vec2::ZERO,
                            spawn_t: 0.0,
                            fade_t: 1.0,
                            cooldown_elapsed: 0.0,
                            flash_t: 1.0,
                        },
                    );
                } else if let Some(pod) = self.pods.get_mut(&ep_id) {
                    pod.primary_run_id = canon_id.clone();
                    pod.selected_run_override = None;
                    if !pod.run_ids.contains(&canon_id) {
                        pod.run_ids.push(canon_id.clone());
                    }
                    // Keep pod.run_ids bounded so long replays stay O(1) and old terminal runs can prune
                    const MAX_POD_HISTORY_RUNS: usize = 10;
                    if pod.run_ids.len() > MAX_POD_HISTORY_RUNS {
                        let excess = pod.run_ids.len() - MAX_POD_HISTORY_RUNS;
                        let mut dropped = 0usize;
                        pod.run_ids.retain(|rid| {
                            if dropped < excess
                                && rid != &pod.primary_run_id
                                && !self.petals.contains_key(rid)
                                && self.runs.get(rid).is_none_or(|r| r.phase.is_terminal())
                            {
                                dropped += 1;
                                false
                            } else {
                                true
                            }
                        });
                    }
                    pod.backend = *backend;
                    pod.brand = brand;
                    pod.color = assigned_color;
                    pod.cooldown_elapsed = 0.0;
                    pod.fade_t = 1.0;
                    pod.flash_t = 1.0;
                } else {
                    let idx = self.pods.len();
                    let angle = ring1_angle(idx, self.pods.len() + 1);
                    let initial_pos = vec2(angle.cos(), angle.sin()) * (RING1_BASE_RADIUS * 0.68);
                    self.pods.insert(
                        ep_id.clone(),
                        EndpointPod {
                            id: ep_id,
                            node: clean_node,
                            model: clean_model,
                            backend: *backend,
                            brand,
                            color: assigned_color,
                            primary_run_id: canon_id.clone(),
                            run_ids: vec![canon_id.clone()],
                            order_idx: order,
                            pos: initial_pos,
                            target_pos: initial_pos,
                            user_offset: Vec2::ZERO,
                            spawn_t: 0.0,
                            fade_t: 1.0,
                            cooldown_elapsed: 0.0,
                            flash_t: 1.0,
                            selected_run_override: None,
                            tps_history: VecDeque::with_capacity(TPS_SPARKLINE_CAP),
                        },
                    );
                }

                // Launch literal traveling route deployment (`travel_t: 0.0 -> 1.0`) +
                // traveling mini Liquid Glass Prompt Capsule gliding Orchestrator -> Endpoint!
                let prompt_snippet = {
                    let clean = collapse_whitespace(prompt_preview);
                    if !clean.is_empty() {
                        truncate_chars(&clean, 20)
                    } else if let Some(tt) = task_type.as_deref().filter(|s| !s.is_empty()) {
                        truncate_chars(tt, 16)
                    } else {
                        "dispatch".to_string()
                    }
                };
                let wire = self.wire_anims.entry(canon_id).or_default();
                wire.sweep = Default::default();
                wire.travel_t = 0.0;
                wire.impact_triggered = false;
                wire.flash_t = 0.7;
                wire.flash_is_error = false;
                wire.retry = attempt.is_some_and(|n| n > 1);
                wire.prompt_packet = Some(PromptPacket {
                    t: 0.0,
                    speed: 0.95,
                    snippet: prompt_snippet,
                });
                if wire.particles.is_empty() {
                    for k in 0..3 {
                        wire.particles.push(WireParticle {
                            t: (k as f32) * 0.24,
                            speed: 1.65,
                            dir: 1.0,
                            size: 4.6,
                            phase_offset: k as f32 * 1.1,
                            strand: k as u8,
                        });
                    }
                }

                self.prune_old_runs();
            }
            SwarmEvent::WorkerPrompt { request_id, started_at_ms, text } => {
                if let Some(run) = self.runs.get_mut(request_id)
                    && run.started_at_ms == *started_at_ms && run.prompt_preview.is_empty()
                    && run.task_type.as_deref() == Some("subagent") && run.peer_access.is_none()
                    && !presence::is_private_worker(run) && !run.phase.is_terminal()
                {
                    run.prompt_preview.clone_from(text);
                }
            }
            SwarmEvent::PrivateProgress { request_id, ts_ms, chunks } => {
                // No orphan route, no guessed owner, no speed calculated from network frames.
                let Some(run) = self.runs.get_mut(request_id) else { return };
                if !presence::is_private_worker(run) || run.phase.is_terminal()
                    || *ts_ms < run.started_at_ms || *chunks <= run.private_chunks { return; }
                run.phase = SwarmPhase::Streaming;
                run.private_chunks = *chunks;
                run.last_activity = now;
                if let Some(wire) = self.wire_anims.get_mut(request_id) {
                    wire.sweep.push(1);
                }
            }
            SwarmEvent::Token {
                ts_ms,
                request_id,
                correlation_id,
                node,
                model,
                token_kind,
                text,
                decode_tps,
            } => {
                if text.is_empty() {
                    return;
                }
                let canon_id =
                    self.resolve_canonical_req_id(request_id, correlation_id.as_deref());
                if !self.runs.contains_key(&canon_id) {
                    let fallback_orch = self.resolve_live_orch_name(
                        &self.orchestrator.name,
                        node,
                        model,
                    );
                    self.ingest_event(
                        &SwarmEvent::Dispatch {
                            ts_ms: *ts_ms,
                            request_id: canon_id.clone(),
                            correlation_id: correlation_id.clone(),
                            parent_request_id: None,
                            orchestrator: fallback_orch,
                            agent_name: None,
                            node: node.clone(),
                            backend: BackendKind::Remote,
                            model: model.clone(),
                            asked_model: model.clone(),
                            task_type: None,
                            peer_access: None,
                            route_reason: None,
                            attempt: None,
                            prompt_preview: String::new(),
                            system_preview: None,
                            stream: true,
                            trace_id: None,
                            span_id: None,
                        },
                        snapshot,
                    );
                }

                let mut spark_spawn: Option<(SparkAnchor, SparkKind, String, String)> = None;
                if let Some(run) = self.runs.get_mut(&canon_id) {
                    if presence::is_private_worker(run) { return; }
                    if run.task_type.as_deref() == Some("subagent") && *ts_ms > 0 && *ts_ms < run.started_at_ms {
                        return;
                    }
                    // A vendor may publish final text after the completion event.
                    // Preserve the result and metrics without reopening the worker.
                    if run.phase.is_terminal() {
                        let target = match token_kind {
                            SwarmTokenKind::Thinking => &mut run.thinking_buf,
                            SwarmTokenKind::Output => &mut run.output_buf,
                            SwarmTokenKind::ToolCall => &mut run.tool_buf,
                        };
                        append_bounded_tail(target, text, MAX_STREAM_BUF_BYTES);
                        return;
                    }
                    run.last_activity = now;
                    if *token_kind == SwarmTokenKind::ToolCall {
                        if let Some(wire) = self.wire_anims.get_mut(&canon_id) {
                            wire.sweep.stop();
                        }
                        run.burst = None;
                        run.decode_tps = 0.0;
                    } else {
                        run.note_text(*ts_ms, now, text.len(), *decode_tps);
                        if let Some(wire) = self.wire_anims.get_mut(&canon_id) {
                            wire.sweep.push(text.len());
                        }
                    }

                    match token_kind {
                        SwarmTokenKind::Thinking => {
                            run.phase = SwarmPhase::Thinking;
                            append_bounded_tail(&mut run.thinking_buf, text, MAX_STREAM_BUF_BYTES);
                            run.reasoning_bytes_acc += text.len() as f64;
                            run.reasoning_tokens =
                                (run.reasoning_bytes_acc / 3.6).round().max(1.0) as u64;
                        }
                        SwarmTokenKind::Output => {
                            run.phase = SwarmPhase::Streaming;
                            append_bounded_tail(&mut run.output_buf, text, MAX_STREAM_BUF_BYTES);
                        }
                        SwarmTokenKind::ToolCall => {
                            let buf_was_empty = run.tool_buf.is_empty();
                            run.phase = SwarmPhase::ToolCalling;
                            append_bounded_tail(&mut run.tool_buf, text, MAX_STREAM_BUF_BYTES);
                            let anchor = if run.is_petal && self.petals.contains_key(&canon_id) {
                                SparkAnchor::Petal(canon_id.clone())
                            } else {
                                SparkAnchor::Pod(run.endpoint_id.clone())
                            };
                            let detail_preview = truncate_chars(run.tool_buf.trim(), 240);
                            if let Some(fn_name) =
                                extract_new_tool_call_name(text, buf_was_empty)
                            {
                                let fn_lower = fn_name.to_ascii_lowercase();
                                let (kind, label) = if fn_lower == "verify_pass" {
                                    (SparkKind::VerifyPass, "✓ verify".to_string())
                                } else if fn_lower == "verify_fail" {
                                    (SparkKind::VerifyFail, "✗ verify".to_string())
                                } else {
                                    let args = text.split_once('(').map_or("", |(_, args)| args);
                                    (activity_kind(&fn_name, args), format_tool_spark_label(&fn_name))
                                };
                                spark_spawn = Some((anchor, kind, label, detail_preview));
                            } else if let Some(sp) = self
                                .sparks
                                .values_mut()
                                .filter(|s| s.anchor == anchor && !matches!(s.kind, SparkKind::VerifyPass | SparkKind::VerifyFail))
                                .max_by_key(|s| s.ts_ms)
                            {
                                // Continuation argument chunk: enrich existing Pod/Petal spark
                                // detail without spawning noisy JSON-fragment sparks!
                                sp.detail = detail_preview;
                                sp.cooldown_elapsed = 0.0;
                                sp.fade_t = 1.0;
                            }
                        }
                    }

                    let ep_id = run.endpoint_id.clone();
                    if let Some(pod) = self.pods.get_mut(&ep_id) {
                        pod.cooldown_elapsed = 0.0;
                        pod.fade_t = 1.0;
                    }
                    if let Some(petal) = self.petals.get_mut(&canon_id) {
                        petal.cooldown_elapsed = 0.0;
                        petal.fade_t = 1.0;
                    }
                }

                if let Some((anchor, kind, label, detail)) = spark_spawn {
                    self.spawn_or_refresh_spark(anchor, kind, label, detail, *ts_ms);
                }
            }
            SwarmEvent::Complete {
                ts_ms,
                request_id,
                correlation_id,
                ok,
                status_code,
                latency_ms,
                ttft_ms,
                decode_tps,
                prompt_tokens,
                completion_tokens,
                reasoning_tokens,
                error,
                trace_id,
                ..
            } => {
                let canon_id =
                    self.resolve_canonical_req_id(request_id, correlation_id.as_deref());
                let Some(run) = self.runs.get_mut(&canon_id) else {
                    return;
                };
                if run.task_type.as_deref() == Some("subagent") && *ts_ms > 0 && *ts_ms < run.started_at_ms {
                    return;
                }
                let was_tool_calling = run.phase == SwarmPhase::ToolCalling;
                let was_petal = run.is_petal;
                run.phase = if *ok {
                    SwarmPhase::Done
                } else {
                    SwarmPhase::Error
                };
                run.ended_at_ms = Some(*ts_ms);
                run.status_code = *status_code;
                if *latency_ms > 0.0 {
                    run.latency_ms = *latency_ms;
                }
                if ttft_ms.is_some() {
                    run.ttft_ms = *ttft_ms;
                }
                // A completed run can only claim the rate supplied at completion.
                run.burst = None;
                run.decode_tps = *decode_tps;
                if *prompt_tokens > 0 {
                    run.prompt_tokens = *prompt_tokens;
                }
                if *completion_tokens > 0 {
                    run.completion_tokens = *completion_tokens;
                }
                if *reasoning_tokens > 0 {
                    run.reasoning_tokens = *reasoning_tokens;
                }
                if error.is_some() {
                    run.error = error.clone();
                }
                if trace_id.is_some() {
                    run.trace_id = trace_id.clone();
                }
                run.last_activity = now;

                let ep_id = run.endpoint_id.clone();
                let wire = self.wire_anims.entry(canon_id.clone()).or_default();
                wire.travel_t = 1.0;
                wire.impact_triggered = true;
                wire.prompt_packet = None;
                wire.flash_t = 1.0;
                wire.flash_is_error = !*ok;
                wire.sweep.stop();

                if let Some(petal) = self.petals.get_mut(&canon_id) {
                    petal.flash_t = 1.0;
                    petal.cooldown_elapsed = 0.0;
                }
                if let Some(pod) = self.pods.get_mut(&ep_id) {
                    pod.flash_t = 1.0;
                }
                if was_tool_calling {
                    let anchor = if was_petal && self.petals.contains_key(&canon_id) {
                        SparkAnchor::Petal(canon_id.clone())
                    } else {
                        SparkAnchor::Pod(ep_id.clone())
                    };
                    if let Some(sp) = self.sparks.values()
                        .filter(|s| s.anchor == anchor)
                        .max_by_key(|s| (s.ts_ms, s.order_idx))
                    {
                        let kind = if *ok { SparkKind::VerifyPass } else { SparkKind::VerifyFail };
                        self.strike_after_layout(sp.id.clone(), kind, (*ts_ms as u64) ^ 0x5A5A);
                    }
                }
            }
            SwarmEvent::TaskOrb {
                ts_ms: _,
                task,
                heartbeat,
            } => {
                let start = *heartbeat && task.state == TaskOrbState::Running
                    && task.action_kind == murmur_core::TaskActionKind::Shell
                    && self.task_orbs.get(&task.id).is_none_or(|old|
                        old.task.last_run_at_ms != task.last_run_at_ms || old.task.run_count != task.run_count);
                self.upsert_task_orb(task.as_ref().clone(), *heartbeat);
                if start && let Some(orb) = self.task_orbs.get_mut(&task.id) {
                    orb.pending_strike = Some(activity_kind("shell", task.command.as_deref().unwrap_or(&task.name)));
                }
                self.layout_task_orbs(false);
            }
        }
    }

    pub(super) fn hydrate_from_summaries(
        &mut self,
        summaries: &[SwarmRunSummary],
        snapshot: Option<&DashboardSnapshot>,
    ) {
        self.presence.hydrate_finished(summaries);
        // Reconstructing existing work must not emit a new dispatch pulse.
        let live_pulses = std::mem::take(&mut self.core_pulses);
        // Snapshots arrive newest first. Walk each parent chain once so even
        // simultaneous launches hydrate in parent-first order. Bound cycles.
        let by_id: HashMap<_, _> = summaries.iter().map(|s| (s.request_id.as_str(), s)).collect();
        let mut seen = HashSet::new();
        let mut ordered = Vec::with_capacity(summaries.len());
        for summary in summaries.iter().rev() {
            let start = ordered.len();
            let mut next = Some(summary);
            while let Some(s) = next {
                if !seen.insert(s.request_id.as_str()) { break; }
                ordered.push(s);
                next = s.parent_request_id.as_deref().and_then(|id| by_id.get(id).copied());
            }
            ordered[start..].reverse();
        }
        for s in ordered {
            let existing_canon =
                self.resolve_canonical_req_id(&s.request_id, s.correlation_id.as_deref());
            // A delayed snapshot can predate an already displayed completion.
            if !s.phase.is_terminal() && self.runs.get(&existing_canon).is_some_and(|run| {
                run.phase.is_terminal() && presence::is_private_worker(run)
            }) {
                continue;
            }
            // Do not spawn brand-new pods/petals on GUI open for runs that already finished
            // before the window opened (historical runs belong in Traces & Replay).
            if s.phase.is_terminal() && !self.runs.contains_key(&existing_canon) {
                continue;
            }
            let ev = SwarmEvent::Dispatch {
                ts_ms: s.started_at_ms,
                request_id: s.request_id.clone(),
                correlation_id: s.correlation_id.clone(),
                parent_request_id: s.parent_request_id.clone(),
                orchestrator: s.orchestrator.clone(),
                agent_name: s.agent_name.clone(),
                node: s.node.clone(),
                backend: s.backend,
                model: s.model.clone(),
                asked_model: s.asked_model.clone(),
                task_type: s.task_type.clone(),
                peer_access: s.peer_access,
                route_reason: s.route_reason.clone(),
                attempt: s.attempt,
                prompt_preview: s.prompt_preview.clone(),
                system_preview: s.system_preview.clone(),
                stream: true,
                trace_id: s.trace_id.clone(),
                span_id: None,
            };
            self.ingest_event(&ev, snapshot);

            let canon_id = self.resolve_canonical_req_id(&s.request_id, s.correlation_id.as_deref());
            if let Some(run) = self.runs.get_mut(&canon_id) {
                if run.private_chunks == 0 || s.phase != SwarmPhase::Prompting {
                    run.phase = s.phase;
                }
                run.ended_at_ms = s.ended_at_ms;
                if !s.thinking_preview.is_empty() {
                    run.thinking_buf = s.thinking_preview.clone();
                }
                if !s.output_preview.is_empty() {
                    run.output_buf = s.output_preview.clone();
                }
                if !s.tool_preview.is_empty() {
                    run.tool_buf = s.tool_preview.clone();
                }
                // A summary has no last-token timestamp. Wait for live text before showing speed.
                run.burst = None;
                run.decode_tps = s.decode_tps;
                run.latency_ms = s.latency_ms;
                run.ttft_ms = s.ttft_ms;
                run.prompt_tokens = s.prompt_tokens;
                run.completion_tokens = s.completion_tokens;
                run.reasoning_tokens = s.reasoning_tokens;
                if !s.phase.is_terminal() && s.completion_tokens > 0 {
                    run.streamed_chunks = s.completion_tokens;
                    run.streamed_bytes_acc = (s.completion_tokens as f64) * 3.6;
                    run.reasoning_bytes_acc = (s.reasoning_tokens as f64) * 3.6;
                }
                run.status_code = s.status_code;
                run.error = s.error.clone();
            }
            if let Some(w) = self.wire_anims.get_mut(&canon_id) {
                w.travel_t = 1.0;
                w.impact_triggered = true;
                w.prompt_packet = None;
                w.retry = false;
                w.flash_t = 0.0;
                w.particles.clear();
                w.sweep = Default::default();
            }
        }
        self.core_pulses = live_pulses;
        for pod in self.pods.values_mut() {
            pod.spawn_t = 1.0;
        }
        for petal in self.petals.values_mut() {
            petal.spawn_t = 1.0;
        }
        self.solve_layout_immediate(None);
    }

    pub(super) fn prune_old_runs(&mut self) {
        if self.runs.len() <= MAX_RETAINED_RUNS {
            return;
        }
        let mut active_refs: HashSet<String> = HashSet::new();
        for pod in self.pods.values() {
            active_refs.insert(pod.primary_run_id.clone());
            for rid in &pod.run_ids {
                active_refs.insert(rid.clone());
            }
        }
        for pid in self.petals.keys() {
            active_refs.insert(pid.clone());
        }
        let mut removable: Vec<(u64, String)> = self
            .runs
            .iter()
            .filter(|(id, r)| r.phase.is_terminal() && !active_refs.contains(*id))
            .map(|(id, r)| (r.order_idx, id.clone()))
            .collect();
        removable.sort_by_key(|(ord, _)| *ord);
        let to_drop = self.runs.len().saturating_sub(MAX_RETAINED_RUNS);
        for (_, rid) in removable.into_iter().take(to_drop) {
            if let Some(removed) = self.runs.remove(&rid)
                && let Some(cid) = removed.correlation_id
            {
                self.corr_to_req.remove(&cid);
            }
            self.wire_anims.remove(&rid);
        }
    }

    pub(super) fn pod_visible_thread_count(&self, pod: &EndpointPod) -> usize {
        let attached_petals = self
            .petals
            .values()
            .filter(|pt| {
                pt.endpoint_id == pod.id
                    || matches!(&pt.parent, PetalParent::Pod(ep) if ep == &pod.id)
            })
            .count();
        (1 + attached_petals).max(1)
    }

    pub(super) fn pod_endpoint_stats(&self, pod: &EndpointPod) -> (usize, f64, SwarmPhase) {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut active_threads = 0usize;
        let mut combined_tps = 0.0_f64;
        let mut rep_phase: Option<SwarmPhase> = None;

        for rid in &pod.run_ids {
            if seen.insert(rid.as_str())
                && let Some(r) = self.runs.get(rid)
                && !r.phase.is_terminal()
            {
                active_threads += 1;
                combined_tps += r.effective_tps();
                if rep_phase.is_none() || r.phase == SwarmPhase::Streaming {
                    rep_phase = Some(r.phase);
                }
            }
        }
        for pt in self.petals.values() {
            // The parent can delegate to a different endpoint. That worker
            // contributes to the fleet total, never to its parent's speed.
            if pt.endpoint_id == pod.id
                && seen.insert(pt.request_id.as_str())
                && let Some(r) = self.runs.get(&pt.request_id)
                && !r.phase.is_terminal()
            {
                active_threads += 1;
                combined_tps += r.effective_tps();
                if rep_phase.is_none() || r.phase == SwarmPhase::Streaming {
                    rep_phase = Some(r.phase);
                }
            }
        }

        let fallback_phase = self
            .runs
            .get(&pod.primary_run_id)
            .map(|r| r.phase)
            .unwrap_or(SwarmPhase::Done);
        (active_threads, combined_tps, rep_phase.unwrap_or(fallback_phase))
    }

    pub(super) fn compute_desired_targets(&mut self) {
        let cores = self.active_cores();
        let pod_order: Vec<String> = self
            .ordered_pods()
            .into_iter()
            .map(|p| p.id.clone())
            .collect();
        let pod_count = pod_order.len();

        if cores.len() <= 1 {
            let core_pos = cores.first().map(|(_, p, _)| *p).unwrap_or(Vec2::ZERO);
            let ring1_r =
                RING1_BASE_RADIUS + ((pod_count as f32 - 4.0).max(0.0) * 28.0).min(150.0);
            for (idx, pid) in pod_order.iter().enumerate() {
                if let Some(pod) = self.pods.get_mut(pid) {
                    let ang = ring1_angle(idx, pod_count);
                    pod.target_pos =
                        core_pos + vec2(ang.cos(), ang.sin()) * ring1_r + pod.user_offset;
                }
            }
        } else {
            // Multi-Core elastic clustering + Shared Endpoint Pods:
            // - Pods hit simultaneously by 2+ distinct Project Cores sit cleanly between
            //   those Cores' centroids so dual color-coded wires converge without crossing.
            // - Single-Core Pods fan cleanly outward around their owning Core.
            let mut by_core: HashMap<String, Vec<String>> = HashMap::new();
            let mut shared_pods: Vec<(String, Vec<Vec2>)> = Vec::new();
            for pid in &pod_order {
                let owners = self
                    .pods
                    .get(pid)
                    .map(|p| self.pod_owning_cores(p, &cores))
                    .unwrap_or_default();
                if owners.len() >= 2 {
                    let pts: Vec<Vec2> = owners
                        .iter()
                        .filter_map(|(ck, _)| {
                            cores.iter().find(|(k, _, _)| k == ck).map(|(_, pos, _)| *pos)
                        })
                        .collect();
                    if pts.len() >= 2 {
                        shared_pods.push((pid.clone(), pts));
                        continue;
                    }
                }
                let matched_key = owners
                    .first()
                    .map(|(ck, _)| ck.clone())
                    .unwrap_or_else(|| cores[0].0.clone());
                by_core.entry(matched_key).or_default().push(pid.clone());
            }

            // Place shared pods midway between their owning Cores, staggered vertically
            for (sidx, (pid, pts)) in shared_pods.into_iter().enumerate() {
                let mut sum = Vec2::ZERO;
                for pt in &pts {
                    sum += *pt;
                }
                let centroid = sum / (pts.len() as f32);
                let axis = (pts[1] - pts[0]).normalized();
                let perp = if axis.length() > 0.1 {
                    vec2(-axis.y, axis.x)
                } else {
                    vec2(0.0, -1.0)
                };
                let sign = if sidx.is_multiple_of(2) { -1.0 } else { 1.0 };
                let band = (sidx / 2) as f32;
                let dist = 192.0 + band * 168.0;
                if let Some(pod) = self.pods.get_mut(&pid) {
                    pod.target_pos = centroid + perp * (sign * dist) + pod.user_offset;
                }
            }

            // Compute cluster centroid so single-Core pods fan outward away from sibling Cores
            let mut cluster_center = Vec2::ZERO;
            for (_, cp, _) in &cores {
                cluster_center += *cp;
            }
            cluster_center = cluster_center / (cores.len() as f32);

            for (core_key, core_pos, _) in &cores {
                let Some(group) = by_core.get(core_key) else {
                    continue;
                };
                let k = group.len();
                let out_vec = *core_pos - cluster_center;
                let base_ang = if out_vec.length() > 1.0 {
                    out_vec.y.atan2(out_vec.x)
                } else {
                    0.0
                };
                let r = RING1_BASE_RADIUS + 36.0 + ((k as f32 - 3.0).max(0.0) * 26.0).min(120.0);
                let spread = if k <= 2 { 0.92 } else { 0.72 };
                for (i, pid) in group.iter().enumerate() {
                    let offset_idx = i as f32 - (k.saturating_sub(1) as f32) * 0.5;
                    let ang = base_ang + offset_idx * spread;
                    if let Some(pod) = self.pods.get_mut(pid) {
                        pod.target_pos =
                            *core_pos + vec2(ang.cos(), ang.sin()) * r + pod.user_offset;
                    }
                }
            }
        }

        let mut by_parent_pod: HashMap<String, Vec<String>> = HashMap::new();
        let mut by_parent_petal: HashMap<String, Vec<String>> = HashMap::new();
        for petal in self.ordered_petals() {
            match &petal.parent {
                PetalParent::Pod(ep) => {
                    by_parent_pod
                        .entry(ep.clone())
                        .or_default()
                        .push(petal.request_id.clone());
                }
                PetalParent::Petal(pr) => {
                    by_parent_petal
                        .entry(pr.clone())
                        .or_default()
                        .push(petal.request_id.clone());
                }
            }
        }

        for (parent_ep, children) in &by_parent_pod {
            let parent_pos = self
                .pods
                .get(parent_ep)
                .map(|p| p.target_pos)
                .unwrap_or(Vec2::ZERO);
            let base_ang = if parent_pos.length() > 1.0 {
                parent_pos.y.atan2(parent_pos.x)
            } else {
                0.0
            };
            let k = children.len();
            let spread = 0.56_f32;
            for (i, req_id) in children.iter().enumerate() {
                let offset_idx = i as f32 - (k.saturating_sub(1) as f32) * 0.5;
                let ang = base_ang + offset_idx * spread;
                if let Some(petal) = self.petals.get_mut(req_id) {
                    petal.target_pos = parent_pos
                        + vec2(ang.cos(), ang.sin()) * RING2_OFFSET_RADIUS
                        + petal.user_offset;
                }
            }
        }

        for (parent_req, children) in &by_parent_petal {
            let parent_pos = self
                .petals
                .get(parent_req)
                .map(|p| p.target_pos)
                .unwrap_or(vec2(RING1_BASE_RADIUS, 0.0));
            let base_ang = if parent_pos.length() > 1.0 {
                parent_pos.y.atan2(parent_pos.x)
            } else {
                0.0
            };
            let k = children.len();
            let spread = 0.52_f32;
            for (i, req_id) in children.iter().enumerate() {
                let offset_idx = i as f32 - (k.saturating_sub(1) as f32) * 0.5;
                let ang = base_ang + offset_idx * spread;
                if let Some(petal) = self.petals.get_mut(req_id) {
                    petal.target_pos = parent_pos
                        + vec2(ang.cos(), ang.sin()) * (RING2_OFFSET_RADIUS * 0.92)
                        + petal.user_offset;
                }
            }
        }

        // Context-anchored Tool & Verify Sparks placed cleanly outside their exact owning Core/Pod/Petal
        let spark_order: Vec<(String, SparkAnchor)> = self
            .ordered_sparks()
            .into_iter()
            .map(|s| (s.id.clone(), s.anchor.clone()))
            .collect();
        let mut core_spark_counts: HashMap<String, usize> = HashMap::new();
        let mut pod_spark_counts: HashMap<String, usize> = HashMap::new();
        for (sid, anchor) in spark_order {
            let desired = match &anchor {
                SparkAnchor::Core(core_key) => {
                    let core_pos = self.core_pos_for_key(core_key);
                    let cnt = core_spark_counts.entry(core_key.clone()).or_insert(0);
                    let slot = *cnt;
                    *cnt += 1;
                    let x = (CORE_SIZE.x + SPARK_SIZE.x) * 0.5 + 26.0;
                    let y = CORE_SIZE.y * 0.5 + 37.0;
                    let side = if slot.is_multiple_of(2) { -1.0 } else { 1.0 };
                    core_pos + match slot {
                        0 | 1 => vec2(0.0, side * y),
                        2 | 3 => vec2(side * x, 0.0),
                        4 | 5 => vec2(side * x, -y),
                        6 | 7 => vec2(side * x, y),
                        _ => vec2(side * x, y * 0.5),
                    }
                }
                SparkAnchor::Pod(ep_id) => {
                    let c = self.pods.get(ep_id).map(|p| p.target_pos).unwrap_or(Vec2::ZERO);
                    let cnt = pod_spark_counts.entry(ep_id.clone()).or_insert(0);
                    let slot = *cnt;
                    *cnt += 1;
                    let sign_y = if c.y <= 0.0 { -1.0 } else { 1.0 };
                    let off_x = if slot == 0 {
                        0.0
                    } else if slot % 2 == 1 {
                        -64.0
                    } else {
                        64.0
                    };
                    vec2(c.x + off_x, c.y + sign_y * (POD_SIZE.y * 0.5 + 30.0))
                }
                SparkAnchor::Petal(req_id) => {
                    let c = self
                        .petals
                        .get(req_id)
                        .map(|p| p.target_pos)
                        .unwrap_or(Vec2::ZERO);
                    let sign_y = if c.y <= 0.0 { -1.0 } else { 1.0 };
                    vec2(c.x, c.y + sign_y * (PETAL_SIZE.y * 0.5 + 26.0))
                }
            };
            if let Some(sp) = self.sparks.get_mut(&sid) {
                sp.target_pos = desired;
            }
        }
    }

    pub(super) fn resolve_layout_overlaps(&mut self, use_target: bool, pinned_key: Option<&str>) {
        struct Body {
            is_pod: bool,
            raw_id: String,
            pos: Vec2,
            size: Vec2,
            pinned: bool,
        }

        let mut bodies: Vec<Body> = Vec::with_capacity(self.pods.len() + self.petals.len());
        for pod in self.ordered_pods() {
            let key = format!("pod:{}", pod.id);
            bodies.push(Body {
                pinned: pinned_key == Some(key.as_str()),
                is_pod: true,
                raw_id: pod.id.clone(),
                pos: if use_target { pod.target_pos } else { pod.pos },
                size: POD_SIZE,
            });
        }
        for petal in self.ordered_petals() {
            let key = format!("petal:{}", petal.request_id);
            bodies.push(Body {
                pinned: pinned_key == Some(key.as_str()),
                is_pod: false,
                raw_id: petal.request_id.clone(),
                pos: if use_target { petal.target_pos } else { petal.pos },
                size: PETAL_SIZE,
            });
        }

        let core_positions: Vec<Vec2> = self
            .active_cores()
            .into_iter()
            .map(|(_, pos, _)| pos)
            .collect();
        let n = bodies.len();
        for _iter in 0..32 {
            let mut any_overlap = false;

            for b in &mut bodies {
                for &core_pos in &core_positions {
                    let req_x = (CORE_SIZE.x + b.size.x) * 0.5 + MIN_CORE_CLEARANCE;
                    let req_y = (CORE_SIZE.y + b.size.y) * 0.5 + MIN_CORE_CLEARANCE;
                    let d = b.pos - core_pos;
                    let ox = req_x - d.x.abs();
                    let oy = req_y - d.y.abs();
                    if ox > 0.0 && oy > 0.0 {
                        any_overlap = true;
                        if d.length() < 1e-3 {
                            b.pos = core_pos + vec2(req_x + 1.0, 0.0);
                        } else if ox < oy {
                            let sign = if d.x >= 0.0 { 1.0 } else { -1.0 };
                            b.pos.x += sign * (ox + 0.5);
                        } else {
                            let sign = if d.y >= 0.0 { 1.0 } else { -1.0 };
                            b.pos.y += sign * (oy + 0.5);
                        }
                    }
                }
            }

            for i in 0..n {
                for j in (i + 1)..n {
                    let req_x = (bodies[i].size.x + bodies[j].size.x) * 0.5 + MIN_NODE_PAD;
                    let req_y = (bodies[i].size.y + bodies[j].size.y) * 0.5 + MIN_NODE_PAD;
                    let d = bodies[j].pos - bodies[i].pos;
                    let ox = req_x - d.x.abs();
                    let oy = req_y - d.y.abs();
                    if ox > 0.0 && oy > 0.0 {
                        any_overlap = true;
                        let push = if d.length() < 1e-3 {
                            let ang = (i as f32 * 2.39996) + (j as f32 * 0.71);
                            vec2(ang.cos() * (ox + 1.0), ang.sin() * (oy + 1.0))
                        } else if ox < oy {
                            let sign = if d.x >= 0.0 { 1.0 } else { -1.0 };
                            vec2(sign * (ox + 0.5), 0.0)
                        } else {
                            let sign = if d.y >= 0.0 { 1.0 } else { -1.0 };
                            vec2(0.0, sign * (oy + 0.5))
                        };

                        match (bodies[i].pinned, bodies[j].pinned) {
                            (true, false) => bodies[j].pos += push,
                            (false, true) => bodies[i].pos -= push,
                            _ => {
                                bodies[i].pos -= push * 0.5;
                                bodies[j].pos += push * 0.5;
                            }
                        }
                    }
                }
            }

            if !any_overlap {
                break;
            }
        }

        // Write back solved pod/petal positions
        let mut solid_obstacles: Vec<(Vec2, Vec2)> =
            Vec::with_capacity(bodies.len() + core_positions.len());
        for &core_pos in &core_positions {
            solid_obstacles.push((core_pos, CORE_SIZE));
        }
        for b in bodies {
            solid_obstacles.push((b.pos, b.size));
            if b.is_pod {
                if let Some(pod) = self.pods.get_mut(&b.raw_id) {
                    if use_target {
                        pod.target_pos = b.pos;
                    } else {
                        pod.pos = b.pos;
                    }
                }
            } else if let Some(petal) = self.petals.get_mut(&b.raw_id) {
                if use_target {
                    petal.target_pos = b.pos;
                } else {
                    petal.pos = b.pos;
                }
            }
        }

        // Separate Tool/Verify sparks cleanly from Core, Pods, Petals, and each other
        let mut spark_bodies: Vec<(String, Vec2)> = self
            .ordered_sparks()
            .into_iter()
            .map(|s| (s.id.clone(), if use_target { s.target_pos } else { s.pos }))
            .collect();

        for _ in 0..16 {
            let mut moved = false;
            for (_, spos) in &mut spark_bodies {
                for &(obs_pos, obs_size) in &solid_obstacles {
                    let req_x = (obs_size.x + SPARK_SIZE.x) * 0.5 + MIN_SPARK_PAD;
                    let req_y = (obs_size.y + SPARK_SIZE.y) * 0.5 + MIN_SPARK_PAD;
                    let d = *spos - obs_pos;
                    let ox = req_x - d.x.abs();
                    let oy = req_y - d.y.abs();
                    if ox > 0.0 && oy > 0.0 {
                        moved = true;
                        if oy <= ox {
                            let sy = if d.y >= 0.0 { 1.0 } else { -1.0 };
                            spos.y += sy * (oy + 0.5);
                        } else {
                            let sx = if d.x >= 0.0 { 1.0 } else { -1.0 };
                            spos.x += sx * (ox + 0.5);
                        }
                    }
                }
            }
            let sn = spark_bodies.len();
            for i in 0..sn {
                for j in (i + 1)..sn {
                    let req_x = SPARK_SIZE.x + MIN_SPARK_PAD;
                    let req_y = SPARK_SIZE.y + MIN_SPARK_PAD;
                    let d = spark_bodies[j].1 - spark_bodies[i].1;
                    let ox = req_x - d.x.abs();
                    let oy = req_y - d.y.abs();
                    if ox > 0.0 && oy > 0.0 {
                        moved = true;
                        if oy <= ox {
                            let sy = if d.y >= 0.0 { 1.0 } else { -1.0 };
                            let push = sy * (oy + 0.5) * 0.5;
                            spark_bodies[i].1.y -= push;
                            spark_bodies[j].1.y += push;
                        } else {
                            let sx = if d.x >= 0.0 { 1.0 } else { -1.0 };
                            let push = sx * (ox + 0.5) * 0.5;
                            spark_bodies[i].1.x -= push;
                            spark_bodies[j].1.x += push;
                        }
                    }
                }
            }
            if !moved {
                break;
            }
        }

        for (sid, pos) in spark_bodies {
            if let Some(sp) = self.sparks.get_mut(&sid) {
                if use_target {
                    sp.target_pos = pos;
                } else {
                    sp.pos = pos;
                }
            }
        }
    }

    pub(super) fn solve_layout_immediate(&mut self, pinned_key: Option<&str>) {
        self.compute_desired_targets();
        self.resolve_layout_overlaps(true, pinned_key);
        for pod in self.pods.values_mut() {
            pod.pos = pod.target_pos;
        }
        for petal in self.petals.values_mut() {
            petal.pos = petal.target_pos;
        }
        for spark in self.sparks.values_mut() {
            spark.pos = spark.target_pos;
        }
        self.layout_task_orbs(true);
        self.emit_pending_strikes();
    }

    pub(super) fn seed_initial_particles_for_all_wires(&mut self) {
        let items: Vec<(String, SwarmPhase, f64, usize)> = self
            .pods
            .values()
            .map(|p| {
                let (active_threads, combined_tps, active_phase) = self.pod_endpoint_stats(p);
                let visible_threads = self.pod_visible_thread_count(p);
                let phase = if active_threads > 0 {
                    active_phase
                } else {
                    self.runs
                        .get(&p.primary_run_id)
                        .map(|r| r.phase)
                        .unwrap_or(SwarmPhase::Done)
                };
                let tps = if active_threads > 0 {
                    combined_tps
                } else {
                    self.runs
                        .get(&p.primary_run_id)
                        .map(SwarmRun::effective_tps)
                        .unwrap_or(0.0)
                };
                (p.primary_run_id.clone(), phase, tps, visible_threads)
            })
            .chain(self.petals.values().map(|pt| {
                let (ph, tps) = self
                    .runs
                    .get(&pt.request_id)
                    .map(|r| (r.phase, r.effective_tps()))
                    .unwrap_or((SwarmPhase::Done, 0.0));
                (pt.request_id.clone(), ph, tps, 1usize)
            }))
            .collect();

        for (rid, phase, eff_tps, threads) in items {
            let wire = self.wire_anims.entry(rid).or_default();
            wire.particles.clear();
            if phase.is_terminal() {
                continue;
            }
            let (_, speed, size, cap) = tps_particle_kinematics(phase, eff_tps);
            let strands = threads.clamp(1, 5);
            let count = (cap / 2 + strands).clamp(4, 12);
            for i in 0..count {
                let frac = (i as f32 + 0.35) / (count as f32);
                let is_ret = !matches!(phase, SwarmPhase::Prompting) && i % 3 == 2;
                wire.particles.push(WireParticle {
                    t: frac.clamp(0.05, 0.95),
                    speed: if is_ret { speed * 1.05 } else { speed },
                    dir: if is_ret { -1.0 } else { 1.0 },
                    size: if is_ret { size * 0.88 } else { size },
                    phase_offset: i as f32 * 0.9,
                    strand: (i % strands) as u8,
                });
            }
        }
    }

    pub(super) fn aggregate_metrics(&self) -> FleetAggregate {
        let mut agg = FleetAggregate {
            active_routes: 0,
            total_routes: self.runs.len(),
            aggregate_tps: 0.0,
            total_prompt_tokens: 0,
            total_completion_tokens: 0,
            total_reasoning_tokens: 0,
            error_count: 0,
            completed_count: 0,
        };
        for run in self.runs.values() {
            if !run.phase.is_terminal() {
                agg.active_routes += 1;
                let tps = run.effective_tps();
                if tps > 0.0 {
                    agg.aggregate_tps += tps;
                }
            } else if run.phase == SwarmPhase::Error {
                agg.error_count += 1;
            } else {
                agg.completed_count += 1;
            }
            agg.total_prompt_tokens = agg.total_prompt_tokens.saturating_add(run.prompt_tokens);
            agg.total_completion_tokens = agg
                .total_completion_tokens
                .saturating_add(run.effective_completion_tokens());
            agg.total_reasoning_tokens = agg
                .total_reasoning_tokens
                .saturating_add(run.reasoning_tokens);
        }
        agg
    }

    pub(super) fn wire_endpoints_world(&self, req_id: &str) -> Option<(Vec2, Vec2, Vec2, Vec2, bool)> {
        if let Some(petal) = self.petals.get(req_id) {
            let (from_center, from_size) = match &petal.parent {
                PetalParent::Pod(ep) => (
                    self.pods.get(ep).map(|p| p.pos).unwrap_or(Vec2::ZERO),
                    POD_SIZE,
                ),
                PetalParent::Petal(pr) => (
                    self.petals.get(pr).map(|p| p.pos).unwrap_or(Vec2::ZERO),
                    PETAL_SIZE,
                ),
            };
            return Some((from_center, from_size, petal.pos, PETAL_SIZE, true));
        }
        for pod in self.pods.values() {
            if pod.primary_run_id == req_id || pod.run_ids.iter().any(|r| r == req_id) {
                let orch_name = self
                    .runs
                    .get(req_id)
                    .map(|r| r.orchestrator.as_str())
                    .unwrap_or("");
                let core_pos = self.core_pos_for_orchestrator(orch_name);
                return Some((core_pos, CORE_SIZE, pod.pos, POD_SIZE, false));
            }
        }
        None
    }

    pub(super) fn wire_midpoint_world(&self, req_id: &str) -> Option<Vec2> {
        let (fc, fs, tc, ts, is_ring2) = self.wire_endpoints_world(req_id)?;
        let from_r = if is_ring2 {
            if (fs.x - POD_SIZE.x).abs() < 1e-3 {
                14.0
            } else {
                11.0
            }
        } else {
            CORE_SIZE.x * 0.5
        };
        let to_r = if is_ring2 { 11.0 } else { 14.0 };
        let (p0, p1, p2, p3) =
            compute_wire_bezier_world(fc, fs, from_r, tc, ts, to_r, is_ring2, 0.0);
        Some(cubic_bezier(p0, p1, p2, p3, 0.5))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn tick(
        &mut self,
        dt: f32,
        anim_time: f32,
        exit_speed_scale: f32,
        pinned_key: Option<&str>,
        hovered: &HitTarget,
        selection: &mut Option<SwarmSelection>,
        focused_core_key: &mut Option<String>,
    ) -> bool {
        let mut needs_fast_repaint = false;

        self.compute_desired_targets();
        self.resolve_layout_overlaps(true, pinned_key);

        let pos_k = 1.0 - (-dt * 11.5).exp();
        let spawn_step = dt * 4.4;
        let flash_decay = dt * 1.45;

        // 0. Advance real-event Core dispatch/heartbeat shockwave ring + ballistic flint-and-steel sparks
        self.core_pulses.retain(|_, (t, _)| {
            *t += dt / 0.68;
            *t < 1.0
        });
        needs_fast_repaint |= !self.core_pulses.is_empty();

        if !self.flint_flashes.is_empty() {
            for fl in &mut self.flint_flashes {
                fl.age += dt;
            }
            self.flint_flashes.retain(|fl| fl.age < fl.duration);
            if !self.flint_flashes.is_empty() {
                needs_fast_repaint = true;
            }
        }
        if !self.flint_particles.is_empty() {
            let drag = (-dt * 1.95).exp();
            let mut crackles: Vec<FlintParticle> = Vec::new();
            for fp in &mut self.flint_particles {
                fp.prev_pos = fp.pos;
                fp.age += dt;
                fp.vel.y += 285.0 * dt;
                fp.vel = fp.vel * drag;
                fp.pos += fp.vel * dt;

                // Secondary ferrocerium crackle split on energetic sparks
                if !fp.split_done
                    && fp.lifetime > 0.68
                    && fp.age > fp.lifetime * 0.44
                    && crackles.len() < 8
                {
                    fp.split_done = true;
                    let base_ang = fp.vel.y.atan2(fp.vel.x);
                    let spd = fp.vel.length().max(40.0) * 0.72;
                    for sign in [-1.0_f32, 1.0_f32] {
                        let a = base_ang + sign * 0.58;
                        let v = vec2(a.cos(), a.sin()) * spd;
                        crackles.push(FlintParticle {
                            pos: fp.pos,
                            prev_pos: fp.pos - v * 0.012,
                            vel: v,
                            age: 0.0,
                            lifetime: 0.26,
                            size: (fp.size * 0.68).max(1.1),
                            accent: fp.accent,
                            split_done: true,
                        });
                    }
                }
            }
            self.flint_particles.retain(|fp| fp.age < fp.lifetime);
            if !crackles.is_empty() && self.flint_particles.len() < 240 {
                self.flint_particles.extend(crackles);
            }
            if !self.flint_particles.is_empty() {
                needs_fast_repaint = true;
            }
        }

        // 1. Advance traveling route beams (`travel_t: 0..1`) & flying Liquid Glass Prompt Capsules
        let mut arrived_rids: Vec<String> = Vec::new();
        for (rid, wire) in &mut self.wire_anims {
            if wire.sweep.active() {
                // Use this worker's own text stream, never the endpoint aggregate
                // or a count of private network frames.
                let rate = self.runs.get(rid)
                    .filter(|r| matches!(r.phase, SwarmPhase::Thinking | SwarmPhase::Streaming)
                        && !presence::is_private_worker(r))
                    .map_or(0.0, SwarmRun::effective_tps);
                needs_fast_repaint |= wire.sweep.tick(dt, rate);
            }
            if wire.travel_t < 1.0 {
                wire.travel_t = (wire.travel_t + dt / 0.38).min(1.0);
                needs_fast_repaint = true;
            }
            if !wire.impact_triggered && wire.travel_t >= 0.95 {
                wire.impact_triggered = true;
                wire.flash_t = wire.flash_t.max(0.88);
                arrived_rids.push(rid.clone());
                needs_fast_repaint = true;
            }
            if let Some(ref mut pkt) = wire.prompt_packet {
                pkt.t += pkt.speed * dt;
                needs_fast_repaint = true;
                if pkt.t >= 1.0 {
                    wire.flash_t = 1.0;
                    arrived_rids.push(rid.clone());
                    wire.prompt_packet = None;
                }
            }
        }
        for rid in arrived_rids {
            if let Some(petal) = self.petals.get_mut(&rid) {
                petal.flash_t = 1.0;
            }
            if let Some(ep_id) = self.runs.get(&rid).map(|r| r.endpoint_id.clone())
                && let Some(pod) = self.pods.get_mut(&ep_id)
            {
                pod.flash_t = 1.0;
            }
        }

        // 2. Smoothly spring positions & bloom pods, petals, and sparks
        for pod in self.pods.values_mut() {
            let wire_travel = self
                .wire_anims
                .get(&pod.primary_run_id)
                .map(|w| w.travel_t)
                .unwrap_or(1.0);
            if wire_travel >= 0.72 && pod.spawn_t < 1.0 {
                pod.spawn_t = (pod.spawn_t + spawn_step).min(1.0);
                needs_fast_repaint = true;
            } else if pod.spawn_t < 1.0 {
                needs_fast_repaint = true;
            }
            if pod.flash_t > 0.0 {
                pod.flash_t = (pod.flash_t - flash_decay).max(0.0);
                needs_fast_repaint = true;
            }
            let diff = pod.target_pos - pod.pos;
            if diff.length() > 0.15 {
                pod.pos += diff * pos_k;
                needs_fast_repaint = true;
            } else {
                pod.pos = pod.target_pos;
            }
        }
        for petal in self.petals.values_mut() {
            let wire_travel = self
                .wire_anims
                .get(&petal.request_id)
                .map(|w| w.travel_t)
                .unwrap_or(1.0);
            if wire_travel >= 0.72 && petal.spawn_t < 1.0 {
                petal.spawn_t = (petal.spawn_t + spawn_step).min(1.0);
                needs_fast_repaint = true;
            } else if petal.spawn_t < 1.0 {
                needs_fast_repaint = true;
            }
            if petal.flash_t > 0.0 {
                petal.flash_t = (petal.flash_t - flash_decay).max(0.0);
                needs_fast_repaint = true;
            }
            let diff = petal.target_pos - petal.pos;
            if diff.length() > 0.15 {
                petal.pos += diff * pos_k;
                needs_fast_repaint = true;
            } else {
                petal.pos = petal.target_pos;
            }
        }
        for sp in self.sparks.values_mut() {
            if sp.spawn_t == 0.0 { sp.pos = sp.target_pos; }
            if sp.spawn_t < 1.0 {
                sp.spawn_t = (sp.spawn_t + spawn_step).min(1.0);
                needs_fast_repaint = true;
            }
            let diff = sp.target_pos - sp.pos;
            if diff.length() > 0.15 {
                sp.pos += diff * pos_k;
                needs_fast_repaint = true;
            } else {
                sp.pos = sp.target_pos;
            }
        }

        self.resolve_layout_overlaps(false, pinned_key);

        // 3. True-to-life entry/exit & hover/selection fade-pause for petals, pods, and sparks
        let is_petal_pinned = |rid: &str, sel: Option<&SwarmSelection>| {
            matches!(hovered, HitTarget::Petal(id) | HitTarget::Wire(id) if id == rid)
                || matches!(sel, Some(SwarmSelection::Petal(id) | SwarmSelection::Wire(id)) if id == rid)
        };

        let mut expired_petals: Vec<String> = Vec::new();
        let petal_ids: Vec<String> = self.petals.keys().cloned().collect();
        for rid in petal_ids {
            let run = self.runs.get(&rid);
            let phase = run.map_or(SwarmPhase::Done, |r| r.phase);
            if phase.is_terminal() && run.is_some_and(|r| self.presence.withdrawn_worker(r)) {
                expired_petals.push(rid);
                needs_fast_repaint = true;
                continue;
            }
            let pinned = is_petal_pinned(&rid, selection.as_ref());
            if let Some(petal) = self.petals.get_mut(&rid) {
                if !phase.is_terminal() {
                    petal.cooldown_elapsed = 0.0;
                    petal.fade_t = 1.0;
                    needs_fast_repaint = true;
                } else if pinned || exit_speed_scale <= 0.0 {
                    if petal.fade_t < 1.0 {
                        petal.fade_t = (petal.fade_t + dt * 4.5).min(1.0);
                        needs_fast_repaint = true;
                    }
                } else {
                    let (hold_s, total_s) = presence::worker_exit(run, phase);
                    let fade_span = (total_s - hold_s).max(0.2);
                    petal.cooldown_elapsed += dt * exit_speed_scale;
                    if petal.cooldown_elapsed >= total_s {
                        expired_petals.push(rid);
                        needs_fast_repaint = true;
                    } else if petal.cooldown_elapsed >= hold_s {
                        let rem = (total_s - petal.cooldown_elapsed).clamp(0.0, fade_span);
                        petal.fade_t = (rem / fade_span).clamp(0.0, 1.0);
                        needs_fast_repaint = true;
                    } else {
                        petal.fade_t = 1.0;
                        needs_fast_repaint = true;
                    }
                }
            }
        }
        for rid in expired_petals {
            self.petals.remove(&rid);
            self.wire_anims.remove(&rid);
            if matches!(selection.as_ref(), Some(SwarmSelection::Petal(id) | SwarmSelection::Wire(id)) if id == &rid)
            {
                *selection = None;
            }
        }

        let mut expired_pods: Vec<String> = Vec::new();
        let pod_ids: Vec<(String, String)> = self
            .pods
            .values()
            .map(|p| (p.id.clone(), p.primary_run_id.clone()))
            .collect();
        for (pid, primary_rid) in pod_ids {
            let has_live_petal = self.petals.values().any(|pt| {
                pt.endpoint_id == pid
                    || matches!(&pt.parent, PetalParent::Pod(ep) if ep == &pid)
            });
            let all_pod_runs_terminal = self.pods.get(&pid).is_none_or(|pod| {
                pod.run_ids
                    .iter()
                    .all(|rid| self.runs.get(rid).is_none_or(|r| r.phase.is_terminal()))
            });
            let run = self.runs.get(&primary_rid);
            if all_pod_runs_terminal
                && !has_live_petal
                && run.is_some_and(|r| self.presence.withdrawn_worker(r))
            {
                expired_pods.push(pid);
                needs_fast_repaint = true;
                continue;
            }
            let sel_ref = selection.as_ref();
            let direct_pinned = matches!(hovered, HitTarget::Pod(id) if id == &pid)
                || matches!(hovered, HitTarget::Wire(rid) if rid == &primary_rid)
                || matches!(sel_ref, Some(SwarmSelection::Pod(id)) if id == &pid)
                || matches!(sel_ref, Some(SwarmSelection::Wire(rid)) if rid == &primary_rid)
                || self.petals.values().any(|pt| {
                    (pt.endpoint_id == pid
                        || matches!(&pt.parent, PetalParent::Pod(ep) if ep == &pid))
                        && is_petal_pinned(&pt.request_id, sel_ref)
                });

            if let Some(pod) = self.pods.get_mut(&pid) {
                if !all_pod_runs_terminal || has_live_petal {
                    pod.cooldown_elapsed = 0.0;
                    pod.fade_t = 1.0;
                    if !all_pod_runs_terminal {
                        needs_fast_repaint = true;
                    }
                } else if direct_pinned || exit_speed_scale <= 0.0 {
                    if pod.fade_t < 1.0 {
                        pod.fade_t = (pod.fade_t + dt * 4.5).min(1.0);
                        needs_fast_repaint = true;
                    }
                } else {
                    let phase = run.map_or(SwarmPhase::Done, |r| r.phase);
                    let (hold_s, total_s) = presence::worker_exit(run, phase);
                    let fade_span = (total_s - hold_s).max(0.2);
                    pod.cooldown_elapsed += dt * exit_speed_scale;
                    if pod.cooldown_elapsed >= total_s {
                        expired_pods.push(pid);
                        needs_fast_repaint = true;
                    } else if pod.cooldown_elapsed >= hold_s {
                        let rem = (total_s - pod.cooldown_elapsed).clamp(0.0, fade_span);
                        pod.fade_t = (rem / fade_span).clamp(0.0, 1.0);
                        needs_fast_repaint = true;
                    } else {
                        pod.fade_t = 1.0;
                        needs_fast_repaint = true;
                    }
                }
            }
        }
        for pid in expired_pods {
            if let Some(removed) = self.pods.remove(&pid) {
                self.wire_anims.remove(&removed.primary_run_id);
                if matches!(selection.as_ref(), Some(SwarmSelection::Pod(id)) if id == &pid)
                    || matches!(selection.as_ref(), Some(SwarmSelection::Wire(rid)) if rid == &removed.primary_run_id)
                {
                    *selection = None;
                }
            }
        }

        // Tool & Verify Sparks 4.0s max auto-fade (paused while hovered or selected)
        let active_core_keys: HashSet<String> = self
            .active_cores()
            .into_iter()
            .map(|(k, _, _)| k)
            .collect();
        let mut expired_sparks: Vec<String> = Vec::new();
        let spark_ids: Vec<String> = self.sparks.keys().cloned().collect();
        for sid in spark_ids {
            let pinned = matches!(hovered, HitTarget::Spark(id) if id == &sid)
                || matches!(selection.as_ref(), Some(SwarmSelection::Spark(id)) if id == &sid);
            if let Some(sp) = self.sparks.get_mut(&sid) {
                // Drop orphaned pod/petal/core sparks if their anchor disappeared or faded out
                let anchor_alive = match &sp.anchor {
                    SparkAnchor::Core(ck) => active_core_keys.contains(ck),
                    SparkAnchor::Pod(ep) => {
                        self.pods.get(ep).is_some_and(|p| p.fade_t > 0.05)
                    }
                    SparkAnchor::Petal(rid) => {
                        self.petals.get(rid).is_some_and(|p| p.fade_t > 0.05)
                    }
                };
                if !anchor_alive {
                    expired_sparks.push(sid);
                    continue;
                }
                if pinned {
                    if sp.fade_t < 1.0 {
                        sp.fade_t = (sp.fade_t + dt * 4.0).min(1.0);
                        needs_fast_repaint = true;
                    }
                } else {
                    sp.cooldown_elapsed += dt;
                    if sp.cooldown_elapsed < 1.4 {
                        needs_fast_repaint = true;
                    }
                    let fade_start = SPARK_COOLDOWN_SECS - SPARK_FADE_SECS;
                    if sp.cooldown_elapsed >= SPARK_COOLDOWN_SECS {
                        expired_sparks.push(sid);
                        needs_fast_repaint = true;
                    } else if sp.cooldown_elapsed >= fade_start {
                        let rem = (SPARK_COOLDOWN_SECS - sp.cooldown_elapsed)
                            .clamp(0.0, SPARK_FADE_SECS);
                        sp.fade_t = (rem / SPARK_FADE_SECS).clamp(0.0, 1.0);
                        needs_fast_repaint = true;
                    } else {
                        sp.fade_t = 1.0;
                    }
                }
            }
        }
        for sid in expired_sparks {
            self.sparks.remove(&sid);
            if matches!(selection.as_ref(), Some(SwarmSelection::Spark(id)) if id == &sid) {
                *selection = None;
            }
        }

        // 3A. Glassed-out Task Orbs: smooth heartbeat decay, persistent recurring tethers,
        // 8s flash-and-dissolve for completed one-shots, 0.6s dissolve for killed tasks.
        self.position_task_orbs(1.0 - (-dt * 11.0).exp());
        let mut expired_tasks: Vec<String> = Vec::new();
        let task_ids: Vec<String> = self.task_orbs.keys().cloned().collect();
        for tid in task_ids {
            let is_held = matches!(hovered, HitTarget::TaskOrb(id) if id == &tid)
                || matches!(selection.as_ref(), Some(SwarmSelection::TaskOrb(id)) if id == &tid);
            if let Some(orb) = self.task_orbs.get_mut(&tid) {
                orb.spawn_t = (orb.spawn_t + dt * 4.5).min(1.0);
                if orb.spawn_t < 0.999 {
                    needs_fast_repaint = true;
                }
                if (orb.pos - orb.target_pos).length() > 0.6 {
                    needs_fast_repaint = true;
                }
                if orb.heartbeat_t > 0.0 {
                    orb.heartbeat_t = (orb.heartbeat_t - dt * 0.85).max(0.0);
                    needs_fast_repaint = true;
                }
                if orb.task.state == TaskOrbState::Running {
                    orb.heartbeat_t = orb.heartbeat_t.max(0.35);
                    orb.fade_t = 1.0;
                    orb.cooldown_elapsed = 0.0;
                    needs_fast_repaint = true;
                } else if orb.task.state == TaskOrbState::Killed {
                    orb.fade_t = (orb.fade_t - dt / TASK_KILLED_FADE_SECS).max(0.0);
                    needs_fast_repaint = true;
                    if orb.fade_t <= 0.01 {
                        expired_tasks.push(tid);
                    }
                } else if orb.task.ephemeral_oneshot && orb.task.state.is_terminal() {
                    if !is_held {
                        orb.cooldown_elapsed += dt;
                    }
                    let fast_ok_shell = orb.task.action_kind == murmur_core::TaskActionKind::Shell
                        && orb.task.last_ok == Some(true)
                        && orb.task.updated_at_ms.saturating_sub(orb.task.created_at_ms) < 2_000;
                    let exit_secs = if fast_ok_shell {
                        3.0
                    } else {
                        LIVE_ONESHOT_TASK_EXIT_SECS
                    };
                    let fade_dur = if fast_ok_shell { 1.0 } else { 1.5 };
                    let fade_start = exit_secs - fade_dur;
                    if orb.cooldown_elapsed >= exit_secs {
                        expired_tasks.push(tid);
                    } else if orb.cooldown_elapsed >= fade_start {
                        let rem = (exit_secs - orb.cooldown_elapsed).clamp(0.0, fade_dur);
                        orb.fade_t = (rem / fade_dur).clamp(0.0, 1.0);
                        needs_fast_repaint = true;
                    } else {
                        orb.fade_t = 1.0;
                    }
                } else {
                    orb.fade_t = 1.0;
                    orb.cooldown_elapsed = 0.0;
                }
            }
        }
        self.emit_pending_strikes();
        for tid in expired_tasks {
            self.task_orbs.remove(&tid);
            if matches!(selection.as_ref(), Some(SwarmSelection::TaskOrb(id)) if id == &tid) {
                *selection = None;
            }
        }

        // 3B. True-to-life smooth exit for idle secondary Project Cores (keeps at least 1 Core alive)
        let orch_keys: Vec<String> = self.orchestrators.keys().cloned().collect();
        let most_recent_key = self
            .orchestrators
            .iter()
            .max_by_key(|(_, st)| st.updated_at_ms)
            .map(|(k, _)| k.clone());
        let active_core_set: HashSet<String> = self
            .orchestrators
            .iter()
            .filter(|(k, st)| {
                !matches!(
                    st.status.trim().to_ascii_lowercase().as_str(),
                    "" | "idle" | "done" | "ready" | "standby"
                ) || self.runs.values().any(|r| {
                    !r.phase.is_terminal() && Self::normalize_orch_key(&r.orchestrator) == **k
                })
            })
            .map(|(k, _)| k.clone())
            .collect();
        let mut retract_cores: Vec<String> = Vec::new();
        for ck in orch_keys {
            let has_live_run = self.runs.values().any(|r| {
                !r.phase.is_terminal() && Self::normalize_orch_key(&r.orchestrator) == ck
            });
            let has_live_pod = self.pods.values().any(|pod| {
                pod.run_ids.iter().any(|rid| {
                    self.runs
                        .get(rid)
                        .is_some_and(|r| Self::normalize_orch_key(&r.orchestrator) == ck)
                })
            });
            let has_live_task = self.task_orbs.values().any(|orb| {
                orb.fade_t > 0.05
                    && orb.task.state != TaskOrbState::Killed
                    && matches!(&orb.anchor, TaskOrbAnchor::Core(k) if *k == ck)
            });
            // Presence outlives requests. A definitive withdrawal or heartbeat
            // expiry also releases the last, selected or focused peer.
            if !has_live_run && self.presence.ended(&ck) {
                let fade = self.core_fade.entry(ck.clone()).or_insert(1.0);
                *fade = (*fade - dt * 3.0).max(0.0);
                if *fade == 0.0 {
                    retract_cores.push(ck);
                }
                needs_fast_repaint = true;
                continue;
            }
            if has_live_run || has_live_pod || has_live_task || self.presence.connected.contains_key(&ck) {
                self.core_quiet_secs.insert(ck.clone(), 0.0);
                self.core_cooldowns.insert(ck.clone(), 0.0);
                let fade = self.core_fade.entry(ck).or_insert(1.0);
                if *fade < 1.0 {
                    *fade = (*fade + dt * 4.5).min(1.0);
                    needs_fast_repaint = true;
                }
                continue;
            }

            let is_idle_status = self
                .orchestrators
                .get(&ck)
                .is_none_or(|st| {
                    matches!(
                        st.status.trim().to_ascii_lowercase().as_str(),
                        "" | "idle" | "done" | "ready" | "standby"
                    )
                });
            if !is_idle_status {
                let quiet = self.core_quiet_secs.entry(ck.clone()).or_insert(0.0);
                *quiet += dt;
                if *quiet >= ORCH_STALE_IDLE_SECS
                    && let Some(st) = self.orchestrators.get_mut(&ck)
                {
                    st.status = "idle".to_string();
                    st.active_task = None;
                    st.detail = None;
                } else {
                    self.core_cooldowns.insert(ck.clone(), 0.0);
                    let fade = self.core_fade.entry(ck).or_insert(1.0);
                    if *fade < 1.0 {
                        *fade = (*fade + dt * 4.5).min(1.0);
                        needs_fast_repaint = true;
                    }
                    continue;
                }
            }

            let other_core_active = active_core_set.iter().any(|k| k != &ck);
            let pinned = self.orchestrators.len() <= 1
                || matches!(hovered, HitTarget::Core(k) if k == &ck)
                || matches!(selection.as_ref(), Some(SwarmSelection::Core(k)) if k == &ck)
                || focused_core_key.as_deref() == Some(ck.as_str())
                || (!other_core_active && most_recent_key.as_deref() == Some(ck.as_str()));

            if pinned || exit_speed_scale <= 0.0 {
                self.core_cooldowns.insert(ck.clone(), 0.0);
                let fade = self.core_fade.entry(ck).or_insert(1.0);
                if *fade < 1.0 {
                    *fade = (*fade + dt * 4.5).min(1.0);
                    needs_fast_repaint = true;
                }
            } else {
                let elapsed = self.core_cooldowns.entry(ck.clone()).or_insert(0.0);
                *elapsed += dt * exit_speed_scale;
                let fade_start = (CORE_IDLE_EXIT_SECS - CORE_EXIT_FADE_SECS).max(0.0);
                if *elapsed >= CORE_IDLE_EXIT_SECS {
                    retract_cores.push(ck);
                    needs_fast_repaint = true;
                } else if *elapsed >= fade_start {
                    let rem = (CORE_IDLE_EXIT_SECS - *elapsed).clamp(0.0, CORE_EXIT_FADE_SECS);
                    self.core_fade
                        .insert(ck, (rem / CORE_EXIT_FADE_SECS).clamp(0.0, 1.0));
                    needs_fast_repaint = true;
                } else {
                    self.core_fade.insert(ck, 1.0);
                    needs_fast_repaint = true;
                }
            }
        }
        for ck in retract_cores {
            if self.orchestrators.len() > 1 || self.presence.ended(&ck) {
                self.orchestrators.remove(&ck);
                self.core_cooldowns.remove(&ck);
                self.core_fade.remove(&ck);
                self.core_quiet_secs.remove(&ck);
                self.core_user_offsets.remove(&ck);
                if matches!(selection.as_ref(), Some(SwarmSelection::Core(k)) if k == &ck) {
                    *selection = None;
                }
                if focused_core_key.as_deref() == Some(ck.as_str()) {
                    *focused_core_key = None;
                }
            }
        }

        // 4. Tick TPS-proportional kinetic particles & flashes
        let wire_targets: Vec<(String, SwarmPhase, f64, usize)> = self
            .pods
            .values()
            .map(|p| {
                let (active_threads, combined_tps, active_phase) = self.pod_endpoint_stats(p);
                let visible_threads = self.pod_visible_thread_count(p);
                let phase = if active_threads > 0 {
                    active_phase
                } else {
                    self.runs
                        .get(&p.primary_run_id)
                        .map(|r| r.phase)
                        .unwrap_or(SwarmPhase::Done)
                };
                let tps = if active_threads > 0 {
                    combined_tps
                } else {
                    self.runs
                        .get(&p.primary_run_id)
                        .map(SwarmRun::effective_tps)
                        .unwrap_or(0.0)
                };
                (p.primary_run_id.clone(), phase, tps, visible_threads)
            })
            .chain(self.petals.values().map(|pt| {
                let (ph, tps) = self
                    .runs
                    .get(&pt.request_id)
                    .map(|r| (r.phase, r.effective_tps()))
                    .unwrap_or((SwarmPhase::Done, 0.0));
                (pt.request_id.clone(), ph, tps, 1usize)
            }))
            .collect();

        for (rid, phase, eff_tps, threads) in wire_targets {
            let wire = self.wire_anims.entry(rid).or_default();
            if wire.flash_t > 0.0 {
                wire.flash_t = (wire.flash_t - dt * 1.35).max(0.0);
                needs_fast_repaint = true;
            }


            for p in &mut wire.particles {
                p.t += p.dir * p.speed * dt;
            }
            wire.particles.retain(|p| p.t >= 0.0 && p.t <= 1.0);

            if !phase.is_terminal() && wire.travel_t >= 0.96 && wire.sweep.active() {
                needs_fast_repaint = true;
                let (base_rate, speed, size, base_cap) = tps_particle_kinematics(phase, eff_tps);
                let strand_count = threads.clamp(1, 5);
                let mult = 1.0 + (strand_count.saturating_sub(1) as f32) * 0.35;
                let desired_rate = base_rate * mult;
                let max_particles = ((base_cap as f32 * mult).round() as usize).clamp(5, 22);

                wire.spawn_accum += dt * desired_rate;
                while wire.spawn_accum >= 1.0 && wire.particles.len() < max_particles {
                    wire.spawn_accum -= 1.0;
                    wire.spawn_seq = wire.spawn_seq.wrapping_add(1);

                    let is_return_streak = !matches!(phase, SwarmPhase::Prompting)
                        && wire.spawn_seq.is_multiple_of(3);
                    let dir = if is_return_streak { -1.0 } else { 1.0 };
                    let start_t = if dir > 0.0 { 0.01 } else { 0.99 };
                    let p_speed = if is_return_streak {
                        (speed * 1.06).min(4.8)
                    } else {
                        speed
                    };
                    let p_size = if is_return_streak { size * 0.88 } else { size };
                    let strand = (wire.spawn_seq as usize % strand_count) as u8;

                    wire.particles.push(WireParticle {
                        t: start_t,
                        speed: p_speed,
                        dir,
                        size: p_size,
                        phase_offset: anim_time * 3.1 + wire.spawn_seq as f32 * 0.7,
                        strand,
                    });
                }
            } else if !wire.particles.is_empty() {
                needs_fast_repaint = true;
            }
        }

        // 5. Sample real-time ECG throughput sparkline curves for fleet & every visible pod
        self.tps_sample_accum += dt;
        let has_active_runs = self.runs.values().any(|r| !r.phase.is_terminal());
        if has_active_runs {
            self.orch_quiet_secs = 0.0;
        } else if !self.orchestrator.status.eq_ignore_ascii_case("idle") {
            self.orch_quiet_secs += dt;
            if self.orch_quiet_secs >= ORCH_STALE_IDLE_SECS {
                self.orchestrator.status = "idle".to_string();
                self.orchestrator.active_task = None;
                self.orchestrator.detail = None;
            }
        }
        let should_sample = self.tps_sample_accum >= TPS_SPARKLINE_SAMPLE_DT
            || (has_active_runs && self.fleet_tps_history.is_empty());
        if should_sample {
            if self.tps_sample_accum >= TPS_SPARKLINE_SAMPLE_DT {
                self.tps_sample_accum = (self.tps_sample_accum - TPS_SPARKLINE_SAMPLE_DT)
                    .min(TPS_SPARKLINE_SAMPLE_DT);
            }
            let pod_samples: Vec<(String, f32)> = self
                .pods
                .values()
                .map(|p| {
                    let (active_threads, combined_tps, _) = self.pod_endpoint_stats(p);
                    let v = if active_threads > 0 {
                        combined_tps as f32
                    } else {
                        0.0
                    };
                    (p.id.clone(), v.max(0.0))
                })
                .collect();
            for (pid, sample) in pod_samples {
                if let Some(pod) = self.pods.get_mut(&pid) {
                    if pod.tps_history.len() >= TPS_SPARKLINE_CAP {
                        pod.tps_history.pop_front();
                    }
                    pod.tps_history.push_back(sample);
                }
            }
            let fleet_tps: f32 = self
                .runs
                .values()
                .filter(|r| !r.phase.is_terminal())
                .map(|r| r.effective_tps() as f32)
                .sum::<f32>()
                .max(0.0);
            if has_active_runs || !self.fleet_tps_history.is_empty() {
                if self.fleet_tps_history.len() >= TPS_SPARKLINE_CAP {
                    self.fleet_tps_history.pop_front();
                }
                self.fleet_tps_history.push_back(fleet_tps);
            }
        }

        needs_fast_repaint
    }

    /// Screen-space obstacles shared by wire labels and question cards.
    pub(super) fn card_obstacles(
        &self,
        camera: SwarmCamera,
        viewport_center: Vec2,
        cores: &[(String, Vec2, SwarmOrchestratorState)],
    ) -> Vec<Rect> {
        let mut obstacles: Vec<Rect> = Vec::new();
        for &(_, core_pos, _) in cores {
            obstacles.push(
                camera
                    .world_rect_to_screen(core_pos, CORE_SIZE, viewport_center)
                    .expand(2.0),
            );
        }
        for pod in self.pods.values() {
            if pod.fade_t > 0.05 {
                let sc = ease_out_cubic(pod.spawn_t).max(0.2);
                obstacles.push(
                    camera
                        .world_rect_to_screen(pod.pos, POD_SIZE * sc, viewport_center)
                        .expand(2.0),
                );
            }
        }
        for petal in self.petals.values() {
            if petal.fade_t > 0.05 {
                let sc = ease_out_cubic(petal.spawn_t).max(0.2);
                obstacles.push(
                    camera
                        .world_rect_to_screen(petal.pos, PETAL_SIZE * sc, viewport_center)
                        .expand(2.0),
                );
            }
        }
        for sp in self.sparks.values() {
            if sp.fade_t > 0.05 {
                let sc = ease_out_cubic(sp.spawn_t).max(0.2);
                obstacles.push(
                    camera
                        .world_rect_to_screen(sp.pos, SPARK_SIZE * sc, viewport_center)
                        .expand(2.0),
                );
            }
        }
        for orb in self.task_orbs.values() {
            if orb.fade_t > 0.05 {
                let sc = ease_out_cubic(orb.spawn_t).max(0.2);
                obstacles.push(
                    camera
                        .world_rect_to_screen(orb.pos, TASK_ORB_SIZE * sc, viewport_center)
                        .expand(2.0),
                );
            }
        }
        obstacles
    }

    pub(super) fn build_wire_geometries(
        &self,
        camera: SwarmCamera,
        viewport_center: Vec2,
        selection: &Option<SwarmSelection>,
        hovered: &HitTarget,
        hovered_dock_node: Option<&str>,
        focused_core: Option<&str>,
    ) -> Vec<ComputedWireGeom> {
        let mut out = Vec::new();
        let zoom = camera.zoom;
        let cores = self.active_cores();

        let obstacles = self.card_obstacles(camera, viewport_center, &cores);

        let mut placed_pills: Vec<Rect> = Vec::new();
        let find_clear_pill = |p0: Vec2,
                               p1: Vec2,
                               p2: Vec2,
                               p3: Vec2,
                               size: Vec2,
                               obs: &[Rect],
                               pills: &[Rect]|
         -> Rect {
            let chord = p3 - p0;
            let len = chord.length().max(1.0);
            let normal = vec2(-chord.y / len, chord.x / len);
            for offset in [0.0f32, 16.0, -16.0, 28.0, -28.0] {
                for t in [0.50f32, 0.42, 0.58, 0.34, 0.66] {
                    let c = cubic_bezier(p0, p1, p2, p3, t) + normal * offset;
                    let cand = Rect::from_center_size(c, size);
                    let hits_node = obs.iter().any(|o| cand.intersects(o));
                    let hits_pill = pills.iter().any(|p| cand.expand(2.0).intersects(p));
                    if !hits_node && !hits_pill {
                        return cand;
                    }
                }
            }
            Rect::default()
        };

        // Ring 1 wires: Owning Orchestrator Core(s) -> Endpoint Pods
        // Shared Endpoint Pods hit by 2+ Project Cores get dual color-coded wires!
        for (idx, pod) in self.ordered_pods().into_iter().enumerate() {
            let owners = self.pod_owning_cores(pod, &cores);
            let is_shared = owners.len() >= 2;
            let (active_threads, combined_tps, active_phase) = self.pod_endpoint_stats(pod);
            let visible_threads = self.pod_visible_thread_count(pod);
            let dock_linked = hovered_dock_node
                .is_some_and(|k| k == pod.node.trim().to_ascii_lowercase());

            for (oidx, (owner_core_key, rep_req_id)) in owners.into_iter().enumerate() {
                let sway = if (idx + oidx) % 2 == 0 { 1.0 } else { -1.0 };
                let core_pos = self.core_pos_for_key(&owner_core_key);
                let run = self
                    .runs
                    .get(&rep_req_id)
                    .or_else(|| self.runs.get(&pod.primary_run_id));
                let pod_sc = 0.84 + 0.16 * ease_out_cubic(pod.spawn_t);
                let (p0w, p1w, p2w, p3w) = compute_wire_bezier_world(
                    core_pos,
                    CORE_SIZE,
                    CORE_SIZE.x * 0.5,
                    pod.pos,
                    POD_SIZE * pod_sc,
                    14.0 * pod_sc,
                    false,
                    sway,
                );
                let p0 = camera.world_to_screen(p0w, viewport_center);
                let p1 = camera.world_to_screen(p1w, viewport_center);
                let p2 = camera.world_to_screen(p2w, viewport_center);
                let p3 = camera.world_to_screen(p3w, viewport_center);

                let phase = if is_shared {
                    run.map(|r| r.phase).unwrap_or(active_phase)
                } else if active_threads > 0 {
                    active_phase
                } else {
                    run.map(|r| r.phase).unwrap_or(SwarmPhase::Done)
                };
                let label = if is_shared {
                    let ws_tag = run
                        .and_then(|r| split_orchestrator_id(&r.orchestrator).1)
                        .map(|w| truncate_chars(&w, 10));
                    let spd = run
                        .map(SwarmRun::effective_tps)
                        .filter(|&v| v > 0.0)
                        .map(format_compact_tps);
                    match (ws_tag, spd) {
                        (Some(w), Some(s)) => format!("{w} · {s}"),
                        (Some(w), None) => w,
                        (None, _) => format_wire_pill_label(run),
                    }
                } else if visible_threads >= 2 && combined_tps > 0.0 {
                    format!("{visible_threads}× · {}", format_compact_tps(combined_tps))
                } else if visible_threads >= 2 {
                    format!("{visible_threads} threads")
                } else {
                    format_wire_pill_label(run)
                };
                let pill_w = ((label.chars().count() as f32 * 6.4) + 26.0).clamp(62.0, 162.0)
                    * zoom.clamp(0.75, 1.15);
                let pill_h = 21.0 * zoom.clamp(0.78, 1.12);
                let pill_rect =
                    find_clear_pill(p0, p1, p2, p3, vec2(pill_w, pill_h), &obstacles, &placed_pills);
                if pill_rect.is_positive() {
                    placed_pills.push(pill_rect);
                }
                let travel_t = self
                    .wire_anims
                    .get(&rep_req_id)
                    .or_else(|| self.wire_anims.get(&pod.primary_run_id))
                    .map(|w| w.travel_t)
                    .unwrap_or(1.0);
                let focus_dim = focused_core
                    .map(|fk| if fk == owner_core_key { 1.0 } else { 0.16 })
                    .unwrap_or(1.0);
                let alpha = ((travel_t * 4.0).clamp(0.25, 1.0).max(ease_out_cubic(pod.spawn_t))
                    * pod.fade_t
                    * focus_dim)
                    .clamp(0.0, 1.0);
                let wire_color = if is_shared {
                    self.core_rim_color(&owner_core_key, &cores)
                        .lerp(pod.color, 0.82)
                } else {
                    pod.color
                };
                out.push(ComputedWireGeom {
                    wire_key: format!("r1::{owner_core_key}::{rep_req_id}"),
                    request_id: rep_req_id.clone(),
                    brand: pod.brand,
                    palette_seed: pod.order_idx,
                    owner_core_key,
                    is_ring2: false,
                    thread_count: if is_shared { 1 } else { visible_threads },
                    node_color: wire_color,
                    p0_screen: p0,
                    p1_screen: p1,
                    p2_screen: p2,
                    p3_screen: p3,
                    pill_rect,
                    pill_label: label,
                    alpha,
                    phase,
                    is_selected: matches!(selection.as_ref(), Some(SwarmSelection::Wire(id)) if id == &rep_req_id),
                    is_hovered: matches!(hovered, HitTarget::Wire(id) if id == &rep_req_id)
                        || matches!(hovered, HitTarget::Pod(id) if id == &pod.id)
                        || dock_linked,
                });
            }
        }

        // Ring 2 wires: Parent Pod/Petal -> Subagent Petals
        for (idx, petal) in self.ordered_petals().into_iter().enumerate() {
            let (from_c, from_s, from_r) = match &petal.parent {
                PetalParent::Pod(ep) => (
                    self.pods.get(ep).map(|p| p.pos).unwrap_or(Vec2::ZERO),
                    POD_SIZE,
                    14.0,
                ),
                PetalParent::Petal(pr) => (
                    self.petals.get(pr).map(|p| p.pos).unwrap_or(Vec2::ZERO),
                    PETAL_SIZE,
                    11.0,
                ),
            };
            let sway = if idx % 2 == 0 { 0.85 } else { -0.85 };
            let (p0w, p1w, p2w, p3w) = compute_wire_bezier_world(
                from_c,
                from_s,
                from_r,
                petal.pos,
                PETAL_SIZE,
                11.0,
                true,
                sway,
            );
            let p0 = camera.world_to_screen(p0w, viewport_center);
            let p1 = camera.world_to_screen(p1w, viewport_center);
            let p2 = camera.world_to_screen(p2w, viewport_center);
            let p3 = camera.world_to_screen(p3w, viewport_center);
            let run = self.runs.get(&petal.request_id);
            let owner_core_key = run
                .map(|r| Self::normalize_orch_key(&r.orchestrator))
                .unwrap_or_default();
            let phase = run.map(|r| r.phase).unwrap_or(SwarmPhase::Done);
            let label = format_wire_pill_label(run);
            let pill_w = ((label.chars().count() as f32 * 6.0) + 22.0).clamp(54.0, 126.0)
                * zoom.clamp(0.75, 1.12);
            let pill_h = 19.0 * zoom.clamp(0.78, 1.10);
            let pill_rect =
                find_clear_pill(p0, p1, p2, p3, vec2(pill_w, pill_h), &obstacles, &placed_pills);
            if pill_rect.is_positive() {
                placed_pills.push(pill_rect);
            }
            let travel_t = self
                .wire_anims
                .get(&petal.request_id)
                .map(|w| w.travel_t)
                .unwrap_or(1.0);
            let focus_dim = focused_core
                .map(|fk| if fk == owner_core_key { 1.0 } else { 0.16 })
                .unwrap_or(1.0);
            let alpha = ((travel_t * 4.0).clamp(0.25, 1.0).max(ease_out_cubic(petal.spawn_t))
                * petal.fade_t
                * focus_dim)
                .clamp(0.0, 1.0);
            let endpoint = self.pods.get(&petal.endpoint_id)
                .filter(|p| run.is_none_or(|r| p.node == r.node && p.model == r.model));
            let node_color = endpoint
                .map(|p| p.color)
                .or_else(|| run.map(|r| self.lookup_node_color(&r.node, &r.model, r.backend)))
                .unwrap_or(SEMANTIC_PURPLE);
            // Cross-provider children may have no pod of their own.
            let brand = endpoint
                .map(|p| p.brand)
                .or_else(|| run.map(|r| r.brand))
                .unwrap_or(EndpointBrand::Generic);
            out.push(ComputedWireGeom {
                wire_key: format!("r2::{}", petal.request_id),
                request_id: petal.request_id.clone(),
                brand,
                palette_seed: petal.order_idx,
                owner_core_key,
                is_ring2: true,
                thread_count: 1,
                node_color,
                p0_screen: p0,
                p1_screen: p1,
                p2_screen: p2,
                p3_screen: p3,
                pill_rect,
                pill_label: label,
                alpha,
                phase,
                is_selected: matches!(selection.as_ref(), Some(SwarmSelection::Wire(id)) if id == &petal.request_id),
                is_hovered: matches!(hovered, HitTarget::Wire(id) if id == &petal.request_id)
                    || matches!(hovered, HitTarget::Petal(id) if id == &petal.request_id),
            });
        }

        out
    }

    pub(super) fn hit_test(
        &self,
        camera: SwarmCamera,
        pointer_screen: Vec2,
        viewport_center: Vec2,
        wires: &[ComputedWireGeom],
    ) -> HitTarget {
        // 1. Context-anchored Tool & Verify Sparks
        for sp in self.ordered_sparks().into_iter().rev() {
            if sp.fade_t <= 0.1 {
                continue;
            }
            let sc = ease_out_cubic(sp.spawn_t).max(0.25);
            let r = camera.world_rect_to_screen(sp.pos, SPARK_SIZE * sc, viewport_center);
            if r.expand(2.0).contains(pointer_screen) {
                return HitTarget::Spark(sp.id.clone());
            }
        }
        // 1B. Glassed-out Task Orbs
        for orb in self.ordered_task_orbs().into_iter().rev() {
            if orb.fade_t <= 0.08 {
                continue;
            }
            let sc = ease_out_cubic(orb.spawn_t).max(0.25);
            let r = camera.world_rect_to_screen(orb.pos, TASK_ORB_SIZE * sc, viewport_center);
            if r.expand(3.0).contains(pointer_screen) {
                return HitTarget::TaskOrb(orb.task.id.clone());
            }
        }
        // 2. Mid-wire pills
        for w in wires.iter().rev() {
            if w.alpha > 0.15
                && w.pill_rect.is_positive()
                && w.pill_rect.expand(2.0).contains(pointer_screen)
            {
                return HitTarget::Wire(w.request_id.clone());
            }
        }
        // 3. Ring 2 Subagent Petals
        for petal in self.ordered_petals().into_iter().rev() {
            if petal.fade_t <= 0.1 {
                continue;
            }
            let sc = ease_out_cubic(petal.spawn_t).max(0.2);
            let r = camera.world_rect_to_screen(petal.pos, PETAL_SIZE * sc, viewport_center);
            if r.contains(pointer_screen) {
                return HitTarget::Petal(petal.request_id.clone());
            }
        }
        // 4. Ring 1 Endpoint Pods
        for pod in self.ordered_pods().into_iter().rev() {
            if pod.fade_t <= 0.1 {
                continue;
            }
            let sc = ease_out_cubic(pod.spawn_t).max(0.2);
            let r = camera.world_rect_to_screen(pod.pos, POD_SIZE * sc, viewport_center);
            if r.contains(pointer_screen) {
                return HitTarget::Pod(pod.id.clone());
            }
        }
        // 5. Center Core(s) — reverse iteration so topmost Core wins hit-test
        for (core_key, core_pos, _) in self.active_cores().into_iter().rev() {
            let core_rect = camera.world_rect_to_screen(core_pos, CORE_SIZE, viewport_center);
            if core_rect.contains(pointer_screen) {
                return HitTarget::Core(core_key);
            }
        }
        // 6. Cubic Bezier wire curves
        let mut best_wire: Option<(f32, String)> = None;
        for w in wires {
            if w.alpha <= 0.15 {
                continue;
            }
            let dist = point_to_cubic_bezier_dist(
                pointer_screen,
                w.p0_screen,
                w.p1_screen,
                w.p2_screen,
                w.p3_screen,
                20,
            );
            if dist <= WIRE_HIT_THRESHOLD_PT
                && best_wire.as_ref().is_none_or(|(bd, _)| dist < *bd)
            {
                best_wire = Some((dist, w.request_id.clone()));
            }
        }
        if let Some((_, rid)) = best_wire {
            return HitTarget::Wire(rid);
        }
        HitTarget::Background
    }
}

#[cfg(test)]
mod spark_ink_tests {
    use super::*;

    #[test]
    fn a_strike_keeps_the_same_action_and_vendor_streaks_on_replay() {
        let burst = |owner: &str| {
            let mut graph = SwarmGraph::default();
            let anchor = SparkAnchor::Core(owner.into());
            graph.emit_flint_burst(&anchor, vec2(200.0, 0.0), SparkKind::Tool, u64::MAX);
            graph.flint_particles.into_iter().map(|p| p.accent).collect::<Vec<_>>()
        };
        let colors = burst("codex");
        assert_eq!(colors.len(), 22);
        assert_eq!(colors, burst("codex"));
        assert_ne!(colors, burst("claude"));
        let base = SparkKind::Tool.accent_color();
        // Tool gold has little blue. A white or graphite highlight has much more.
        assert_eq!(colors.iter().filter(|c| c.b > 0.5).count(), 13);
        assert!(colors.iter().all(|c| *c != base));
        assert!(burst("unknown").iter().all(|color| *color == base));
    }

    #[test]
    fn verification_streaks_stay_red_or_green_with_multicolor_brands() {
        for i in 0..12 {
            let fail = SparkKind::VerifyFail.particle_ink(EndpointBrand::Antigravity, 1, i);
            let pass = SparkKind::VerifyPass.particle_ink(EndpointBrand::Antigravity, 1, i);
            assert!(fail.r > fail.g && fail.r > fail.b);
            assert!(pass.g > pass.r && pass.g > pass.b);
        }
    }

    #[test]
    fn every_regular_spark_fan_has_all_google_colors_in_varied_positions() {
        for kind in [SparkKind::Tool, SparkKind::Read, SparkKind::Write, SparkKind::Mcp,
            SparkKind::Skill, SparkKind::Compact]
        {
            let (count, expected) = if kind == SparkKind::Tool { (22, 13) } else { (7, 4) };
            let mut positions = HashSet::new();
            for seed in (0..32).chain([u64::MAX]) {
                for brand in [EndpointBrand::Gemini, EndpointBrand::Antigravity,
                    EndpointBrand::Model(BrandIconKey::Gemma)]
                {
                    let fan: Vec<_> = (0..count).map(|i| kind.particle_ink(brand, seed, i)).collect();
                    assert!(GOOGLE_WAVE_COLORS.iter().all(|c| fan.contains(c)));
                    let marked: Vec<_> = fan.iter().enumerate()
                        .filter_map(|(i, c)| GOOGLE_WAVE_COLORS.contains(c).then_some(i))
                        .collect();
                    assert_eq!(marked.len(), expected);
                    positions.insert(marked);
                }
            }
            assert!(positions.len() >= 8);
        }
    }

    #[test]
    fn spark_fans_keep_both_vendor_tones_and_permission_amber() {
        for brand in [EndpointBrand::OpenAi, EndpointBrand::Kimi, EndpointBrand::Anthropic,
            EndpointBrand::DeepSeek, EndpointBrand::Nous, EndpointBrand::OpenRouter,
            EndpointBrand::Mistral, EndpointBrand::Xai, EndpointBrand::Copilot,
            EndpointBrand::Model(BrandIconKey::Qwen)]
        {
            let primary = brand.vendor_color().unwrap();
            let secondary = if brand == EndpointBrand::OpenAi {
                Color::hex(0xA1A1A1)
            } else {
                brand.highlight_color(primary)
            };
            for seed in [0, 1, 247, u64::MAX] {
                let fan: Vec<_> = (0..7).map(|i| SparkKind::Read.particle_ink(brand, seed, i)).collect();
                assert!(fan.contains(&primary) && fan.contains(&secondary), "{brand:?}");
                assert_eq!(fan.iter().filter(|&&c| c == primary || c == secondary).count(), 4);
                for index in 0..7 {
                    let c = SparkKind::Permission.particle_ink(brand, seed, index);
                    assert!(c.r > c.g && c.g > c.b, "{brand:?}");
                }
            }
        }
    }

    #[test]
    fn spark_splits_inherit_the_exact_vendor_streak() {
        let mut graph = SwarmGraph::default();
        graph.emit_flint_burst(&SparkAnchor::Core("agy".into()), vec2(200.0, 0.0), SparkKind::Read, 7);
        assert_eq!(graph.flint_particles.len(), 7);
        graph.flint_particles.retain(|p| p.accent == GOOGLE_WAVE_COLORS[0]);
        assert_eq!(graph.flint_particles.len(), 1);
        graph.flint_particles[0].lifetime = 0.8;
        graph.flint_particles[0].age = 0.36;
        graph.tick(0.016, 0.0, 1.0, None, &HitTarget::Background, &mut None, &mut None);
        assert_eq!(graph.flint_particles.len(), 3);
        assert!(graph.flint_particles.iter().all(|p| p.accent == GOOGLE_WAVE_COLORS[0]));
    }
}
