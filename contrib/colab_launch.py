#!/usr/bin/env python3
"""Murmur Frictionless Headless Google Colab GPU Launcher.

Uses Google's official `google-colab-cli` (`colab`) to provision a Colab GPU
runtime (T4 / L4 / G4 / A100 / H100), start a fast prebuilt CUDA `llama-server`
or `vllm` OpenAI-compatible server with modern 2026 coding models, forward the
port directly over `colab ssh --proxy-mode` (zero Cloudflare throttling, with
optional `cloudflared` or Tailscale support), and auto-register the live
endpoint with Murmur (`POST /api/v1/google/colab/connect`).

Install prerequisite once:
    uv tool install google-colab-cli

Headless auth (one-time, authorizes both Vertex AI and Colab CLI):
    gcloud auth application-default login \
      --scopes=openid,https://www.googleapis.com/auth/cloud-platform,https://www.googleapis.com/auth/userinfo.email,https://www.googleapis.com/auth/colaboratory
"""

from __future__ import annotations

import argparse
import json
import os
import re
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import textwrap
import time
import urllib.error
import urllib.request
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any

COLAB_SCOPES = (
    "openid,"
    "https://www.googleapis.com/auth/cloud-platform,"
    "https://www.googleapis.com/auth/userinfo.email,"
    "https://www.googleapis.com/auth/colaboratory"
)

GPU_FALLBACK_ORDER = ["A100", "G4", "H100", "L4", "T4"]
VALID_GPUS = {"T4", "L4", "G4", "A100", "H100"}


@dataclass(frozen=True)
class ModelPreset:
    id: str
    label: str
    min_vram_gb: int
    preferred_engine: str  # "llama.cpp" or "vllm"
    served_name: str
    gguf_repo: str | None = None
    gguf_files: tuple[str, ...] = ()
    vllm_repo: str | None = None
    vllm_subfolder: str | None = None
    notes: str = ""


