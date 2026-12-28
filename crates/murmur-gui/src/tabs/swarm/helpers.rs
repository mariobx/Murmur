#![forbid(unsafe_code)]

use super::*;

pub(super) fn fnv1a_index(key: &str, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    ((hash ^ (hash >> 32)) as usize) % len
}

pub(super) fn build_replay_curl_command(run: &SwarmRun) -> String {
    let model = if !run.asked_model.trim().is_empty() {
        run.asked_model.trim()
    } else if !run.node.trim().is_empty() && !run.node.eq_ignore_ascii_case("local") {
        // Use `<node>/<model>` routing syntax
        &run.model
    } else {
        &run.model
    };
    let model_id = if !run.asked_model.trim().is_empty() {
        model.to_string()
    } else if !run.node.trim().is_empty() && !run.node.eq_ignore_ascii_case("local") {
        format!("{}/{}", run.node.trim(), run.model.trim())
    } else {
        run.model.trim().to_string()
    };
    let mut messages = Vec::new();
    if let Some(ref sys) = run.system_preview
        && !sys.trim().is_empty()
    {
        messages.push(serde_json::json!({
            "role": "system",
            "content": truncate_chars(sys.trim(), 600),
        }));
    }
    let user_prompt = if run.prompt_preview.trim().is_empty() {
        "Hello"
    } else {
        run.prompt_preview.trim()
    };
    messages.push(serde_json::json!({
        "role": "user",
        "content": truncate_chars(user_prompt, 1200),
    }));
    let payload = serde_json::json!({
        "model": model_id,
        "stream": true,
        "messages": messages,
    });
    let json_body = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string());
    let single_escaped = json_body.replace('\'', "'\\''");
    format!(
        "curl -N http://127.0.0.1:11435/v1/chat/completions \\\n  -H 'Content-Type: application/json' \\\n  -d '{single_escaped}'"
    )
}

// Canonical keys are already lowercase. Keep per-frame spark and wire lookups allocation-free.
fn brand_key(value: &str) -> std::borrow::Cow<'_, str> {
    let value = value.trim();
    if value.bytes().any(|b| b.is_ascii_uppercase()) {
        value.to_ascii_lowercase().into()
    } else {
        value.into()
    }
}

pub(super) fn infer_orchestrator_brand(name: &str) -> (EndpointBrand, Color) {
    // Project names and paired contact names can themselves contain vendor names.
    let lower = if let Some((harness, _)) = name.split_once('·') {
        brand_key(harness)
    } else if name.contains(['(', '/', ':', '—']) || name.contains(" - ") {
        split_orchestrator_id(name).0.to_ascii_lowercase().into()
    } else {
        brand_key(name)
    };
    let brand = if lower == "agy" || lower.contains("antigravity") {
        EndpointBrand::Antigravity
    } else if lower.contains("claude") || lower.contains("anthropic") {
        EndpointBrand::Anthropic
    } else if lower.contains("gemini") || lower.contains("google") {
        EndpointBrand::Gemini
    } else if lower.contains("kimi") || lower.contains("moonshot") {
        EndpointBrand::Kimi
    } else if lower.contains("nous") || lower.contains("hermes") {
        EndpointBrand::Nous
    } else if lower.contains("openrouter") {
        EndpointBrand::OpenRouter
    } else if lower.contains("chatgpt") || lower.contains("codex") || lower.contains("openai") {
        EndpointBrand::OpenAi
    } else if lower.contains("copilot") {
        EndpointBrand::Copilot
    } else if lower.contains("cursor") {
        EndpointBrand::Model(BrandIconKey::Cursor)
    } else if lower.contains("qwen") {
        EndpointBrand::Model(BrandIconKey::Qwen)
    } else if lower.contains("minimax") {
        EndpointBrand::Model(BrandIconKey::MiniMax)
    } else if lower.starts_with("glm") || lower.contains("zhipu") {
        EndpointBrand::Model(BrandIconKey::Zhipu)
    } else if lower.contains("deepseek") {
        EndpointBrand::DeepSeek
    } else if lower.contains("grok") || lower.contains("xai") {
        EndpointBrand::Xai
    } else if lower.contains("mistral") {
        EndpointBrand::Mistral
    } else {
        EndpointBrand::Generic
    };
    let color = brand.vendor_color().unwrap_or(SEMANTIC_TEAL);
    (brand, color)
}

