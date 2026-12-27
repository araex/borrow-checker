#!/usr/bin/env python3
"""Regression tests for pass-6 runner findings in spikes/run.py.

Run with: python3 spikes/tests/test_run_regressions.py

Each test imports spikes/run.py as a module, overrides module-level state
(CANDIDATES, RESULT_TAG, ONLY, environment variables) as needed, and restores
it afterwards. No test runs the full spike, Docker, emulators, or platform
builds. The stale-binary test performs a real build of a tiny dependency-free
Cargo fixture through the runner helpers. Android tests execute the emitted
shell command locally through a mock adb against an isolated temp root; no
real emulator or adb is involved.
"""

import importlib.util
import os
import shutil
import sys
import tempfile
import time
from pathlib import Path
from unittest import mock

RUN_PY = Path(__file__).resolve().parent.parent / "run.py"

spec = importlib.util.spec_from_file_location("spike_run", RUN_PY)
run_py = importlib.util.module_from_spec(spec)
spec.loader.exec_module(run_py)

# Portable locations, derived from the environment rather than this machine.
# SPIKE_TEST_SCRATCH overrides the scratch directory; CARGO overrides the
# cargo binary. Otherwise the runner's own toolchain directory and PATH apply.
SCRATCH = Path(os.environ.get("SPIKE_TEST_SCRATCH") or tempfile.gettempdir())


def _cargo_bin():
    for candidate in (
        run_py.TOOLCHAIN / "cargo",
        os.environ.get("CARGO"),
        shutil.which("cargo"),
    ):
        if candidate and Path(candidate).exists():
            return Path(candidate).resolve().parent
    return run_py.TOOLCHAIN


CARGO_BIN = _cargo_bin()

FAILURES = []


def check(name, condition, detail=""):
    if condition:
        print(f"PASS {name}")
    else:
        print(f"FAIL {name}: {detail}")
        FAILURES.append(name)


def expect_infra(name, fn, *args, **kwargs):
    try:
        fn(*args, **kwargs)
    except run_py.InfrastructureError:
        print(f"PASS {name}")
    except Exception as error:
        print(f"FAIL {name}: expected InfrastructureError, got {type(error).__name__}: {error}")
        FAILURES.append(name)
    else:
        print(f"FAIL {name}: expected InfrastructureError, none raised")
        FAILURES.append(name)


# ---------------------------------------------------------------------------
# Finding 2: lowercase artifact tags; Case/case regression
# ---------------------------------------------------------------------------

def test_result_tag_case():
    original = run_py.RESULT_TAG
    try:
        run_py.RESULT_TAG = "case"
        check("tag lowercase 'case' is valid", run_py.valid_result_tag())
        run_py.RESULT_TAG = "Case"
        check("tag mixed-case 'Case' is rejected", not run_py.valid_result_tag())
        run_py.RESULT_TAG = "CASE"
        check("tag uppercase 'CASE' is rejected", not run_py.valid_result_tag())
        run_py.RESULT_TAG = "Case1"
        check("tag 'Case1' is rejected", not run_py.valid_result_tag())

        # validate_environment must raise for mixed-case tags.
        run_py.RESULT_TAG = "Case"
        expect_infra("validate_environment rejects 'Case'", run_py.validate_environment)
        run_py.RESULT_TAG = "case"
        # 'case' is valid; validate_environment should not raise for the tag.
        # (It may raise for other reasons only if env is broken; with defaults it passes.)
        try:
            run_py.validate_environment()
            print("PASS validate_environment accepts 'case'")
        except run_py.InfrastructureError as error:
            print(f"FAIL validate_environment accepts 'case': {error}")
            FAILURES.append("validate_environment accepts 'case'")

        # result_name must not embed an invalid tag.
        run_py.RESULT_TAG = "Case"
        name = run_py.result_name("local")
        check(
            "result_name omits invalid mixed-case tag",
            "-tag-" not in name,
            f"got {name!r}",
        )
        run_py.RESULT_TAG = "case"
        name = run_py.result_name("local")
        check(
            "result_name includes valid lowercase tag",
            "-tag-case-" in name,
            f"got {name!r}",
        )
    finally:
        run_py.RESULT_TAG = original


