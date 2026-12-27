#![forbid(unsafe_code)]

use std::collections::HashMap;

use murmur_core::BackendKind;
use rust_glass::Painter;
use rust_glass::prelude::*;

use crate::theme::BG_BLACK;

/// Official full-color dark-mode AI vendor, model family, engine, and orchestrator brand icons
/// bundled offline (43 crisp 64x64 RGBA PNGs from MIT-licensed `@lobehub/icons` + official assets).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BrandIconKey {
    // Orchestrators & Frontier Cloud Vendors
    Antigravity,
    Claude,
    Gemini,
    Colab,
    Vertex,
    OpenAi,
    Kimi,
    Nous,
    OpenRouter,
    DeepSeek,
    Groq,
    Xai,
    Mistral,
    Together,
    Fireworks,
    Cerebras,
    Cursor,
    Copilot,
    // Local Engines & Hubs
    Ollama,
    LmStudio,
    Vllm,
    HuggingFace,
    // Open-Weight & Model Family Companies (works through Nous, OpenRouter, or local GPUs!)
    Qwen,
    Meta,
    Gemma,
    Nvidia,
    Zhipu,
    MiniMax,
    Cohere,
    Perplexity,
    Ibm,
    Microsoft,
    StepFun,
    ByteDance,
    Yi,
    Nova,
    InternLm,
    Liquid,
    Ai2,
    Flux,
    Ai21,
    Baichuan,
    Inflection,
}

impl BrandIconKey {
    /// Signature Apple Dark OLED accent color for each model family / vendor brand.
    pub fn signature_color(self) -> Option<Color> {
        match self {
            Self::Antigravity => Some(Color::hex(0x4285F4)),
            Self::Claude => Some(Color::hex(0xEA723D)),
            Self::Gemini => Some(Color::hex(0x4E8CFF)),
            Self::Gemma => Some(Color::hex(0x60A5FA)),
            Self::Colab => Some(Color::hex(0xF9AB00)),
            Self::Vertex => Some(Color::hex(0x4285F4)),
            Self::OpenAi => Some(Color::WHITE),
            Self::Kimi => Some(Color::hex(0x2563EB)),
            Self::Nous => Some(Color::hex(0xF59E0B)),
            Self::OpenRouter => Some(Color::hex(0x6366F1)),
            Self::DeepSeek => Some(Color::hex(0x4D6BFE)),
            Self::Groq => Some(Color::hex(0xF55036)),
            Self::Xai => Some(Color::hex(0xE4E4E7)),
            Self::Mistral => Some(Color::hex(0xFF7000)),
            Self::Together => Some(Color::hex(0x38BDF8)),
            Self::Fireworks => Some(Color::hex(0xA855F7)),
            Self::Cerebras => Some(Color::hex(0xF97316)),
            Self::Cursor => Some(Color::hex(0x38BDF8)),
            Self::Copilot => Some(Color::hex(0x58A6FF)),
            Self::Qwen => Some(Color::hex(0x7C6BFF)),
            Self::Meta => Some(Color::hex(0x0A84FF)),
            Self::Nvidia => Some(Color::hex(0x76B900)),
            Self::Zhipu => Some(Color::hex(0x3B82F6)),
            Self::MiniMax => Some(Color::hex(0xFF4D6D)),
            Self::Cohere => Some(Color::hex(0xD98BF0)),
            Self::Perplexity => Some(Color::hex(0x22D3EE)),
            Self::Ibm => Some(Color::hex(0x60A5FA)),
            Self::Microsoft => Some(Color::hex(0x38BDF8)),
            Self::StepFun => Some(Color::hex(0x2563EB)),
            Self::ByteDance => Some(Color::hex(0x34D399)),
            Self::Yi => Some(Color::hex(0x30D158)),
            Self::Nova => Some(Color::hex(0xC084FC)),
            Self::InternLm => Some(Color::hex(0x94A3B8)),
            Self::Liquid => Some(Color::hex(0xE2E8F0)),
            Self::Ai2 => Some(Color::hex(0xF43F8E)),
            Self::Flux => Some(Color::hex(0xE4E4E7)),
            Self::Ai21 => Some(Color::hex(0xF472B6)),
            Self::Baichuan => Some(Color::hex(0xFB923C)),
            Self::Inflection => Some(Color::hex(0x34D399)),
            Self::Ollama | Self::LmStudio | Self::Vllm | Self::HuggingFace => None,
        }
    }
}