pub(super) fn infer_endpoint_brand(
    node: &str,
    model: &str,
    backend: BackendKind,
    remote_url: Option<&str>,
    local_hostname: Option<&str>,
) -> EndpointBrand {
    let n = brand_key(node);
    let u = brand_key(remote_url.unwrap_or(""));
    let is_ide_copilot = n.contains("copilot") || u.contains("githubcopilot");

    // A directly delegated CLI keeps its own badge even if its model is from another vendor.
    match n.as_ref() {
        "antigravity-cli" | "antigravity-acp" | "agy" | "agy-cli" => return EndpointBrand::Antigravity,
        "gemini-cli-acp" | "gemini-cli" | "gemini-acp" => return EndpointBrand::Gemini,
        "kimi-acp" => return EndpointBrand::Kimi,
        "deepseek-acp" => return EndpointBrand::DeepSeek,
        "mistral-acp" => return EndpointBrand::Mistral,
        "grok-acp" => return EndpointBrand::Xai,
        "codex-cli" | "codex-acp" => return EndpointBrand::OpenAi,
        "claude-cli" | "claude-acp" | "claude-code-acp" => return EndpointBrand::Anthropic,
        "hermes-acp" | "hermes-cli" => return EndpointBrand::Nous,
        "qwen-code-acp" | "qwen-acp" => return EndpointBrand::Model(BrandIconKey::Qwen),
        "minimax-acp" => return EndpointBrand::Model(BrandIconKey::MiniMax),
        "glm-acp" => return EndpointBrand::Model(BrandIconKey::Zhipu),
        "cursor-acp" => return EndpointBrand::Model(BrandIconKey::Cursor),
        "copilot-acp" => return EndpointBrand::Copilot,
        _ => {}
    }

    // Hardware keeps its assigned node hue, even when a local model ID
    // resembles a hosted brand. Delegated CLIs above keep their own identity.
    if n == "local"
        || local_hostname.is_some_and(|h| !h.is_empty() && n.eq_ignore_ascii_case(h.trim()))
    {
        return EndpointBrand::LocalGpu;
    }
    let hardware = !matches!(backend, BackendKind::Remote)
        || u.starts_with("http://") || n.contains("colab");
    let known_provider = matches!(n.as_ref(), "nous" | "openrouter" | "together" | "fireworks"
        | "groq" | "cerebras" | "kimi" | "openai" | "anthropic" | "google"
        | "gemini" | "claude" | "copilot" | "deepseek" | "mistral" | "xai");
    // 1. Model family first: calling Claude/DeepSeek/OpenAI/Grok/Mistral/Gemini/Kimi via
    //    multi-model aggregators like Nous or OpenRouter gets that model's true vendor brand!
    // Strip the outer router label so nous/deepseek/... has the same signature
    // as deepseek/... and doesn't get identified as a Nous model.
    let family = model.trim().split_once('/')
        .filter(|(provider, _)| provider.eq_ignore_ascii_case("nous"))
        .map_or(model, |(_, model)| model);
    if (known_provider || !hardware && remote_url.is_some())
        && let Some(icon) = BrandTextureAtlas::infer_model_only(family) {
        return match icon {
            BrandIconKey::Claude => EndpointBrand::Anthropic,
            BrandIconKey::Gemini => EndpointBrand::Gemini,
            BrandIconKey::Kimi => EndpointBrand::Kimi,
            BrandIconKey::DeepSeek => EndpointBrand::DeepSeek,
            BrandIconKey::Xai => EndpointBrand::Xai,
            BrandIconKey::Mistral => EndpointBrand::Mistral,
            BrandIconKey::Nous => EndpointBrand::Nous,
            BrandIconKey::OpenAi if is_ide_copilot => EndpointBrand::Copilot,
            BrandIconKey::OpenAi if n.contains("cursor") => EndpointBrand::Model(BrandIconKey::Cursor),
            BrandIconKey::OpenAi => EndpointBrand::OpenAi,
            other => EndpointBrand::Model(other),
        };
    }

    // 2. Provider / Node / URL fallback
    let has = |word: &str| n.contains(word) || u.contains(word);
    if has("antigravity") {
        return EndpointBrand::Antigravity;
    }
    if is_ide_copilot {
        return EndpointBrand::Copilot;
    }
    if has("cursor") {
        return EndpointBrand::Model(BrandIconKey::Cursor);
    }
    if has("kimi") || has("moonshot") {
        return EndpointBrand::Kimi;
    }
    if has("anthropic") || has("claude") {
        return EndpointBrand::Anthropic;
    }
    if has("gemini") || has("google") || has("generativelanguage.googleapis") {
        return EndpointBrand::Gemini;
    }
    if has("deepseek") {
        return EndpointBrand::DeepSeek;
    }
    if has("xai") || has("x.ai") || has("grok") {
        return EndpointBrand::Xai;
    }
    if has("mistral") {
        return EndpointBrand::Mistral;
    }
    if has("nous") || has("hermes") {
        return EndpointBrand::Nous;
    }
    if has("openrouter") {
        return EndpointBrand::OpenRouter;
    }
    if has("openai") || has("codex") || has("chatgpt") {
        return EndpointBrand::OpenAi;
    }
    if n.contains("colab")
        || n.contains("runpod")
        || n.contains("tunnel")
        || n.contains("cloud")
        || u.starts_with("https://")
    {
        return EndpointBrand::CloudTunnel;
    }
    if matches!(
        backend,
        BackendKind::Unsloth
            | BackendKind::Strata
            | BackendKind::Ollama
            | BackendKind::LlamaServer
            | BackendKind::LmStudio
            | BackendKind::Vllm
            | BackendKind::Sglang
            | BackendKind::Mlx
    ) {
        return EndpointBrand::LocalGpu;
    }
    EndpointBrand::Generic
}

pub(super) fn is_local_gpu_node(node: &str, snap: &DashboardSnapshot) -> bool {
    node.eq_ignore_ascii_case("local")
        || (!snap.host.hostname.is_empty() && node.eq_ignore_ascii_case(&snap.host.hostname))
}

pub(super) fn local_gpu_memory_gb(snap: &DashboardSnapshot) -> (f64, f64) {
    let total = snap.headroom.total_gpu_pool_gb;
    if total > 0.0 {
        let used = (total - snap.headroom.available_gpu_pool_gb).max(0.0);
        return (used, total);
    }
    let vram_tot = snap.hardware.vram_total_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    let vram_used = snap.hardware.vram_used_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    (vram_used, vram_tot)
}