# ---------------------------------------------------------------------------
# Finding 5: an invalid SPIKE_ONLY stays visible in the artifact filename
# ---------------------------------------------------------------------------

def test_invalid_only_marker():
    original = run_py.ONLY
    try:
        run_py.ONLY = "10"
        name = run_py.result_name("local", infrastructure=True)
        check(
            "invalid SPIKE_ONLY 10 is visible in the artifact name",
            "invalid-only-10" in name,
            f"got {name!r}",
        )
        run_py.ONLY = "Foo"
        name = run_py.result_name("local")
        check(
            "invalid SPIKE_ONLY is lowercased into the marker",
            "invalid-only-foo" in name,
            f"got {name!r}",
        )
        for bad in ("", "1,2", "../../etc", "x" * 33, "UPPER CASE"):
            run_py.ONLY = bad
            name = run_py.result_name("local")
            check(
                f"invalid SPIKE_ONLY {bad!r} collapses to a safe marker",
                "invalid-only-unknown" in name and (not bad or bad not in name),
                f"got {name!r}",
            )
        run_py.ONLY = "3"
        name = run_py.result_name("local")
        check(
            "valid SPIKE_ONLY keeps the plain -only- marker",
            "-only-3" in name and "invalid-only" not in name,
            f"got {name!r}",
        )
        run_py.ONLY = None
        name = run_py.result_name("local")
        check(
            "unset SPIKE_ONLY adds no marker",
            "only" not in name,
            f"got {name!r}",
        )
    finally:
        run_py.ONLY = original


# ---------------------------------------------------------------------------
# Finding 1: pinned CARGO_TARGET_DIR, --locked, matching artifact execution
# ---------------------------------------------------------------------------

def test_cargo_build_pins_target_dir():
    """cargo_build must override an inherited CARGO_TARGET_DIR and use --locked."""
    captured = {}

    def fake_run(command, check=True, env=None, quiet=False, home=None, timeout=None):
        captured["command"] = command
        captured["env"] = env
        return mock.Mock(returncode=0, stdout="", stderr="")

    with tempfile.TemporaryDirectory() as tmp:
        pinned = Path(tmp) / "owned-run" / "host-target"
        stale = Path(tmp) / "stale-inherited-target"
        stale.mkdir(parents=True)

        with mock.patch.dict(os.environ, {"CARGO_TARGET_DIR": str(stale)}):
            with mock.patch.object(run_py, "run", fake_run):
                result = run_py.cargo_build(pinned, ["-p", "spike-puregit"])

        check(
            "cargo_build returns the pinned target dir",
            result == pinned,
            f"got {result!r}",
        )
        check(
            "cargo_build env overrides inherited CARGO_TARGET_DIR",
            captured["env"].get("CARGO_TARGET_DIR") == str(pinned),
            f"got {captured['env']!r}",
        )
        check(
            "cargo_build env does not leak the stale inherited dir",
            captured["env"].get("CARGO_TARGET_DIR") != str(stale),
            f"got {captured['env']!r}",
        )
        cmd = captured["command"]
        check("cargo_build uses --locked", "--locked" in cmd, f"got {cmd!r}")
        check("cargo_build uses --release", "--release" in cmd, f"got {cmd!r}")
        check("cargo_build starts with cargo", cmd[0] == "cargo", f"got {cmd!r}")


def test_host_binary_matches_build_target():
    """The executed host binary path must sit inside the pinned build target dir."""
    with tempfile.TemporaryDirectory() as tmp:
        run_dir = Path(tmp) / "run"
        target = run_py.host_target_dir(run_dir)
        binary = run_py.host_binary(run_dir, "spike-puregit")
        check(
            "host_target_dir is inside run_dir",
            str(target).startswith(str(run_dir)),
            f"target={target!r} run_dir={run_dir!r}",
        )
        check(
            "host_binary is inside host_target_dir",
            str(binary).startswith(str(target)),
            f"binary={binary!r} target={target!r}",
        )
        check(
            "host_binary is under release/",
            binary.parent.name == "release",
            f"got {binary!r}",
        )


