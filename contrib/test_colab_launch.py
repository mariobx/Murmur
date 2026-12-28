"""Offline launcher checks. Never provision a real session or open an SSH tunnel."""
import contextlib
import io
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import colab_launch as launcher


class LauncherTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        stack.enter_context(patch.dict(os.environ, XDG_STATE_HOME=temporary.name))
        self.output = io.StringIO()
        stack.enter_context(contextlib.redirect_stderr(self.output))
        stack.enter_context(contextlib.redirect_stdout(self.output))
        for name, value in [
            ("find_colab_bin", "colab"), ("detect_colab_auth_mode", []),
            ("pick_free_local_port", 18000), ("wait_local_models_ready", True),
            ("shutil.which", "ssh"), ("secrets.token_urlsafe", "test-only-key"),
        ]:
            stack.enter_context(patch("colab_launch." + name, return_value=value))
        self.provision = stack.enter_context(patch.object(launcher, "ensure_session_provisioned", return_value="T4"))
        ssh = stack.enter_context(patch.object(launcher, "start_ssh_port_forward"))
        ssh.return_value.pid = 12345
        self.execute = stack.enter_context(patch.object(launcher.subprocess, "Popen"))
        self.execute.return_value.stdout = ["MURMUR_META_ENGINE=llama.cpp|local-test", "test-only-key"]
        self.execute.return_value.wait.return_value = 0
        self.register = stack.enter_context(patch.object(launcher, "post_murmur_colab_connect"))

    def test_confirmed(self):
        self.register.return_value = {"ok": True, "online": True}
        self.assertEqual(launcher.main(["--detach"]), 0)
        self.assertIn("LIVE", self.output.getvalue())
        self.assertNotIn("test-only-key", self.output.getvalue())
        self.assertIn("127.0.0.1:18000/v1#test-only-key", self.register.call_args.args[1])
        state = launcher.session_state_path("murmur-gpu").read_text()
        self.assertEqual(json.loads(state)["served_model"], "local-test")
        self.assertNotIn("test-only-key", state)

    def test_unconfirmed(self):
        for result in ({"ok": True, "online": False}, {"ok": False}, OSError("offline")):
            self.register.side_effect = [result]
            self.assertEqual(launcher.main(["--detach"]), 1)
        self.assertNotIn("LIVE", self.output.getvalue())
        self.assertNotIn("test-only-key", self.output.getvalue())

    def test_no_implicit_public_tunnel(self):
        with patch.object(launcher.shutil, "which", return_value=None):
            self.assertEqual(launcher.main(["--detach"]), 2)
        self.assertEqual(launcher.main(["--engine", "ollama", "--tunnel", "cloudflared"]), 2)
        self.provision.assert_not_called()

    def test_bootstrap_and_notebook_syntax(self):
        for model in launcher.MODEL_PRESETS:
            source = launcher.build_remote_bootstrap_script(
                model_choice=model, engine_choice="auto", tunnel_mode="ssh", remote_port=8000, api_key="fixture"
            )
            compile(source, model, "exec")
        notebook = json.loads(Path(__file__).with_name("colab-serve.ipynb").read_text())
        for cell in notebook["cells"]:
            if cell["cell_type"] == "code":
                lines = "".join(cell["source"]).splitlines()
                # Notebook shell escapes are expanded by IPython, including inside blocks.
                for i, line in enumerate(lines):
                    if line.lstrip().startswith(("!", "%")):
                        lines[i] = " " * (len(line) - len(line.lstrip())) + "pass"
                compile("\n".join(lines), "cell", "exec")


if __name__ == "__main__":
    unittest.main()