const BRAND_PNGS: &[(BrandIconKey, &[u8])] = &[
    (
        BrandIconKey::Antigravity,
        include_bytes!("../../../assets/brands/antigravity.png"),
    ),
    (
        BrandIconKey::Claude,
        include_bytes!("../../../assets/brands/claude.png"),
    ),
    (
        BrandIconKey::Gemini,
        include_bytes!("../../../assets/brands/gemini.png"),
    ),
    (
        BrandIconKey::Colab,
        include_bytes!("../../../assets/brands/colab.png"),
    ),
    (
        BrandIconKey::Vertex,
        include_bytes!("../../../assets/brands/vertex.png"),
    ),
    (
        BrandIconKey::OpenAi,
        include_bytes!("../../../assets/brands/openai.png"),
    ),
    (
        BrandIconKey::Kimi,
        include_bytes!("../../../assets/brands/kimi.png"),
    ),
    (
        BrandIconKey::Nous,
        include_bytes!("../../../assets/brands/nous.png"),
    ),
    (
        BrandIconKey::OpenRouter,
        include_bytes!("../../../assets/brands/openrouter.png"),
    ),
    (
        BrandIconKey::DeepSeek,
        include_bytes!("../../../assets/brands/deepseek.png"),
    ),
    (
        BrandIconKey::Groq,
        include_bytes!("../../../assets/brands/groq.png"),
    ),
    (
        BrandIconKey::Xai,
        include_bytes!("../../../assets/brands/xai.png"),
    ),
    (
        BrandIconKey::Mistral,
        include_bytes!("../../../assets/brands/mistral.png"),
    ),
    (
        BrandIconKey::Together,
        include_bytes!("../../../assets/brands/together.png"),
    ),
    (
        BrandIconKey::Fireworks,
        include_bytes!("../../../assets/brands/fireworks.png"),
    ),
    (
        BrandIconKey::Cerebras,
        include_bytes!("../../../assets/brands/cerebras.png"),
    ),
    (
        BrandIconKey::Cursor,
        include_bytes!("../../../assets/brands/cursor.png"),
    ),
    (
        BrandIconKey::Copilot,
        include_bytes!("../../../assets/brands/copilot.png"),
    ),
    (
        BrandIconKey::Ollama,
        include_bytes!("../../../assets/brands/ollama.png"),
    ),
    (
        BrandIconKey::LmStudio,
        include_bytes!("../../../assets/brands/lmstudio.png"),
    ),
    (
        BrandIconKey::Vllm,
        include_bytes!("../../../assets/brands/vllm.png"),
    ),
    (
        BrandIconKey::HuggingFace,
        include_bytes!("../../../assets/brands/huggingface.png"),
    ),
    (
        BrandIconKey::Qwen,
        include_bytes!("../../../assets/brands/qwen.png"),
    ),
    (
        BrandIconKey::Meta,
        include_bytes!("../../../assets/brands/meta.png"),
    ),
    (
        BrandIconKey::Gemma,
        include_bytes!("../../../assets/brands/gemma.png"),
    ),
    (
        BrandIconKey::Nvidia,
        include_bytes!("../../../assets/brands/nvidia.png"),
    ),
    (
        BrandIconKey::Zhipu,
        include_bytes!("../../../assets/brands/zhipu.png"),
    ),
    (
        BrandIconKey::MiniMax,
        include_bytes!("../../../assets/brands/minimax.png"),
    ),
    (
        BrandIconKey::Cohere,
        include_bytes!("../../../assets/brands/cohere.png"),
    ),
    (
        BrandIconKey::Perplexity,
        include_bytes!("../../../assets/brands/perplexity.png"),
    ),
    (
        BrandIconKey::Ibm,
        include_bytes!("../../../assets/brands/ibm.png"),
    ),
    (
        BrandIconKey::Microsoft,
        include_bytes!("../../../assets/brands/microsoft.png"),
    ),
    (
        BrandIconKey::StepFun,
        include_bytes!("../../../assets/brands/stepfun.png"),
    ),
    (
        BrandIconKey::ByteDance,
        include_bytes!("../../../assets/brands/bytedance.png"),
    ),
    (
        BrandIconKey::Yi,
        include_bytes!("../../../assets/brands/yi.png"),
    ),
    (
        BrandIconKey::Nova,
        include_bytes!("../../../assets/brands/nova.png"),
    ),
    (
        BrandIconKey::InternLm,
        include_bytes!("../../../assets/brands/internlm.png"),
    ),
    (
        BrandIconKey::Liquid,
        include_bytes!("../../../assets/brands/liquid.png"),
    ),
    (
        BrandIconKey::Ai2,
        include_bytes!("../../../assets/brands/ai2.png"),
    ),
    (
        BrandIconKey::Flux,
        include_bytes!("../../../assets/brands/flux.png"),
    ),
    (
        BrandIconKey::Ai21,
        include_bytes!("../../../assets/brands/ai21.png"),
    ),
    (
        BrandIconKey::Baichuan,
        include_bytes!("../../../assets/brands/baichuan.png"),
    ),
    (
        BrandIconKey::Inflection,
        include_bytes!("../../../assets/brands/inflection.png"),
    ),
];