def test_stale_binary_not_executed():
    """Real regression: an inherited CARGO_TARGET_DIR contains a stale but
    compatible executable. The pinned build must produce the fresh artifact in
    the pinned directory, executing it must run the fresh program, and the
    stale executable must never run. Uses a tiny dependency-free Cargo fixture
    built through the runner helpers (real cargo, real execution)."""
    if not (CARGO_BIN / "cargo").exists():
        print(f"SKIP test_stale_binary_not_executed: no cargo at {CARGO_BIN}")
        return
    SCRATCH.mkdir(parents=True, exist_ok=True)
    name = "tinystaleprobe"
    with tempfile.TemporaryDirectory(dir=SCRATCH) as tmp:
        tmp = Path(tmp)
        # Tiny isolated fixture: no dependencies, so no network downloads.
        fixture = tmp / "fixture"
        (fixture / "src").mkdir(parents=True)
        (fixture / "Cargo.toml").write_text(
            f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n\n'
            f'[[bin]]\nname = "{name}"\npath = "src/main.rs"\n'
        )
        (fixture / "src" / "main.rs").write_text(
            'fn main() { println!("FRESH-ARTIFACT-RUNS"); }\n'
        )
        run_dir = tmp / "owned-run"
        run_dir.mkdir()
        pinned = run_py.host_target_dir(run_dir)
        # Inherited target dir holding a stale compatible executable that
        # leaves a marker when it runs.
        stale = tmp / "inherited-target"
        (stale / "release").mkdir(parents=True)
        marker = tmp / "stale-was-executed"
        stale_binary = stale / "release" / name
        stale_binary.write_text(f'#!/bin/sh\necho STALE-ARTIFACT\ntouch "{marker}"\n')
        stale_binary.chmod(0o755)
        stale_bytes = stale_binary.read_bytes()

        environment = {
            "CARGO_TARGET_DIR": str(stale),
            "CARGO_NET_OFFLINE": "true",
        }
        # run() executes with cwd=ROOT; point it at the isolated fixture.
        with mock.patch.dict(os.environ, environment), \
             mock.patch.object(run_py, "ROOT", fixture):
            # Lockfile for --locked, generated offline (the crate has no deps).
            run_py.run(["cargo", "generate-lockfile", "--offline"], quiet=True)

            # Control: the stale artifact really is an executable that runs.
            control = run_py.run([str(stale_binary)], check=False, quiet=True)
            check(
                "control: stale artifact executes and prints STALE",
                control.returncode == 0 and "STALE-ARTIFACT" in control.stdout,
                f"rc={control.returncode} out={control.stdout!r} err={control.stderr!r}",
            )
            check("control: stale execution left its marker", marker.exists())
            marker.unlink()

            # The real build through the runner helper, with the stale
            # CARGO_TARGET_DIR inherited in the environment.
            run_py.cargo_build(pinned, ["-p", name])
            fresh_binary = run_py.host_binary(run_dir, name)
            check(
                "pinned build produced the fresh artifact in the pinned dir",
                fresh_binary.exists(),
                f"missing {fresh_binary}",
            )
            check(
                "fresh artifact differs from the stale script",
                fresh_binary.exists() and fresh_binary.read_bytes() != stale_bytes,
            )
            check(
                "build did not write into the inherited stale dir",
                stale_binary.read_bytes() == stale_bytes,
                "stale artifact was overwritten by the build",
            )

            # Execute the artifact exactly where the runner would execute it.
            executed = run_py.run([str(fresh_binary)], check=False, quiet=True)
            check(
                "pinned fresh artifact runs and prints FRESH",
                executed.returncode == 0 and "FRESH-ARTIFACT-RUNS" in executed.stdout,
                f"rc={executed.returncode} out={executed.stdout!r} err={executed.stderr!r}",
            )
            check(
                "stale artifact was never executed during build and run",
                not marker.exists(),
                "stale marker file exists: the stale binary ran",
            )


