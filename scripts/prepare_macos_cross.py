#!/usr/bin/env python3
"""Provision a pinned Apple macOS SDK and rcodesign on Linux x86_64 CI runners.

Downloads the official Apple Command Line Tools macOS 15.5 SDK package and
indygreg's apple-codesign (rcodesign) binary, verifies their SHA-256 digests,
and extracts the SDK in pure userspace (7z + PBZX + cpio) without running any
installers. The SDK stays outside git and is never distributed in releases.
"""
import argparse
import hashlib
import json
import lzma
from pathlib import Path
import platform
import shlex
import shutil
import struct
import subprocess
import tarfile
import tempfile
import urllib.parse
import urllib.request

PINS = {
    "sdk": {
        "source": (
            "https://swcdn.apple.com/content/downloads/52/01/"
            "082-41241-A_0747ZN8FHV/dectd075r63pppkkzsb75qk61s0lfee22j/"
            "CLTools_macOSNMOS_SDK.pkg"
        ),
        "package_sha256": (
            "ba3453d62b3d2babf67f3a4a44e8073d6555c85f114856f4390a1f53bd76e24a"
        ),
        "sdk_version": "15.5",
    },
    "signer": {
        "version": "0.29.0",
        "archive_sha256": (
            "dbe85cedd8ee4217b64e9a0e4c2aef92ab8bcaaa41f20bde99781ff02e600002"
        ),
    },
}


def download(url: str, destination: Path, expected_sha256: str) -> None:
    request = urllib.request.Request(url, headers={"User-Agent": "etgold-release-ci"})
    digest = hashlib.sha256()
    with urllib.request.urlopen(request, timeout=180) as response, destination.open("wb") as out:
        while chunk := response.read(1024 * 1024):
            digest.update(chunk)
            out.write(chunk)
    actual = digest.hexdigest()
    if actual != expected_sha256:
        destination.unlink(missing_ok=True)
        raise ValueError(
            f"SHA-256 mismatch for {url}: expected {expected_sha256}, got {actual}"
        )


def signer_url(version: str) -> str:
    tag = urllib.parse.quote(f"apple-codesign/{version}", safe="")
    name = f"apple-codesign-{version}-x86_64-unknown-linux-musl.tar.gz"
    return f"https://github.com/indygreg/apple-platform-rs/releases/download/{tag}/{name}"


def read_exact(source, size: int) -> bytes:
    data = source.read(size)
    if len(data) != size:
        raise ValueError("Truncated PBZX payload")
    return data


def unpack_pbzx(source, destination) -> None:
    if read_exact(source, 4) != b"pbzx":
        raise ValueError("Expected a PBZX payload")
    (flags,) = struct.unpack(">Q", read_exact(source, 8))
    while flags & (1 << 24):
        flags, length = struct.unpack(">QQ", read_exact(source, 16))
        if length > 1 << 24:
            raise ValueError(f"Unexpected PBZX chunk length: {length}")
        chunk = read_exact(source, length)
        destination.write(
            lzma.decompress(chunk) if chunk.startswith(b"\xfd7zXZ\x00") else chunk
        )
    if source.read(1):
        raise ValueError("Trailing data in PBZX payload")


def extract_signer(archive: Path, destination: Path) -> None:
    with tarfile.open(archive, "r:gz") as package:
        members = [
            m for m in package.getmembers()
            if m.isfile() and Path(m.name).name == "rcodesign"
        ]
        if len(members) != 1:
            raise ValueError("Expected exactly one rcodesign executable in archive")
        with package.extractfile(members[0]) as src, destination.open("wb") as dst:
            shutil.copyfileobj(src, dst)
    destination.chmod(0o755)


def prepare(output: Path) -> dict[str, str]:
    output = output.resolve()
    if output.exists():
        shutil.rmtree(output)
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=f".{output.name}-", dir=output.parent) as tmp:
        staging = Path(tmp)
        sdk_pkg = staging / "sdk.pkg"
        signer_archive = staging / "rcodesign.tar.gz"

        print("==> Downloading verified Apple macOS SDK package...")
        download(PINS["sdk"]["source"], sdk_pkg, PINS["sdk"]["package_sha256"])

        print("==> Downloading verified rcodesign...")
        download(
            signer_url(PINS["signer"]["version"]),
            signer_archive,
            PINS["signer"]["archive_sha256"],
        )

        print("==> Extracting macOS SDK (XAR -> PBZX -> CPIO)...")
        payload = staging / "Payload"
        with payload.open("wb") as target:
            subprocess.run(
                ["7z", "x", "-tXar", "-so", str(sdk_pkg), "Payload"],
                stdout=target,
                check=True,
            )
        cpio = staging / "payload.cpio"
        with payload.open("rb") as src, cpio.open("wb") as dst:
            unpack_pbzx(src, dst)
        sdk_tree = staging / "sdk"
        sdk_tree.mkdir()
        with cpio.open("rb") as src:
            subprocess.run(
                [
                    "cpio",
                    "--extract",
                    "--make-directories",
                    "--no-absolute-filenames",
                    "--preserve-modification-time",
                    "--no-preserve-owner",
                    "--quiet",
                ],
                stdin=src,
                cwd=sdk_tree,
                check=True,
            )

        sdk_ver = PINS["sdk"]["sdk_version"]
        sdk_relative = (
            Path("sdk/Library/Developer/CommandLineTools/SDKs")
            / f"MacOSX{sdk_ver}.sdk"
        )
        settings = json.loads((staging / sdk_relative / "SDKSettings.json").read_text())
        if settings["Version"] != sdk_ver:
            raise ValueError(
                f"Extracted SDK version {settings['Version']} != expected {sdk_ver}"
            )

        signer = staging / "rcodesign"
        extract_signer(signer_archive, signer)
        subprocess.run([str(signer), "--version"], check=True)

        for archive in (sdk_pkg, signer_archive, payload, cpio):
            archive.unlink()
        staging.rename(output)

    return {
        "SDKROOT": str(output / sdk_relative),
        "ETGOLD_RCODESIGN": str(output / "rcodesign"),
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--output",
        type=Path,
        required=True,
        help="Output directory for extracted SDK and rcodesign",
    )
    parser.add_argument(
        "--github-env",
        type=Path,
        help="Optional GITHUB_ENV file to append SDKROOT and ETGOLD_RCODESIGN",
    )
    args = parser.parse_args()
    if platform.system() != "Linux" or platform.machine() not in ("x86_64", "amd64"):
        parser.error("prepare_macos_cross.py requires Linux x86_64")
    for tool in ("7z", "cpio"):
        if shutil.which(tool) is None:
            parser.error(f"Missing required tool: {tool}")

    env = prepare(args.output)
    if args.github_env:
        with args.github_env.open("a", encoding="utf-8") as fh:
            for k, v in env.items():
                fh.write(f"{k}={v}\n")
    for k, v in env.items():
        print(f"export {k}={shlex.quote(v)}")


if __name__ == "__main__":
    main()