/// Decodes a bundled PNG byte slice into RGBA8 pixels cleanly (zero unsafe).
pub fn decode_png_rgba(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let buf_len = reader.output_buffer_size()?;
    let mut buf = vec![0u8; buf_len];
    let info = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for chunk in raw.as_chunks::<2>().0 {
                out.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        png::ColorType::Indexed => return None,
    };
    Some((info.width, info.height, rgba))
}

/// GPU-resident atlas of official full-color brand icons uploaded once during `App::setup`.
#[derive(Debug, Clone, Default)]
pub struct BrandTextureAtlas {
    map: HashMap<BrandIconKey, ImageId>,
}

impl BrandTextureAtlas {
    pub fn load(ctx: &mut Context) -> Self {
        let mut map = HashMap::with_capacity(BRAND_PNGS.len());
        for &(key, bytes) in BRAND_PNGS {
            if let Some((w, h, rgba)) = decode_png_rgba(bytes) {
                map.insert(key, ctx.add_image(w, h, rgba));
            }
        }
        Self { map }
    }

    pub fn is_loaded(&self) -> bool {
        !self.map.is_empty()
    }

    pub fn get(&self, key: BrandIconKey) -> Option<ImageId> {
        self.map.get(&key).copied()
    }

    /// Pass 1: Infers the model family / creator company strictly from `model` ID.
    /// Ensures multi-model routers (Nous, OpenRouter, Together, Fireworks, local GPUs)
    /// always display the real model company's logo (Claude, DeepSeek, OpenAI, Qwen, Meta,
    /// Gemma, NVIDIA, IBM, Mistral, xAI, MiniMax, Zhipu, Cohere, Perplexity, Liquid, Ai2...).
    pub fn infer_model_only(model: &str) -> Option<BrandIconKey> {
        let m = model.trim().to_ascii_lowercase();
        if m.is_empty() {
            return None;
        }
        let tail = m.rsplit('/').next().unwrap_or(&m);

        if m.contains("claude") || m.contains("anthropic") {
            return Some(BrandIconKey::Claude);
        }
        if m.contains("gemma") {
            return Some(BrandIconKey::Gemma);
        }
        if m.contains("gemini") {
            return Some(BrandIconKey::Gemini);
        }
        if m.contains("kimi") || m.contains("moonshot") || tail == "k3" || tail.starts_with("k3.") || tail.starts_with("k3-") || tail.starts_with("k2") {
            return Some(BrandIconKey::Kimi);
        }
        if m.contains("nous") || m.contains("hermes-2") || m.contains("hermes-3") || m.contains("hermes-4") || tail.starts_with("hermes") {
            return Some(BrandIconKey::Nous);
        }
        if m.contains("deepseek") {
            return Some(BrandIconKey::DeepSeek);
        }
        if m.contains("x-ai/") || m.contains("xai/") || m.contains("grok") {
            return Some(BrandIconKey::Xai);
        }
        if m.contains("mistral")
            || m.contains("mixtral")
            || m.contains("codestral")
            || m.contains("devstral")
            || m.contains("pixtral")
            || m.contains("ministral")
            || m.contains("magistral")
        {
            return Some(BrandIconKey::Mistral);
        }
        if m.contains("qwen") || m.contains("qwq") || m.contains("qvq") {
            return Some(BrandIconKey::Qwen);
        }
        if m.contains("meta-llama") || m.contains("meta/") || tail.starts_with("llama") || m.contains("-llama") {
            return Some(BrandIconKey::Meta);
        }
        if m.contains("nvidia") || m.contains("nemotron") {
            return Some(BrandIconKey::Nvidia);
        }
        if m.contains("zhipu") || m.contains("z-ai/") || m.contains("chatglm") || tail.starts_with("glm-") || tail.starts_with("glm4") || tail.starts_with("glm5") {
            return Some(BrandIconKey::Zhipu);
        }
        if m.contains("minimax") || m.contains("abab") {
            return Some(BrandIconKey::MiniMax);
        }
        if m.contains("cohere") || tail.starts_with("command-") || tail.starts_with("c4ai-command") || tail.starts_with("aya-") {
            return Some(BrandIconKey::Cohere);
        }
        if m.contains("perplexity") || tail.starts_with("sonar") {
            return Some(BrandIconKey::Perplexity);
        }
        if m.contains("ibm") || m.contains("granite") {
            return Some(BrandIconKey::Ibm);
        }
        if m.contains("microsoft") || tail.starts_with("phi-") || tail.starts_with("phi3") || tail.starts_with("phi4") || tail.starts_with("mai-") {
            return Some(BrandIconKey::Microsoft);
        }
        if m.contains("stepfun") || tail.starts_with("step-1") || tail.starts_with("step-2") || tail.starts_with("step-3") {
            return Some(BrandIconKey::StepFun);
        }
        if m.contains("bytedance") || m.contains("doubao") || tail.starts_with("seed-") {
            return Some(BrandIconKey::ByteDance);
        }
        if m.contains("01-ai") || tail.starts_with("yi-") {
            return Some(BrandIconKey::Yi);
        }
        if m.contains("amazon/nova") || tail.starts_with("nova-") {
            return Some(BrandIconKey::Nova);
        }
        if m.contains("internlm") || m.contains("internvl") {
            return Some(BrandIconKey::InternLm);
        }
        if m.contains("liquid") || tail.starts_with("lfm") {
            return Some(BrandIconKey::Liquid);
        }
        if m.contains("allenai") || m.contains("molmo") || m.contains("olmo") || tail.starts_with("tulu") {
            return Some(BrandIconKey::Ai2);
        }
        if m.contains("flux") || m.contains("black-forest") {
            return Some(BrandIconKey::Flux);
        }
        if m.contains("ai21") || m.contains("jamba") {
            return Some(BrandIconKey::Ai21);
        }
        if m.contains("baichuan") {
            return Some(BrandIconKey::Baichuan);
        }
        if m.contains("inflection") {
            return Some(BrandIconKey::Inflection);
        }
        if m.contains("openai")
            || m.contains("chatgpt")
            || m.contains("codex")
            || tail.starts_with("gpt-")
            || tail.starts_with("o1")
            || tail.starts_with("o3")
            || tail.starts_with("o4")
        {
            return Some(BrandIconKey::OpenAi);
        }
        None
    }