/// Computes the crisp 1-line micro-footer for each Endpoint Pod + whether thermal/memory
/// pressure should tint the pod's outer rim warm Apple Amber.
pub(super) fn pod_micro_footer(
    node: &str,
    brand: EndpointBrand,
    snapshot: Option<&DashboardSnapshot>,
) -> (String, bool) {
    if let Some(snap) = snapshot {
        if is_local_gpu_node(node, snap) {
            let mut parts: Vec<String> = Vec::new();
            let temp_warn = snap.hardware.gpu_temp_c.is_some_and(|t| t >= 85.0);
            if let Some(t) = snap.hardware.gpu_temp_c {
                parts.push(format!("{t:.0}°C"));
            }
            if let Some(w) = snap.hardware.gpu_power_w {
                parts.push(format!("{w:.0}W"));
            }
            let (used, total) = local_gpu_memory_gb(snap);
            let mem_warn = total > 0.0 && (used / total) >= 0.90;
            if total > 0.0 {
                parts.push(format!("{used:.0}/{total:.0}G"));
            }
            let text = if parts.is_empty() {
                "LOCAL GPU".to_string()
            } else {
                parts.join(" · ")
            };
            return (text, temp_warn || mem_warn);
        }

        if let Some(rn) = snap
            .remote_nodes
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(node))
        {
            if brand.is_cloud_vendor() || rn.url.trim().to_ascii_lowercase().starts_with("https://")
            {
                return ("CLOUD".to_string(), false);
            }
            let kind = if rn.ephemeral { "EPHEMERAL" } else { "REMOTE" };
            if rn.latency_ms > 0.0 {
                return (format!("{:.0}ms · {kind}", rn.latency_ms), false);
            }
            return (kind.to_string(), false);
        }
    }

    if brand.is_cloud_vendor() {
        return ("CLOUD".to_string(), false);
    }
    if node.eq_ignore_ascii_case("local") {
        return ("LOCAL GPU".to_string(), false);
    }
    if brand == EndpointBrand::CloudTunnel {
        return ("EPHEMERAL".to_string(), false);
    }
    ("REMOTE GPU".to_string(), false)
}

pub(super) fn tps_particle_kinematics(phase: SwarmPhase, effective_tps: f64) -> (f32, f32, f32, usize) {
    let tps = effective_tps.max(0.0) as f32;
    let speed = (0.75 + (tps / 32.0).powf(0.82)).clamp(0.85, 4.6);
    let norm = ((speed - 0.85) / (4.6 - 0.85)).clamp(0.0, 1.0);
    match phase {
        SwarmPhase::Prompting => {
            let p_speed = speed.max(1.65);
            (4.8 + norm * 4.2, p_speed, 4.6 + norm * 0.8, 9)
        }
        SwarmPhase::Thinking | SwarmPhase::Streaming | SwarmPhase::ToolCalling => {
            let rate = 3.2 + norm * 8.8;
            let size = 4.0 + norm * 1.1;
            let cap = (5.0 + norm * 9.0).round() as usize;
            (rate, speed, size, cap.clamp(5, 14))
        }
        SwarmPhase::Done | SwarmPhase::Error => (0.0, 0.85, 3.5, 0),
    }
}


pub(super) fn draw_google_wave_ring(
    p: &mut Painter<'_>,
    center: Vec2,
    radius: f32,
    width: f32,
    phase_rad: f32,
    alpha: f32,
) {
    let seg = TAU * 0.25;
    for i in 0..4 {
        let start = phase_rad + i as f32 * seg;
        let c0 = GOOGLE_WAVE_COLORS[i];
        let c1 = GOOGLE_WAVE_COLORS[(i + 1) % 4];
        p.arc(
            center,
            radius,
            width * 2.3,
            start,
            seg + 0.02,
            c0.alpha(0.18 * alpha),
            c1.alpha(0.18 * alpha),
        );
        p.arc(
            center,
            radius,
            width,
            start,
            seg + 0.015,
            c0.lerp(Color::WHITE, 0.10).alpha(0.92 * alpha),
            c1.lerp(Color::WHITE, 0.10).alpha(0.92 * alpha),
        );
    }
}

/// Extracts a real tool/function name from a streaming or non-streaming `ToolCall` chunk
/// while ignoring continuation JSON argument fragments (like `"{\"path\":"` or `"\"foo\"}"`).
pub(super) fn extract_new_tool_call_name(text: &str, buf_was_empty: bool) -> Option<String> {
    let first = text.trim().lines().next()?.trim();
    if first.is_empty() {
        return None;
    }
    let candidate = if let Some((before, _)) = first.split_once('(') {
        before.trim()
    } else if buf_was_empty {
        first.split_whitespace().next().unwrap_or("")
    } else {
        return None;
    };
    if candidate.is_empty() {
        return None;
    }
    let mut chars = candidate.chars();
    let first_ch = chars.next()?;
    if !(first_ch.is_ascii_alphabetic() || first_ch == '_') {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':')) {
        return None;
    }
    // Keep the transport prefix until classification, including on streamed calls.
    Some(truncate_chars(candidate, 128))
}

