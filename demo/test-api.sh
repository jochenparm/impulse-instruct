#!/usr/bin/env bash
# Exercise the running app. The full check creates and removes one scratch track.
set -euo pipefail
exec python3 - "$@" <<'PY'
import argparse
import json
import os
import uuid
from urllib.request import Request, urlopen

parser = argparse.ArgumentParser(description="Check Kapellmeister REST and Streamable HTTP MCP")
parser.add_argument("--url", default=os.environ.get("KAPELLMEISTER_URL", "http://127.0.0.1:8765"))
parser.add_argument("--minimal", action="store_true", help="read the project and exercise a refused command")
args = parser.parse_args()
headers = {"Accept":"application/json, text/event-stream","Content-Type":"application/json"}
token = os.environ.get("KAPELLMEISTER_API_TOKEN")
if token:
    headers["Authorization"] = "Bearer " + token
base = args.url.rstrip("/")
counter = 0

def http(path, body=None, method=None, extra=None):
    data = json.dumps(body).encode() if body is not None else None
    request = Request(base + path, data=data, method=method, headers={**headers, **(extra or {})})
    with urlopen(request, timeout=35) as response:
        if response.headers.get_content_type() == "text/event-stream":
            for line in response:
                if line.startswith(b"data:") and line[5:].strip():
                    event = json.loads(line[5:])
                    if body and event.get("id") == body.get("id"):
                        return response.headers, event
            return response.headers, None
        payload = response.read()
        return response.headers, json.loads(payload) if payload else None

session_headers = {}
def rpc(method, params=None, notify=False):
    global counter
    msg = {"jsonrpc":"2.0","method":method}
    if not notify:
        counter += 1
        msg["id"] = counter
    if params is not None:
        msg["params"] = params
    meta, res = http("/mcp",msg,extra=session_headers)
    if meta.get("mcp-session-id"):
        session_headers["mcp-session-id"] = meta["mcp-session-id"]
    if res is not None:
        if "error" in res:
            raise RuntimeError(res["error"])
        return res["result"]

def call(name, arguments):
    return rpc("tools/call", {"name":name,"arguments":arguments})

def need(condition, reason):
    if not condition:
        raise RuntimeError(reason)

need(http("/api/status")[1]["name"] == "Kapellmeister","unexpected application")
init = rpc("initialize",{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"kapellmeister-smoke","version":"1"}})
session_headers["MCP-Protocol-Version"] = init["protocolVersion"]
try:
    rpc("notifications/initialized", notify=True)
    names = {t["name"] for t in rpc("tools/list",{})["tools"]}
    need({"get_project","set_tempo","apply_transaction"} <= names, "command tools missing")
    need("tracks" in call("get_project",{})["structuredContent"]["project"], "project missing")
    refused = call("set_tempo",{"bpm":0})
    need(refused.get("isError") and "error" in refused["structuredContent"], "invalid tempo was accepted")
    if not args.minimal:
        label = "Control smoke " + uuid.uuid4().hex[:12]
        created = http("/api/cmd/add_track",{"name":label})[1]["created"]
        track = created[0]["track"]
        try:
            result = call("apply_transaction", {"at":"now","label":label,"cmds":[
                {"cmd":"set_mix","track":track,"pan":0.25},{"cmd":"rename_track","track":track,"name":label+" edited"}]})
            need(not result.get("isError"),result)
            rev = result["structuredContent"]["rev"]
            entries = http(f"/api/log?since={rev-1}")[1]
            need(any(e["rev"] == rev and e["label"] == label and e["author"]["kind"] == "mcp" for e in entries), "MCP transaction absent from log")
            print(f"MCP transaction {label}, revision {rev}")
        finally:
            http("/api/cmd/remove_track",{"track":track})
    print(f'{init["serverInfo"]["name"]} {init["protocolVersion"]}: {len(names)} tools, project read, invalid tempo refused')
finally:
    if "mcp-session-id" in session_headers:
        http("/mcp",method="DELETE",extra=session_headers)
PY
