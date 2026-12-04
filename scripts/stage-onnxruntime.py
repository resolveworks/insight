#!/usr/bin/env python3
"""Stage ONNX Runtime and write a Tauri bundle overlay for one release target."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import tempfile
from urllib.request import urlopen
from zipfile import ZipFile


# Match the pinned Microsoft builds used by Xberg 1.5.5. Newer releases
# no longer contain an Intel macOS runtime.
ARCHIVES = {
    "1.32.0": "a9150bc2992cbbb6722070da9910e1ffa989a8bfc67bdd5bb8e745ca755641db",
    "1.23.2": "25fe172f7fcdf34f2b5b02c8b997f6b88abc282956849d4af4335af23d0c4e4a",
}
TARGETS = {
    "x86_64-unknown-linux-gnu": ("1.32.0", "linux-x64", "libonnxruntime.so"),
    "x86_64-pc-windows-msvc": ("1.32.0", "win-x64", "onnxruntime.dll"),
    "aarch64-apple-darwin": ("1.32.0", "osx-arm64", "libonnxruntime.dylib"),
    "x86_64-apple-darwin": ("1.23.2", "osx-x64", "libonnxruntime.dylib"),
}
NOTICES = ("LICENSE", "ThirdPartyNotices.txt")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=TARGETS)
    target = parser.parse_args().target
    version, rid, library = TARGETS[target]
    package = "microsoft.ml.onnxruntime"
    url = f"https://api.nuget.org/v3-flatcontainer/{package}/{version}/{package}.{version}.nupkg"
    stage = Path(__file__).resolve().parents[1] / "src-tauri" / "onnxruntime"

    with tempfile.TemporaryFile() as archive:
        with urlopen(url, timeout=60) as response:
            shutil.copyfileobj(response, archive)
        archive.seek(0)
        actual = hashlib.file_digest(archive, "sha256").hexdigest()
        if actual != ARCHIVES[version]:
            raise ValueError(f"ONNX Runtime {version}: unexpected archive SHA-256 {actual}")

        stage.mkdir(parents=True, exist_ok=True)
        # Only the CPU runtime and its notices, not headers, providers, or model data.
        with ZipFile(archive) as package:
            for member in (*NOTICES, f"runtimes/{rid}/native/{library}"):
                with package.open(member) as source, (stage / Path(member).name).open("wb") as dest:
                    shutil.copyfileobj(source, dest)

    resources = {f"onnxruntime/{name}": f"onnxruntime/{name}" for name in NOTICES}
    bundle = {"resources": resources}
    if rid.startswith("osx-"):
        # Tauri places the dylib in Contents/Frameworks and signs it with the app.
        bundle["macOS"] = {"frameworks": [f"onnxruntime/{library}"]}
    elif rid == "win-x64":
        resources[f"onnxruntime/{library}"] = library
        bundle["windows"] = {"bundleVCRuntime": True}
    else:
        resources[f"onnxruntime/{library}"] = f"onnxruntime/{library}"

    overlay = stage / "bundle.json"
    overlay.write_text(json.dumps({"bundle": bundle}, indent=2) + "\n", encoding="utf-8")
    print(overlay)


if __name__ == "__main__":
    main()