# ---------------------------------------------------------------------------
# Finding 3: bounded nonblocking allocation flock with monotonic deadline
# ---------------------------------------------------------------------------

def test_directory_lock_contention_times_out():
    """A held flock must cause InfrastructureError within the configured deadline."""
    if run_py.fcntl is None:
        print("SKIP test_directory_lock_contention_times_out: no fcntl")
        return

    import fcntl

    with tempfile.TemporaryDirectory() as tmp:
        fd = os.open(tmp, os.O_RDONLY)
        try:
            # Hold the lock from this process (flock is per-open-file-description,
            # so a second open of the same path contends).
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)

            contender = os.open(tmp, os.O_RDONLY)
            try:
                with mock.patch.dict(os.environ, {"SPIKE_LOCK_TIMEOUT": "0.3"}):
                    start = time.monotonic()
                    expect_infra(
                        "contended directory_lock raises InfrastructureError",
                        lambda: _acquire(run_py, contender),
                    )
                    elapsed = time.monotonic() - start
                    check(
                        "contention timeout respects the deadline (elapsed < 5s)",
                        elapsed < 5.0,
                        f"elapsed={elapsed:.2f}s",
                    )
                    check(
                        "contention timeout is bounded below by the deadline (elapsed >= 0.3s)",
                        elapsed >= 0.25,
                        f"elapsed={elapsed:.2f}s",
                    )
            finally:
                os.close(contender)
        finally:
            fcntl.flock(fd, fcntl.LOCK_UN)
            os.close(fd)


def _acquire(module, fd):
    """Enter and exit directory_lock; used to trigger acquisition."""
    with module.directory_lock(fd):
        pass


def test_directory_lock_uncontended_succeeds():
    """An uncontended lock must acquire and release cleanly."""
    if run_py.fcntl is None:
        print("SKIP test_directory_lock_uncontended_succeeds: no fcntl")
        return

    with tempfile.TemporaryDirectory() as tmp:
        fd = os.open(tmp, os.O_RDONLY)
        try:
            with mock.patch.dict(os.environ, {"SPIKE_LOCK_TIMEOUT": "5"}):
                with run_py.directory_lock(fd):
                    pass
            print("PASS uncontended directory_lock acquires and releases")
        except Exception as error:
            print(f"FAIL uncontended directory_lock: {type(error).__name__}: {error}")
            FAILURES.append("uncontended directory_lock")
        finally:
            os.close(fd)


def test_directory_lock_invalid_timeout_rejected():
    with mock.patch.dict(os.environ, {"SPIKE_LOCK_TIMEOUT": "not-a-number"}):
        expect_infra("invalid SPIKE_LOCK_TIMEOUT rejected", run_py.lock_timeout)
    with mock.patch.dict(os.environ, {"SPIKE_LOCK_TIMEOUT": "-1"}):
        expect_infra("negative SPIKE_LOCK_TIMEOUT rejected", run_py.lock_timeout)
    with mock.patch.dict(os.environ, {"SPIKE_LOCK_TIMEOUT": "0"}):
        expect_infra("zero SPIKE_LOCK_TIMEOUT rejected", run_py.lock_timeout)


def test_lock_timeout_validated_in_environment():
    with mock.patch.dict(os.environ, {"SPIKE_LOCK_TIMEOUT": "bogus"}):
        expect_infra(
            "validate_environment rejects invalid SPIKE_LOCK_TIMEOUT",
            run_py.validate_environment,
        )


# ---------------------------------------------------------------------------
# Finding 4: ownership-checked full Android run-root cleanup (mocks only)
# ---------------------------------------------------------------------------

def test_android_ownership_check_rejects_unowned_paths():
    token = "a" * 64
    # Paths that do not match the exact owned run-root shape must be refused.
    for bad in (
        "/data/local/tmp/other",
        "/data/local/tmp/spike-run-abc",  # too short
        "/data/local/tmp/spike-run-" + "g" * 32,  # non-hex
        "/sdcard/spike-run-" + "a" * 32,  # wrong prefix
        "/data/local/tmp/spike-run-" + "a" * 32 + "/extra",
        "relative/path",
    ):
        expect_infra(
            f"ownership check refuses {bad!r}",
            run_py.android_ownership_check,
            bad,
            token,
        )


