"""Exercise the extracted CLI and gateway together without a graphics session."""

import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time


def verify(directory, state):
    suffix = ".exe" if os.name == "nt" else ""
    client = directory / ("murmur" + suffix)
    daemon = directory / ("murmurd" + suffix)
    if suffix and not (directory / "murmur-desktop.exe").is_file():
        raise RuntimeError("Missing Windows desktop launcher")
    env = dict(os.environ, HOME=str(state), XDG_CONFIG_HOME=str(state / "config"),
               XDG_DATA_HOME=str(state / "data"), MURMUR_HOST="127.0.0.1",
               MURMUR_DB_PATH=str(state / "smoke.sqlite3"), NO_PROXY="127.0.0.1,localhost")
    with socket.socket() as reservation:
        reservation.bind(("127.0.0.1", 0))
        port = reservation.getsockname()[1]
    env["MURMUR_PORT"] = str(port)

    def run(*args):
        return subprocess.check_output(args, cwd=state, env=env, text=True, timeout=15).strip()

    version = run(client, "--version")
    if not version.startswith("murmur ") or run(daemon, "--version") != version.replace("murmur ", "murmurd "):
        raise RuntimeError("Packaged GUI and daemon versions differ")

    with subprocess.Popen([daemon], cwd=state, env=env, stdin=subprocess.DEVNULL) as child:
        try:
            deadline = time.monotonic() + 25
            while child.poll() is None and time.monotonic() < deadline:
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=0.5):
                        break
                except OSError:
                    time.sleep(0.1)
            else:
                raise RuntimeError("The packaged gateway did not start")
            tasks = json.loads(run(client, "--url", f"http://127.0.0.1:{port}", "task", "list", "--json"))
            if child.poll() is not None or tasks.get("tasks") != []:
                raise RuntimeError("Expected a new, empty task database")
            print(f"{version} connected to its packaged daemon in {directory}")
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    child.kill()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="Murmur smoke ") as tmp:
        verify(Path(sys.argv[1]).resolve(strict=True), Path(tmp))
