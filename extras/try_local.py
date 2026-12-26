"""Try the full continuity loop in a temporary workspace with fictional events."""
from datetime import datetime, timezone
from itertools import permutations
from pathlib import Path
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time

PILOTS = ("codex", "claude-code", "antigravity")


def check(ok, message):
    if not ok:
        raise RuntimeError(message)


def sample(pilot, question, reply):
    stamp = datetime.now(timezone.utc).isoformat()
    if pilot == "antigravity":
        return [{"type": kind, "created_at": stamp, "content": text, "status": "DONE"}
                for kind, text in [("USER_INPUT", f"<USER_REQUEST>{question}</USER_REQUEST>"),
                                   ("PLANNER_RESPONSE", reply)]]
    pair = [("user", question), ("assistant", reply)]
    if pilot == "claude-code":
        return [{"type": role, "timestamp": stamp, "sessionId": "trial", "uuid": role,
                 "message": {"content": text, "stop_reason": "end_turn"}} for role, text in pair]
    return [{"type": "response_item", "timestamp": stamp,
             "payload": {"type": "message", "role": role, "phase": "final_answer",
                         "content": [{"type": "text", "text": text}]}} for role, text in pair]


def run(executable):
    start = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="plug-tour-") as temp:
        home = Path(temp).resolve()
        project = home / "sample"
        env = {key: val for key, val in os.environ.items()
               if key.upper() in {"PATH", "SYSTEMROOT", "WINDIR", "PATHEXT", "COMSPEC"}}
        env.update(HOME=temp, USERPROFILE=temp, TEMP=temp, TMP=temp, CODEX_HOME=temp,
                   CLAUDE_CONFIG_DIR=temp, GIT_CEILING_DIRECTORIES=temp)

        def call(*args, stdin="", actor="tour"):
            out = subprocess.run([executable, *args], cwd=project if project.exists() else home,
                                 env=dict(env, HOME=str(home / actor), USERPROFILE=str(home / actor)),
                                 input=stdin.encode(), capture_output=True, check=False, timeout=30)
            check(out.returncode == 0, f"{args[0]} failed: {out.stderr.decode('utf8', 'replace')[:350]}")
            return out.stdout.decode("utf8")

        call("init", project)
        call("index")
        check("deployment" in call("search", "deployment"), "missing starter item")
        decisions = project / "self/records"
        first = decisions / "permit.md"
        first.write_text("---\nkind: decision\nchosen: twelve\n---\n## Decision\nBirchbay limit 12\n", encoding="utf8")
        memory = project / "self/memory/limit.md"
        memory.write_text("Birchbay limit 12", encoding="utf8")
        call("index")
        check("limit 12" in call("search", "Birchbay"), "initial choice missing")
        old = json.loads(call("memory", "--resolve", "limit.md"))
        second = decisions / "revision.md"
        second.write_text("---\nkind: decision\nsupersedes: permit\nchosen: twenty-four\n---\n"
                          "## Decision\nBirchbay limit 24 for the pilot only\n", encoding="utf8")
        memory.write_text("Birchbay limit 24 for the pilot only", encoding="utf8")
        sources = []
        for pilot in PILOTS:
            rows = sample(pilot, "Review Birchbay trial.", "peer-" + pilot)
            path = home / (pilot + ".jsonl")
            path.write_text("".join(json.dumps(x) + "\n" for x in rows), encoding="utf8")
            sources.append(pilot + "=" + str(path))
        env["PLUG_TRACE_SOURCES"] = ";".join(sources)
        call("trace", "sync")
        call("index")
        for origin, receiver in permutations(PILOTS, 2):
            reply = call("catchup", "--topic", "Birchbay", "--since", "2h", "--pilot", origin, actor=receiver)
            check("peer-" + origin in reply, "missing transcript")
            current = call("search", "What did we decide about Birchbay?", actor=receiver)
            check("limit 24" in current and "limit 12" not in current, "obsolete result")
            hint = json.loads(call("memory", "--resolve", "limit.md", "--expect", old["sha256_lf"], actor=receiver))
            check(hint["state"] == "changed" and "pilot only" in hint["text"], "stale native hint")
        print("Six simulated handoffs verified. The revised limit is 24 for the pilot only.")
        for origin, receiver in permutations(PILOTS, 2):
            brief = json.loads(call("handoff", "open", "--pilot", origin,
                                    "--focus", "scope", "--topic", "Birchbay"))
            env["ENTRYPLUG_BLIND_TICKET"] = brief["ticket"]
            check("peer-" not in call("catchup", "--json", actor=receiver), "opinion revealed early")
            requests = [
                dict(jsonrpc="2.0", id=1, method="tools/list"),
                *[dict(jsonrpc="2.0", id=i, method="tools/call", params=dict(name=name, arguments={}))
                  for i, name in enumerate(["catchup", "memory", "search"], 2)],
            ]
            packet = call("mcp", actor=receiver, stdin="".join(json.dumps(q) + "\n" for q in requests))
            results = [json.loads(row)["result"] for row in packet.splitlines()]
            check(len(results) == 4 and [t["name"] for t in results[0]["tools"]] == ["catchup"], "review surface")
            check("peer-" not in packet and "Review Birchbay trial" in packet, "brief content")
            check(all(reply["isError"] for reply in results[2:]), "unscoped review lookup")
            revealed = call("handoff", "compare", brief["ticket"], stdin="Only the pilot. See revision.md",
                            actor=receiver)
            check("peer-" + origin in revealed and all("peer-" + p not in revealed for p in PILOTS if p != origin),
                  "revealed another session")
            del env["ENTRYPLUG_BLIND_TICKET"]
        print("Six independent reviews verified with scoped command-line and MCP reads.")
        brief = call("handoff", "open", "--focus", "scope", "--topic", "Birchbay")
        check("peer-" not in brief, "opinion visible too early")
        reveal = call("handoff", "compare", json.loads(brief)["ticket"], stdin="Only the pilot. See revision.md")
        check(all("peer-" + p in reveal for p in PILOTS), "missing peer comparison")
        memory.write_text("---\nstatus: withdrawn\n---\nBirchbay limit 24", encoding="utf8")
        check("unavailable" in call("memory", "--resolve", "limit.md"), "withdrawn hint exposed")
        call("index")
        check("limit 24" not in call("search", "Birchbay", "--scope", "memory"), "withdrawn hint indexed")
        print("Judgment sealed before comparison. Withdrawn memory suppressed.")
        second.unlink()
        call("index")
        check("limit 12" in call("search", "Birchbay"), "temporary fixture rollback failed")
        check(not json.loads(call("search", "unknownorchard", "--json"))["rows"], "unsupported hit")
        print("Original fictional decision restored.")
    check(not home.exists(), "temporary files left behind")
    print(f"Temporary workspace removed in {time.monotonic() - start:.2f}s. No client installation required.")


if __name__ == "__main__":
    run(str(Path(sys.argv[1]).resolve()) if len(sys.argv) == 2 else shutil.which("plug") or "plug")
