"""Run installed, pinned PP-OCR recognizers on one known text line (CPU NCNN)."""
import argparse
import hashlib
import json
import time
from pathlib import Path

import ncnn
import numpy as np
import psutil
from PIL import Image, ImageDraw, ImageFont

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("model_dir", type=Path)
parser.add_argument("--font", required=True)
args = parser.parse_args()
intake = json.loads((args.model_dir / "intake.json").read_text())
image = Image.new("RGB", (320, 48), "white")
expected = "CyberFly 2026"
ImageDraw.Draw(image).text((4, 1), expected, font=ImageFont.truetype(args.font, 37), fill="black")
proc = psutil.Process()
passed = True
for stem, keyfile in [("en_PP-OCRv5_mobile_rec", "ppocr_keys_en.txt"), ("PP_OCRv6_small_rec", "ppocr_keys_v6.txt")]:
    for name in [stem + ".param", stem + ".bin", keyfile]:
        assert hashlib.sha256((args.model_dir/name).read_bytes()).hexdigest() == intake[name]["sha256"]
    start = time.perf_counter()
    net = ncnn.Net()
    net.opt.num_threads = 2
    assert net.load_param(str(args.model_dir / (stem + ".param"))) == 0
    assert net.load_model(str(args.model_dir / (stem + ".bin"))) == 0
    keys = (args.model_dir / keyfile).read_text(encoding="utf-8").splitlines()
    assert keys[0] == ""
    load_s = time.perf_counter() - start
    for run in ["first", "warm"]:
        start = time.perf_counter()
        cpu = proc.cpu_times()
        ex = net.create_extractor()
        chw = np.ascontiguousarray((np.asarray(image, dtype=np.float32).transpose(2,0,1)-127.5)/127.5)
        assert ex.input("input", ncnn.Mat(chw)) == 0
        ret, logits = ex.extract("output")
        assert ret == 0
        scores = np.asarray(logits).squeeze()
        assert scores.shape[-1] == len(keys), (scores.shape, len(keys))
        ids = scores.argmax(-1).tolist()
        text = "".join(keys[k] for j,k in enumerate(ids) if k and (j==0 or k!=ids[j-1]))
        now = proc.cpu_times()
        elapsed = time.perf_counter()-start
        mem = proc.memory_info()
        print(json.dumps(dict(runtime=ncnn.__version__, model=stem, run=run, input=expected, output=text,
            load_s=load_s, elapsed_s=elapsed, cpu_s=now.user+now.system-cpu.user-cpu.system,
            process_peak_bytes=getattr(mem,"peak_wset",None))), flush=True)
        passed &= text == expected
raise SystemExit(0 if passed else 1)