/// Classify the reported operation, never arbitrary words in a prompt or tool result.
pub(super) fn activity_kind(tool: &str, detail: &str) -> SparkKind {
    let name = tool.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
    let is_skill_file = |path: &str| {
        let path = path.trim_matches(|c: char| c.is_whitespace() || matches!(c, '"' | ')') || c == char::from(39));
        path.rsplit(['/', char::from(92)]).next() == Some("SKILL.md")
    };
    match name.as_str() {
        "call_mcp_tool" | "mcp" => SparkKind::Mcp,
        n if n.starts_with("mcp:") || n.starts_with("mcp__") => SparkKind::Mcp,
        "skill" | "load_skill" | "use_skill" | "read_skill" => SparkKind::Skill,
        "read" | "read_file" | "view_file" | "open_file" | "readfile" => {
            if is_skill_file(detail) { SparkKind::Skill } else { SparkKind::Read }
        }
        "bash" | "shell" | "run_command" | "exec_command"
            if detail.strip_prefix("cat ").is_some_and(|s| !s.contains([';', '|', '&', '>']) && is_skill_file(s)) =>
            SparkKind::Skill,
        "edit" | "write" | "write_file" | "edit_file" | "write_to_file" | "apply_patch"
        | "multiedit" | "replace_file_content" | "multi_replace_file_content" => SparkKind::Write,
        "precompact" | "context_compaction" | "compact_context" => SparkKind::Compact,
        "permission_request" | "request_permission" => SparkKind::Permission,
        _ => SparkKind::Tool,
    }
}

pub(super) fn format_tool_spark_label(fn_name: &str) -> String {
    let lower = fn_name.to_ascii_lowercase();
    let sym = if lower.contains("read")
        || lower.contains("view")
        || lower.contains("grep")
        || lower.contains("glob")
        || lower.contains("search")
        || lower.contains("find")
        || lower.contains("list")
        || lower.contains("fetch")
        || lower.contains("inspect")
    {
        '⌕'
    } else if lower.contains("edit")
        || lower.contains("write")
        || lower.contains("patch")
        || lower.contains("replace")
        || lower.contains("create")
    {
        '✎'
    } else if lower.contains("bash")
        || lower.contains("shell")
        || lower.contains("cmd")
        || lower.contains("command")
        || lower.contains("exec")
        || lower.contains("run")
        || lower.contains("test")
        || lower.contains("build")
        || lower.contains("cargo")
        || lower.contains("git")
        || lower.contains("pytest")
        || lower.contains("ruff")
        || lower.contains("python")
        || lower.contains("node")
        || lower.contains("npm")
    {
        '⌘'
    } else {
        '⚙'
    };
    let short_name = if let Some(rest) = fn_name.strip_prefix("mcp:") {
        rest.to_string()
    } else if let Some(rest) = fn_name.strip_prefix("mcp__") {
        rest.replace("__", ".")
    } else {
        fn_name.to_string()
    };
    format!("{sym} {}", truncate_chars(&short_name, 13))
}

pub(super) fn swarm_card_glass_material(
    base: Material,
    accent: AccentPreset,
    reduce_transparency: bool,
) -> Material {
    let mut m = base;
    m.refraction = 19.0;
    m.depth = 15.0;
    m.outer_refraction = 3.2;
    m.outer_depth = 4.0;
    m.shadow = 0.44;
    m.shadow_radius = 22.0;
    m.shadow_y = 8.0;
    m.inner_glow = 0.20;
    m.light_spill = 0.26;
    if reduce_transparency {
        m.dispersion = 0.0;
        m.tint = Some(BG_SURFACE.alpha(0.95));
    } else {
        m.blur = base.blur.clamp(13.0, 26.0);
        m.rim = 0.62;
        m.rim_width = 0.95;
        m.rim_base = 0.34;
        m.dispersion = if accent.is_monochrome() { 0.035 } else { 0.065 };
        m.tint = Some(BG_SURFACE.alpha(if accent.is_monochrome() {
            0.75
        } else {
            0.70
        }));
    }
    m
}

pub(super) fn swarm_pill_glass_material(base: Material, reduce_transparency: bool) -> Material {
    let mut m = base;
    m.refraction = 12.5;
    m.depth = 8.5;
    m.shadow = 0.34;
    m.shadow_radius = 11.0;
    m.shadow_y = 3.5;
    m.rim = 0.58;
    m.rim_width = 0.9;
    m.rim_base = 0.32;
    if reduce_transparency {
        m.dispersion = 0.0;
        m.tint = Some(BG_ELEVATED.alpha(0.95));
    } else {
        m.blur = 11.0;
        m.dispersion = 0.03;
        m.tint = Some(BG_ELEVATED.alpha(0.78));
    }
    m
}

pub(super) fn phase_primary_color(phase: SwarmPhase, accent: AccentPreset) -> Color {
    match phase {
        SwarmPhase::Prompting => match accent {
            AccentPreset::ProMonochrome => SEMANTIC_TEAL,
            AccentPreset::AppleBlue => SEMANTIC_BLUE.lerp(SEMANTIC_TEAL, 0.45),
            AccentPreset::NocturnalAmber => SEMANTIC_AMBER,
            AccentPreset::NocturnalCrimson => DOT_WARN,
        },
        SwarmPhase::Thinking => SEMANTIC_PURPLE,
        SwarmPhase::Streaming => DOT_OK,
        SwarmPhase::ToolCalling => SEMANTIC_TEAL,
        SwarmPhase::Done => DOT_OK.alpha(0.75),
        SwarmPhase::Error => DOT_BAD,
    }
}

