"""Install the pinned upstream G2P data and modules into an isolated Python environment."""
import hashlib
import io
import sys
import sysconfig
import urllib.request
import zipfile
from pathlib import Path

REV = "3638bcfb4a32ba0c0953e0fae7bfbfcb48b8c587"
ASSETS = {
    "mithi_py.zip": "31372ac7e714a9acc65cc2401cef6da96f0e8f8e78371bb41637c65e4479ef1b",
    "mithi_en.zip": "a3d205b89d8ab5abaace1767b0c3fcd62ac2c031fe215f138e635c90c80f0cc9",
}
if sys.prefix == sys.base_prefix:
    raise SystemExit("Run with the worker's isolated virtualenv Python")
for name, digest in ASSETS.items():
    with urllib.request.urlopen(f"https://huggingface.co/spaces/Oomni/mithi-tiny-demo/resolve/{REV}/{name}", timeout=60) as response:
        data = response.read()
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f"Digest mismatch for {name}")
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        archive.extractall(Path(sysconfig.get_paths()["purelib"]))
