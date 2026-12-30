#!/usr/bin/python3
"""A host wire fixture that never answers its own request."""

import json
import os
import pathlib
import signal
import subprocess
import sys
import time
import traceback


def fixture_error(kind, value, trace):
    with open(pathlib.Path(sys.argv[0]).parent / "fixture-error.log", "a") as saved:
        traceback.print_exception(kind, value, trace, file=saved)
    sys.__excepthook__(kind, value, trace)


sys.excepthook = fixture_error


def send(frame):
    print(json.dumps(frame), flush=True)


def receive():
    return json.loads(sys.stdin.readline())


def wait_for_operator(kind):
    marker = pathlib.Path(f"relay-fixture-{kind}")
    for _ in range(3000):
        if marker.exists():
            return
        time.sleep(0.01)
    raise AssertionError("test did not release the fixture")


def start_child_in_own_group():
    # The fallback outlasts the relay startup and disconnect test deadlines.
    child = subprocess.Popen(["/bin/sleep", "60"], preexec_fn=os.setpgrp)
    pathlib.Path("relay-child-pid").write_text(str(child.pid))
    # Keep the child alive across guard observations before replying.
    time.sleep(0.5)


def codex_usage(thread, turn, input_tokens, output_tokens):
    send({"method": "thread/tokenUsage/updated", "params": {
        "threadId": thread, "turnId": turn, "tokenUsage": {"total": {
            "inputTokens": input_tokens, "outputTokens": output_tokens,
            "cachedInputTokens": input_tokens // 2, "reasoningOutputTokens": 0,
        }},
    }})

def codex_reroute(thread, turn):
    send({"method": "model/rerouted", "params": {
        "threadId": thread, "turnId": turn, "fromModel": "fixture-codex",
        "toModel": "fixture-other-model", "reason": "fixture-reroute",
    }})


def codex_history(request, *ids):
    assert request["params"]["threadId"] == "fixture-thread"
    assert request["params"]["limit"] <= 2
    assert request["params"]["itemsView"] == "notLoaded"
    assert request["params"]["sortDirection"] == "desc"
    send({"id": request["id"], "result": {"data": [
        {"id": turn_id, "status": "completed", "items": []} for turn_id in ids
    ], "nextCursor": None, "backwardsCursor": None}})


def report(report_kind, text):
    tools = pathlib.Path(sys.argv[0]).parent
    subprocess.run(
        [tools / "hub", "agent", "report", report_kind, text], check=True,
        env={**os.environ, "HUB_TEST_USER_DIR": (tools / "user-dir").read_text()},
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
    )


def nested_call(workspace=None, prompt="Nested child"):
    tools = pathlib.Path(sys.argv[0]).parent
    project = (tools / "project").read_text()
    environment = os.environ.copy()
    environment["PATH"] = f"{tools}:/usr/bin:/bin"
    environment["HUB_TEST_USER_DIR"] = (tools / "user-dir").read_text()
    with subprocess.Popen(
        [tools / "hub", "--project", project, "mcp", "serve"], env=environment,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
    ) as process:
        def request(request_id, method, params):
            params["_meta"] = {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {
                    "extensions": {"io.modelcontextprotocol/tasks": {}},
                },
            }
            deadline = time.monotonic() + 10
            while True:
                process.stdin.write(json.dumps({"jsonrpc": "2.0", "id": request_id,
                                                "method": method, "params": params}) + "\n")
                process.stdin.flush()
                reply = json.loads(process.stdout.readline())
                assert reply.get("id") == request_id, reply
                if not reply.get("error", {}).get("data", {}).get("retryable"):
                    return reply
                # Task-lock contention is a protocol response, including at
                # admission. Never retry an accepted or failed agent execution.
                assert time.monotonic() < deadline, reply
                time.sleep(0.05)

        admitted = request(1, "tools/call", {"name": "agent_run", "arguments": {
            "kind": "codex", "workspace": workspace or os.environ["HUB_WORKSPACE_ID"],
            "prompt": prompt, "evidence": {"role": "reviewer"},
        }})
        assert "result" in admitted, admitted
        created = admitted["result"]
        assert created["resultType"] == "task"
        for request_id in range(2, 202):
            reply = request(request_id, "tasks/get", {"taskId": created["taskId"]})
            assert "result" in reply, reply
            snapshot = reply["result"]
            if snapshot["status"] == "completed":
                process.stdin.close()
                return json.dumps(snapshot["result"]["structuredContent"])
            assert snapshot["status"] == "working", snapshot
            time.sleep(0.05)
    raise AssertionError("nested client returned no result")


