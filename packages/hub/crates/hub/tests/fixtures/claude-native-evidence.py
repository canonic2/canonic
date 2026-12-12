"""Offline installed-host reproduction.

Usage: python3 crates/hub/tests/fixtures/claude-native-evidence.py OUTPUT_DIR [--hub HUB]
Uses the installed Claude CLI, a real owned PTY and a scripted loopback provider.
Every profile, project and transcript belongs to OUTPUT_DIR. No credentials are
copied. evidence.json contains allowlisted metadata from native session files.
"""
import argparse
import errno
import fcntl
import http.server
import json
import os
import pathlib
import select
import shlex
import shutil
import signal
import struct
import subprocess
import sys
import termios
import threading
import time


def hook(output):
    event = json.load(sys.stdin)
    with open(output, "a") as saved:
        saved.write(json.dumps({key: event[key] for key in [
            "session_id", "hook_event_name", "agent_id", "transcript_path",
            "agent_transcript_path", "tool_use_id", "tool_name", "prompt_id"
        ] if key in event}) + "\n")


class Provider(http.server.BaseHTTPRequestHandler):
    requests = 0
    spawned = False
    finished = threading.Event()

    def log_message(self, *_):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("content-length", 0))) or b"{}")
        if "count_tokens" in self.path:
            data = json.dumps({"input_tokens": 10}).encode()
            self.send_response(200)
            self.end_headers()
            self.wfile.write(data)
            return
        Provider.requests += 1
        number = Provider.requests
        names = {tool.get("name") for tool in body.get("tools", [])}
        agent = next((name for name in ["Agent", "Task"] if name in names), None)
        spawn = agent and not Provider.spawned
        if spawn:
            Provider.spawned = True
        content = ([{"type": "tool_use", "id": "toolu_fixture_spawn", "name": agent,
                    "input": {"description": "Acme fixture", "subagent_type": "general-purpose",
                              "prompt": "Return the Acme fixture result."}}] if spawn else
                   [{"type": "text", "text": "Acme fixture finished."}])
        usage = {"input_tokens": 10, "output_tokens": 7,
                 "cache_read_input_tokens": 3, "cache_creation_input_tokens": 2}
        message = {"id": "msg_fixture_" + str(number), "type": "message", "role": "assistant",
                   "model": body.get("model", "claude-fixture"), "content": content,
                   "stop_reason": "tool_use" if spawn else "end_turn", "stop_sequence": None,
                   "usage": usage}
        self.send_response(200)
        if not body.get("stream"):
            self.send_header("content-type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps(message).encode())
        else:
            self.send_header("content-type", "text/event-stream")
            self.end_headers()

            def event(name, fields):
                value = {"type": name, **fields}
                self.wfile.write(("event: " + name + "\ndata: " + json.dumps(value) + "\n\n").encode())

            event("message_start", {"message": {**message, "content": [], "stop_reason": None,
                                                "usage": {**usage, "output_tokens": 0}}})
            block = content[0]
            event("content_block_start", {"index": 0, "content_block":
                  {**block, "input": {}} if spawn else {"type": "text", "text": ""}})
            event("content_block_delta", {"index": 0, "delta":
                  {"type": "input_json_delta", "partial_json": json.dumps(block["input"])} if spawn else
                  {"type": "text_delta", "text": block["text"]}})
            event("content_block_stop", {"index": 0})
            event("message_delta", {"delta": {"stop_reason": message["stop_reason"], "stop_sequence": None},
                                    "usage": {"output_tokens": 7}})
            event("message_stop", {})
        self.wfile.flush()
        if number >= 3:
            Provider.finished.set()


def main(root, hub=None):
    root.mkdir(parents=True, exist_ok=False)
    root = root.resolve()
    project, profile, home = [root / name for name in ["project", "profile", "home"]]
    for directory in [project, profile, home, project / ".claude"]:
        directory.mkdir(parents=True, exist_ok=True)
    metadata = {"hasCompletedOnboarding": True, "theme": "dark", "bypassPermissionsModeAccepted": True,
                "customApiKeyResponses": {"approved": ["acme-local-test-key"], "rejected": []},
                "projects": {str(project): {"hasTrustDialogAccepted": True, "hasCompletedProjectOnboarding": True}}}
    (profile / ".claude.json").write_text(json.dumps(metadata))
    (home / ".claude.json").write_text(json.dumps(metadata))
    output = root / "hooks.jsonl"
    command = " ".join(shlex.quote(word) for word in [sys.executable, str(pathlib.Path(__file__).resolve()), "--hook", str(output)])
    names = ["SessionStart", "SessionEnd", "UserPromptSubmit", "SubagentStart", "SubagentStop", "PostToolUse", "Stop"]
    settings = {"permissions": {"allow": ["Agent"]},
                "hooks": {name: [{"hooks": [{"type": "command", "command": command}]}] for name in names}}
    (project / ".claude" / "settings.local.json").write_text(json.dumps(settings))
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Provider)
    serving = threading.Thread(target=server.serve_forever)
    env = {"PATH": os.environ["PATH"], "HOME": str(home), "CLAUDE_CONFIG_DIR": str(profile),
           "ANTHROPIC_API_KEY": "acme-local-test-key", "ANTHROPIC_BASE_URL": "http://127.0.0.1:" + str(server.server_port),
           "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1", "TERM": "xterm-256color", "NO_COLOR": "1"}
    if hub:
        hub = hub.resolve()
        env["PATH"] = str(hub.parent) + os.pathsep + env["PATH"]
        env["HUB_TEST_USER_DIR"] = str(root / "hub-user")
        setup = subprocess.run([str(hub), "--project", str(project), "setup", "--agent", "claude", "--yes", "--json"],
                               cwd=project, env=env, capture_output=True, text=True, timeout=30)
        (root / "setup.json").write_text(setup.stdout)
        (root / "setup.stderr").write_text(setup.stderr)
        setup.check_returncode()
    cli = shutil.which("claude")
    version = subprocess.check_output([cli, "--version"], env=env, text=True, timeout=10).strip()
    master, slave = os.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 45, 120, 0, 0))

    def terminal():
        os.setsid()
        fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

    # Fork before the HTTP serving thread starts; preexec_fn must not run in a
    # child forked from a multithreaded Python process.
    child = subprocess.Popen([cli, "--permission-mode", "default", "--model", "claude-sonnet-4-6",
                              "--setting-sources", "project,local", "Run the Acme fixture."], cwd=project, env=env,
                             stdin=slave, stdout=slave, stderr=slave, preexec_fn=terminal)
    os.close(slave)
    serving.start()
    (root / "process.json").write_text(json.dumps({"helper": os.getpid(), "child": child.pid}))
    transcript = bytearray()
    exit_sent = False
    exit_confirmed = False
    try:
        deadline = time.monotonic() + 45
        while time.monotonic() < deadline and child.poll() is None:
            ready, _, _ = select.select([master], [], [], 0.05)
            if ready:
                try:
                    data = os.read(master, 65536)
                except OSError as error:
                    if error.errno == errno.EIO:
                        break
                    raise
                transcript.extend(data)
                (root / "terminal.txt").write_bytes(transcript)
                for _ in range(data.count(b"\x1b[6n")):
                    os.write(master, b"\x1b[1;1R")
                if exit_sent and not exit_confirmed and b"Exit and stop tasks" in transcript:
                    os.write(master, b"\r")
                    exit_confirmed = True
            if Provider.finished.is_set() and not exit_sent and output.exists():
                events = [json.loads(line) for line in output.read_text().splitlines()]
                stopped_child = any(event["hook_event_name"] == "SubagentStop" for event in events)
                stopped_parent = events and events[-1]["hook_event_name"] == "Stop" and not events[-1].get("agent_id")
                if stopped_child and stopped_parent:
                    os.write(master, b"/exit\r")
                    exit_sent = True
        if not Provider.finished.is_set():
            raise RuntimeError("Native fixture did not complete; terminal text is kept in fixture terminal.txt")
        child.wait(timeout=10)
    finally:
        server.shutdown()
        serving.join()
        server.server_close()
        (root / "terminal.txt").write_bytes(transcript)
        os.close(master)
        if child.poll() is None:
            os.killpg(child.pid, signal.SIGTERM)
            try:
                child.wait(timeout=3)
            except subprocess.TimeoutExpired:
                os.killpg(child.pid, signal.SIGKILL)
                child.wait(timeout=3)
    hooks = [json.loads(line) for line in output.read_text().splitlines()]
    paths = {event.get("transcript_path") for event in hooks} | {event.get("agent_transcript_path") for event in hooks}
    evidence = {"version": version, "requests": Provider.requests, "hooks": hooks, "transcripts": []}
    for name in sorted(path for path in paths if path):
        path = pathlib.Path(name)
        if not path.is_relative_to(root) or not path.is_file():
            continue
        entries = []
        for line in path.read_text().splitlines():
            row = json.loads(line)
            entry = {key: row[key] for key in ["type", "uuid", "parentUuid", "sessionId", "agentId", "version", "isSidechain"] if key in row}
            if isinstance(row.get("message"), dict):
                entry["message"] = {key: row["message"][key] for key in ["id", "model", "usage", "stop_reason"] if key in row["message"]}
                entry["tools"] = [{key: block[key] for key in ["type", "id", "name", "tool_use_id"] if key in block}
                                  for block in row["message"].get("content", []) if isinstance(block, dict)]
            entries.append(entry)
        meta = path.with_suffix(".meta.json")
        evidence["transcripts"].append({"path": str(path.relative_to(root)), "entries": entries,
                                        "metadata": json.loads(meta.read_text()) if meta.exists() else None})
    (root / "evidence.json").write_text(json.dumps(evidence, indent=2) + "\n")
    if hub:
        query = subprocess.run([str(hub), "--project", str(project), "trace", "list", "--limit", "100", "--json"],
                               cwd=project, env=env, capture_output=True, text=True, timeout=15)
        (root / "traces.json").write_text(query.stdout)
        (root / "traces.stderr").write_text(query.stderr)
        query.check_returncode()
        result = json.loads(query.stdout)
        spans = result["data"]["items"]
        sessions = [span for span in spans if span["kind"] == "session"]
        children = [span for span in spans if span["kind"] == "subagent"]
        measurements = [span for span in spans if span.get("measurement")]
        assert len(sessions) == 1, result
        assert children, result
        assert len(measurements) >= 3, result
        assert all(span["tokens"]["input"] == 10 and span["tokens"]["output"] == 7 for span in measurements), result
        assert all(span["trace_id"] == sessions[0]["trace_id"] for span in spans), result
        assert all(span.get("parent_span_id") for span in children + measurements), result
        assert "Acme fixture finished." not in query.stdout
    print(json.dumps({"version": version, "requests": Provider.requests, "evidence": str(root / "evidence.json")}))


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--hook":
        hook(sys.argv[2])
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("output", type=pathlib.Path)
        parser.add_argument("--hub", type=pathlib.Path)
        args = parser.parse_args()
        try:
            main(args.output, args.hub)
        finally:
            root = args.output.resolve()
            if args.hub and (root / "project" / ".hub" / "local" / "state").is_dir():
                env = {"PATH": os.environ["PATH"], "HOME": str(root / "home"),
                       "HUB_TEST_USER_DIR": str(root / "hub-user")}
                stopped = subprocess.run([str(args.hub.resolve()), "--project", str(root / "project"), "manager", "stop", "--json"],
                                         env=env, capture_output=True, text=True, timeout=15)
                (root / "manager-stop.json").write_text(stopped.stdout)
                (root / "manager-stop.stderr").write_text(stopped.stderr)
                stopped.check_returncode()