def test_android_ownership_check_rejects_bad_tokens():
    root = "/data/local/tmp/spike-run-" + "a" * 32
    for bad in ("", "short", "g" * 64, "A" * 64, "a" * 63, "a" * 65):
        expect_infra(
            f"ownership check refuses token {bad!r}",
            run_py.android_ownership_check,
            root,
            bad,
        )


def test_android_ownership_check_accepts_owned_path():
    root = "/data/local/tmp/spike-run-" + "0123456789abcdef" * 2
    token = "b" * 64
    command = run_py.android_ownership_check(root, token)
    check(
        "ownership check verifies directory, non-symlink, marker, and token",
        "test -d" in command
        and "test ! -L" in command
        and ".spike-run-owner" in command
        and '"$SPIKE_OWNER_TOKEN"' in command,
        f"got {command!r}",
    )
    check(
        "ownership check does not embed the owner token in the command",
        token not in command,
        f"got {command!r}",
    )


def test_android_cleanup_command_removes_full_root():
    root = "/data/local/tmp/spike-run-" + "0123456789abcdef" * 2
    token = "c" * 64
    adb = ["/sdk/platform-tools/adb"]
    command = run_py.android_cleanup_command(adb, root, token)
    shell_command = command[-1]
    check(
        "cleanup command starts with adb shell",
        command[0] == adb[0] and command[1] == "shell",
        f"got {command!r}",
    )
    check(
        "cleanup command reads the owner token from stdin, not from an argument",
        "read -r SPIKE_OWNER_TOKEN" in shell_command and token not in shell_command,
        f"got {shell_command!r}",
    )
    check(
        "cleanup command includes ownership check before rm",
        shell_command.index("test -d") < shell_command.index("rm -rf"),
        f"got {shell_command!r}",
    )
    check(
        "cleanup command removes the entire run root (rm -rf root)",
        f"rm -rf {root}" in shell_command,
        f"got {shell_command!r}",
    )
    check(
        "cleanup command verifies removal (test ! -e)",
        "test ! -e" in shell_command,
        f"got {shell_command!r}",
    )
    check(
        "cleanup command does not pkill or broadly delete",
        "pkill" not in shell_command and "rm -rf /" not in shell_command.replace(f"rm -rf {root}", ""),
        f"got {shell_command!r}",
    )