schema = {"type": "object", "properties": {"label": {"type": "string"}}, "required": ["label"]}
message = "Give the fixture a label"
kind = pathlib.Path(sys.argv[0]).name
start = receive()
if kind in ("gemini", "agy", "copilot", "opencode"):
    expected_flag = "--acp" if kind in ("gemini", "copilot") else "acp"
    assert expected_flag in sys.argv[1:], sys.argv
    assert start["method"] == "initialize"
    send({
        "jsonrpc": "2.0", "id": start["id"],
        "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}},
    })
    session_req = receive()
    resuming = session_req["method"] == "session/load"
    if resuming:
        assert session_req["params"]["sessionId"] == "fixture-acp-session"
        send({
            "jsonrpc": "2.0", "method": "session/update",
            "params": {
                "sessionId": "fixture-acp-session",
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "OLD REPLAY"}},
            },
        })
        result = {"models": {"currentModelId": "fixture-acp-default"}}
        if kind != "copilot":
            result["sessionId"] = "fixture-acp-session"
        if kind == "opencode":
            result["configOptions"] = [{"id": "model", "category": "model"}]
        send({"jsonrpc": "2.0", "id": session_req["id"], "result": result})
    else:
        assert session_req["method"] == "session/new"
        assert session_req["params"]["cwd"]
        send({
            "jsonrpc": "2.0", "id": session_req["id"],
            "result": {
                "sessionId": "fixture-acp-session",
                "models": {"currentModelId": "fixture-acp-default"},
                "configOptions": [{"id": "model", "category": "model"}] if kind == "opencode" else [],
            },
        })
    next_req = receive()
    if next_req["method"] in ("session/set_model", "session/set_config_option"):
        if kind == "opencode":
            assert next_req["method"] == "session/set_config_option"
            assert next_req["params"]["configId"] == "model"
            model_id = next_req["params"]["value"]
        else:
            assert next_req["method"] == "session/set_model"
            model_id = next_req["params"]["modelId"]
        if model_id == "fixture-bad-model":
            send({"jsonrpc": "2.0", "id": next_req["id"], "error": {"code": -32602, "message": "unknown model"}})
            sys.exit(0)
        send({"jsonrpc": "2.0", "id": next_req["id"], "result": {}})
        next_req = receive()
    assert next_req["method"] == "session/prompt"
    assert next_req["params"]["sessionId"] == "fixture-acp-session"
    send({
        "jsonrpc": "2.0", "id": "acp-perm-1", "method": "session/request_permission",
        "params": {
            "sessionId": "fixture-acp-session",
            "toolCall": {
                "toolCallId": "call_1", "name": "run_command", "title": "echo Acme",
                "kind": "execute", "rawInput": {"command": "echo Acme"},
            },
            "options": [
                {"optionId": "allow_once_id", "name": "Allow", "kind": "allow_once"},
                {"optionId": "reject_once_id", "name": "Deny", "kind": "reject_once"},
            ],
        },
    })
    perm_reply = receive()
    assert perm_reply["id"] == "acp-perm-1"
    decision = perm_reply["result"]["outcome"]
    verdict = decision.get("optionId", decision.get("outcome"))
    for chunk in ["ACP ", f"{kind}:{verdict}"]:
        send({
            "jsonrpc": "2.0", "method": "session/update",
            "params": {
                "sessionId": "fixture-acp-session",
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": chunk}},
            },
        })
    usage = {"inputTokens": 15, "outputTokens": 6, "cachedReadTokens": 4}
    if kind != "opencode":
        usage["cachedWriteTokens"] = 2
        usage["thoughtTokens"] = 1
    send({
        "jsonrpc": "2.0", "id": next_req["id"],
        "result": {"stopReason": "end_turn", "usage": usage},
    })
    sys.exit(0)
