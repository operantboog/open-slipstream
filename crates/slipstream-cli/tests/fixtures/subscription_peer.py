#!/usr/bin/env python3
"""Synthetic Codex 0.166.0 stdio peer. No subprocesses or network. Only cancel creates a private PID marker."""
import base64
import json
import os
import signal
import sys

THREAD = "00000000-0000-7000-8000-000000000001"
TURN = "00000000-0000-7000-8000-000000000002"
OTHER = "00000000-0000-7000-8000-000000000003"
LOCK = {"type": "readOnly", "networkAccess": False}
CASES = """
account-only text image local-image locked merged-config shell web thread-mcp exit wrong-account signed-out mcp mcp-page provider sandbox
network persistent instructions approval denied other-turn other-thread other-completion
missing interrupted failed wait cancel oversize truncated mcp-startup mcp-event
browser_use browser_use_external browser_use_full_cdp_access
settings-ok settings-early-model settings-provider settings-sandbox settings-network
settings-cwd settings-approval settings-thread settings-model reroute-early reroute
hook-started hook-completed shutdown-hook early-tool reply-tool started-tool completion-tool
""".split()


def check(ok):
    if not ok:
        raise ValueError("protocol mismatch")


def send(**obj):
    print(json.dumps(obj, separators=(",", ":")), flush=True)


def settings(cwd, thread=THREAD, model="gpt-5.4", effort="low", **changes):
    # ThreadSettingsUpdatedNotification uses sandboxPolicy, unlike thread/start.
    profile = dict(cwd=cwd, model=model, modelProvider="openai", effort=effort,
                   approvalPolicy="never", approvalsReviewer="user", sandboxPolicy=LOCK,
                   collaborationMode=dict(mode="default", settings=dict(model=model)))
    profile.update(changes)
    send(method="thread/settings/updated", params=dict(threadId=thread, threadSettings=profile))


def reroute():
    send(method="model/rerouted",
         params=dict(threadId=THREAD, turnId=TURN, fromModel="gpt-5.4", toModel="fixture-other",
                     reason="highRiskCyberActivity"))


def hook(cwd, phase, shutdown=False):
    run = dict(id="hook", displayOrder=1, entries=[],
               eventName="sessionEnd" if shutdown else "preModelRequest",
               executionMode="sync", handlerType="command", scope="thread" if shutdown else "turn",
               sourcePath=cwd + "/fixture",
               startedAt=1, status="running" if phase == "started" else "completed")
    send(method="hook/" + phase, params=dict(threadId=THREAD, turnId=None if shutdown else TURN, run=run))


def check_input(case, turn, start, markers):
    check(turn["threadId"] == THREAD and turn.get("cwd", start["cwd"]) == start["cwd"])
    check(turn.get("approvalPolicy", "never") == "never")
    sandbox = turn.get("sandboxPolicy", LOCK)
    check(sandbox["type"] == "readOnly" and sandbox.get("networkAccess", False) is False)
    items = turn["input"]
    text = [i["text"] for i in items if i["type"] == "text"]
    images = [i for i in items if i["type"] in ("image", "localImage")]
    check(text and all(isinstance(t, str) and t.strip() for t in text))
    check(len(text) + len(images) == len(items) and len(images) <= 1)
    if markers:
        check(any("fixture-user" in t for t in text))
        check(any("fixture-system" in t for t in text + [
            start.get("baseInstructions") or "", start.get("developerInstructions") or ""
        ]))
    if case in ("text", "locked"):
        check(not images)
    if case in ("image", "local-image"):
        check(images and images[0]["type"] == ("image" if case == "image" else "localImage"))
    for image in images:
        if image["type"] == "image":
            header, data = image["url"].split(",", 1)
            check(header in ("data:image/jpeg;base64", "data:image/png;base64"))
            check("fileId" not in image and base64.b64decode(data, validate=True))
        else:
            path = image["path"]
            check(os.path.dirname(path) == start["cwd"])
            check(os.path.basename(path) not in ("", ".", ".."))