pub(super) fn pod_key_for_core(owner_core_key: &str, node: &str, model: &str) -> String {
    format!(
        "{}::{}::{}",
        owner_core_key.trim().to_ascii_lowercase(),
        node.trim().to_ascii_lowercase(),
        model.trim()
    )
}

pub(super) fn ring1_angle(index: usize, count: usize) -> f32 {
    // Keep Pod 0 anchored stably in the upper-right quadrant across 1 -> 2 -> 3 -> 4+ pods
    // so adding a second endpoint never flips Pod 0 (or its petals) 180 deg across the Core.
    match count {
        0 | 1 => -0.22,
        2 => {
            if index == 0 {
                -0.18
            } else {
                PI - 0.18
            }
        }
        3 => match index {
            0 => -PI / 6.0,
            1 => -5.0 * PI / 6.0,
            _ => FRAC_PI_2,
        },
        _ => -FRAC_PI_2 + (PI / count as f32) + (index as f32) * (TAU / count as f32),
    }
}

pub(super) fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

#[allow(dead_code)]
pub(super) fn rect_rim_port(center: Vec2, size: Vec2, target: Vec2) -> (Vec2, Vec2) {
    rounded_rect_rim_port(center, size, 0.0, target)
}

pub(super) fn rounded_rect_rim_port(
    center: Vec2,
    size: Vec2,
    corner_radius: f32,
    target: Vec2,
) -> (Vec2, Vec2) {
    let d = target - center;
    let half = size * 0.5;
    let min_half = half.x.min(half.y).max(0.0);
    let r = corner_radius.clamp(0.0, min_half);
    let d_len = d.length();
    if d_len < 1e-4 {
        return (center + vec2(half.x, 0.0), vec2(1.0, 0.0));
    }
    let dir = d / d_len;

    // Exact circle fast path (e.g. circular Orchestrator Core or Capsule with equal half-axes).
    if (half.x - half.y).abs() < 1e-3 && r >= min_half - 1e-3 {
        return (center + dir * r, dir);
    }

    let tx = if dir.x.abs() > 1e-5 {
        half.x / dir.x.abs()
    } else {
        f32::MAX
    };
    let ty = if dir.y.abs() > 1e-5 {
        half.y / dir.y.abs()
    } else {
        f32::MAX
    };
    let t_rect = tx.min(ty);
    let rect_pt = dir * t_rect;

    if r <= 1e-4 {
        let normal = if tx < ty {
            vec2(dir.x.signum(), 0.0)
        } else {
            vec2(0.0, dir.y.signum())
        };
        let blended = (normal * 0.55 + dir * 0.45).normalized();
        return (center + rect_pt, blended);
    }

    let inner = vec2((half.x - r).max(0.0), (half.y - r).max(0.0));
    if rect_pt.x.abs() <= inner.x || rect_pt.y.abs() <= inner.y {
        let normal = if tx < ty {
            vec2(dir.x.signum(), 0.0)
        } else {
            vec2(0.0, dir.y.signum())
        };
        let blended = (normal * 0.55 + dir * 0.45).normalized();
        return (center + rect_pt, blended);
    }

    let c = vec2(dir.x.signum() * inner.x, dir.y.signum() * inner.y);
    let proj = dir.dot(c);
    let c_len_sq = c.dot(c);
    let disc = (proj * proj - (c_len_sq - r * r)).max(0.0);
    let t_arc = proj + disc.sqrt();
    let pt_local = dir * t_arc;
    let arc_normal = (pt_local - c).normalized();
    let blended = (arc_normal * 0.55 + dir * 0.45).normalized();
    (center + pt_local, blended)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compute_wire_bezier_world(
    from_center: Vec2,
    from_size: Vec2,
    from_corner_radius: f32,
    to_center: Vec2,
    to_size: Vec2,
    to_corner_radius: f32,
    is_ring2: bool,
    sway_sign: f32,
) -> (Vec2, Vec2, Vec2, Vec2) {
    let (raw_p0, n0) =
        rounded_rect_rim_port(from_center, from_size, from_corner_radius, to_center);
    let (raw_p3, n3) =
        rounded_rect_rim_port(to_center, to_size, to_corner_radius, from_center);
    // Seat wire endpoints 1.5px inside the rim so Pass-2 under-card conduits never show an air gap.
    let d0 = (to_center - from_center).normalized();
    let p0 = raw_p0 - d0 * 1.5;
    let p3 = raw_p3 + d0 * 1.5;
    let span = (p3 - p0).length();
    let tangent = if is_ring2 {
        (span * 0.38).clamp(28.0, 96.0)
    } else {
        (span * 0.36).clamp(40.0, 136.0)
    };
    let dir = (p3 - p0).normalized();
    let perp = vec2(-dir.y, dir.x);
    let sway = (span * 0.065).clamp(6.0, 18.0) * sway_sign;

    let p1 = p0 + n0 * tangent + perp * sway;
    let p2 = p3 + n3 * tangent + perp * sway;
    (p0, p1, p2, p3)
}

pub(super) fn cubic_bezier(p0: Vec2, p1: Vec2, p2: Vec2, p3: Vec2, t: f32) -> Vec2 {
    let u = 1.0 - t;
    let tt = t * t;
    let uu = u * u;
    let uuu = uu * u;
    let ttt = tt * t;
    p0 * uuu + p1 * (3.0 * uu * t) + p2 * (3.0 * u * tt) + p3 * ttt
}

pub(super) fn point_to_segment_dist(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let ab = b - a;
    let len_sq = ab.dot(ab);
    if len_sq < 1e-6 {
        return (p - a).length();
    }
    let t = ((p - a).dot(ab) / len_sq).clamp(0.0, 1.0);
    (p - (a + ab * t)).length()
}

pub(super) fn point_to_cubic_bezier_dist(
    p: Vec2,
    p0: Vec2,
    p1: Vec2,
    p2: Vec2,
    p3: Vec2,
    samples: usize,
) -> f32 {
    let n = samples.max(4);
    let mut prev = p0;
    let mut best = f32::MAX;
    for i in 1..=n {
        let t = i as f32 / n as f32;
        let cur = cubic_bezier(p0, p1, p2, p3, t);
        best = best.min(point_to_segment_dist(p, prev, cur));
        prev = cur;
    }
    best
}

pub(super) fn format_wire_pill_label(run: Option<&SwarmRun>) -> String {
    let Some(r) = run else {
        return "idle".to_string();
    };
    let prefix = r
        .task_type
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, 8));

    match r.phase {
        SwarmPhase::Prompting => match prefix {
            Some(p) => format!("{p} · prompt…"),
            None => "prompting…".to_string(),
        },
        SwarmPhase::Thinking => match prefix {
            Some(p) if r.effective_tps() > 0.0 => format!("{p} · think {:.0}", r.effective_tps()),
            Some(p) => format!("{p} · think…"),
            None => "thinking…".to_string(),
        },
        SwarmPhase::Streaming => {
            let spd = run_speed_label(r);
            match prefix {
                Some(p) => format!("{p} · {spd}"),
                None => spd,
            }
        }
        SwarmPhase::ToolCalling => match prefix {
            Some(p) => format!("{p} · tool"),
            None => "tool call".to_string(),
        },
        SwarmPhase::Done => {
            let secs = r.effective_latency_ms() / 1000.0;
            if secs >= 0.1 {
                format!("done · {secs:.1}s")
            } else {
                "done".to_string()
            }
        }
        SwarmPhase::Error => {
            if r.status_code > 0 {
                format!("err {}", r.status_code)
            } else {
                "error".to_string()
            }
        }
    }
}

