"""Measure first and warm requests to a fresh, verified llama.cpp CPU model."""
import argparse
import hashlib
import json
import socket
import subprocess
import time
import urllib.request
from pathlib import Path
import psutil

p = argparse.ArgumentParser(description=__doc__)
p.add_argument("server", type=Path)
p.add_argument("weights", type=Path)
p.add_argument("profile", choices=["chat", "embedding"])
args = p.parse_args()
chat = args.profile == "chat"
expected = ("df0fd4ee07072c607c29a0a1cb4f98918426cca12f45a2776bdd6ee6d09a4de3" if chat else
            "6f1bd4ac6c5df7444f9cca7ca36cafe6cfa34cd6f49fefb1e0b4be8143aed8bc")
with args.weights.open("rb") as f:
    assert hashlib.file_digest(f, "sha256").hexdigest() == expected
with socket.socket() as sock:
    sock.bind(("127.0.0.1",0))
    port = sock.getsockname()[1]
url = f"http://127.0.0.1:{port}"
start = time.monotonic()
cmd = [str(args.server), "-m",str(args.weights), "--host","127.0.0.1","--port",str(port),"-t","2","-ngl","0","-c","512","--parallel","1","--alias",args.profile]
cmd += ["--reasoning","off"] if chat else ["--embedding"]
proc = subprocess.Popen(cmd,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
try:
    while True:
        if proc.poll() is not None or time.monotonic()-start > 180: raise RuntimeError("worker startup failed")
        try:
            with urllib.request.urlopen(url+"/health",timeout=2):break
        except OSError: time.sleep(.25)
    load = time.monotonic()-start
    task = psutil.Process(proc.pid)
    for run in ["first","warm"]:
        text = "Reply with the single word Chennai." if chat else "CyberFly local inference"
        body = {"model":args.profile,"messages":[{"role":"user","content":text}],"temperature":0,"max_tokens":12} if chat else {"model":args.profile,"input":text}
        cpu = task.cpu_times()
        start = time.monotonic()
        req = urllib.request.Request(url+("/v1/chat/completions" if chat else "/v1/embeddings"),json.dumps(body).encode(),{"Content-Type":"application/json"})
        with urllib.request.urlopen(req,timeout=180) as r: data = json.load(r)
        elapsed = time.monotonic()-start
        t = task.cpu_times()
        output = data["choices"][0]["message"]["content"] if chat else data["data"][0]["embedding"]
        assert output
        summary = output if chat else {"dimensions":len(output),"first8":output[:8]}
        print(json.dumps(dict(run=run,input=text,output=summary,load_s=load,elapsed_s=elapsed,cpu_s=t.user+t.system-cpu.user-cpu.system,
            peak_bytes=getattr(task.memory_info(),"peak_wset",None),sha256=expected)),flush=True)
finally:
    proc.terminate()
    proc.wait(timeout=30)