elif kind == "codex":
    assert start["method"] == "initialize"
    send({"id": start["id"], "result": {}})
    assert receive()["method"] == "initialized"
    thread = receive()
    assert "approvalsReviewer" not in thread["params"]
    follow_up = thread["method"] == "thread/resume"
    if follow_up:
        assert thread["params"]["threadId"] == "fixture-thread"
        assert thread["params"]["excludeTurns"] is True
    else:
        assert thread["method"] == "thread/start"
    model = thread["params"].get("model")
    if model == "fixture-startup-handover":
        pathlib.Path("relay-startup-execution").write_text(os.environ["HUB_EXECUTION_ID"])
        wait_for_operator(kind)
        sys.exit(23)
    if model == "fixture-startup-failure":
        print("fixture private startup stderr", file=sys.stderr)
        sys.exit(23)
    if model == "fixture-process-group":
        start_child_in_own_group()
    returned_thread = "fixture-thread"
    if model == "fixture-mismatch":
        returned_thread = "wrong-thread"
    send({"id": thread["id"], "result": {"thread": {"id": returned_thread}, "model": "fixture-codex"}})
    turn = receive()
    previous = None
    if turn["method"] == "thread/turns/list":
        assert follow_up
        previous = "external-turn" if model == "fixture-history-advanced" else "fixture-turn"
        codex_history(turn, previous)
        turn = receive()
    assert turn["method"] == "turn/start"
    assert turn["params"]["threadId"] == "fixture-thread"
    prompt = turn["params"]["input"][0]["text"]
    assert (prompt == "Ask again") == follow_up
    turn_id = "fixture-resumed-turn" if follow_up else "fixture-turn"
    send({"id": turn["id"], "result": {"turn": {"id": turn_id}}})
    if prompt == "Ask without waiting":
        for name, status in [("docs", "failed"), ("calendar", "failed"), ("docs", "ready")]:
            send({"method": "mcpServer/startupStatus/updated", "params": {
                "threadId": "fixture-thread", "name": name, "environmentId": "dev",
                "status": status, "failureReason": "reauthenticationRequired" if status == "failed" else None,
                "error": "private-diagnostic" if status == "failed" else None}})
        for item in [
            {"type": "agentMessage", "text": "Review complete"},
            {"type": "agentMessage", "id": "private-id", "text": "Which branch?",
             "delivery": "async", "questions": [{"title": "Which branch?", "options": ["work", "test"]}]},
        ]:
            send({"method": "item/completed", "params": {
                "threadId": "fixture-thread", "turnId": turn_id, "item": item}})
        send({"method": "turn/completed", "params": {"threadId": "fixture-thread",
             "turn": {"id": turn_id, "status": "completed"}}})
        sys.exit(0)
    if prompt in ("Nested child", "Nested grandchild"):
        grandchild = pathlib.Path(sys.argv[0]).parent / "trace-grandchild"
        if prompt == "Nested child" and grandchild.exists():
            send({"method": "item/completed", "params": {"threadId": "fixture-thread", "turnId": turn_id,
                 "item": {"type": "agentMessage", "text": nested_call(grandchild.read_text(), "Nested grandchild")}}})
        codex_usage("fixture-thread", "fixture-turn", 12, 4)
        send({"method": "turn/completed", "params": {"threadId": "fixture-thread",
             "turn": {"id": "fixture-turn", "status": "completed"}}})
        sys.exit(0)
    if prompt == "Report, then ask":
        pathlib.Path("relay-turn-started").touch()
        wait_for_operator("report")
        report("progress", "tests pass")
        wait_for_operator(kind)
    if prompt == "Leave a report":
        review = pathlib.Path(os.environ["HUB_ARTIFACTS_DIR"], "review.md")
        review.write_text("No findings")
        send({"method": "item/completed", "params": {"threadId": "fixture-thread", "turnId": turn_id,
             "item": {"type": "agentMessage", "text": str(review)}}})
        send({"method": "turn/completed", "params": {"threadId": "fixture-thread",
             "turn": {"id": turn_id, "status": "completed"}}})
        sys.exit(0)
    if prompt == "Work until released":
        pathlib.Path("relay-turn-started").touch()
        wait_for_operator(kind)
        send({"method": "turn/completed", "params": {"threadId": "fixture-thread",
             "turn": {"id": turn_id, "status": "completed"}}})
        sys.exit(0)
    if prompt == "Finish when stopped":
        def finish(*_):
            send({"method": "turn/completed", "params": {"threadId": "fixture-thread",
                 "turn": {"id": turn_id, "status": "completed"}}})
            os._exit(0)
        signal.signal(signal.SIGTERM, finish)
        pathlib.Path("relay-turn-started").touch()
        while True:
            signal.pause()
    if prompt == "Exit when stopped":
        pathlib.Path("relay-turn-started").touch()
        while True:
            signal.pause()
    if prompt == "Stay open after finishing":
        send({"method": "turn/completed", "params": {"threadId": "fixture-thread",
             "turn": {"id": turn_id, "status": "completed"}}})
        while True:
            signal.pause()
    if prompt in ("Request a file change first", "Repeat a request ID"):
        unsupported = {"id": "unsupported", "method": "item/fileChange/requestApproval",
                       "params": {"threadId": "fixture-thread", "turnId": turn_id}}
        send(unsupported)
        reply = receive()
        assert reply["id"] == "unsupported" and "error" in reply, reply
        if prompt == "Repeat a request ID":
            send(unsupported)
            while True:
                signal.pause()
    question = {"id": "source-question", "method": "mcpServer/elicitation/request", "params": {
        "threadId": "fixture-thread", "turnId": turn_id, "serverName": "fixture-server",
        "message": message, "mode": "form", "requestedSchema": schema,
    }}
    native_approval = prompt == "Review a native command"
    if native_approval:
        question = {"id": "source-question", "method": "item/commandExecution/requestApproval",
                    "params": {"threadId": "fixture-thread", "turnId": turn_id,
                               "cwd": os.getcwd(), "command": "printf Acme"}}
    send(question)
    if model == "fixture-usage-burst":
        for counter in range(1, 65):
            codex_usage("fixture-thread", turn_id, counter, 1)
            codex_usage("fixture-thread", "foreign-turn", 99000 + counter, 99000)
        pathlib.Path("relay-usage-sent").touch()
    if prompt == "Withdraw while parked":
        wait_for_operator("withdraw-ready")
        send({"method": "serverRequest/resolved", "params": {
            "threadId": "fixture-thread", "requestId": question["id"],
        }})
        pathlib.Path("relay-withdrawn").touch()
        wait_for_operator("withdraw-complete")
        send({"method": "turn/completed", "params": {"threadId": "fixture-thread",
             "turn": {"id": turn_id, "status": "completed"}}})
        # Keep the native pipe open until the parked MCP round is drained.
        sys.stdin.readline()
        sys.exit(0)
    if prompt in ("Withdraw first", "Exit while waiting"):
        wait_for_operator(kind)
        for _ in range(24):
            send({"method": "item/agentMessage/delta", "params": {"delta": "irrelevant"}})
        if prompt == "Exit while waiting":
            sys.exit(1)
        send({"method": "serverRequest/resolved", "params": {
            "threadId": "fixture-thread", "requestId": question["id"],
        }})
        question["id"] = "next-question"
        send(question)
    reply = receive()
    assert reply["id"] == question["id"]
    if prompt == "Ask 130 questions":
        for index in range(2, 131):
            question["id"] = f"question-{index}"
            send(question)
            reply = receive()
            assert reply["id"] == question["id"]
    if native_approval:
        label = reply["result"]["decision"]
    else:
        action = reply["result"]["action"]
        label = reply["result"]["content"]["label"] if action == "accept" else action
    if model != "fixture-usage-burst":
        codex_usage("fixture-thread", turn_id, 100 if follow_up else 20, 4 if follow_up else 2)
    codex_usage("fixture-thread", turn_id, 120 if follow_up else 100, 9 if follow_up else 4)
    codex_usage("foreign-thread", turn_id, 88888, 88888)
    codex_usage("fixture-thread", "foreign-turn", 99999, 99999)
    codex_reroute("fixture-thread", "foreign-turn")
    if model == "fixture-model-reroute":
        codex_reroute("fixture-thread", turn_id)
    send({"method": "item/completed", "params": {"threadId": "fixture-thread", "turnId": turn_id,
         "item": {"type": "agentMessage", "text": label}}})
    send({"method": "turn/completed", "params": {"threadId": "fixture-thread",
         "turn": {"id": turn_id, "status": "completed"}}})
    if previous == "fixture-turn":
        history = receive()
        assert history["method"] == "thread/turns/list"
        tail = "external-turn" if model == "fixture-history-race" else previous
        codex_history(history, turn_id, tail)
