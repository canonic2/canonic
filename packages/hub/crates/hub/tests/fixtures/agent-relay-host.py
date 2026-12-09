#!/usr/bin/python3
"""A host wire fixture that never answers its own request."""

import json
import os
import pathlib
import subprocess
import sys
import time


def send(frame):
    print(json.dumps(frame), flush=True)


def receive():
    return json.loads(sys.stdin.readline())


def wait_for_operator(kind):
    marker = pathlib.Path(f"relay-fixture-{kind}")
    for _ in range(500):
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


def nested_call():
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
            process.stdin.write(json.dumps({"jsonrpc": "2.0", "id": request_id,
                                            "method": method, "params": params}) + "\n")
            process.stdin.flush()
            return json.loads(process.stdout.readline())

        created = request(1, "tools/call", {"name": "agent_run", "arguments": {
            "kind": "codex", "workspace": os.environ["HUB_WORKSPACE_ID"],
            "prompt": "Nested child", "evidence": {"role": "reviewer"},
        }})["result"]
        assert created["resultType"] == "task"
        for request_id in range(2, 202):
            reply = request(request_id, "tasks/get", {"taskId": created["taskId"]})
            if reply.get("error", {}).get("data", {}).get("retryable"):
                time.sleep(0.05)
                continue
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
if kind == "codex":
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
    if prompt == "Nested child":
        codex_usage("fixture-thread", "fixture-turn", 12, 4)
        send({"method": "turn/completed", "params": {"threadId": "fixture-thread",
             "turn": {"id": "fixture-turn", "status": "completed"}}})
        sys.exit(0)
    if prompt == "Work until released":
        pathlib.Path("relay-turn-started").touch()
        wait_for_operator(kind)
        send({"method": "turn/completed", "params": {"threadId": "fixture-thread",
             "turn": {"id": turn_id, "status": "completed"}}})
        sys.exit(0)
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
    if "--model" in sys.argv and sys.argv[sys.argv.index("--model") + 1] == "fixture-process-group":
        start_child_in_own_group()
    send({"type": "control_response", "response": {"subtype": "success", "request_id": start["request_id"]}})
    assert "--resume" not in sys.argv
    user = receive()
    assert user["type"] == "user"
    prompt = user["message"]["content"]
    send({"type": "system", "subtype": "init", "session_id": "fixture-session"})
    usage = {"input_tokens": 3, "output_tokens": 7, "cache_read_input_tokens": 11,
             "cache_creation_input_tokens": 13}
    model_usage = {"fixture-claude": {"inputTokens": 3, "outputTokens": 7, "cacheReadInputTokens": 11,
                                     "cacheCreationInputTokens": 13}}
    if prompt == "Nest one":
        send({"type": "result", "subtype": "success", "is_error": False,
              "session_id": "fixture-session", "result": nested_call(),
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
    assert reply["request_id"] == question["request_id"] and reply["response"]["action"] == "accept"
    send({"type": "result", "subtype": "success", "is_error": False,
          "session_id": "fixture-session", "result": reply["response"]["content"]["label"],
          "usage": usage, "modelUsage": model_usage})
