"""Fetch pinned upstream bytes into an operator-private intake directory."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import tempfile
from urllib.request import urlopen

from blake3 import blake3


def inspect_stream(stream, expected, output=None):
    size = expected["bytes"]
    sha = hashlib.sha256()
    git = hashlib.sha1(f"blob {size}\0".encode())
    blob = blake3()
    count = 0
    while chunk := stream.read(1024 * 1024):
        count += len(chunk)
        if count > size:
            raise ValueError("File exceeds locked length")
        sha.update(chunk)
        git.update(chunk)
        blob.update(chunk)
        if output is not None:
            output.write(chunk)
    if count != size or sha.hexdigest() != expected.get("sha256", sha.hexdigest()):
        raise ValueError("Length or SHA-256 mismatch")
    if "git_blob" in expected and git.hexdigest() != expected["git_blob"]:
        raise ValueError("Git blob mismatch")
    return {"bytes": count, "sha256": sha.hexdigest(), "blake3": blob.hexdigest()}


def acquire(model, root):
    directory = root / model["repo"].split("/")[1] / model["revision"]
    inventory = {}
    for name, expected in model["files"].items():
        path = directory / name
        path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        if path.exists():
            with path.open("rb") as source:
                inventory[name] = inspect_stream(source, expected)
            continue
        url = f"https://huggingface.co/{model['repo']}/resolve/{model['revision']}/{name}"
        print(f"Fetching {name} ({expected['bytes']} bytes)", flush=True)
        with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as tmp:
            pending = Path(tmp.name)
        try:
            with urlopen(url, timeout=120) as source, pending.open("wb") as sink:
                inventory[name] = inspect_stream(source, expected, sink)
            os.replace(pending, path)
        finally:
            pending.unlink(missing_ok=True)
    # A complete inventory is emitted only after checking every required asset.
    with tempfile.NamedTemporaryFile(mode="w", dir=directory, delete=False) as stream:
        json.dump(inventory, stream, indent=2, sort_keys=True)
        stream.write("\n")
        receipt = Path(stream.name)
    os.replace(receipt, directory / "intake.json")
    print(f"Verified {len(inventory)} files in {directory}", flush=True)


if __name__ == "__main__":
    os.umask(0o077)
    catalog = json.loads(Path(__file__).with_name("model-intake.lock.json").read_text())
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--model", choices=catalog)
    args = parser.parse_args()
    for key in ([args.model] if args.model else catalog):
        acquire(catalog[key], args.root)