else:
    assert start["request"]["subtype"] == "initialize"
    if "fixture-root" in sys.argv:
        print("fixture private startup stderr: --dangerously-skip-permissions cannot be used with root/sudo privileges", file=sys.stderr)
        sys.exit(37)
    if "fixture-limit" in sys.argv or "fixture-late-limit" in sys.argv:
        if "fixture-late-limit" in sys.argv:
            send({"type": "control_response", "response": {"subtype": "success", "request_id": start["request_id"]}})
            assert receive()["type"] == "user"
        print("--dangerously-skip-permissions cannot be used with root/sudo privileges", file=sys.stderr)
        print("x" * 16384, file=sys.stderr)
        print("fixture private startup stderr: refusing to launch, usage limit reached", file=sys.stderr)
        print("resets at 2099-01-01T02:00:00.125+02:00", file=sys.stderr)
        sys.exit(37)
    if "--model" in sys.argv and sys.argv[sys.argv.index("--model") + 1] == "fixture-process-group":
        start_child_in_own_group()
    send({"type": "control_response", "response": {"subtype": "success", "request_id": start["request_id"]}})
    assert "--resume" not in sys.argv
    user = receive()
    assert user["type"] == "user"
    prompt = user["message"]["content"]
    send({"type": "system", "subtype": "init", "session_id": "fixture-session"})
    if "fixture-echo" in sys.argv:
        assert sys.argv.count("--model") == 1 and sys.argv[sys.argv.index("--model") + 1] == "fixture-echo"
        assert prompt not in sys.argv
        assert not any(arg.startswith(("--system-prompt", "--append-system-prompt")) for arg in sys.argv)
        send({"type": "result", "subtype": "success", "is_error": False,
              "session_id": "fixture-session", "result": prompt})
        sys.exit(0)
    usage = {"input_tokens": 3, "output_tokens": 7, "cache_read_input_tokens": 11,
             "cache_creation_input_tokens": 13}
    model_usage = {"fixture-claude": {"inputTokens": 3, "outputTokens": 7, "cacheReadInputTokens": 11,
                                     "cacheCreationInputTokens": 13}}
    if prompt == "Nest one":
        target = pathlib.Path(sys.argv[0]).parent / "trace-child"
        send({"type": "result", "subtype": "success", "is_error": False,
              "session_id": "fixture-session", "result": nested_call(target.read_text() if target.exists() else None),
              "usage": usage, "modelUsage": model_usage})
        sys.exit(0)
    question = {"type": "control_request", "request_id": "source-question", "request": {
        "subtype": "elicitation", "mcp_server_name": "fixture-server", "message": message,
        "mode": "form", "requested_schema": schema,
    }}
    send(question)
    if prompt == "Withdraw first":
        wait_for_operator(kind)
        send({"type": "control_cancel_request", "request_id": question["request_id"]})
        question["request_id"] = "next-question"
        send(question)
    reply = receive()["response"]
    assert reply["request_id"] == question["request_id"]
    action = reply["response"]["action"]
    assert action in ("accept", "decline", "cancel")
    label = reply["response"]["content"]["label"] if action == "accept" else action
    send({"type": "result", "subtype": "success", "is_error": False,
          "session_id": "fixture-session", "result": label,
          "usage": usage, "modelUsage": model_usage})