pub(super) fn format_compact_tps(tps: f64) -> String {
    if tps <= 0.0 || !tps.is_finite() {
        "—".to_string()
    } else if tps >= 100.0 {
        format!("{tps:.0} t/s")
    } else {
        format!("{tps:.1} t/s")
    }
}

pub(super) fn run_speed_label(run: &SwarmRun) -> String {
    let tps = run.effective_tps();
    let label = format_compact_tps(tps);
    if tps > 0.0 && !(run.decode_tps.is_finite() && run.decode_tps > 0.0) {
        format!("~{label}")
    } else {
        label
    }
}

pub(super) fn private_elapsed(run: &SwarmRun) -> String {
    let ms = if run.phase.is_terminal() {
        run.effective_latency_ms()
    } else {
        // Include time before the GUI connected to this local request.
        (chrono::Utc::now().timestamp_millis().saturating_sub(run.started_at_ms).max(0) as f64)
            .max(run.started_instant.elapsed().as_secs_f64() * 1000.0)
    };
    format!("{:.1}s", ms / 1000.0)
}

pub(super) fn private_status(run: &SwarmRun) -> String {
    match run.phase {
        SwarmPhase::Error => "Request interrupted".into(),
        SwarmPhase::Done => "Reply sent".into(),
        _ if run.private_chunks > 0 => format!("{} response chunk{}", run.private_chunks,
            if run.private_chunks == 1 { "" } else { "s" }),
        _ => "Awaiting reply".into(),
    }
}

pub(super) fn output_placeholder(run: &SwarmRun) -> &str {
    match run.phase {
        SwarmPhase::Done => "No output text was shared.",
        SwarmPhase::Error => run.error.as_deref().unwrap_or("Request failed."),
        SwarmPhase::ToolCalling => "Tool call in progress.",
        SwarmPhase::Thinking => "Waiting for output while the agent reasons.",
        _ if !run.streaming => "Waiting for the final response.",
        _ => "No output text yet. Some agents share only a final response.",
    }
}

pub(super) fn format_compact_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// A Thisbe core without counts must still be distinct from a host core.
pub(super) struct PeerCapacity(Option<murmur_core::PeerAccess>);

impl PeerCapacity {
    pub(super) fn nodes(&self) -> usize {
        self.0.map_or(0, |access| usize::from(access.nodes))
    }

    pub(super) fn incoming_label(access: murmur_core::PeerAccess) -> String {
        format!("In  {}", Self(Some(access)).label())
    }

    pub(super) fn outgoing_label(&self) -> String {
        if self.0.is_some() { format!("Out  {}", self.label()) } else { self.label() }
    }

    pub(super) fn label(&self) -> String {
        let Some(murmur_core::PeerAccess { nodes, models }) = self.0 else {
            return "Thisbe peer".into();
        };
        let node = if nodes == 1 { "node" } else { "nodes" };
        let model = if models == 1 { "model" } else { "models" };
        format!("{nodes} {node} · {models} {model}")
    }
}