def test_android_cleanup_runs_on_normal_and_abnormal_paths():
    """Mock the android() flow: cleanup must run on success and on failure."""
    root_name = "spike-run-" + "0123456789abcdef" * 2
    token = "d" * 64

    call_log = []
    stdin_log = []

    def fake_run(command, check=True, env=None, quiet=False, home=None, timeout=None, stdin_text=None, redact=()):
        call_log.append(list(command))
        stdin_log.append(stdin_text)
        return mock.Mock(returncode=0, stdout="", stderr="")

    fake_fixture = mock.Mock()
    fake_fixture.https_port = 0
    fake_fixture.https_control_ok = False
    fake_fixture.control = 1111
    fake_fixture.ssh = 2222
    fake_fixture.decoy = 3333

    with tempfile.TemporaryDirectory() as tmp:
        run_dir = Path(tmp) / root_name
        run_dir.mkdir()

        with mock.patch.object(run_py, "run", fake_run), \
             mock.patch.object(run_py, "cargo_build", lambda *a, **k: Path(a[0])), \
             mock.patch.object(run_py, "candidate_args", lambda *a, **k: []), \
             mock.patch.object(run_py, "host_git_controls", lambda *a, **k: None), \
             mock.patch.object(run_py, "record_candidate_health", lambda *a, **k: None), \
             mock.patch.object(run_py, "probe3_selected", lambda: False), \
             mock.patch.object(run_py, "CANDIDATES", ["spike-puregit"]), \
             mock.patch.object(run_py.secrets, "token_hex", lambda n: token[: n * 2]):
            # Normal path: android() completes, cleanup must be the last call.
            call_log.clear()
            results = []
            reasons = []
            run_py.android(fake_fixture, run_dir, results, reasons)
            cleanup_calls = [c for c in call_log if any("rm -rf" in str(part) for part in c)]
            check(
                "normal path: cleanup command was issued",
                len(cleanup_calls) == 1,
                f"call_log={call_log!r}",
            )
            if cleanup_calls:
                joined = " ".join(str(p) for p in cleanup_calls[0])
                check(
                    "normal path: cleanup targets the full remote root",
                    f"/data/local/tmp/{root_name}" in joined and "rm -rf" in joined,
                    f"got {joined!r}",
                )
            check(
                "normal path: owner token never appears in a command argument",
                all(token not in str(part) for c in call_log for part in c),
                f"call_log={call_log!r}",
            )
            check(
                "normal path: owner token reached the remote shell over stdin",
                any(s == token + "\n" for s in stdin_log if s),
                f"stdin_log={stdin_log!r}",
            )

            # Abnormal path: the simulated allocation (remote mkdir, owner
            # marker, HOME, push) succeeds; the first candidate execution
            # fails. Cleanup must still be issued, after the allocation.
            call_log.clear()
            allocation_indices = []

            def failing_run(command, check=True, env=None, quiet=False, home=None, timeout=None, stdin_text=None, redact=()):
                call_log.append(list(command))
                stdin_log.append(stdin_text)
                joined = " ".join(str(part) for part in command)
                if "rm -rf" in joined:
                    return mock.Mock(returncode=0, stdout="", stderr="")
                if "mkdir" in joined or "push" in joined or "readelf" in joined:
                    allocation_indices.append(len(call_log) - 1)
                    return mock.Mock(returncode=0, stdout="", stderr="")
                raise run_py.InfrastructureError("simulated mid-run failure")

            with mock.patch.object(run_py, "run", failing_run):
                try:
                    run_py.android(fake_fixture, run_dir, [], [])
                    print("FAIL abnormal path: expected InfrastructureError")
                    FAILURES.append("abnormal path raises")
                except run_py.InfrastructureError:
                    cleanup_calls = [c for c in call_log if any("rm -rf" in str(part) for part in c)]
                    check(
                        "abnormal path: cleanup command was still issued",
                        len(cleanup_calls) == 1,
                        f"call_log={call_log!r}",
                    )
                    check(
                        "abnormal path: failure occurred after simulated allocation",
                        len(allocation_indices) >= 3,
                        f"allocation call indices={allocation_indices!r} call_log={call_log!r}",
                    )
                    if cleanup_calls and allocation_indices:
                        cleanup_index = call_log.index(cleanup_calls[0])
                        check(
                            "abnormal path: cleanup issued after the allocation calls",
                            cleanup_index > max(allocation_indices),
                            f"cleanup index={cleanup_index} allocation indices={allocation_indices!r}",
                        )


# ---------------------------------------------------------------------------
# Finding 4b: the emitted Android cleanup shell command executed locally
# ---------------------------------------------------------------------------

MOCK_ADB = '''#!/usr/bin/env python3
"""Mock adb: runs 'shell <command>' locally with /data/local/tmp mapped to
MOCK_ADB_ROOT. Never contacts a device or emulator."""
import os
import subprocess
import sys

args = sys.argv[1:]
if len(args) == 2 and args[0] == "shell":
    root = os.environ["MOCK_ADB_ROOT"]
    sys.exit(subprocess.call(["sh", "-c", args[1].replace("/data/local/tmp", root)]))
sys.exit(2)
'''


def _write_mock_adb(directory):
    adb = Path(directory) / "mock-adb"
    adb.write_text(MOCK_ADB)
    adb.chmod(0o755)
    return adb