    /// Pass 2: Infers brand strictly from provider/node/orchestrator name, URL, or backend engine.
    pub fn infer_provider_only(
        name: &str,
        url: Option<&str>,
        backend: Option<BackendKind>,
    ) -> Option<BrandIconKey> {
        let hay = format!(
            "{} {}",
            name.trim().to_ascii_lowercase(),
            url.unwrap_or("").trim().to_ascii_lowercase()
        );

        if hay.contains("antigravity") {
            return Some(BrandIconKey::Antigravity);
        }
        if hay.contains("cursor") {
            return Some(BrandIconKey::Cursor);
        }
        if hay.contains("copilot") || hay.contains("githubcopilot") {
            return Some(BrandIconKey::Copilot);
        }
        if hay.contains("colab") {
            return Some(BrandIconKey::Colab);
        }
        if hay.contains("vertex") || hay.contains("aiplatform.googleapis") {
            return Some(BrandIconKey::Vertex);
        }
        if hay.contains("claude") || hay.contains("anthropic") {
            return Some(BrandIconKey::Claude);
        }
        if hay.contains("gemini") || hay.contains("generativelanguage.googleapis") {
            return Some(BrandIconKey::Gemini);
        }
        if hay.contains("kimi") || hay.contains("moonshot") {
            return Some(BrandIconKey::Kimi);
        }
        if hay.contains("nous") || hay.contains("hermes") {
            return Some(BrandIconKey::Nous);
        }
        if hay.contains("openrouter") {
            return Some(BrandIconKey::OpenRouter);
        }
        if hay.contains("deepseek") {
            return Some(BrandIconKey::DeepSeek);
        }
        if hay.contains("groq") {
            return Some(BrandIconKey::Groq);
        }
        if hay.contains("xai") || hay.contains("x.ai") || hay.contains("grok") {
            return Some(BrandIconKey::Xai);
        }
        if hay.contains("mistral") {
            return Some(BrandIconKey::Mistral);
        }
        if hay.contains("together") {
            return Some(BrandIconKey::Together);
        }
        if hay.contains("fireworks") {
            return Some(BrandIconKey::Fireworks);
        }
        if hay.contains("cerebras") {
            return Some(BrandIconKey::Cerebras);
        }
        if hay.contains("openai") || hay.contains("chatgpt") || hay.contains("codex") {
            return Some(BrandIconKey::OpenAi);
        }
        if hay.contains("cohere") {
            return Some(BrandIconKey::Cohere);
        }
        if hay.contains("perplexity") {
            return Some(BrandIconKey::Perplexity);
        }
        if hay.contains("nvidia") {
            return Some(BrandIconKey::Nvidia);
        }
        if hay.contains("ollama") || backend == Some(BackendKind::Ollama) {
            return Some(BrandIconKey::Ollama);
        }
        if hay.contains("lmstudio")
            || hay.contains("lm studio")
            || backend == Some(BackendKind::LmStudio)
        {
            return Some(BrandIconKey::LmStudio);
        }
        if hay.contains("vllm") || backend == Some(BackendKind::Vllm) {
            return Some(BrandIconKey::Vllm);
        }
        if hay.contains("huggingface") || hay.contains("hf.co") {
            return Some(BrandIconKey::HuggingFace);
        }
        None
    }