/// Use the requesting side's grant only for an owner-side Thisbe core.
/// A borrower has Thisbe as its *node*, under its ordinary orchestrator.
/// Concurrent projects can share a display name. Never sum their counts,
/// reuse a completed grant, or assume the host fleet when counts are absent.
pub(super) fn peer_capacity(graph: &SwarmGraph, core_key: &str) -> Option<PeerCapacity> {
    if !murmur_core::swarm::is_thisbe_peer(core_key) {
        return None;
    }
    let mut active = graph.runs.values()
        .filter(|r| !r.phase.is_terminal()
            && SwarmGraph::normalize_orch_key(&r.orchestrator) == core_key)
        .map(|r| r.peer_access);
    // Idle cards describe available grants across projects. Active cards
    // use the narrower scope reported by the current dispatch.
    let Some(first) = active.next() else {
        return Some(PeerCapacity(graph.presence.capacity(core_key)));
    };
    let counts = first.filter(|access| {
        access.nodes > 0 && access.models > 0 && active.all(|other| other == Some(*access))
    });
    Some(PeerCapacity(counts))
}

/// A connection to the dashboard says nothing about local inference engines.
/// Prefer primary-model counts from backend probes when available.
pub(super) fn local_fleet_status(snap: &DashboardSnapshot) -> (bool, &'static str) {
    let (online, models) = if !snap.backends.is_empty() {
        (
            snap.backends.values().any(|b| b.online),
            snap.backends.values().any(|b| b.online && b.models > 0),
        )
    } else if !snap.local_engines.is_empty() {
        (
            snap.local_engines.iter().any(|e| e.online),
            snap.local_engines.iter().any(|e| e.online && !e.models.is_empty()),
        )
    } else {
        return (false, "Unknown");
    };
    (online, if !online { "Offline" } else if models { "Ready" } else { "No models" })
}

pub(super) fn count_online_nodes(snapshot: Option<&DashboardSnapshot>, connected: bool) -> usize {
    let Some(snap) = snapshot.filter(|_| connected) else {
        return 0;
    };
    let local = usize::from(local_fleet_status(snap).0);
    let remotes = snap.remote_nodes.iter().filter(|n| n.online).count();
    local + remotes
}

pub(super) fn lookup_node_health_summary(
    node: &str,
    brand: EndpointBrand,
    snapshot: Option<&DashboardSnapshot>,
    connected: bool,
) -> (String, Color) {
    let Some(snap) = snapshot else {
        return ("UNKNOWN".to_string(), DOT_IDLE);
    };
    if !connected {
        return ("UNCONFIRMED".to_string(), DOT_WARN);
    }
    if is_local_gpu_node(node, snap) {
        let (_, status) = local_fleet_status(snap);
        let (used, total) = local_gpu_memory_gb(snap);
        return match status {
            "Ready" if total > 0.0 => (format!("ONLINE · {used:.0}/{total:.0}G"), DOT_OK),
            "Ready" => ("ONLINE".to_string(), DOT_OK),
            "No models" => ("ONLINE · NO MODELS".to_string(), DOT_WARN),
            "Offline" => ("OFFLINE".to_string(), DOT_BAD),
            _ => ("UNKNOWN".to_string(), DOT_IDLE),
        };
    }
    let Some(rn) = snap.remote_nodes.iter().find(|r| r.name.trim().eq_ignore_ascii_case(node)) else {
        return ("UNKNOWN".to_string(), DOT_IDLE);
    };
    if !rn.online {
        let color = match rn.health_label() {
            "Offline" => DOT_BAD,
            "Unconfirmed" => DOT_WARN,
            _ => DOT_IDLE,
        };
        return (rn.health_label().to_ascii_uppercase(), color);
    }
    if rn.models.is_empty() {
        return ("ONLINE · NO MODELS".to_string(), DOT_WARN);
    }
    let ping = if rn.latency_ms > 0.0 {
        format!("ONLINE · {:.0}ms", rn.latency_ms)
    } else {
        "ONLINE".to_string()
    };
    (ping, brand.vendor_color().unwrap_or(DOT_OK))
}

pub(super) fn append_bounded_tail(buf: &mut String, addition: &str, max_bytes: usize) {
    buf.push_str(addition);
    if buf.len() <= max_bytes {
        return;
    }
    let excess = buf.len() - max_bytes;
    let mut cut = excess;
    while cut < buf.len() && !buf.is_char_boundary(cut) {
        cut += 1;
    }
    if let Some(rel_nl) = buf[cut..].bytes().take(192).position(|b| b == b'\n') {
        cut += rel_nl + 1;
    }
    buf.drain(..cut);
}