def serve(case, markers=False):
    check(case in CASES)
    seen = set()

    def read():
        line = sys.stdin.buffer.readline(8 * 1024 * 1024 + 1)
        check(line.endswith(b"\n"))
        message = json.loads(line)
        if message["method"] == "initialized":
            check("id" not in message)
        else:
            key = message["id"]
            check(type(key) in (str, int) and key not in seen)
            seen.add(key)
        return message.get("id"), message["method"], message.get("params")

    key, method, params = read()
    check(method == "initialize" and params["clientInfo"]["name"] and params["clientInfo"]["version"])
    send(id=key, result=dict(userAgent="fixture/0.166.0", codexHome="/fixture",
                            platformFamily="unix", platformOs="macos"))
    check(read()[1] == "initialized")
    key, method, params = read()
    check(method == "account/read" and set(params) == {"refreshToken"}
          and params["refreshToken"] is False)
    account = dict(type="chatgpt", email=None, planType="plus")
    if case == "wrong-account":
        account = {"type": "apiKey"}
    if case == "signed-out":
        account = None
    send(id=key, result=dict(account=account, requiresOpenaiAuth=True))

    # A client that incorrectly continues after a bad preflight can still get
    # a plausible answer. A negative test must catch that success.
    probes = set()
    while True:
        if case == "account-only" and len(probes)==2:
            check(sys.stdin.buffer.readline() == b"")
            return
        key, method, params = read()
        if method == "thread/start":
            break
        check(method not in probes and isinstance(params, dict))
        probes.add(method)
        if method == "mcpServerStatus/list":
            check(params.get("cursor") is None and params.get("serverName") is None)
            server = dict(name="fixture", authStatus="unsupported", tools={},
                          resources=[], resourceTemplates=[])
            send(id=key, result=dict(data=[server] if case == "mcp" else [],
                                     nextCursor="another" if case == "mcp-page" else None))
        elif method == "config/read":
            config = dict(model_provider="openai", approval_policy="never",
                          sandbox_mode="read-only", web_search="disabled", mcp_servers={})
            disabled = {arg[9:-6] : False for arg in sys.argv if arg.startswith("features.") and arg.endswith("=false")}
            config.update(features=disabled, notify=[], project_doc_max_bytes=0)
            if case == "merged-config":
                config["mcp_servers"] = {"dummy": {"enabled": False}}
            elif case == "shell":
                config["features"]["shell_tool"] = True
            elif case.startswith("browser_use"):
                config["features"][case] = True
            elif case == "web":
                config["web_search"] = "live"
            send(id=key, result=dict(config=config, origins={}, layers=[]))
        else:
            raise ValueError
    if case == "locked":
        check("mcpServerStatus/list" in probes)
    check(params["ephemeral"] is True and params["modelProvider"] == "openai")
    check(params["sandbox"] == "read-only" and params["approvalPolicy"] == "never")
    cwd = params["cwd"]
    check(os.path.isabs(cwd) and cwd == os.getcwd())
    provider = "fixture" if case == "provider" else "openai"
    thread = dict(id=THREAD, sessionId=THREAD, cliVersion="0.166.0", source="appServer",
                  createdAt=1, updatedAt=1, cwd=cwd, preview="", projectId=None, turns=[],
                  status={"type": "idle"}, ephemeral=case != "persistent", modelProvider=provider)
    policy = dict(LOCK, networkAccess=case == "network")
    if case == "sandbox":
        policy = {"type": "workspaceWrite"}
    sources = [cwd + "/foreign"] if case == "instructions" else []
    if case == "settings-ok":
        send(method="thread/started", params=dict(thread=thread))
        settings(cwd, effort="medium")
    elif case == "settings-early-model":
        settings(cwd, model="fixture-other")
    send(id=key, result=dict(thread=thread, cwd=cwd, model=params.get("model") or "gpt-5.4",
                             modelProvider=provider, approvalPolicy="never", approvalsReviewer="user",
                             sandbox=policy, instructionSources=sources))

    key, method, listing = read()
    check(method == "mcpServerStatus/list" and listing["threadId"] == THREAD)
    if case == "mcp-startup":
        send(method="mcpServer/startupStatus/updated",
             params=dict(name="fixture", status="ready", threadId=THREAD))
    # A client ignoring changes before the listing reply will still get a
    # successful turn, so a false acceptance cannot pass as a peer error.
    if case == "settings-provider":
        settings(cwd, modelProvider="fixture")
    elif case == "settings-sandbox":
        settings(cwd, sandboxPolicy={"type": "workspaceWrite"})
    elif case == "settings-network":
        settings(cwd, sandboxPolicy=dict(LOCK, networkAccess=True))
    elif case == "settings-cwd":
        settings(cwd + "/foreign")
    elif case == "settings-approval":
        settings(cwd, approvalPolicy="on-request")
    elif case == "settings-thread":
        settings(cwd, thread=OTHER)
    elif case == "settings-ok":
        settings(cwd, sandboxPolicy={"type": "readOnly"})
    send(id=key, result=dict(data=[server] if case == "thread-mcp" else [], nextCursor=None))
    key, method, turn = read()
    check(method == "turn/start")
    check_input(case, turn, params, markers)
    if case in ("text","image"):
        expected = "fixture-user projected" if case=="image" else "fixture-user full"
        check(turn["input"][0]["text"] == expected)
    if case == "denied":
        send(id=key, error=dict(code=-32000, message="fixture-private-error"))
        return
    state = dict(id=TURN, status="inProgress", items=[], error=None)
    forbidden = dict(type="webSearch", id="fixture-tool", query="fixture")
    if case == "reroute-early":
        reroute()
    elif case == "early-tool":
        send(method="item/started",
             params=dict(threadId=THREAD, turnId=TURN, startedAtMs=1001, item=forbidden))
    elif case == "hook-started":
        hook(cwd, "started")
    send(id=key, result={"turn": dict(state, items=[forbidden]) if case == "reply-tool" else state})
    send(method="turn/started", params=dict(threadId=THREAD,
                                            turn=dict(state, items=[forbidden]) if case == "started-tool" else state))
    if case == "settings-model":
        settings(cwd, model="fixture-other")
    elif case == "settings-ok":
        settings(cwd)
    elif case == "reroute":
        reroute()
    elif case == "hook-completed":
        hook(cwd, "completed")
    if case == "mcp-event":
        send(method="mcpServer/event/stream/notification",
             params=dict(subscriptionId="fixture",
                         notification=dict(method="notifications/tools/list_changed", params={})))
    if case == "cancel":
        check(os.path.dirname(cwd) == os.environ["TMPDIR"])
        check(os.path.basename(cwd).startswith("slipstream-codex-"))
        os.mkdir(f"waiting-{os.getpid()}", mode=0o700)
        # The alarm bounds this wait. Closing stdin alone must not satisfy the test.
        signal.pause()
        raise ValueError
    if case == "wait":
        key, method, params = read()
        check(method == "turn/interrupt" and params == dict(threadId=THREAD, turnId=TURN))
        send(id=key, result={})
    if case == "approval":
        send(id="approval", method="item/commandExecution/requestApproval",
             params=dict(threadId=THREAD, turnId=TURN, itemId="blocked", startedAtMs=1001))

    def item(phase, text, thread_id=THREAD, turn_id=TURN):
        message = dict(type="agentMessage", id=phase, phase=phase, text=text)
        send(method="item/completed", params=dict(threadId=thread_id, turnId=turn_id,
                                                  completedAtMs=1002, item=message))

    item("commentary", "fixture-commentary")
    item("partial_answer", "fixture-partial")
    if case not in ("missing", "wait"):
        item("final_answer", "x" * (2 * 1024 * 1024 + 1) if case == "oversize" else "stop",
             OTHER if case == "other-thread" else THREAD, OTHER if case == "other-turn" else TURN)
    if case == "truncated":
        sys.stdout.write('{"method":"turn/completed","params":')
        sys.stdout.flush()
        return
    state["status"] = "completed"
    if case in ("interrupted", "wait"):
        state["status"] = "interrupted"
    elif case == "failed":
        state.update(status="failed", error={"message": "fixture-private-error"})
    elif case == "other-completion":
        state["id"] = OTHER
    elif case == "completion-tool":
        state["items"] = [forbidden]
    elif case == "settings-ok":
        state["items"] = [dict(type="agentMessage", id="final_answer", phase="final_answer", text="stop")]
    send(method="turn/completed", params=dict(threadId=THREAD, turn=state))
    if case in ("settings-ok", "shutdown-hook"):
        check(sys.stdin.buffer.readline() == b"")
        if case == "shutdown-hook":
            hook(cwd, "completed", shutdown=True)
        else:
            send(method="thread/closed", params=dict(threadId=THREAD))
    if case=="exit":
        sys.exit(7)


if __name__ == "__main__":
    if hasattr(signal, "alarm"):
        signal.alarm(10)
    try:
        args = sys.argv[2:]
        markers = args[:1] == ["--markers"]
        args = args[int(markers):]
        check(not args or (args[0] == "app-server" and "--stdio" in args))
        serve(sys.argv[1], markers)
    except (ValueError, TypeError, IndexError, KeyError, OSError, RecursionError, AttributeError):
        sys.exit(2)