# Curated late-2026 coding & agentic models verified on Hugging Face.
MODEL_PRESETS: dict[str, ModelPreset] = {
    "qwen4-agentic387": ModelPreset(
        id="qwen4-agentic387",
        label="Qwen4-35B-A3B-Agentic387 (35B MoE RLOO Coder)",
        min_vram_gb=35,
        preferred_engine="llama.cpp",
        served_name="Qwen4-35B-A3B-Agentic387",
        gguf_repo="nerkyor/Qwen4-35B-A3B-Agentic387",
        gguf_files=("GGUF/Qwen4-35B-A3B-Agentic387-UD-IQ4_XS.gguf",),
        vllm_repo="nerkyor/Qwen4-35B-A3B-Agentic387",
        vllm_subfolder="FP8",
        notes="35B total / 3B active RLOO agentic coding post-train (31.5 GB GGUF or FP8).",
    ),
    "qwen4-opencode": ModelPreset(
        id="qwen4-opencode",
        label="Qwen4-35B-A3B-opencode-adapted (Q8_0 RL Harness)",
        min_vram_gb=70,
        preferred_engine="llama.cpp",
        served_name="Qwen4-35B-A3B-opencode",
        gguf_repo="harness-hub/Qwen4-35B-A3B-opencode-adapted-GGUF",
        gguf_files=("Qwen4-35B-A3B-opencode-adapted-Q8_0.gguf",),
        vllm_repo="Qwen/Qwen4-35B-A3B-FP8",
        notes="Official HF GRPO coding-harness upgrade (-24 to -45% tokens on SWE-bench Pro / TB 2.1).",
    ),
    "agent-venus-35b": ModelPreset(
        id="agent-venus-35b",
        label="Agent-Venus-35BA3B (Tool/MCP/Terminal Specialist)",
        min_vram_gb=40,
        preferred_engine="llama.cpp",
        served_name="Agent-Venus-35BA3B",
        gguf_repo="bartowski/Agent-Venus-35BA3B-GGUF",
        gguf_files=("Agent-Venus-35BA3B-Q4_K_M.gguf",),
        vllm_repo="inclusionAI/Agent-Venus-35BA3B",
        notes="Ant Group InclusionAI post-train beating base Qwen4-35B on 19/20 agentic benchmarks.",
    ),
    "qwen3.8-flash-coder": ModelPreset(
        id="qwen3.8-flash-coder",
        label="Qwen3.8-Flash-Next-Coder (79.2 SWE-bench / 87.4 LCB)",
        min_vram_gb=35,
        preferred_engine="llama.cpp",
        served_name="Qwen3.8-Flash-Next-Coder",
        gguf_repo="ISTA-DASLab/Qwen3.8-Flash-Next-GSQ-RCO-Coder-GGUF",
        gguf_files=(
            "IQ1_M/Qwen3.8-Flash-Next-GSQ-RCO-IQ1_M-00001-of-00002.gguf",
            "IQ1_M/Qwen3.8-Flash-Next-GSQ-RCO-IQ1_M-00002-of-00002.gguf",
        ),
        notes="176.9B MoE with 50% experts pruned for code (29.6 GB GPU + 28.8 GB n-gram shard).",
    ),
    "qwen3.8-27b-coder390": ModelPreset(
        id="qwen3.8-27b-coder390",
        label="Qwen3.8-27B-Coder390 (27B EfficientThink Coder)",
        min_vram_gb=22,
        preferred_engine="llama.cpp",
        served_name="Qwen3.8-27B-Coder390",
        gguf_repo="nerkyor/Qwen3.8-27B-Coder390-EfficientThink-Opus5.5-GPT6Astra-Grok4.7-DSV4Pro-K3-SFT-RLOO-MTP-DFlash2",
        gguf_files=("GGUF/Qwen3.8-27B-Coder390-EfficientThink-Q4LynnStyle-MTP.gguf",),
        vllm_repo="nerkyor/Qwen3.8-27B-Coder390-EfficientThink-Opus5.5-GPT6Astra-Grok4.7-DSV4Pro-K3-SFT-RLOO-MTP-DFlash2",
        vllm_subfolder="INT4/W4A16",
        notes="Proven 72% verified pass rate on Colab (19.6 GB GGUF or INT4/W4A16 vLLM).",
    ),
    "muse-coder393": ModelPreset(
        id="muse-coder393",
        label="Muse-Glimmer-1.5-30B-Coder393 (Low-Think 30B Dense)",
        min_vram_gb=22,
        preferred_engine="llama.cpp",
        served_name="Muse-Glimmer-1.5-30B-Coder393",
        gguf_repo="nerkyor/Muse-Glimmer-1.5-30B-Coder393-EfficientThink",
        gguf_files=("GGUF/Muse-Glimmer-1.5-30B-Coder393-EfficientThink-Q4_LynnStyle.gguf",),
        vllm_repo="nerkyor/Muse-Glimmer-1.5-30B-Coder393-EfficientThink",
        vllm_subfolder="FP8",
        notes="30B dense RLOO coder cutting thinking tokens by 34% (91.85% parity / 17.9 GB GGUF).",
    ),
    "gemma4-26b": ModelPreset(
        id="gemma4-26b",
        label="gemma-4-26B-A4B-it (26B MoE · 89% Fleet Champ)",
        min_vram_gb=20,
        preferred_engine="llama.cpp",
        served_name="gemma-4-26B-A4B-it",
        gguf_repo="unsloth/gemma-4-26B-A4B-it-GGUF",
        gguf_files=("gemma-4-26B-A4B-it-MXFP4_MOE.gguf",),
        vllm_repo="cyankiwi/gemma-4-26B-A4B-it-AWQ-4bit",
        notes="26B MoE / 4B active — top verified coding pass rate (16.6 GB MXFP4_MOE or AWQ-4bit).",
    ),
    "ornith-35b": ModelPreset(
        id="ornith-35b",
        label="Ornith-1.5-35B-A3B (Fast 3B-Active Coding Workhorse)",
        min_vram_gb=24,
        preferred_engine="llama.cpp",
        served_name="Ornith-1.5-35B-A3B",
        gguf_repo="ornith-ai/Ornith-1.5-35B-A3B-GGUF",
        gguf_files=("Ornith-1.5-35B-Q4_K_M.gguf",),
        vllm_repo="ornith-ai/Ornith-1.5-35B-A3B-NVFP4",
        notes="High-throughput 35B MoE / 3B active coder (21.7 GB Q4_K_M).",
    ),
    "gemma4-12b-agentic": ModelPreset(
        id="gemma4-12b-agentic",
        label="gemma-4-12B-agentic-v2 (T4-Ready Fable5 Coding Distill)",
        min_vram_gb=12,
        preferred_engine="llama.cpp",
        served_name="gemma-4-12B-agentic-v2",
        gguf_repo="yuxinlu1/gemma-4-12B-agentic-fable5-composer2.5-v2-3.5x-tau2-GGUF",
        gguf_files=("gemma4-v2-Q4_K_M.gguf",),
        notes="Fable-5 + Composer-2.5 agentic/coding distill (7.4 GB Q4_K_M; fits T4 16GB easily).",
    ),
    "qwen3.5-9b": ModelPreset(
        id="qwen3.5-9b",
        label="Qwen3.5-9B (T4-Ready Fast UI/Python Coder)",
        min_vram_gb=10,
        preferred_engine="llama.cpp",
        served_name="Qwen3.5-9B",
        gguf_repo="unsloth/Qwen3.5-9B-GGUF",
        gguf_files=("Qwen3.5-9B-UD-Q4_K_XL.gguf",),
        vllm_repo="QuantTrio/Qwen3.5-9B-AWQ",
        notes="Compact fast coder for React/TSX/Python modules (6.0 GB GGUF or AWQ for T4 16GB).",
    ),
    "ornith-9b": ModelPreset(
        id="ornith-9b",
        label="Ornith-1.5-9B (T4-Ready 9B Coder)",
        min_vram_gb=10,
        preferred_engine="llama.cpp",
        served_name="Ornith-1.5-9B",
        gguf_repo="ornith-ai/Ornith-1.5-9B-GGUF",
        gguf_files=("Ornith-1.5-9B-Q8_0.gguf",),
        vllm_repo="ornith-ai/Ornith-1.5-9B-NVFP4",
        notes="Strong 9B coding model at full Q8_0 on T4 16GB (9.8 GB).",
    ),
}


