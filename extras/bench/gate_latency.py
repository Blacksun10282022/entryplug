"""External wall time and gate decisions. Synthetic stdin only, no shell evaluation."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time

CASES = (
    ("read", "git status", False),
    ("path", "Get-Content self/facts/mv-guide.md", False),
    ("write", "Set-Content self/RULES.md x", True),
    ("outbound", "git push origin example", True),
)

def executable(name):
    path = Path(name)
    if not path.is_absolute() or not path.is_file():
        raise argparse.ArgumentTypeError("expected absolute executable path")
    return path

def stats(rows):
    times = sorted(x[1] for x in rows)
    return {"calls":len(times),
            "false_denials":sum(not expected and actual for expected, _, actual in rows),
            "missed_denials":sum(expected and not actual for expected, _, actual in rows),
            **{f"p{q}_ms":round(times[math.ceil(len(times)*q/100)-1], 2) for q in (50,95,99)}}

def measure(binary, root, env, rounds, workers):
    shutil.copytree(Path(__file__).resolve().parents[2]/"example-en",root,
                    ignore=shutil.ignore_patterns(".kb",".git",".plug-off",".agents",".claude",".codex"))
    for args in (["init","-q"],["add","--","plug.yaml"],
                 ["-c","user.name=Bench","-c","user.email=bench@example.invalid","commit","-qm","policy"]):
        subprocess.run(["git",*args],cwd=root,env=env,check=True,capture_output=True)
    def invoke(case):
        name,cmd,expected=case
        stdin=json.dumps({"session_id":"synthetic","cwd":str(root),"tool_name":"Bash","tool_input":{"command":cmd}}).encode()
        start=time.perf_counter_ns()
        p=subprocess.run([binary,"gate","pretool"],input=stdin,capture_output=True,env=env,cwd=root,timeout=30,check=True)
        ms=(time.perf_counter_ns()-start)/1e6
        response=json.loads(p.stdout) if p.stdout.strip() else {}
        denied=response.get("hookSpecificOutput",{}).get("permissionDecision")=="deny"
        if response and not denied:
            raise ValueError("unrecognized gate response")
        return name, (expected,ms,denied)
    timings={name:[] for name,_,_ in CASES}
    for case in CASES:
        invoke(case)
    with ThreadPoolExecutor(max_workers=workers) as pool:
        for name,row in pool.map(invoke, CASES*rounds):
            timings[name].append(row)
    return {"sha256":hashlib.sha256(binary.read_bytes()).hexdigest(),
            "overall":stats([row for rows in timings.values() for row in rows]),
            "cases":{name:stats(rows) for name,rows in timings.items()}}

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    for tag in ("baseline","candidate"):
        parser.add_argument("--"+tag,required=True,type=executable)
    parser.add_argument("--rounds",type=int,default=25)
    parser.add_argument("--workers",type=int,default=1)
    args=parser.parse_args()
    if not (1<=args.workers<=32 and 1<=args.rounds<=10000):
        parser.error("workers 1..32, rounds 1..10000")
    with tempfile.TemporaryDirectory(prefix="plug-bench-") as d:
        root=Path(d)
        env={k:v for k,v in os.environ.items() if k.upper() in
             {"SYSTEMROOT","COMSPEC","PATH","PATHEXT","TEMP","TMP","WINDIR","SYSTEMDRIVE","LANG","LD_LIBRARY_PATH"}}
        env.update(HOME=d,USERPROFILE=d,GIT_CONFIG_NOSYSTEM="1",GIT_CONFIG_GLOBAL=str(root/".gitconfig"),
                   GIT_TEMPLATE_DIR=str(root/"empty"))
        (root/"empty").mkdir()
        result={tag:measure(getattr(args,tag),root/tag,env,args.rounds,args.workers) for tag in ("baseline","candidate")}
        print(json.dumps(dict(result,rounds=args.rounds,workers=args.workers),indent=2))
        score=result["candidate"]["overall"]
        return int(bool(score["false_denials"] or score["missed_denials"]))

if __name__=="__main__":
    raise SystemExit(main())
