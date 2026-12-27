#!/usr/bin/env python3
"""Runs the Git library spike against the fixture.

    spikes/run.py local            build and run on this machine
    spikes/run.py android          build with the NDK, run in the emulator
    spikes/run.py repro <target>   build a client twice and compare the bytes

The fixture always runs on this machine. The candidates connect to it.
"""

import argparse
import hashlib
import os
import re
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SPIKES = ROOT / "spikes"
TOOLCHAIN = Path.home() / ".rustup/toolchains/stable-aarch64-apple-darwin/bin"
SDK = Path(os.environ.get("ANDROID_HOME", str(Path.home() / "Library/Android/sdk")))
NDK = SDK / "ndk/30.0.16248370"
CANDIDATES = ["spike-git2", "spike-gix"]
DATA = Path(os.environ.get("SPIKE_DATA", "/private/var/folders/s5/s1n1bx8s35b9338f3fkw8fhc0000gn/T/opencode/spike-data"))


def run(command, check=True, env=None, quiet=False, home=None):
    environment = dict(os.environ)
    if home:
        home.mkdir(parents=True, exist_ok=True)
        (home / ".spike-home").touch()
        environment["HOME"] = str(home)
    environment["PATH"] = f"{TOOLCHAIN}:{SDK / 'platform-tools'}:{Path.home() / '.local/bin'}:" + environment["PATH"]
    if env:
        environment.update(env)
    if not quiet:
        print("+", " ".join(str(c) for c in command), flush=True)
    result = subprocess.run([str(c) for c in command], cwd=ROOT, env=environment, text=True, capture_output=True)
    if check and result.returncode != 0:
        sys.stdout.write(result.stdout)
        sys.stderr.write(result.stderr)
        sys.exit(f"command failed with exit code {result.returncode}")
    return result