    /// Model-first brand icon inference:
    /// 1. Matches the **model family / creator company** first (`Qwen`, `Claude`, `DeepSeek`,
    ///    `OpenAI`, `Meta`, `Gemma`, `NVIDIA`, `IBM`, `Mistral`, `xAI`, `MiniMax`, `Zhipu`,
    ///    `Cohere`, `Perplexity`, `Liquid`, `Ai2`, `Nous/Hermes`, `Kimi`...) — except Copilot/Cursor
    ///    which keep their own harness mark for GPT routes.
    /// 2. Falls back to the **node / provider / orchestrator / engine** mark (`Antigravity`,
    ///    `Colab`, `Vertex`, `Nous`, `OpenRouter`, `Ollama`, `vLLM`, etc.).
    pub fn infer(
        name: &str,
        model: &str,
        url: Option<&str>,
        backend: Option<BackendKind>,
    ) -> Option<BrandIconKey> {
        let nl = name.trim().to_ascii_lowercase();
        let is_ide_copilot = nl.contains("copilot") || nl.contains("cursor");
        if let Some(model_brand) = Self::infer_model_only(model)
            && !(is_ide_copilot && model_brand == BrandIconKey::OpenAi)
        {
            return Some(model_brand);
        }
        Self::infer_provider_only(name, url, backend)
    }