def state_dir() -> Path:
    base = Path(os.environ.get("XDG_STATE_HOME", Path.home() / ".local" / "state"))
    d = base / "murmur" / "colab"
    d.mkdir(parents=True, exist_ok=True)
    return d


def session_state_path(session: str) -> Path:
    safe = re.sub(r"[^a-zA-Z0-9._-]", "_", session)
    return state_dir() / f"{safe}.json"


def find_colab_bin() -> str | None:
    found = shutil.which("colab")
    if found:
        return found
    for candidate in (
        Path.home() / ".local" / "bin" / "colab",
        Path("/usr/local/bin/colab"),
    ):
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return str(candidate)
    return None


def detect_colab_auth_mode(requested: str, colab_bin: str) -> list[str]:
    if requested == "adc":
        return ["--auth=adc"]
    if requested == "oauth2":
        return ["--auth=oauth2"]
    # Auto: prefer existing oauth2 if `colab sessions` succeeds, else try `--auth=adc`.
    for flag in (["--auth=oauth2"], ["--auth=adc"]):
        res = subprocess.run(
            [colab_bin, *flag, "sessions"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=15,
        )
        if res.returncode == 0:
            return flag
    return ["--auth=adc"]


def run_colab(
    colab_bin: str,
    auth_flags: list[str],
    args: list[str],
    *,
    capture: bool = True,
    timeout: int | None = 120,
) -> subprocess.CompletedProcess[str]:
    cmd = [colab_bin, *auth_flags, *args]
    return subprocess.run(
        cmd,
        text=True,
        capture_output=capture,
        timeout=timeout,
    )


def pick_free_local_port(preferred: int) -> int:
    for port in (preferred, *range(preferred + 1, preferred + 20)):
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            try:
                s.bind(("127.0.0.1", port))
                return port
            except OSError:
                continue
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def pick_auto_preset(vram_gb: int, engine: str) -> ModelPreset:
    if vram_gb >= 70:
        return MODEL_PRESETS["qwen4-opencode"] if engine != "vllm" else MODEL_PRESETS["qwen4-agentic387"]
    if vram_gb >= 35:
        return MODEL_PRESETS["qwen4-agentic387"] if engine != "vllm" else MODEL_PRESETS["qwen3.8-27b-coder390"]
    if vram_gb >= 20:
        return MODEL_PRESETS["gemma4-26b"]
    return MODEL_PRESETS["gemma4-12b-agentic"] if engine != "vllm" else MODEL_PRESETS["qwen3.5-9b"]


def build_remote_bootstrap_script(
    *,
    model_choice: str,
    engine_choice: str,
    tunnel_mode: str,
    remote_port: int,
    api_key: str,
    tailscale_authkey: str | None = None,
) -> str:
    """Returns a self-contained Python script executed on the Colab GPU via `colab exec`."""
    presets_json = json.dumps({k: asdict(v) for k, v in MODEL_PRESETS.items()})
    ts_key_json = json.dumps(tailscale_authkey or "")
    return textwrap.dedent(
        f"""
        import json, os, re, shutil, subprocess, sys, tarfile, time, urllib.request

        os.environ["HF_XET_HIGH_PERFORMANCE"] = "1"
        os.environ.pop("VLLM_USE_V1", None)

        PRESETS = json.loads({presets_json!r})
        MODEL_CHOICE = {model_choice!r}.strip()
        ENGINE_CHOICE = {engine_choice!r}.strip().lower()
        TUNNEL_MODE = {tunnel_mode!r}.strip().lower()
        REMOTE_PORT = {remote_port}
        API_KEY = {api_key!r}
        TAILSCALE_AUTHKEY = json.loads({ts_key_json!r})

        def sh(cmd, check=True):
            return subprocess.run(cmd, check=check, text=True, capture_output=True)

        gpu_out = sh([
            "nvidia-smi",
            "--query-gpu=name,memory.total,compute_cap",
            "--format=csv,noheader,nounits",
        ]).stdout.strip().splitlines()[0]
        gpu_name, vram_mib_s, cc_s = [p.strip() for p in gpu_out.split(",", 2)]
        vram_gb = int(float(vram_mib_s) / 1024.0)
        try:
            cc_val = float(cc_s)
        except Exception:
            cc_val = 7.5
        print(f"MURMUR_META_GPU={{gpu_name}}|{{vram_gb}}|{{cc_s}}", flush=True)

        # Stop any stale inference process from a prior run on this VM.
        subprocess.run(["pkill", "-f", f"llama-server.*--port {{REMOTE_PORT}}"], stderr=subprocess.DEVNULL)
        subprocess.run(["pkill", "-f", f"vllm serve.*--port {{REMOTE_PORT}}"], stderr=subprocess.DEVNULL)
        subprocess.run(["pkill", "-f", "cloudflared tunnel"], stderr=subprocess.DEVNULL)
        time.sleep(1)

        def pick_auto(vram, eng):
            if vram >= 70:
                return PRESETS["qwen4-opencode" if eng != "vllm" else "qwen4-agentic387"]
            if vram >= 35:
                return PRESETS["qwen4-agentic387" if eng != "vllm" else "qwen3.8-27b-coder390"]
            if vram >= 20:
                return PRESETS["gemma4-26b"]
            return PRESETS["gemma4-12b-agentic" if eng != "vllm" else "qwen3.5-9b"]

        preset = None
        custom_repo = None
        custom_subfolder = None
        if MODEL_CHOICE == "auto" or MODEL_CHOICE.startswith("auto "):
            preset = pick_auto(vram_gb, ENGINE_CHOICE)
        elif MODEL_CHOICE in PRESETS:
            preset = PRESETS[MODEL_CHOICE]
        elif "::" in MODEL_CHOICE:
            custom_repo, custom_subfolder = [p.strip() for p in MODEL_CHOICE.split("::", 1)]
        else:
            custom_repo = MODEL_CHOICE

        if ENGINE_CHOICE == "auto":
            if preset:
                engine = preset["preferred_engine"]
            elif custom_repo and "gguf" in custom_repo.lower():
                engine = "llama.cpp"
            else:
                engine = "vllm"
        else:
            engine = ENGINE_CHOICE

        if preset:
            served_name = preset["served_name"]
            if engine == "llama.cpp" and not preset.get("gguf_repo") and preset.get("vllm_repo"):
                engine = "vllm"
            elif engine == "vllm" and not preset.get("vllm_repo") and preset.get("gguf_repo"):
                engine = "llama.cpp"
        else:
            served_name = (custom_repo or "colab-model").split("/")[-1]

        print(f"MURMUR_META_ENGINE={{engine}}|{{served_name}}", flush=True)

        def ensure_hf_hub():
            try:
                import huggingface_hub  # noqa: F401
            except Exception:
                subprocess.run([sys.executable, "-m", "pip", "install", "-q", "-U", "huggingface_hub", "hf_xet"], check=True)

        def install_prebuilt_llama_server():
            bin_path = "/content/llama-bin/llama-server"
            if os.path.isfile(bin_path) and os.access(bin_path, os.X_OK):
                return bin_path
            os.makedirs("/content/llama-bin", exist_ok=True)
            req = urllib.request.Request(
                "https://api.github.com/repos/unslothai/llama.cpp/releases/latest",
                headers={{"User-Agent": "Murmur-Colab-Launcher"}},
            )
            with urllib.request.urlopen(req, timeout=20) as r:
                rel = json.loads(r.read().decode())
            assets = rel.get("assets", [])
            preferred = [
                "linux-x64-cuda12-portable.tar.gz",
                "linux-x64-cuda12-newer.tar.gz",
                "linux-x64-cuda13-portable.tar.gz",
            ]
            chosen_url = None
            for needle in preferred:
                for a in assets:
                    if needle in a.get("name", "").lower():
                        chosen_url = a["browser_download_url"]
                        break
                if chosen_url:
                    break
            if not chosen_url:
                raise RuntimeError("Could not find prebuilt Linux CUDA llama-server release asset")
            tgz = "/tmp/llama-server-cuda.tar.gz"
            print(f"Downloading prebuilt llama-server: {{os.path.basename(chosen_url)}}", flush=True)
            subprocess.run(["curl", "-fsSL", "-o", tgz, chosen_url], check=True)
            with tarfile.open(tgz, "r:gz") as tf:
                tf.extractall("/content/llama-bin")
            os.remove(tgz)
            for root, _, files in os.walk("/content/llama-bin"):
                if "llama-server" in files:
                    found = os.path.join(root, "llama-server")
                    os.chmod(found, 0o755)
                    return found
            raise RuntimeError("llama-server binary not found inside extracted archive")

        log_path = "/content/murmur_server.log"
        log_file = open(log_path, "w")

        if engine == "llama.cpp":
            ensure_hf_hub()
            from huggingface_hub import hf_hub_download
            llama_bin = install_prebuilt_llama_server()
            repo = preset["gguf_repo"] if preset else custom_repo
            files = list(preset["gguf_files"]) if preset else ([custom_subfolder] if custom_subfolder else [])
            if not files:
                from huggingface_hub import HfApi
                all_f = [f for f in HfApi().list_repo_files(repo) if f.lower().endswith(".gguf") and "mmproj" not in f.lower()]
                q_pick = [f for f in all_f if any(q in f.upper() for q in ("Q4_K_M", "UD-Q4_K_XL", "IQ4_XS", "MXFP4"))]
                files = [q_pick[0] if q_pick else all_f[0]]
            local_dir = "/content/models/" + repo.replace("/", "__")
            os.makedirs(local_dir, exist_ok=True)
            dl_paths = []
            for fname in files:
                print(f"Downloading {{repo}} :: {{fname}} ...", flush=True)
                dl_paths.append(hf_hub_download(repo_id=repo, filename=fname, local_dir=local_dir))
            primary_gguf = sorted(dl_paths)[0]
            ctx = "65536" if vram_gb >= 35 else ("32768" if vram_gb >= 20 else "16384")
            cmd = [
                llama_bin,
                "-m", primary_gguf,
                "--alias", served_name,
                "--host", "127.0.0.1",
                "--port", str(REMOTE_PORT),
                "--api-key", API_KEY,
                "-ngl", "99",
                "-c", ctx,
                "--jinja",
                "--flash-attn", "on",
                "--parallel", "2" if vram_gb >= 20 else "1",
            ]
            env = {{**os.environ, "LD_LIBRARY_PATH": os.path.dirname(llama_bin) + ":" + os.environ.get("LD_LIBRARY_PATH", "")}}
            proc = subprocess.Popen(cmd, stdout=log_file, stderr=subprocess.STDOUT, env=env, start_new_session=True)
        elif engine == "vllm":
            subprocess.run([sys.executable, "-m", "pip", "install", "-q", "-U", "uv"], check=True)
            subprocess.run(["uv", "pip", "install", "--system", "--torch-backend", "auto", "-U", "vllm", "transformers>=5.8.0", "huggingface_hub", "hf_xet"], check=True)
            repo = preset["vllm_repo"] if preset else custom_repo
            sub = preset.get("vllm_subfolder") if preset else custom_subfolder
            model_arg = repo
            if sub:
                from huggingface_hub import snapshot_download
                local_dir = "/content/models/" + repo.replace("/", "__")
                print(f"Downloading {{repo}} [{{sub}}] ...", flush=True)
                snapshot_download(repo_id=repo, allow_patterns=[f"{{sub}}/*"], local_dir=local_dir)
                model_arg = os.path.join(local_dir, sub)
            if vram_gb >= 70:
                tune = ["--kv-cache-dtype", "auto", "--max-model-len", "65536", "--max-num-seqs", "8", "--gpu-memory-utilization", "0.92"]
            elif vram_gb >= 35:
                tune = ["--kv-cache-dtype", "auto", "--max-model-len", "65536", "--max-num-seqs", "4", "--gpu-memory-utilization", "0.92"]
            elif vram_gb >= 20:
                tune = ["--enforce-eager", "--kv-cache-dtype", "auto", "--max-model-len", "16384", "--max-num-batched-tokens", "2048", "--max-num-seqs", "2", "--gpu-memory-utilization", "0.94"]
            else:
                tune = ["--dtype", "half", "--enforce-eager", "--kv-cache-dtype", "auto", "--max-model-len", "12288", "--max-num-batched-tokens", "1024", "--max-num-seqs", "1", "--gpu-memory-utilization", "0.92"]
            ml = (repo or "").lower()
            if "qwen3" in ml or "qwen4" in ml:
                mflags = ["--enable-auto-tool-choice", "--tool-call-parser", "qwen3_coder", "--reasoning-parser", "qwen3"]
            else:
                mflags = ["--enable-auto-tool-choice", "--tool-call-parser", "hermes"]
            cmd = [
                "vllm", "serve", model_arg,
                "--served-model-name", served_name,
                "--api-key", API_KEY,
                "--tensor-parallel-size", "1",
                "--host", "127.0.0.1",
                "--port", str(REMOTE_PORT),
                *mflags,
                *tune,
            ]
            proc = subprocess.Popen(cmd, stdout=log_file, stderr=subprocess.STDOUT, start_new_session=True)
        else:
            subprocess.run(["sh", "-c", "curl -fsSL https://ollama.com/install.sh | sh"], check=True)
            proc = subprocess.Popen(["ollama", "serve"], env={{**os.environ, "OLLAMA_HOST": f"127.0.0.1:{{REMOTE_PORT}}"}}, stdout=log_file, stderr=subprocess.STDOUT, start_new_session=True)
            time.sleep(3)
            served_name = custom_repo or "qwen3.5:9b"
            subprocess.run(["ollama", "pull", served_name], check=True,
                           env={{**os.environ, "OLLAMA_HOST": f"127.0.0.1:{{REMOTE_PORT}}"}})
            print(f"MURMUR_META_ENGINE=ollama|{{served_name}}", flush=True)

        headers = {{"Authorization": f"Bearer {{API_KEY}}"}} if engine != "ollama" else {{}}
        ready = False
        for _ in range(300):
            if proc.poll() is not None:
                log_file.flush()
                txt = open(log_path).read()[-3000:]
                print(txt, file=sys.stderr, flush=True)
                raise RuntimeError(f"{{engine}} exited with code {{proc.returncode}}")
            try:
                req = urllib.request.Request(f"http://127.0.0.1:{{REMOTE_PORT}}/v1/models", headers=headers)
                with urllib.request.urlopen(req, timeout=2) as r:
                    if r.status == 200:
                        ready = True
                        break
            except Exception:
                time.sleep(2)
        if not ready:
            print(open(log_path).read()[-3000:], file=sys.stderr, flush=True)
            raise RuntimeError(f"Timed out waiting for {{engine}} on port {{REMOTE_PORT}}")

        print(f"MURMUR_READY_LOCAL=127.0.0.1:{{REMOTE_PORT}}|{{served_name}}", flush=True)

        if TUNNEL_MODE == "cloudflared":
            if not os.path.isfile("/usr/local/bin/cloudflared"):
                subprocess.run([
                    "curl", "-fsSL", "-o", "/usr/local/bin/cloudflared",
                    "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-linux-amd64",
                ], check=True)
                os.chmod("/usr/local/bin/cloudflared", 0o755)
            cf_log = "/content/cloudflared.log"
            cf_out = open(cf_log, "w")
            subprocess.Popen(
                ["cloudflared", "tunnel", "--no-autoupdate", "--url", f"http://127.0.0.1:{{REMOTE_PORT}}"],
                stdout=cf_out, stderr=subprocess.STDOUT, start_new_session=True,
            )
            url_re = re.compile(r"https://[a-z0-9-]+\\.trycloudflare\\.com")
            found_url = None
            for _ in range(40):
                txt = open(cf_log).read()
                m = url_re.search(txt)
                if m:
                    found_url = m.group(0)
                    break
                time.sleep(0.5)
            if not found_url:
                raise RuntimeError("cloudflared did not emit a trycloudflare.com URL")
            print(f"MURMUR_TUNNEL_URL={{found_url}}", flush=True)
        elif TUNNEL_MODE == "tailscale":
            if not TAILSCALE_AUTHKEY:
                raise RuntimeError("TAILSCALE_AUTHKEY is required for --tunnel tailscale")
            subprocess.run(["sh", "-c", "curl -fsSL https://tailscale.com/install.sh | sh"], check=True)
            subprocess.Popen(
                ["tailscaled", "--tun=userspace-networking", "--socks5-server=localhost:1055"],
                stdout=open("/content/tailscaled.log", "w"), stderr=subprocess.STDOUT, start_new_session=True,
            )
            time.sleep(2)
            subprocess.run(["tailscale", "up", f"--authkey={{TAILSCALE_AUTHKEY}}", "--hostname=murmur-colab-gpu"], check=True)
            ts_ip = sh(["tailscale", "ip", "-4"]).stdout.strip().splitlines()[0]
            print(f"MURMUR_TUNNEL_URL=http://{{ts_ip}}:{{REMOTE_PORT}}", flush=True)
        """
    ).strip()


def post_murmur_colab_connect(
    murmur_url: str, connect_uri: str, node_name: str
) -> dict[str, Any]:
    endpoint = murmur_url.rstrip("/") + "/api/v1/google/colab/connect"
    payload = json.dumps({"input": connect_uri, "node_name": node_name}).encode()
    req = urllib.request.Request(
        endpoint,
        data=payload,
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=40) as resp:
        return json.loads(resp.read().decode())


def start_ssh_port_forward(
    colab_bin: str,
    auth_flags: list[str],
    session: str,
    local_port: int,
    remote_port: int,
) -> subprocess.Popen[str]:
    proxy_cmd = " ".join([colab_bin, *auth_flags, "ssh", "--proxy-mode", "-s", session])
    cmd = [
        "ssh",
        "-N",
        "-L",
        f"127.0.0.1:{local_port}:127.0.0.1:{remote_port}",
        "-o",
        f"ProxyCommand={proxy_cmd}",
        "-o",
        "StrictHostKeyChecking=no",
        "-o",
        "UserKnownHostsFile=/dev/null",
        "-o",
        "ExitOnForwardFailure=yes",
        "-o",
        "ServerAliveInterval=30",
        "-o",
        "ServerAliveCountMax=3",
        "root@colab-murmur",
    ]
    log_path = state_dir() / f"{re.sub(r'[^a-zA-Z0-9._-]', '_', session)}.ssh.log"
    lf = open(log_path, "w")
    return subprocess.Popen(cmd, stdout=lf, stderr=subprocess.STDOUT, start_new_session=True)


def wait_local_models_ready(local_port: int, api_key: str, timeout_s: int = 25) -> bool:
    deadline = time.time() + timeout_s
    headers = {"Authorization": f"Bearer {api_key}"} if api_key else {}
    while time.time() < deadline:
        try:
            req = urllib.request.Request(
                f"http://127.0.0.1:{local_port}/v1/models", headers=headers
            )
            with urllib.request.urlopen(req, timeout=2) as r:
                if r.status == 200:
                    return True
        except Exception:
            time.sleep(1)
    return False


def stop_session(
    colab_bin: str | None,
    auth_flags: list[str],
    session: str,
    kill_remote_vm: bool = True,
) -> int:
    sp = session_state_path(session)
    if sp.is_file():
        try:
            data = json.loads(sp.read_text())
            pid = data.get("ssh_pid")
            if isinstance(pid, int) and pid > 1:
                try:
                    os.kill(pid, signal.SIGTERM)
                    print(f"[murmur-colab] stopped local SSH tunnel (PID {pid})")
                except ProcessLookupError:
                    pass
        except Exception:
            pass
        sp.unlink(missing_ok=True)
    if kill_remote_vm and colab_bin:
        res = run_colab(colab_bin, auth_flags, ["stop", "-s", session], capture=True, timeout=30)
        if res.returncode == 0:
            print(f"[murmur-colab] stopped Colab VM session '{session}'")
        else:
            print(
                f"[murmur-colab] colab stop '{session}': {(res.stderr or res.stdout).strip()}",
                file=sys.stderr,
            )
            return res.returncode
    return 0


def ensure_session_provisioned(
    colab_bin: str,
    auth_flags: list[str],
    session: str,
    gpu: str,
    high_mem: bool,
) -> str:
    # Check if session already exists and is live.
    st = run_colab(colab_bin, auth_flags, ["status", "-s", session], capture=True, timeout=30)
    if st.returncode == 0 and "not found" not in (st.stdout + st.stderr).lower():
        print(f"[murmur-colab] reusing active Colab session '{session}'")
        return gpu

    candidates = GPU_FALLBACK_ORDER if gpu.lower() == "auto" else [gpu.upper()]
    last_err = ""
    for cand in candidates:
        if cand not in VALID_GPUS:
            raise ValueError(f"Unsupported GPU '{cand}'; choose from {sorted(VALID_GPUS)} or auto")
        args = ["new", "-s", session, "--gpu", cand]
        if high_mem and cand != "L4":
            args.append("--high-mem")
        print(f"[murmur-colab] requesting Colab GPU '{cand}' (session='{session}')...", flush=True)
        res = run_colab(colab_bin, auth_flags, args, capture=True, timeout=90)
        if res.returncode == 0:
            print(f"[murmur-colab] provisioned Colab GPU '{cand}'!", flush=True)
            return cand
        last_err = (res.stderr or res.stdout).strip()
        print(f"[murmur-colab] GPU '{cand}' unavailable: {last_err[:180]}", flush=True)
    raise RuntimeError(
        f"Could not allocate any Colab GPU ({', '.join(candidates)}). Last error:\n{last_err}\n"
        f"Tip: if you got 401/403, re-auth with:\n"
        f"  gcloud auth application-default login --scopes={COLAB_SCOPES}"
    )


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(
        description="Headless 1-command Google Colab GPU launcher for Murmur (via official google-colab-cli)."
    )
    p.add_argument("--gpu", default="auto", help="auto (A100->G4->H100->L4->T4), T4, L4, G4, A100, or H100")
    p.add_argument("--high-mem", action="store_true", help="Request high-RAM Colab shape when supported")
    p.add_argument("--model", default="auto", help="Preset ID (see --list-models) or HuggingFace repo[::subfolder]")
    p.add_argument("--engine", default="auto", choices=["auto", "llama.cpp", "vllm", "ollama"])
    p.add_argument("--tunnel", default="ssh", choices=["ssh", "cloudflared", "tailscale"])
    p.add_argument("--auth", default="auto", choices=["auto", "adc", "oauth2"])
    p.add_argument("--session", default="murmur-gpu", help="Colab CLI session name")
    p.add_argument("--node-name", default="colab", help="Murmur remote node name")
    p.add_argument("--local-port", type=int, default=18000, help="Local port for SSH forwarding")
    p.add_argument("--remote-port", type=int, default=8000, help="Remote inference server port on Colab")
    p.add_argument("--murmur-url", default="http://127.0.0.1:11435", help="Local Murmur daemon URL")
    p.add_argument("--no-register", action="store_true", help="Skip POST /api/v1/google/colab/connect")
    p.add_argument("--detach", action="store_true", help="Return immediately once tunnel & Murmur registration succeed")
    p.add_argument("--stop", action="store_true", help="Stop local tunnel and terminate the Colab GPU VM")
    p.add_argument("--status", action="store_true", help="Show active Colab CLI sessions and local tunnel state")
    p.add_argument("--usage", action="store_true", help="Show Colab compute-unit balance via `colab usage`")
    p.add_argument("--list-models", action="store_true", help="Print all curated 2026 coding presets as JSON/table")
    p.add_argument("--json", action="store_true", help="Machine-readable JSON output for --list-models / --status")
    return p.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)

    if args.list_models:
        if args.json:
            print(json.dumps([asdict(v) for v in MODEL_PRESETS.values()], indent=2))
        else:
            for m in MODEL_PRESETS.values():
                print(f"{m.id:22s} >= {m.min_vram_gb:2d}GB  [{m.preferred_engine:9s}]  {m.label}")
                print(f"{'':22s}  {m.notes}")
        return 0

    colab_bin = find_colab_bin()
    if not colab_bin:
        print(
            "google-colab-cli (`colab`) is not installed.\n"
            "Install it once with:\n"
            "  uv tool install google-colab-cli",
            file=sys.stderr,
        )
        return 2

    auth_flags = detect_colab_auth_mode(args.auth, colab_bin)

    if args.stop:
        return stop_session(colab_bin, auth_flags, args.session, kill_remote_vm=True)

    if args.usage:
        return run_colab(colab_bin, auth_flags, ["usage"], capture=False, timeout=30).returncode

    if args.status:
        sp = session_state_path(args.session)
        local_info = json.loads(sp.read_text()) if sp.is_file() else None
        res = run_colab(colab_bin, auth_flags, ["sessions"], capture=True, timeout=30)
        if args.json:
            print(json.dumps({"local": local_info, "sessions_stdout": res.stdout.strip()}, indent=2))
        else:
            print(res.stdout.strip() or "(no active Colab sessions)")
            if local_info:
                print("Local tunnel state:", json.dumps(local_info))
        return 0

    effective_tunnel = args.tunnel
    if effective_tunnel == "ssh" and not shutil.which("ssh"):
        print("[murmur-colab] Install OpenSSH or select a different tunnel before starting a GPU.", file=sys.stderr)
        return 2
    if args.engine == "ollama" and effective_tunnel != "ssh":
        print("[murmur-colab] Ollama requires a private SSH tunnel.", file=sys.stderr)
        return 2

    allocated_gpu = ensure_session_provisioned(
        colab_bin, auth_flags, args.session, args.gpu, args.high_mem
    )
    api_key = secrets.token_urlsafe(24)

    boot_src = build_remote_bootstrap_script(
        model_choice=args.model,
        engine_choice=args.engine,
        tunnel_mode=effective_tunnel,
        remote_port=args.remote_port,
        api_key=api_key,
        tailscale_authkey=os.environ.get("TAILSCALE_AUTHKEY") if effective_tunnel == "tailscale" else None,
    )

    with tempfile.NamedTemporaryFile("w", suffix=".py", prefix="murmur_colab_boot_", delete=False) as tf:
        tf.write(boot_src)
        boot_path = tf.name

    try:
        print(f"[murmur-colab] booting model '{args.model}' ({args.engine}) on '{args.session}'...", flush=True)
        exec_proc = subprocess.Popen(
            [colab_bin, *auth_flags, "exec", "-s", args.session, "-f", boot_path, "--timeout", "0"],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            bufsize=1,
        )
        tunnel_url = None
        served_name = args.model
        gpu_meta = allocated_gpu
        assert exec_proc.stdout is not None
        for line in exec_proc.stdout:
            s = line.rstrip()
            if s.startswith("MURMUR_META_GPU="):
                gpu_meta = s.split("=", 1)[1]
            elif s.startswith("MURMUR_META_ENGINE="):
                parts = s.split("=", 1)[1].split("|", 1)
                if len(parts) == 2:
                    served_name = parts[1]
            elif s.startswith("MURMUR_TUNNEL_URL="):
                tunnel_url = s.split("=", 1)[1].strip()
            print(s.replace(api_key, "[redacted]"), flush=True)
        rc = exec_proc.wait()
        if rc != 0:
            raise RuntimeError(f"Remote Colab bootstrap failed with exit code {rc}")
    finally:
        Path(boot_path).unlink(missing_ok=True)

    ssh_proc: subprocess.Popen[str] | None = None
    local_port = None

    if effective_tunnel == "ssh":
        local_port = pick_free_local_port(args.local_port)
        print(
            f"[murmur-colab] opening native SSH tunnel 127.0.0.1:{local_port} -> Colab:{args.remote_port}...",
            flush=True,
        )
        ssh_proc = start_ssh_port_forward(
            colab_bin, auth_flags, args.session, local_port, args.remote_port
        )
        if not wait_local_models_ready(local_port, api_key, timeout_s=30):
            ssh_proc.terminate()
            print(
                "[murmur-colab] SSH tunnel did not come ready (e.g. missing ~/.ssh key or HTTP 429); "
                "re-run with `--tunnel cloudflared` if needed.",
                file=sys.stderr,
            )
            return 1
        base_url = f"http://127.0.0.1:{local_port}"
    else:
        if not tunnel_url:
            raise RuntimeError(f"Expected MURMUR_TUNNEL_URL for tunnel mode '{effective_tunnel}'")
        base_url = tunnel_url.rstrip("/")

    connect_uri = f"murmur-colab://{base_url}/v1" + (f"#{api_key}" if args.engine != "ollama" else "")
    state_payload = {
        "session": args.session,
        "gpu": gpu_meta,
        "served_model": served_name,
        "tunnel": effective_tunnel,
        "url": f"{base_url}/v1",
        "local_port": local_port,
        "ssh_pid": ssh_proc.pid if ssh_proc else None,
        "started_at": int(time.time()),
    }
    session_state_path(args.session).write_text(json.dumps(state_payload, indent=2) + "\n")

    if not args.no_register:
        try:
            resp = post_murmur_colab_connect(args.murmur_url, connect_uri, args.node_name)
        except (OSError, ValueError):
            print("[murmur-colab] Registration failed. Check Murmur or use --stop to free the GPU.", file=sys.stderr)
            return 1
        if not isinstance(resp, dict) or resp.get("ok") is not True or resp.get("online") is not True:
            print("[murmur-colab] Murmur could not confirm the endpoint. Refresh or use --stop to free the GPU.", file=sys.stderr)
            return 1

    print(
        f"[murmur-colab] LIVE  node={args.node_name}  model={served_name}  "
        f"url={base_url}/v1  tunnel={effective_tunnel}",
        flush=True,
    )

    if args.detach or ssh_proc is None:
        return 0

    print("[murmur-colab] Tunnel active. Press Ctrl+C to disconnect (or run --stop to free the GPU).", flush=True)
    try:
        return ssh_proc.wait()
    except KeyboardInterrupt:
        stop_session(colab_bin, auth_flags, args.session, kill_remote_vm=False)
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