class Fixture:
    """The test server, started once and stopped at the end."""

    def __init__(self, root):
        self.root = root
        self.process = None

    def __enter__(self):
        run(["cargo", "build", "--release", "-p", "spike-fixture"], quiet=True)
        shutil.rmtree(self.root, ignore_errors=True)
        self.root.mkdir(parents=True)
        binary = ROOT / "target/release/spike-fixture"
        # The fixture runs until its standard input closes. Keep it open.
        self.process = subprocess.Popen(
            [str(binary), "--root", str(self.root)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        line = self.process.stdout.readline().strip()
        match = re.fullmatch(r"FIXTURE ssh=(\d+) control=(\d+) decoy=(\d+)", line)
        if not match:
            self.process.kill()
            sys.exit(f"the fixture did not start. First line: {line!r}. Error output: {self.process.stderr.read()}")
        self.ssh, self.control, self.decoy = (int(g) for g in match.groups())
        print(f"fixture: ssh {self.ssh}, control {self.control}, decoy {self.decoy}", flush=True)
        return self

    def __exit__(self, *_):
        # Closing the input is the documented way to stop the fixture.
        try:
            self.process.stdin.close()
        except OSError:
            pass
        try:
            self.process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.process.kill()


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def strip_and_hash(binary, platform):
    """Strip a copy of the binary and return its hash and size."""
    copy = binary.with_name(binary.name + ".stripped")
    shutil.copy(binary, copy)
    if platform == "android":
        strip = NDK / "toolchains/llvm/prebuilt/darwin-x86_64/bin/llvm-strip"
        run([strip, copy], quiet=True)
    else:
        run(["strip", "-S", copy], quiet=True)
    size = copy.stat().st_size
    copy.unlink()
    return sha256(binary), size


def candidate_args(platform, fixture):
    host = {"android": "10.0.2.2", "linux": "host.docker.internal"}.get(platform, "127.0.0.1")
    return [
        "--control", f"{host}:{fixture.control}",
        "--host", host,
        "--ssh-port", fixture.ssh,
        "--decoy-port", fixture.decoy,
        "--user", "spike",
        "--platform", platform,
        "--dir", "/data/local/tmp/spike" if platform == "android" else str(DATA / platform),
    ]


RESULTS = SPIKES / "results"


def keep(log_name, text):
    """Keep the tables of one run under spikes/results, without the command lines."""
    RESULTS.mkdir(exist_ok=True)
    lines = [line for line in text.splitlines() if not line.startswith("+")]
    (RESULTS / log_name).write_text("\n".join(lines) + "\n")


def report(results):
    """Print the tables the candidates printed. Exit code 1 when a probe failed."""
    failed = False
    for name, code, text in results:
        print(text.rstrip())
        if code == 1:
            failed = True
        elif code != 0:
            print(f"### {name}: the run itself failed with exit code {code}")
            failed = True
    return 1 if failed else 0


def local(fixture):
    run(["cargo", "build", "--release", "-p", "spike-git2", "-p", "spike-gix"], quiet=True)
    results = []
    for name in CANDIDATES:
        result = run([ROOT / "target/release" / name, *candidate_args("local", fixture)], check=False, home=DATA / "home-local")
        results.append((name, result.returncode, result.stdout + result.stderr))
    return results


def android(fixture):
    env = {"ANDROID_NDK_HOME": str(NDK), "ANDROID_HOME": str(SDK)}
    run(
        ["cargo", "ndk", "-t", "arm64-v8a", "-P", "33", "build", "--release", "-p", "spike-git2", "-p", "spike-gix"],
        env=env,
        quiet=True,
    )
    adb = SDK / "platform-tools/adb"
    serial = os.environ.get("SPIKE_SERIAL")
    adb = [adb] + (["-s", serial] if serial else [])
    run([*adb, "shell", "mkdir -p /data/local/tmp/spike/home && touch /data/local/tmp/spike/home/.spike-home"], quiet=True)
    results = []
    environment = []
    for name in CANDIDATES:
        binary = ROOT / "target/aarch64-linux-android/release" / name
        run([*adb, "push", binary, f"/data/local/tmp/{name}"], quiet=True)
        # The shared libraries the client needs from outside the Android system.
        readelf = NDK / "toolchains/llvm/prebuilt/darwin-x86_64/bin/llvm-readelf"
        needed = re.findall(r"NEEDED\)\s+Shared library: \[(\S+)\]", run([readelf, "-d", binary], quiet=True).stdout)
        print(f"{name} needs: {' '.join(needed) or 'nothing beyond the Android system'}")
        quoted = " ".join(f"'{a}'" if " " in str(a) else str(a) for a in candidate_args("android", fixture))
        # OpenSSL reads the CPU feature list and runs an SVE instruction without
        # a trap when the list names SVE. The API 33 emulator on Apple silicon
        # names SVE but faults on the instruction. The variable disables that
        # detection. It is a workaround for the emulator, and it is reported.
        startup = run([*adb, "shell", f"/data/local/tmp/{name} >/dev/null 2>&1; echo exit-code $?; true"], check=False).stdout.strip()
        workaround = f"OPENSSL_armcap={os.environ.get('SPIKE_OPENSSL_ARMCAP', '0')} "
        starts = "yes" if startup.endswith(" 2") else f"no ({startup})"
        print(f"{name} starts without OPENSSL_armcap: {starts}; probes run with the workaround `{workaround.strip()}`")
        environment.append(f"{name} needs: {' '.join(needed) or 'nothing beyond the Android system'}. {name} starts without OPENSSL_armcap: {starts}. The probes ran with `{workaround.strip()}`.")
        result = run([*adb, "shell", f"HOME=/data/local/tmp/spike/home {workaround}/data/local/tmp/{name} {quoted}"], check=False)
        results.append((name, result.returncode, result.stdout + result.stderr))
    return [("", 0, "\n".join(environment) + "\n")] + results


def strip_hash(binary, target, tag):
    """Strip a copy of the binary. Return the hash and the size of the copy."""
    stripped = binary.with_name(binary.name + "." + tag + ".stripped")
    shutil.copy(binary, stripped)
    if target == "android":
        strip = NDK / "toolchains/llvm/prebuilt/darwin-x86_64/bin/llvm-strip"
        run([strip, stripped], quiet=True)
    elif target == "linux":
        # The Rust image has binutils.
        run(["docker", "run", "--rm", "-v", f"{DATA}:/d", "rust:1.100.1", "strip", "-S", f"/d/{stripped.relative_to(DATA)}"], quiet=True)
    else:
        run(["strip", "-S", stripped], quiet=True)
    size = stripped.stat().st_size
    digest = sha256(stripped)
    stripped.unlink()
    return digest, size


def build(name, target_dir, target):
    env = {"CARGO_TARGET_DIR": str(target_dir), "ANDROID_NDK_HOME": str(NDK), "ANDROID_HOME": str(SDK)}
    common = ["build", "--release", "--locked", "-p", name]
    if target == "android":
        run(["cargo", "ndk", "-t", "arm64-v8a", "-P", "33", *common], env=env, quiet=True)
        return target_dir / "aarch64-linux-android/release" / name
    if target == "linux":
        # Two clean directories, bind-mounted into the build container.
        rel = target_dir.relative_to(DATA)
        run(
            ["docker", "run", "--rm", "-v", f"{ROOT}:/work:ro", "-v", f"{target_dir}:/repro-{target_dir.name[-1]}", "-w", "/work", "-e", "CARGO_HOME=/cargo", "-e", f"CARGO_TARGET_DIR=/repro-{target_dir.name[-1]}", "rust:1.100.1", "cargo", *common],
            quiet=True,
        )
        return target_dir / "release" / name
    run(["cargo", *common], env=env, quiet=True)
    return target_dir / "release" / name


REPRO_ROWS = []


def repro(target):
    """Build one client twice, in two clean directories at different paths."""
    outcomes = []
    for name in CANDIDATES:
        hashes = []
        for attempt in ("a", "b"):
            target_dir = DATA / f"repro-{target}-{attempt}"
            shutil.rmtree(target_dir, ignore_errors=True)
            target_dir.mkdir(parents=True)
            binary = build(name, target_dir, target)
            hashes.append(strip_hash(binary, target, attempt))
        same = hashes[0][0] == hashes[1][0]
        outcomes.append(same)
        row = f"| {name} | {target} | {'same' if same else 'different'} | {hashes[0][1]} and {hashes[1][1]} bytes | `{hashes[0][0][:16]}` / `{hashes[1][0][:16]}` |"
        print(row)
        REPRO_ROWS.append(row)
    return 1 if not all(outcomes) else 0


def linux(fixture):
    """Build in a Rust image. Run in a minimal container with no Git and no SSH client."""
    # On Linux the client starts without the workaround, so the probes run without it.
    armcap = "" if os.environ.get("SPIKE_LINUX_ARMCAP", "none") == "none" else f"OPENSSL_armcap={os.environ['SPIKE_LINUX_ARMCAP']}"
    image = os.environ.get("SPIKE_LINUX_IMAGE", "rust:1.100.1")
    runtime = os.environ.get("SPIKE_LINUX_RUNTIME", "debian:trixie-slim")
    run(["docker", "pull", image], quiet=True)
    run(["docker", "pull", runtime], quiet=True)
    build = [
        "docker", "run", "--rm",
        "-v", f"{ROOT}:/work:ro",
        "-v", "spike-linux-target:/work/target",
        "-w", "/work",
        "-e", "CARGO_HOME=/cargo",
        image,
    ]
    run([*build, "rustc", "--version"], quiet=True)
    run([*build, "cargo", "build", "--release", "--locked", "-p", "spike-git2", "-p", "spike-gix"], quiet=True)
    results = []
    for name in CANDIDATES:
        args = " ".join(str(a) for a in candidate_args("linux", fixture))
        script = (
            "if command -v git >/dev/null || command -v ssh >/dev/null; then echo 'TOOLS PRESENT'; exit 3; fi; "
            "if printenv SSH_AUTH_SOCK >/dev/null 2>&1; then echo 'AGENT PRESENT'; exit 3; fi; "
            f"target/release/{name} >/dev/null 2>&1; echo \"starts without OPENSSL_armcap: exit-code $?\"; "
            f"echo \"probes run with {armcap or 'no OPENSSL_armcap variable'}\"; {armcap + ' ' if armcap else ''}target/release/{name} {args}"
        )
        command = [
            "docker", "run", "--rm",
            "-v", "spike-linux-target:/work/target:ro",
            "-e", "HOME=/tmp/spike-home",
            "-w", "/work",
            runtime,
            "sh", "-c",
            "mkdir -p /tmp/spike-home && touch /tmp/spike-home/.spike-home; echo 'needs:'; ldd target/release/" + name + " | grep -v 'linux-vdso\\|ld-linux' | sed 's/^/  /'; " + script,
        ]
        result = run(command, check=False)
        results.append((name, result.returncode, result.stdout + result.stderr))
    return results


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("command", choices=["local", "android", "linux", "repro"])
    parser.add_argument("target", nargs="?", choices=["host", "android", "linux"])
    args = parser.parse_args()
    DATA.mkdir(parents=True, exist_ok=True)
    if args.command == "repro":
        if not args.target:
            sys.exit("repro needs a target: host, android or linux")
        print(f"\n### Reproducible build, target {args.target}. Stripped release binaries, two clean build directories at different paths.\n")
        header = "| Candidate | Target | Stripped bytes | Size | SHA-256, first 16 of each build |\n|---|---|---|---|---|"
        print(header)
        code = repro(args.target)
        keep(f"repro-{args.target}.md", header + "\n" + "\n".join(REPRO_ROWS))
        sys.exit(code)
    with Fixture(DATA / "fixture") as fixture:
        if args.command == "local":
            results = local(fixture)
        elif args.command == "android":
            results = android(fixture)
        else:
            results = linux(fixture)
    keep(f"{args.command}.md", "".join(text for _, _, text in results))
    sys.exit(report(results))


if __name__ == "__main__":
    try:
        sys.exit(main() or 0)
    except KeyboardInterrupt:
        sys.exit(130)