    pub fn image_for(
        &self,
        name: &str,
        model: &str,
        url: Option<&str>,
        backend: Option<BackendKind>,
    ) -> Option<ImageId> {
        Self::infer(name, model, url, backend).and_then(|k| self.get(k))
    }

    /// Provider-first lookup for Fleet Dock node pills (e.g. `[NOUS]` pill shows Nous logo even
    /// while routing Claude/DeepSeek/Qwen models on its Pods).
    pub fn image_for_provider(
        &self,
        name: &str,
        model: &str,
        url: Option<&str>,
        backend: Option<BackendKind>,
    ) -> Option<ImageId> {
        Self::infer_provider_only(name, url, backend)
            .or_else(|| Self::infer_model_only(model))
            .and_then(|k| self.get(k))
    }
}

/// Paints a crisp dark OLED medallion disc containing a full-color brand GPU texture.
pub fn draw_brand_texture_medallion(
    p: &mut Painter<'_>,
    center: Vec2,
    radius: f32,
    img: ImageId,
    rim_color: Color,
) {
    let r = radius.max(5.0);
    let med = Rect::from_center_size(center, Vec2::splat(r * 2.0));
    p.fill(med, Corner::Capsule, BG_BLACK.lerp(rim_color, 0.12).alpha(0.90));
    p.stroke(med, Corner::Capsule, 1.0, rim_color.alpha(0.68));
    let icon_side = (r * 1.46).max(7.0);
    let icon_r = Rect::from_center_size(center, Vec2::splat(icon_side));
    p.image(
        icon_r,
        Corner::Radius(2.0),
        img,
        rect(0.0, 0.0, 1.0, 1.0),
        Color::WHITE,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_43_bundled_brand_pngs_decode_to_64x64_rgba() {
        assert_eq!(BRAND_PNGS.len(), 43);
        for &(key, bytes) in BRAND_PNGS {
            let (w, h, rgba) =
                decode_png_rgba(bytes).unwrap_or_else(|| panic!("failed decoding {key:?}"));
            assert_eq!(w, 64, "{key:?} width");
            assert_eq!(h, 64, "{key:?} height");
            assert_eq!(rgba.len(), 64 * 64 * 4, "{key:?} rgba len");
        }
    }

    #[test]
    fn infer_brand_icon_prefers_model_family_across_nous_openrouter_and_local() {
        // Orchestrator Cores (empty model -> provider/harness mark)
        assert_eq!(
            BrandTextureAtlas::infer("Antigravity · Local-AI-Dash", "", None, None),
            Some(BrandIconKey::Antigravity)
        );
        assert_eq!(
            BrandTextureAtlas::infer("Claude Code · FuzzerLLM", "", None, None),
            Some(BrandIconKey::Claude)
        );

        // Multi-model routing through Nous & OpenRouter -> exact model company logo wins!
        assert_eq!(
            BrandTextureAtlas::infer("nous", "deepseek/deepseek-r1", None, Some(BackendKind::Remote)),
            Some(BrandIconKey::DeepSeek)
        );
        assert_eq!(
            BrandTextureAtlas::infer("nous", "openai/gpt-5", None, Some(BackendKind::Remote)),
            Some(BrandIconKey::OpenAi)
        );
        assert_eq!(
            BrandTextureAtlas::infer("nous", "anthropic/claude-sonnet-4", None, Some(BackendKind::Remote)),
            Some(BrandIconKey::Claude)
        );
        assert_eq!(
            BrandTextureAtlas::infer("nous", "x-ai/grok-3", None, Some(BackendKind::Remote)),
            Some(BrandIconKey::Xai)
        );
        assert_eq!(
            BrandTextureAtlas::infer("nous", "meta-llama/llama-4-maverick", None, Some(BackendKind::Remote)),
            Some(BrandIconKey::Meta)
        );
        assert_eq!(
            BrandTextureAtlas::infer("nous", "qwen/qwen3-coder-32b", None, Some(BackendKind::Remote)),
            Some(BrandIconKey::Qwen)
        );
        assert_eq!(
            BrandTextureAtlas::infer("nous", "Hermes-4-70B", None, Some(BackendKind::Remote)),
            Some(BrandIconKey::Nous)
        );
        assert_eq!(
            BrandTextureAtlas::infer("openrouter", "minimax/minimax-m1", None, Some(BackendKind::Remote)),
            Some(BrandIconKey::MiniMax)
        );
        assert_eq!(
            BrandTextureAtlas::infer("openrouter", "z-ai/glm-4.5", None, Some(BackendKind::Remote)),
            Some(BrandIconKey::Zhipu)
        );

        // Local & remote GPU open-weight model families
        assert_eq!(
            BrandTextureAtlas::infer("NYX", "gemma-4-26B-A4B-it", None, Some(BackendKind::Remote)),
            Some(BrandIconKey::Gemma)
        );
        assert_eq!(
            BrandTextureAtlas::infer("NYX", "NVIDIA-Nemotron-3.5-Bolt-E4B", None, Some(BackendKind::Remote)),
            Some(BrandIconKey::Nvidia)
        );
        assert_eq!(
            BrandTextureAtlas::infer("NYX", "granite-4.2-8b", None, Some(BackendKind::Remote)),
            Some(BrandIconKey::Ibm)
        );
        assert_eq!(
            BrandTextureAtlas::infer("NYX", "LFM2.5-24B-A2B", None, Some(BackendKind::Remote)),
            Some(BrandIconKey::Liquid)
        );
        assert_eq!(
            BrandTextureAtlas::infer("NYX", "molmoweb2-4B", None, Some(BackendKind::Remote)),
            Some(BrandIconKey::Ai2)
        );
        assert_eq!(
            BrandTextureAtlas::infer("local", "qwen3:8b", None, Some(BackendKind::Ollama)),
            Some(BrandIconKey::Qwen)
        );

        // Unrecognized/custom models fall back cleanly to provider/engine mark
        assert_eq!(
            BrandTextureAtlas::infer("colab", "Ornith-1.5-122B", None, Some(BackendKind::Remote)),
            Some(BrandIconKey::Colab)
        );
        assert_eq!(
            BrandTextureAtlas::infer("local", "custom-finetune", None, Some(BackendKind::Ollama)),
            Some(BrandIconKey::Ollama)
        );
        assert_eq!(
            BrandTextureAtlas::infer("vertex", "custom-endpoint", Some("https://us-central1-aiplatform.googleapis.com"), None),
            Some(BrandIconKey::Vertex)
        );
        // Provider-first lookup for Fleet Dock pills keeps `[NOUS]` as Nous logo
        assert_eq!(
            BrandTextureAtlas::infer_provider_only("nous", None, Some(BackendKind::Remote)),
            Some(BrandIconKey::Nous)
        );
    }
}