pub(super) fn tail_str(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

pub(super) fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn run_rolling_preview(
    run: Option<&SwarmRun>,
    max_lines: usize,
    max_chars_per_line: usize,
) -> (Vec<String>, Color) {
    let Some(r) = run else {
        return (vec!["Idle".to_string()], TEXT_MUTED);
    };
    if presence::is_private_worker(r) {
        let label = format!("{}\n{}", r.orchestrator, private_status(r));
        return (extract_rolling_lines(&label, max_lines, max_chars_per_line, false),
            if r.phase == SwarmPhase::Error { DOT_BAD } else { SEMANTIC_TEAL });
    }
    if let Some(ref err) = r.error
        && !err.trim().is_empty()
    {
        return (
            extract_rolling_lines(err, max_lines, max_chars_per_line, false),
            DOT_BAD,
        );
    }
    match r.phase {
        SwarmPhase::Thinking => {
            if !r.thinking_buf.trim().is_empty() {
                return (
                    extract_rolling_lines(&r.thinking_buf, max_lines, max_chars_per_line, true),
                    SWARM_THINK_INK,
                );
            }
        }
        SwarmPhase::ToolCalling => {
            if !r.tool_buf.trim().is_empty() {
                return (
                    extract_rolling_lines(&r.tool_buf, max_lines, max_chars_per_line, true),
                    SWARM_TOOL_INK,
                );
            }
        }
        SwarmPhase::Prompting => {
            if !r.prompt_preview.trim().is_empty() {
                return (
                    extract_rolling_lines(&r.prompt_preview, max_lines, max_chars_per_line, false),
                    TEXT_SECONDARY,
                );
            }
            return (vec!["Dispatching prompt…".to_string()], TEXT_SECONDARY);
        }
        SwarmPhase::Streaming | SwarmPhase::Done | SwarmPhase::Error => {}
    }

    if !r.output_buf.trim().is_empty() {
        return (
            extract_rolling_lines(&r.output_buf, max_lines, max_chars_per_line, true),
            SWARM_OUTPUT_INK,
        );
    }
    if !r.thinking_buf.trim().is_empty() {
        return (
            extract_rolling_lines(&r.thinking_buf, max_lines, max_chars_per_line, true),
            SWARM_THINK_INK,
        );
    }
    if !r.tool_buf.trim().is_empty() {
        return (
            extract_rolling_lines(&r.tool_buf, max_lines, max_chars_per_line, true),
            SWARM_TOOL_INK,
        );
    }
    if r.phase.is_terminal() {
        return (
            extract_rolling_lines(output_placeholder(r), max_lines, max_chars_per_line, false),
            TEXT_MUTED,
        );
    }
    if !r.prompt_preview.trim().is_empty() {
        return (
            extract_rolling_lines(&r.prompt_preview, max_lines, max_chars_per_line, false),
            TEXT_SECONDARY,
        );
    }
    (vec![truncate_utf8(r.phase.label(), 24)], TEXT_MUTED)
}

/// Word-boundary-aware line extractor for live pod & petal preview boxes.
/// Avoids chopping short words mid-letter (e.g. `"passed i" / "n 0.03s."`), snapping cleanly
/// on whitespace while only hard-breaking single tokens wider than `max_chars`.
pub(super) fn extract_rolling_lines(
    text: &str,
    max_lines: usize,
    max_chars: usize,
    from_tail: bool,
) -> Vec<String> {
    if max_lines == 0 || max_chars == 0 {
        return Vec::new();
    }
    let slice = if from_tail {
        let raw_tail = tail_str(text, 1024);
        // If `tail_str` cut mid-word on a very long buffer, advance to the next clean boundary.
        if raw_tail.len() < text.len() {
            if let Some(pos) = raw_tail.find(|c: char| c.is_whitespace()) {
                raw_tail[pos..].trim_start()
            } else {
                raw_tail
            }
        } else {
            raw_tail
        }
    } else {
        let end = text.len().min(1024);
        let mut safe_end = end;
        while safe_end > 0 && !text.is_char_boundary(safe_end) {
            safe_end -= 1;
        }
        &text[..safe_end]
    };

    let mut wrapped: Vec<String> = Vec::new();
    for raw in slice.lines() {
        let trimmed = raw.trim_end_matches('\r');
        if trimmed.trim().is_empty() {
            continue;
        }
        let indent_len = trimmed.chars().take_while(|c| *c == ' ').count().min(2);
        let mut cur = " ".repeat(indent_len);
        let mut cur_len = indent_len;

        for word in trimmed.split_whitespace() {
            let wlen = word.chars().count();
            if cur_len > indent_len && cur_len + 1 + wlen <= max_chars {
                cur.push(' ');
                cur.push_str(word);
                cur_len += 1 + wlen;
            } else if cur_len == indent_len && cur_len + wlen <= max_chars {
                cur.push_str(word);
                cur_len += wlen;
            } else {
                if cur_len > indent_len {
                    wrapped.push(std::mem::take(&mut cur));
                    cur_len = 0;
                }
                if wlen <= max_chars {
                    cur.push_str(word);
                    cur_len = wlen;
                } else {
                    // Only hard-break single tokens longer than the entire box width.
                    for ch in word.chars() {
                        if cur_len >= max_chars {
                            wrapped.push(std::mem::take(&mut cur));
                            cur_len = 0;
                        }
                        cur.push(ch);
                        cur_len += 1;
                    }
                }
            }
        }
        if !cur.trim().is_empty() {
            wrapped.push(cur);
        }
    }

    if wrapped.is_empty() {
        vec!["…".to_string()]
    } else if from_tail && wrapped.len() > max_lines {
        wrapped.split_off(wrapped.len() - max_lines)
    } else {
        wrapped.truncate(max_lines);
        wrapped
    }
}

/// Extracts a concise human-readable subagent/thread badge from colon- or path-delimited
/// agent identifiers (e.g. `"local-coder:code:test_crash_clusterer.py"` -> `"test_crash_cl…"`).
pub(super) fn short_agent_badge(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let tail = trimmed
        .rsplit(':')
        .find(|seg| !seg.trim().is_empty())
        .unwrap_or(trimmed)
        .trim();
    let basename = tail
        .rsplit(['/', '\\'])
        .find(|seg| !seg.trim().is_empty())
        .unwrap_or(tail)
        .trim();
    truncate_chars(basename, max_chars)
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

