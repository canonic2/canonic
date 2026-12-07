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
    send({"id": thread["id"], "result": {"thread": {"id": returned_thread}}})
    turn = receive()
    assert turn["method"] == "turn/start"
    assert turn["params"]["threadId"] == "fixture-thread"
    prompt = turn["params"]["input"][0]["text"]
    assert (prompt == "Ask again") == follow_up
    send({"id": turn["id"], "result": {"turn": {"id": "fixture-turn"}}})
    question = {"id": "source-question", "method": "mcpServer/elicitation/request", "params": {
        "threadId": "fixture-thread", "turnId": "fixture-turn", "serverName": "fixture-server",
        "message": message, "mode": "form", "requestedSchema": schema,
    }}
    send(question)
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
    assert reply["id"] == question["id"] and reply["result"]["action"] == "accept"
    label = reply["result"]["content"]["label"]
    send({"method": "item/completed", "params": {"threadId": "fixture-thread", "turnId": "fixture-turn",
         "item": {"type": "agentMessage", "text": label}}})
    send({"method": "turn/completed", "params": {"threadId": "fixture-thread",
         "turn": {"id": "fixture-turn", "status": "completed"}}})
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
          "session_id": "fixture-session", "result": reply["response"]["content"]["label"]})