def _populate_remote_root(root, token):
    """An owned run root with nested repositories, a HOME, and key files."""
    root.mkdir(parents=True)
    (root / ".spike-run-owner").write_text(token)
    repo = root / "data" / "spike-puregit" / "repo"
    (repo / ".git" / "objects").mkdir(parents=True)
    (repo / ".git" / "config").write_text("[core]\n")
    (repo / ".git" / "objects" / "abc123").write_text("object")
    (repo / "file.txt").write_text("content")
    home = root / "home"
    (home / ".ssh").mkdir(parents=True)
    (home / ".ssh" / "id_ed25519").write_text("PRIVATE KEY")
    (home / ".ssh" / "known_hosts").write_text("host key")
    (home / ".spike-home").write_text("")


def test_android_cleanup_executes_against_local_root():
    """Execute the emitted cleanup shell command through a mock adb against an
    isolated local root: an owner token mismatch must prevent removal, a
    symlinked root must be refused, and the owned root with nested
    repositories, HOME, and key files must be fully removed."""
    SCRATCH.mkdir(parents=True, exist_ok=True)
    token = "f" * 64
    wrong_token = "0" * 64
    hexname = "0123456789abcdef" * 2
    remote_root = f"/data/local/tmp/spike-run-{hexname}"
    with tempfile.TemporaryDirectory(dir=SCRATCH) as tmp:
        tmp = Path(tmp)
        adb = _write_mock_adb(tmp)
        mock_remote = tmp / "remote"
        mock_remote.mkdir()
        local_root = mock_remote / f"spike-run-{hexname}"

        def cleanup(token_value):
            command = run_py.android_cleanup_command([str(adb)], remote_root, token_value)
            with mock.patch.dict(os.environ, {"MOCK_ADB_ROOT": str(mock_remote)}):
                return run_py.run(
                    command,
                    check=False,
                    quiet=True,
                    stdin_text=token_value + "\n",
                    redact=(token_value,),
                )

        # 1. Owner token mismatch prevents removal.
        _populate_remote_root(local_root, wrong_token)
        result = cleanup(token)
        check(
            "token mismatch: cleanup command fails",
            result.returncode != 0,
            f"rc={result.returncode} out={result.stdout!r} err={result.stderr!r}",
        )
        check("token mismatch: run root still present", local_root.exists())
        check(
            "token mismatch: nested repository intact",
            (local_root / "data" / "spike-puregit" / "repo" / ".git" / "config").exists(),
        )
        check(
            "token mismatch: HOME key files intact",
            (local_root / "home" / ".ssh" / "id_ed25519").exists(),
        )

        # 2. The owned root is fully removed, including nested repositories,
        # HOME, and key files.
        (local_root / ".spike-run-owner").write_text(token)
        result = cleanup(token)
        check(
            "owned root: cleanup command succeeds",
            result.returncode == 0,
            f"rc={result.returncode} out={result.stdout!r} err={result.stderr!r}",
        )
        check("owned root: run root removed", not local_root.exists())
        check(
            "owned root: nested repositories removed",
            not (local_root / "data").exists(),
        )
        check(
            "owned root: HOME and key files removed",
            not (local_root / "home").exists(),
        )
        check("owned root: mock remote parent untouched", mock_remote.exists())

        # 3. A symlinked run root is refused and its target is untouched.
        victim = tmp / "victim"
        victim.mkdir()
        (victim / "keep.txt").write_text("keep")
        (victim / ".spike-run-owner").write_text(token)
        local_root.symlink_to(victim)
        result = cleanup(token)
        check(
            "symlink root: cleanup refused",
            result.returncode != 0,
            f"rc={result.returncode} out={result.stdout!r} err={result.stderr!r}",
        )
        check("symlink root: target intact", (victim / "keep.txt").exists())
        check("symlink root: symlink itself intact", local_root.is_symlink())


def test_android_cleanup_failure_is_reported():
    """If the cleanup command itself fails, the failure must surface."""
    root = "/data/local/tmp/spike-run-" + "0123456789abcdef" * 2
    token = "e" * 64
    adb = ["adb"]
    cleanup_command = run_py.android_cleanup_command(adb, root, token)

    def fake_run(command, check=True, env=None, quiet=False, home=None, timeout=None):
        return mock.Mock(returncode=1, stdout="", stderr="cleanup denied")

    with mock.patch.object(run_py, "run", fake_run):
        expect_infra(
            "clean_external raises on cleanup failure",
            run_py.clean_external,
            cleanup_command,
        )
        # With a primary error, both must be reported.
        try:
            run_py.clean_external(cleanup_command, run_py.InfrastructureError("primary"))
            print("FAIL clean_external with primary: expected InfrastructureError")
            FAILURES.append("clean_external with primary")
        except run_py.InfrastructureError as error:
            check(
                "clean_external reports both primary and cleanup failure",
                "primary" in str(error) and "cleanup" in str(error),
                f"got {error}",
            )


# ---------------------------------------------------------------------------
# Finding 6: secrets travel over stdin and are redacted from run() messages
# ---------------------------------------------------------------------------

def test_run_passes_stdin_text():
    """run() must deliver stdin_text to the child's standard input."""
    result = run_py.run(["cat"], check=False, quiet=True, stdin_text="token-line\n")
    check(
        "run() passes stdin_text to the child",
        result.returncode == 0 and result.stdout == "token-line\n",
        f"rc={result.returncode} out={result.stdout!r} err={result.stderr!r}",
    )


def test_run_redacts_secrets_from_error_messages():
    """A secret must not survive in any error message run() builds."""
    token = "f" * 64
    try:
        run_py.run(["sh", "-c", f"echo {token}; echo {token} >&2; exit 1"], redact=(token,))
        print("FAIL run() redaction: expected InfrastructureError")
        FAILURES.append("run() redaction raises")
    except run_py.InfrastructureError as error:
        message = str(error)
        check(
            "run() error message contains no secret",
            token not in message,
            f"got {message!r}",
        )
        check(
            "run() error message shows the redaction marker",
            "<redacted>" in message,
            f"got {message!r}",
        )


def test_clean_external_redacts_secrets():
    """A cleanup failure message must not leak a secret from its output."""
    token = "e" * 64
    cleanup_command = ["sh", "-c", f"echo {token} >&2; exit 1"]

    def fake_run(command, check=True, env=None, quiet=False, home=None, timeout=None, stdin_text=None, redact=()):
        return mock.Mock(returncode=1, stdout="", stderr=token)

    with mock.patch.object(run_py, "run", fake_run):
        try:
            run_py.clean_external(cleanup_command, redact=(token,))
            print("FAIL clean_external redaction: expected InfrastructureError")
            FAILURES.append("clean_external redaction raises")
        except run_py.InfrastructureError as error:
            check(
                "clean_external failure message contains no secret",
                token not in str(error) and "<redacted>" in str(error),
                f"got {error}",
            )


# ---------------------------------------------------------------------------

def main():
    test_result_tag_case()
    test_invalid_only_marker()
    test_cargo_build_pins_target_dir()
    test_host_binary_matches_build_target()
    test_stale_binary_not_executed()
    test_directory_lock_contention_times_out()
    test_directory_lock_uncontended_succeeds()
    test_directory_lock_invalid_timeout_rejected()
    test_lock_timeout_validated_in_environment()
    test_android_ownership_check_rejects_unowned_paths()
    test_android_ownership_check_rejects_bad_tokens()
    test_android_ownership_check_accepts_owned_path()
    test_android_cleanup_command_removes_full_root()
    test_android_cleanup_runs_on_normal_and_abnormal_paths()
    test_android_cleanup_executes_against_local_root()
    test_android_cleanup_failure_is_reported()
    test_run_passes_stdin_text()
    test_run_redacts_secrets_from_error_messages()
    test_clean_external_redacts_secrets()

    print()
    if FAILURES:
        print(f"{len(FAILURES)} FAILURES: {FAILURES}")
        return 1
    print("ALL TESTS PASSED")
    return 0


if __name__ == "__main__":
    sys.exit(main())
