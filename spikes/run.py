#!/usr/bin/env python3
"""Runs the Git library spike against the fixture.

    spikes/run.py local            build and run on this machine
    spikes/run.py android          build with the NDK, run in the emulator
    spikes/run.py repro <target>   build a client twice and compare the bytes

The fixture always runs on this machine. The candidates connect to it.
"""

import argparse
import errno
import hashlib
import http.client
import math
import os
import re
import select
import secrets
import shlex
import shutil
import signal
import socket
import ssl
import stat
import subprocess
import sys
import time
from contextlib import contextmanager
from pathlib import Path
from typing import NamedTuple

try:
    import fcntl
except ImportError:  # pragma: no cover - only used on non-POSIX hosts
    fcntl = None

ROOT = Path(__file__).resolve().parent.parent
SPIKES = ROOT / "spikes"
TOOLCHAIN = Path.home() / ".rustup/toolchains/stable-aarch64-apple-darwin/bin"
SDK = Path(os.environ.get("ANDROID_HOME", str(Path.home() / "Library/Android/sdk")))
NDK = SDK / "ndk/30.0.16248370"
# SPIKE_CANDIDATES selects the clients of a run, for example "spike-puregit".
# A run of other clients than the three of the first spike keeps its tables
# under results/<candidate>-<platform>.md, so that those tables stay as they are.
ALLOWED_CANDIDATES = {"spike-git2", "spike-gix", "spike-puregit"}
CANDIDATES = os.environ.get("SPIKE_CANDIDATES", "spike-git2 spike-gix").split()
ONLY = os.environ.get("SPIKE_ONLY")
RESULT_TAG = os.environ.get("SPIKE_RESULT_TAG")
VALID_ONLY = {str(number) for number in (*range(1, 10), 11)}
DIRECTORY_FLAGS = (
    os.O_RDONLY
    | getattr(os, "O_DIRECTORY", 0)
    | getattr(os, "O_NOFOLLOW", 0)
    | getattr(os, "O_CLOEXEC", 0)
)
PRIVATE_DIRECTORY_MODE = 0o700
DEFAULT_COMMAND_TIMEOUT = 600.0
DEFAULT_READINESS_TIMEOUT = 10.0
DEFAULT_LOCK_TIMEOUT = 30.0
COMMAND_TIMEOUT_ENV = "SPIKE_COMMAND_TIMEOUT"
READINESS_TIMEOUT_ENV = "SPIKE_READINESS_TIMEOUT"
LOCK_TIMEOUT_ENV = "SPIKE_LOCK_TIMEOUT"
MAX_RESULT_TAG_LENGTH = 32
LOCK_RETRY_INTERVAL = 0.05


def packages():
    """The `-p` arguments that build the clients of this run."""
    return [arg for name in CANDIDATES for arg in ("-p", name)]


FIRST_SPIKE = ["spike-git2", "spike-gix"]
DATA = Path(os.environ.get("SPIKE_DATA", "/private/var/folders/s5/s1n1bx8s35b9338f3fkw8fhc0000gn/T/opencode/spike-data"))


class InfrastructureError(RuntimeError):
    """The experiment could not produce trustworthy candidate evidence."""


def valid_result_tag():
    return (
        RESULT_TAG is not None
        and len(RESULT_TAG) <= MAX_RESULT_TAG_LENGTH
        and re.fullmatch(r"[a-z0-9_-]+", RESULT_TAG) is not None
    )


def validated_timeout(value, description):
    try:
        timeout = float(value)
    except (TypeError, ValueError) as error:
        raise InfrastructureError(f"{description} must be a positive finite number of seconds") from error
    if not math.isfinite(timeout) or timeout <= 0:
        raise InfrastructureError(f"{description} must be a positive finite number of seconds")
    return timeout


def command_timeout():
    # SPIKE_TIMEOUT is retained as a short alias for scratch and older runs.
    value = os.environ.get(COMMAND_TIMEOUT_ENV, os.environ.get("SPIKE_TIMEOUT", DEFAULT_COMMAND_TIMEOUT))
    return validated_timeout(value, f"{COMMAND_TIMEOUT_ENV} (or SPIKE_TIMEOUT)")


def readiness_timeout():
    value = os.environ.get(READINESS_TIMEOUT_ENV, DEFAULT_READINESS_TIMEOUT)
    return validated_timeout(value, READINESS_TIMEOUT_ENV)


def lock_timeout():
    value = os.environ.get(LOCK_TIMEOUT_ENV, DEFAULT_LOCK_TIMEOUT)
    return validated_timeout(value, LOCK_TIMEOUT_ENV)


def probe3_selected():
    return ONLY is None or ONLY == "3"


def validate_environment():
    if not CANDIDATES:
        raise InfrastructureError("SPIKE_CANDIDATES must name at least one candidate")
    if len(set(CANDIDATES)) != len(CANDIDATES):
        raise InfrastructureError("SPIKE_CANDIDATES must not contain duplicates")
    unknown = sorted(set(CANDIDATES) - ALLOWED_CANDIDATES)
    if unknown:
        raise InfrastructureError(f"unknown SPIKE_CANDIDATES: {', '.join(unknown)}")
    if ONLY is not None and ONLY not in VALID_ONLY:
        raise InfrastructureError("SPIKE_ONLY must be one of 1..9 or 11; empty, 10, and unknown probes are invalid")
    if RESULT_TAG is not None and not valid_result_tag():
        raise InfrastructureError(
            f"SPIKE_RESULT_TAG must match [a-z0-9_-]+, must not be empty, and must be at most {MAX_RESULT_TAG_LENGTH} characters"
        )
    command_timeout()
    readiness_timeout()
    lock_timeout()


def file_identity(info):
    return info.st_dev, info.st_ino


def require_path_directory(path, expected, description):
    current = os.stat(path, follow_symlinks=False)
    if not stat.S_ISDIR(current.st_mode) or file_identity(current) != expected:
        raise InfrastructureError(f"{description} {path} was swapped or replaced")


def require_directory_entry(parent_fd, name, directory_fd, expected, description):
    opened = os.fstat(directory_fd)
    current = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
    if (
        not stat.S_ISDIR(opened.st_mode)
        or not stat.S_ISDIR(current.st_mode)
        or file_identity(opened) != expected
        or file_identity(current) != expected
    ):
        raise InfrastructureError(f"{description} {name!r} was swapped or replaced")


def clear_directory(directory_fd, path):
    """Remove entries relative to an open directory, never through their targets."""
    for name in os.listdir(directory_fd):
        remove_directory_entry(directory_fd, name, path / name)


def remove_directory_entry(parent_fd, name, path):
    original = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
    identity = file_identity(original)
    if stat.S_ISDIR(original.st_mode):
        # O_NOFOLLOW and the before/after identity checks ensure that a replaced
        # child is refused rather than recursively removed through its new path.
        child_fd = os.open(name, DIRECTORY_FLAGS, dir_fd=parent_fd)
        try:
            require_directory_entry(parent_fd, name, child_fd, identity, "run child directory")
            clear_directory(child_fd, path)
            require_directory_entry(parent_fd, name, child_fd, identity, "run child directory")
            os.rmdir(name, dir_fd=parent_fd)
        finally:
            os.close(child_fd)
    else:
        # In particular, unlink a symlink itself. Never open or recursively
        # remove its target, including when the target is a directory.
        current = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
        if file_identity(current) != identity:
            raise InfrastructureError(f"run child {str(path)!r} was swapped or replaced")
        os.unlink(name, dir_fd=parent_fd)


def require_directory_security(info, description, private=False):
    """Check directory type, ownership, and cooperating-writer permissions."""
    if not stat.S_ISDIR(info.st_mode):
        raise InfrastructureError(f"{description} is not a directory")
    if info.st_uid != os.geteuid():
        raise InfrastructureError(f"{description} is not owned by the current user")
    mode = stat.S_IMODE(info.st_mode)
    if mode & 0o022:
        raise InfrastructureError(f"{description} has group/other write permission")
    if private and mode != PRIVATE_DIRECTORY_MODE:
        raise InfrastructureError(f"{description} is not a mode-0700 private directory")


def require_open_directory(directory_fd, expected, description, private=False):
    opened = os.fstat(directory_fd)
    require_directory_security(opened, description, private=private)
    if file_identity(opened) != expected:
        raise InfrastructureError(f"{description} descriptor was swapped or replaced")


@contextmanager
def directory_lock(directory_fd):
    """Serialize cooperating writers; non-cooperating writers are out of scope.

    Acquisition is nonblocking with a monotonic deadline so a stuck
    cooperating writer produces an infrastructure failure instead of an
    indefinite block.
    """
    if fcntl is None or not hasattr(fcntl, "flock"):
        yield
        return
    limit = lock_timeout()
    deadline = time.monotonic() + limit
    while True:
        try:
            fcntl.flock(directory_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            break
        except (BlockingIOError, InterruptedError):
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise InfrastructureError(
                    f"could not acquire allocation lock on fd {directory_fd} within {limit:g} seconds"
                )
            time.sleep(min(LOCK_RETRY_INTERVAL, remaining))
        except OSError as error:
            # EACCES/EAGAIN surface as BlockingIOError on CPython; anything
            # else is a real failure, not contention.
            if error.errno in (errno.EACCES, errno.EAGAIN):
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise InfrastructureError(
                        f"could not acquire allocation lock on fd {directory_fd} within {limit:g} seconds"
                    ) from error
                time.sleep(min(LOCK_RETRY_INTERVAL, remaining))
            else:
                raise InfrastructureError(f"could not lock allocation parent fd {directory_fd}: {error}") from error
        except (ValueError, TypeError) as error:
            raise InfrastructureError(f"could not lock allocation parent fd {directory_fd}: {error}") from error
    try:
        yield
    finally:
        try:
            fcntl.flock(directory_fd, fcntl.LOCK_UN)
        except (OSError, ValueError, TypeError) as error:
            raise InfrastructureError(f"could not unlock allocation parent fd {directory_fd}: {error}") from error


def mkdir_open_directory(parent_fd, name):
    """Mkdir then open a private directory, returning its pre-open identity.

    Cooperating writers serialize with directory_lock. Non-cooperating
    pre-open pathname swaps are explicitly outside the accepted threat
    boundary; post-open identity mismatches are still refused.
    """
    try:
        os.mkdir(name, PRIVATE_DIRECTORY_MODE, dir_fd=parent_fd)
    except FileExistsError:
        raise
    except OSError as error:
        raise InfrastructureError(f"could not create private directory {name!r}: {error}") from error
    created_identity = None
    try:
        created = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
        created_identity = file_identity(created)
        require_directory_security(created, f"new private directory {name!r}", private=True)
        directory_fd = os.open(name, DIRECTORY_FLAGS, dir_fd=parent_fd)
        return directory_fd, created_identity
    except BaseException as error:
        # Roll back only the identity recorded after mkdir. A substituted
        # entry is left untouched for diagnosis rather than removed by name.
        if created_identity is not None:
            try:
                current = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
                if file_identity(current) == created_identity:
                    os.rmdir(name, dir_fd=parent_fd)
            except (InfrastructureError, OSError, ValueError):
                pass
        if isinstance(error, InfrastructureError):
            raise
        if isinstance(error, (OSError, ValueError)):
            raise InfrastructureError(f"could not open private directory {name!r}: {error}") from error
        raise


def check_new_directory(parent_fd, name, directory_fd, description, expected_identity=None):
    opened = os.fstat(directory_fd)
    require_directory_security(opened, description, private=True)
    identity = file_identity(opened)
    if expected_identity is not None and identity != expected_identity:
        raise InfrastructureError(f"{description} {name!r} changed identity during open")
    # Check both the descriptor and its parent-relative entry after open.
    require_directory_entry(parent_fd, name, directory_fd, identity, description)
    current = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
    require_directory_security(current, description, private=True)
    if file_identity(current) != identity:
        raise InfrastructureError(f"{description} {name!r} was swapped or replaced")
    return identity


def discard_created_directory(parent_fd, name, directory_fd, identity, description):
    """Best-effort creation rollback, without removing a substituted entry."""
    if parent_fd is None or directory_fd is None or identity is None:
        return
    try:
        require_directory_entry(parent_fd, name, directory_fd, identity, description)
        os.rmdir(name, dir_fd=parent_fd)
    except FileNotFoundError:
        pass
    except (InfrastructureError, OSError, ValueError):
        # The original creation error is more useful. In particular, never
        # turn a failed identity check into permission to unlink the new entry.
        pass


def allocate_directory(parent_fd, prefix, description):
    """Allocate one random private directory while holding its parent lock."""
    with directory_lock(parent_fd):
        for _ in range(100):
            name = f"{prefix}{secrets.token_hex(16)}"
            try:
                directory_fd, identity = mkdir_open_directory(parent_fd, name)
            except FileExistsError:
                # Random-name collisions are retried. This is not a claim
                # that non-cooperating pre-open swaps are defended against.
                continue
            try:
                identity = check_new_directory(
                    parent_fd, name, directory_fd, description, expected_identity=identity
                )
            except BaseException:
                discard_created_directory(parent_fd, name, directory_fd, identity, description)
                try:
                    os.close(directory_fd)
                except OSError:
                    pass
                raise
            return name, directory_fd, identity
        raise InfrastructureError(f"could not allocate {description} after 100 random names")


class OwnedRunDirectory:
    """A run root and private allocation namespace pinned by descriptors."""

    def __init__(
        self,
        path,
        parent_fd,
        directory_fd,
        parent_identity,
        identity,
        allocation_path=None,
        allocation_parent_fd=None,
        allocation_identity=None,
    ):
        self.path = path
        self.parent_fd = parent_fd  # allocation namespace, or DATA for old callers
        self.directory_fd = directory_fd
        self.parent_identity = parent_identity
        self.identity = identity
        self.allocation_path = allocation_path
        self.allocation_parent_fd = allocation_parent_fd
        self.allocation_identity = allocation_identity

    def close_descriptors(self):
        descriptors = [self.directory_fd, self.parent_fd, self.allocation_parent_fd]
        self.directory_fd = None
        self.parent_fd = None
        self.allocation_parent_fd = None
        errors = []
        for fd in dict.fromkeys(fd for fd in descriptors if fd is not None):
            try:
                os.close(fd)
            except OSError as error:
                errors.append(str(error))
        if errors:
            raise InfrastructureError(f"could not close run directory descriptors for {self.path}: {'; '.join(errors)}")

    def cleanup(self):
        if self.parent_fd is None and self.directory_fd is None:
            return
        private = self.allocation_path is not None
        try:
            # Cooperating cleanup and allocation use the same parent locks.
            with directory_lock(self.parent_fd):
                require_open_directory(
                    self.parent_fd, self.parent_identity, "run parent directory", private=private
                )
                require_open_directory(
                    self.directory_fd, self.identity, "owned run directory", private=private
                )
                require_directory_entry(
                    self.parent_fd, self.path.name, self.directory_fd, self.identity, "owned run directory"
                )
                clear_directory(self.directory_fd, self.path)
                # Do not rmdir a replacement that appeared while the original
                # descriptor was being emptied. All operations are dir_fd-relative.
                require_open_directory(
                    self.parent_fd, self.parent_identity, "run parent directory", private=private
                )
                require_directory_entry(
                    self.parent_fd, self.path.name, self.directory_fd, self.identity, "owned run directory"
                )
                os.rmdir(self.path.name, dir_fd=self.parent_fd)
                if self.allocation_parent_fd is not None:
                    # The namespace contained only this run root. rmdir, rather
                    # than recursive deletion, refuses unexpected added entries.
                    with directory_lock(self.allocation_parent_fd):
                        require_open_directory(
                            self.allocation_parent_fd,
                            self.allocation_identity,
                            "allocation parent directory",
                        )
                        require_directory_entry(
                            self.allocation_parent_fd,
                            self.allocation_path.name,
                            self.parent_fd,
                            self.parent_identity,
                            "owned allocation namespace",
                        )
                        os.rmdir(self.allocation_path.name, dir_fd=self.allocation_parent_fd)
        except InfrastructureError as error:
            raise InfrastructureError(f"could not clean owned run directory {self.path}: {error}") from error
        except (OSError, ValueError) as error:
            raise InfrastructureError(f"could not clean owned run directory {self.path}: {error}") from error
        finally:
            self.close_descriptors()


def create_run_dir():
    """Create a private namespace and run root for cooperating Git writers.

    Non-cooperating pre-open pathname swaps are outside the accepted threat
    boundary. Ownership, mode, descriptor, and post-open identity mismatches
    fail closed; cleanup remains descriptor-relative and identity-checked.
    """
    parent_path = Path(os.path.abspath(str(DATA)))
    parent_fd = None
    allocation_fd = None
    directory_fd = None
    allocation_name = None
    name = None
    allocation_identity = None
    identity = None
    parent_identity = None
    try:
        parent_path.mkdir(parents=True, exist_ok=True, mode=PRIVATE_DIRECTORY_MODE)
        parent_fd = os.open(parent_path, DIRECTORY_FLAGS)
        parent_info = os.fstat(parent_fd)
        require_directory_security(parent_info, "run parent directory")
        parent_identity = file_identity(parent_info)
        require_path_directory(parent_path, parent_identity, "run parent directory")
        allocation_name, allocation_fd, allocation_identity = allocate_directory(
            parent_fd, "spike-allocation-", "new allocation namespace"
        )
        name, directory_fd, identity = allocate_directory(
            allocation_fd, "spike-run-", "new run directory"
        )
        require_path_directory(parent_path, parent_identity, "run parent directory")
        allocation_path = parent_path / allocation_name
        return OwnedRunDirectory(
            allocation_path / name,
            allocation_fd,
            directory_fd,
            allocation_identity,
            identity,
            allocation_path=allocation_path,
            allocation_parent_fd=parent_fd,
            allocation_identity=parent_identity,
        )
    except BaseException as error:
        # Roll back under the same cooperating locks where possible. Identity
        # mismatches still leave substituted entries untouched.
        if allocation_fd is not None:
            try:
                with directory_lock(allocation_fd):
                    discard_created_directory(allocation_fd, name, directory_fd, identity, "new run directory")
            except (InfrastructureError, OSError, ValueError):
                pass
        if parent_fd is not None:
            try:
                with directory_lock(parent_fd):
                    discard_created_directory(
                        parent_fd, allocation_name, allocation_fd, allocation_identity, "new allocation namespace"
                    )
            except (InfrastructureError, OSError, ValueError):
                pass
        for fd in dict.fromkeys(fd for fd in (directory_fd, allocation_fd, parent_fd) if fd is not None):
            try:
                os.close(fd)
            except OSError:
                pass
        if isinstance(error, InfrastructureError):
            raise
        if isinstance(error, (OSError, ValueError)):
            raise InfrastructureError(f"could not create owned run directory under {parent_path}: {error}") from error
        raise


def launch_environment(overrides=None):
    """Return a launch environment with no inherited Git redirection."""
    environment = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
    environment.pop("SSH_AUTH_SOCK", None)
    if overrides:
        environment.update(overrides)
    return environment


def close_process_streams(process):
    errors = []
    for name in ("stdin", "stdout", "stderr"):
        stream = getattr(process, name, None)
        if stream is not None:
            try:
                stream.close()
            except (OSError, ValueError) as error:
                errors.append(f"could not close {name}: {error}")
    return errors


def kill_and_reap(process, force_group=False):
    """Kill the exact process group created for process, then reap its leader."""
    errors = []
    try:
        # On a timeout, signal the saved PGID even if the leader exited between
        # communicate() and cleanup; its children may still hold the pipes.
        if force_group or getattr(process, "returncode", None) is None:
            try:
                # start_new_session=True makes the child leader's PID its PGID.
                # Never use a pathname, a shell pipeline, or a broad pkill here.
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                try:
                    process.kill()
                except ProcessLookupError:
                    pass
            except OSError as error:
                errors.append(f"could not kill process group {process.pid}: {error}")
                try:
                    process.kill()
                except OSError as kill_error:
                    errors.append(f"could not kill process {process.pid}: {kill_error}")
        process.wait()
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        errors.append(f"could not reap process {process.pid}: {error}")
    errors.extend(close_process_streams(process))
    if errors:
        raise InfrastructureError("; ".join(errors))


def redact_secrets(text, secrets):
    """Remove secret values from text that may be printed or reported."""
    for secret in secrets:
        if secret:
            text = text.replace(str(secret), "<redacted>")
    return text


def run(command, check=True, env=None, quiet=False, home=None, timeout=None, stdin_text=None, redact=()):
    command = [str(c) for c in command]
    limit = command_timeout() if timeout is None else validated_timeout(timeout, "command timeout")
    shown = redact_secrets(shlex.join(command), redact)
    environment = launch_environment()
    if home:
        try:
            home.mkdir(parents=True, exist_ok=False)
            (home / ".spike-home").touch(exist_ok=False)
        except OSError as error:
            raise InfrastructureError(f"could not prepare candidate HOME {home}: {error}") from error
        environment["HOME"] = str(home)
    environment["PATH"] = f"{TOOLCHAIN}:{SDK / 'platform-tools'}:{Path.home() / '.local/bin'}:" + environment.get("PATH", "")
    if env:
        # Explicit per-command values are applied only after inherited GIT_*
        # variables have been removed.
        environment.update(env)
    if not quiet:
        print("+", shown, flush=True)
    try:
        process = subprocess.Popen(
            command,
            cwd=ROOT,
            env=environment,
            text=True,
            stdin=subprocess.PIPE if stdin_text is not None else subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        raise InfrastructureError(f"could not launch {shown}: {error}") from error
    try:
        stdout, stderr = process.communicate(input=stdin_text, timeout=limit)
    except subprocess.TimeoutExpired as error:
        try:
            kill_and_reap(process, force_group=True)
        except InfrastructureError as cleanup_error:
            raise InfrastructureError(
                f"command timed out after {limit:g} seconds: {shown}; cleanup failed: {cleanup_error}"
            ) from error
        raise InfrastructureError(f"command timed out after {limit:g} seconds: {shown}") from error
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        try:
            kill_and_reap(process, force_group=True)
        except InfrastructureError as cleanup_error:
            raise InfrastructureError(f"command execution failed: {error}; cleanup failed: {cleanup_error}") from error
        raise InfrastructureError(f"command execution failed for {shown}: {error}") from error
    except BaseException:
        kill_and_reap(process, force_group=True)
        raise
    result = subprocess.CompletedProcess(command, process.returncode, stdout, stderr)
    if check and result.returncode != 0:
        message = f"command failed with exit code {result.returncode}: {shown}"
        if result.stdout:
            message += f"\nstdout:\n{redact_secrets(result.stdout.rstrip(), redact)}"
        if result.stderr:
            message += f"\nstderr:\n{redact_secrets(result.stderr.rstrip(), redact)}"
        raise InfrastructureError(message)
    return result


def host_target_dir(run_dir):
    return Path(run_dir) / "host-target"


def host_binary(run_dir, name):
    return host_target_dir(run_dir) / "release" / name


def cargo_build(target_dir, package_args, android=False):
    """Build into an explicit target directory, ignoring any inherited one."""
    target_dir = Path(target_dir)
    env = {"CARGO_TARGET_DIR": str(target_dir)}
    command = ["cargo"]
    if android:
        env.update({"ANDROID_NDK_HOME": str(NDK), "ANDROID_HOME": str(SDK)})
        command += ["ndk", "-t", "arm64-v8a", "-P", "33"]
    command += ["build", "--release", "--locked", *package_args]
    run(command, env=env, quiet=True)
    return target_dir


def cleanup_failure(result, description, redact=()):
    message = f"{description} failed with exit code {result.returncode}"
    if result.stdout:
        message += f"\nstdout:\n{redact_secrets(result.stdout.rstrip(), redact)}"
    if result.stderr:
        message += f"\nstderr:\n{redact_secrets(result.stderr.rstrip(), redact)}"
    return InfrastructureError(message)


def clean_external(cleanup_command, primary=None, **run_kwargs):
    """Clean one exact external resource, preserving a primary failure."""
    try:
        cleanup = run(cleanup_command, check=False, quiet=True, **run_kwargs)
    except InfrastructureError as error:
        if primary is not None:
            raise InfrastructureError(f"{primary}; cleanup failed: {error}") from primary
        raise
    if cleanup.returncode != 0:
        error = cleanup_failure(cleanup, "external resource cleanup", redact=run_kwargs.get("redact", ()))
        if primary is not None:
            raise InfrastructureError(f"{primary}; {error}") from primary
        raise error


def run_with_cleanup(command, cleanup_command, **kwargs):
    """Run a command and always clean its exact external resource."""
    try:
        result = run(command, **kwargs)
    except BaseException as primary:
        clean_external(cleanup_command, primary)
        raise
    clean_external(cleanup_command)
    return result


def docker_run(arguments, purpose, **kwargs):
    """Run a named container and remove that exact name on every exit."""
    if re.fullmatch(r"[a-z0-9][a-z0-9-]{0,31}", purpose) is None:
        raise InfrastructureError(f"invalid Docker cleanup purpose: {purpose!r}")
    name = f"spike-{purpose}-{secrets.token_hex(8)}"
    command = ["docker", "run", "--name", name, *[str(argument) for argument in arguments]]
    return run_with_cleanup(command, ["docker", "rm", "-f", name], **kwargs)


HTTPS_SERVER = '''
import http.server, pathlib, ssl, sys, threading

log = pathlib.Path(sys.argv[1])
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(sys.argv[2], sys.argv[3])
log_lock = threading.Lock()


def log_line(line):
    with log_lock:
        with log.open("a") as out:
            out.write(line + "\\n")


class Handler(http.server.BaseHTTPRequestHandler):
    def parse_request(self):
        parsed = super().parse_request()
        if parsed:
            token = "authorization" if self.headers.get("Authorization") is not None else "-"
            # Log after parsing but before method dispatch, so unsupported
            # methods are recorded before the normal 501 response as well.
            log_line(f"request {self.command} {self.path} {token}")
        return parsed

    def answered(self):
        self.send_response(404)
        self.end_headers()

    do_GET = answered
    do_POST = answered
    do_HEAD = answered

    def log_message(self, *args):
        pass


class Server(http.server.ThreadingHTTPServer):
    allow_reuse_address = True

    def get_request(self):
        connection, address = self.socket.accept()
        log_line("connection")
        # The handshake runs in the thread of the request, so that a refused
        # handshake does not stop the server.
        return context.wrap_socket(connection, server_side=True, do_handshake_on_connect=False), address

    def handle_error(self, request, address):
        error = sys.exc_info()[1]
        if isinstance(error, ssl.SSLError):
            log_line("tls-error")
        else:
            log_line("handler-error")


server = Server(("127.0.0.1", 0), Handler)
print(f"READY {server.server_address[1]}", flush=True)
server.serve_forever()
'''


def process_readiness_line(process, timeout):
    """Read one bounded readiness line without an indefinite readline."""
    limit = validated_timeout(timeout, "readiness timeout")
    deadline = time.monotonic() + limit
    data = bytearray()
    while b"\n" not in data and len(data) < 4096:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return "", True
        ready, _, _ = select.select([process.stdout], [], [], remaining)
        if not ready:
            return "", True
        chunk = os.read(process.stdout.fileno(), min(4096, 4096 - len(data)))
        if not chunk:
            break
        data.extend(chunk)
    line = bytes(data).split(b"\n", 1)[0].decode("utf-8", errors="replace").strip()
    return line, False


class Fixture:
    """The test servers, started once and stopped at the end: the SSH server
    of the fixture, and an HTTPS server whose certificate is not trusted."""

    def __init__(self, root):
        self.root = root
        self.process = None
        self.https = None
        self.https_port = 0
        self.https_control_ok = False

    def __enter__(self):
        try:
            cargo_build(host_target_dir(self.root.parent), ["-p", "spike-fixture"])
            # The parent is a fresh, exclusively owned run directory. Never
            # remove or reuse a predictable fixture path left by another run.
            self.root.mkdir()
            binary = host_binary(self.root.parent, "spike-fixture")
            # The fixture runs until its standard input closes. Keep it open.
            try:
                self.process = subprocess.Popen(
                    [str(binary), "--root", str(self.root)],
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    text=True,
                    env=launch_environment(),
                    start_new_session=True,
                )
            except (OSError, subprocess.SubprocessError, ValueError) as error:
                raise InfrastructureError(f"could not launch fixture {binary}: {error}") from error
            limit = readiness_timeout()
            line, timed_out = process_readiness_line(self.process, limit)
            match = re.fullmatch(r"FIXTURE ssh=(\d+) control=(\d+) decoy=(\d+)", line)
            if timed_out:
                raise InfrastructureError(
                    f"the fixture SSH readiness did not produce a line within {limit:g} seconds"
                )
            if not match:
                status = self.process.poll()
                reason = f"exit code {status}" if status is not None else "invalid readiness line"
                raise InfrastructureError(f"the fixture did not start ({reason}). First line: {line!r}")
            self.ssh, self.control, self.decoy = (int(g) for g in match.groups())
            if ONLY is None or ONLY == "11":
                self.start_https()
            print(f"fixture: ssh {self.ssh}, control {self.control}, decoy {self.decoy}, https {self.https_port or 'off'}", flush=True)
            return self
        except InfrastructureError as error:
            try:
                self.close(force=True)
            except InfrastructureError as cleanup_error:
                raise InfrastructureError(f"{error}; fixture cleanup failed: {cleanup_error}") from error
            raise
        except (OSError, subprocess.SubprocessError, ValueError) as error:
            try:
                self.close(force=True)
            except InfrastructureError as cleanup_error:
                raise InfrastructureError(f"fixture setup failed: {error}; fixture cleanup failed: {cleanup_error}") from error
            raise InfrastructureError(f"fixture setup failed: {error}") from error
        except BaseException as error:
            try:
                self.close(force=True)
            except InfrastructureError as cleanup_error:
                raise InfrastructureError(f"{error}; fixture cleanup failed: {cleanup_error}") from error
            raise

    def start_https(self):
        """An HTTPS server with a certificate that no client trusts."""
        directory = self.root / "https"
        directory.mkdir()
        run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1",
             "-keyout", directory / "key.pem", "-out", directory / "cert.pem", "-days", "2", "-nodes",
             "-subj", "/CN=borrowchecker-spike",
             "-addext", "subjectAltName=IP:127.0.0.1,IP:10.0.2.2,DNS:host.docker.internal"], quiet=True)
        (self.root / "https-requests.log").write_text("")
        with (self.root / "https-server.log").open("w") as error_output:
            try:
                self.https = subprocess.Popen(
                    [sys.executable, "-c", HTTPS_SERVER, str(self.root / "https-requests.log"),
                     str(directory / "cert.pem"), str(directory / "key.pem")],
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.PIPE,
                    stderr=error_output,
                    env=launch_environment(),
                    start_new_session=True,
                )
            except (OSError, subprocess.SubprocessError, ValueError) as error:
                raise InfrastructureError(f"could not launch the HTTPS test server: {error}") from error
        limit = readiness_timeout()
        line, timed_out = self.https_readiness_line(limit)
        match = re.fullmatch(r"READY (\d+)", line)
        if not match:
            status = self.https.poll()
            error = (self.root / "https-server.log").read_text()
            if status is not None:
                reason = f"exit code {status}"
            elif timed_out:
                reason = f"no readiness line within {limit:g} seconds"
            else:
                reason = "invalid readiness line"
            raise InfrastructureError(f"the HTTPS test server did not start ({reason}; first line {line!r}): {error}")
        self.https_port = int(match.group(1))
        self.positive_control()

    def https_readiness_line(self, timeout=None):
        """Read one bounded line without trusting a child to finish its write."""
        return process_readiness_line(self.https, readiness_timeout() if timeout is None else timeout)

    def control_call(self, request):
        """Make one bounded request to the fixture's line-oriented control protocol."""
        with socket.create_connection(("127.0.0.1", self.control), timeout=5.0) as connection:
            connection.settimeout(5.0)
            with connection.makefile("rwb") as stream:
                stream.write(request.encode("utf-8") + b"\n")
                stream.flush()
                reply = []
                while True:
                    line = stream.readline()
                    if not line:
                        raise RuntimeError(f"the fixture closed the connection during {request}")
                    text = line.decode("utf-8").rstrip("\r\n")
                    if text == ".":
                        return reply
                    if text.startswith("ERR "):
                        raise RuntimeError(f"the fixture answered {text!r} to {request}")
                    reply.append(text)

    def https_counters(self):
        """Return a validated counter mapping from one HTTPSC reply."""
        reply = self.control_call("HTTPSC")
        counters = {}
        for line in reply:
            name, separator, value = line.partition(" ")
            if not separator or not name or not value.isdigit() or name in counters:
                raise RuntimeError(f"invalid HTTPSC counter line: {line!r}")
            counters[name] = value
        return counters

    def fixture_failure_text(self):
        """Return the fixture's cumulative failure text, validating the reply."""
        reply = self.control_call("COUNTERS")
        seen = set()
        failures = None
        for line in reply:
            name, separator, value = line.partition(" ")
            if not separator or not name or name in seen:
                raise RuntimeError(f"invalid COUNTERS counter line: {line!r}")
            seen.add(name)
            if name == "fixture_failures":
                failures = value
        if failures is None:
            raise RuntimeError(f"COUNTERS returned no fixture_failures: {reply!r}")
        return failures

    def positive_control(self):
        """Prove that HTTPS requests and their authorization counters work."""
        try:
            connection = http.client.HTTPSConnection(
                "127.0.0.1", self.https_port,
                context=ssl._create_unverified_context(), timeout=5.0,
            )
            try:
                connection.request("GET", "/https-control", headers={"Authorization": "Bearer spike-control"})
                response = connection.getresponse()
                status = response.status
                response.read()
            finally:
                connection.close()
            if status != 404:
                raise RuntimeError(f"the HTTPS control returned {status}, not 404")

            counters = self.https_counters()
            expected = {
                "connections": "1",
                "tls_errors": "0",
                "requests": "1",
                "with_authorization": "1",
                "handler_errors": "0",
                "handler_errors_total": "0",
            }
            if any(counters.get(name) != value for name, value in expected.items()):
                raise RuntimeError(f"unexpected HTTPSC counters: {counters!r}")
            reply = self.control_call("HTTPSR")
            if reply != ["ok"]:
                raise RuntimeError(f"unexpected HTTPSR reply: {reply!r}")
        except (OSError, ValueError, RuntimeError, http.client.HTTPException) as error:
            raise InfrastructureError(f"HTTPS positive control failed: {error}") from error
        self.https_control_ok = True

    def health_errors(self):
        """Return child and HTTPS handler failures observed after candidates ran."""
        errors = []
        if self.process is None:
            errors.append("the fixture child is not running")
        else:
            status = self.process.poll()
            if status is not None:
                errors.append(f"the fixture child exited with code {status}")

        if self.https_port:
            if self.https is None:
                errors.append("the HTTPS child is not running")
            else:
                status = self.https.poll()
                if status is not None:
                    errors.append(f"the HTTPS child exited with code {status}")
            try:
                counters = self.https_counters()
                for name in ("handler_errors", "handler_errors_total"):
                    value = counters.get(name)
                    if value is None:
                        raise RuntimeError(f"HTTPSC returned no {name}: {counters!r}")
                    if int(value) != 0:
                        errors.append(f"the HTTPS handler recorded {name}={value}")
            except (OSError, ValueError, RuntimeError, http.client.HTTPException) as error:
                errors.append(f"the HTTPSC health check failed: {error}")
        try:
            failures = self.fixture_failure_text()
            if failures:
                errors.append(f"the fixture recorded fixture_failures={failures!r}")
        except (OSError, ValueError, RuntimeError, http.client.HTTPException) as error:
            errors.append(f"the COUNTERS health check failed: {error}")
        return errors

    def close(self, force=False):
        """Stop and reap both children, including after a partial startup."""
        errors = []
        https, self.https = self.https, None
        if https is not None:
            try:
                kill_and_reap(https, force_group=force)
            except InfrastructureError as error:
                errors.append(f"HTTPS cleanup failed: {error}")
        process, self.process = self.process, None
        if process is not None:
            if force:
                try:
                    kill_and_reap(process, force_group=True)
                except InfrastructureError as error:
                    errors.append(f"fixture cleanup failed: {error}")
            else:
                # Closing the input is the documented way to stop the fixture.
                try:
                    if process.stdin:
                        process.stdin.close()
                except (OSError, ValueError) as error:
                    errors.append(f"could not close fixture input: {error}")
                try:
                    process.wait(timeout=readiness_timeout())
                except subprocess.TimeoutExpired:
                    errors.append("fixture did not exit after its input closed")
                    try:
                        kill_and_reap(process, force_group=True)
                    except InfrastructureError as error:
                        errors.append(f"fixture cleanup failed: {error}")
                except InfrastructureError as error:
                    errors.append(str(error))
                    try:
                        kill_and_reap(process, force_group=True)
                    except InfrastructureError as cleanup_error:
                        errors.append(f"fixture cleanup failed: {cleanup_error}")
                except (OSError, subprocess.SubprocessError, ValueError) as error:
                    errors.append(f"could not wait for fixture: {error}")
                    try:
                        kill_and_reap(process, force_group=True)
                    except InfrastructureError as cleanup_error:
                        errors.append(f"fixture cleanup failed: {cleanup_error}")
                else:
                    errors.extend(close_process_streams(process))
        if errors:
            raise InfrastructureError("; ".join(errors))

    def __exit__(self, exc_type, exc, traceback):
        try:
            self.close()
        except InfrastructureError as cleanup_error:
            if exc is not None:
                raise InfrastructureError(f"{exc}; fixture cleanup failed: {cleanup_error}") from cleanup_error
            raise


def sha256(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def candidate_args(platform, fixture, run_dir=None, candidate=None, git_control_results=None):
    host = {"android": "10.0.2.2", "linux": "host.docker.internal"}.get(platform, "127.0.0.1")
    run_dir = Path(run_dir) if run_dir is not None else fixture.root.parent
    candidate = candidate or "candidate"
    if platform == "android":
        directory = f"/data/local/tmp/{run_dir.name}/data/{candidate}"
    elif platform == "linux":
        directory = f"/tmp/{run_dir.name}/data/{candidate}"
    else:
        directory = str(run_dir / platform / candidate)
    # A public repository over HTTPS. An empty SPIKE_HTTPS_PUBLIC leaves it out.
    public = os.environ.get("SPIKE_HTTPS_PUBLIC", "https://github.com/octocat/Hello-World.git")
    public_ref = os.environ.get("SPIKE_HTTPS_PUBLIC_REF", "refs/heads/master")
    args = []
    if fixture.https_port:
        args += ["--https-untrusted", f"{host}:{fixture.https_port}"]
    args += [
        "--control", f"{host}:{fixture.control}",
        "--host", host,
        "--ssh-port", fixture.ssh,
        "--decoy-port", fixture.decoy,
        "--user", "spike",
        "--platform", platform,
        "--dir", directory,
        "--https-public-ref", public_ref,
    ]
    if fixture.https_control_ok:
        args.append("--https-control-ok")
    if ONLY is not None:
        args += ["--only", ONLY]
    if public:
        args += ["--https-public", public]
    if git_control_results is not None and probe3_selected():
        args += ["--git-control-results", str(git_control_results)]
    return args


def host_git_controls(platform, fixture, run_dir, name):
    """Run the common crate's six host controls and return their exact evidence."""
    if not probe3_selected():
        raise InfrastructureError("host Git controls are only available when probe 3 is selected")
    helper_candidate = f"git-control-{platform}-{name}"
    helper_args = candidate_args("local", fixture, run_dir, helper_candidate)
    completed = run(
        [host_binary(run_dir, name), "--git-control-only", *helper_args],
        home=run_dir / f"home-git-control-{platform}-{name}",
    )
    lines = [line for line in completed.stdout.splitlines() if line.startswith("GIT_CONTROLS")]
    if len(lines) != 1:
        raise InfrastructureError(f"{name}: host Git control did not print exactly one GIT_CONTROLS line: {completed.stdout!r}")
    match = re.fullmatch(r"GIT_CONTROLS reached=([0-9]+) not-reached=([0-9]+) no-git=([0-9]+)", lines[0])
    if not match:
        raise InfrastructureError(f"{name}: malformed host Git control line: {lines[0]!r}")
    reached, not_reached, no_git = (int(value) for value in match.groups())
    if (reached, not_reached, no_git) != (6, 0, 0):
        raise InfrastructureError(
            f"{name}: host Git controls were incomplete: reached={reached} not-reached={not_reached} no-git={no_git}"
        )
    return f"{reached},{not_reached},{no_git}"


RESULTS = SPIKES / "results"


def sanitized_only_marker():
    """A filename-safe marker for an invalid SPIKE_ONLY value.

    The value is lowercased and must then satisfy the lowercase result-tag
    rules; anything else collapses to a fixed marker, so no raw environment
    value reaches an artifact filename.
    """
    value = (ONLY or "").lower()
    if len(value) <= MAX_RESULT_TAG_LENGTH and re.fullmatch(r"[a-z0-9_-]+", value) is not None:
        return value
    return "unknown"


def result_name(command, infrastructure=False):
    if ONLY is None:
        only = ""
    elif ONLY in VALID_ONLY:
        only = f"-only-{ONLY}"
    else:
        # An invalid selector still needs a visible, safe artifact name.
        only = f"-invalid-only-{sanitized_only_marker()}"
    # The trailing dash is part of the tag namespace, so a tag cannot absorb
    # either the probe selector or the infrastructure-failure suffix.
    tag = f"-tag-{RESULT_TAG}-" if valid_result_tag() else ""
    failure = "-infrastructure-failure" if infrastructure else ""
    return f"{command}{only}{tag}{failure}.md"


def keep(log_name, text, candidates=None):
    """Keep one artifact without following results or destination symlinks."""
    try:
        write_result(log_name, text, candidates)
    except InfrastructureError:
        raise
    except (OSError, ValueError) as error:
        raise InfrastructureError(f"could not persist result artifact {log_name!r}: {error}") from error


def require_regular_file(info, description):
    if not stat.S_ISREG(info.st_mode):
        raise InfrastructureError(f"{description} is not a regular file")
    return file_identity(info)


def require_file_entry(parent_fd, name, file_fd, expected, description):
    opened = os.fstat(file_fd)
    current = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
    if (
        not stat.S_ISREG(opened.st_mode)
        or not stat.S_ISREG(current.st_mode)
        or file_identity(opened) != expected
        or file_identity(current) != expected
    ):
        raise InfrastructureError(f"{description} {name!r} was swapped or replaced")


def write_result(log_name, text, candidates=None):
    try:
        _write_result(log_name, text, candidates)
    except InfrastructureError:
        raise
    except (OSError, ValueError) as error:
        raise InfrastructureError(f"could not persist result artifact {log_name!r}: {error}") from error


def _write_result(log_name, text, candidates=None):
    if (
        not log_name
        or log_name in {".", ".."}
        or "/" in log_name
        or "\\" in log_name
        or "\0" in log_name
    ):
        raise InfrastructureError(f"invalid result artifact name: {log_name!r}")
    candidates = CANDIDATES if candidates is None else candidates
    if candidates != FIRST_SPIKE:
        # Another set of clients never replaces the tables of the first spike.
        # Invalid environment values still need a safe infrastructure artifact.
        if candidates and len(set(candidates)) == len(candidates) and set(candidates) <= ALLOWED_CANDIDATES:
            prefix = "-".join(candidates) + "-"
        else:
            prefix = "invalid-candidates-"
        log_name = prefix + log_name
    if RESULT_TAG is not None and not valid_result_tag():
        log_name = "invalid-result-tag-" + log_name

    lines = [line for line in text.splitlines() if not line.startswith("+")]
    contents = "\n".join(lines) + "\n"
    results_path = Path(os.path.abspath(str(RESULTS)))
    try:
        os.mkdir(results_path)
    except FileExistsError:
        pass
    # lstat plus O_NOFOLLOW rejects a symlinked results directory itself, not
    # merely a symlink inside an otherwise trustworthy directory. Once opened,
    # every operation below is relative to this trusted staging descriptor.
    if not stat.S_ISDIR(os.lstat(results_path).st_mode):
        raise InfrastructureError(f"results path {results_path} is not a real directory")
    results_fd = os.open(results_path, DIRECTORY_FLAGS)
    temporary_fd = None
    temporary_name = None
    temporary_identity = None
    published = False
    try:
        results_info = os.fstat(results_fd)
        if not stat.S_ISDIR(results_info.st_mode):
            raise InfrastructureError(f"results path {results_path} is not a real directory")
        results_identity = file_identity(results_info)
        require_path_directory(results_path, results_identity, "results directory")
        for _ in range(100):
            temporary_name = f".{log_name}.{secrets.token_hex(16)}.tmp"
            try:
                temporary_fd = os.open(
                    temporary_name,
                    os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_CLOEXEC", 0),
                    0o600,
                    dir_fd=results_fd,
                )
                break
            except FileExistsError:
                temporary_fd = None
                continue
        if temporary_fd is None:
            raise InfrastructureError(f"could not allocate a temporary artifact in {results_path}")
        temporary_identity = require_regular_file(os.fstat(temporary_fd), "temporary artifact")
        require_file_entry(results_fd, temporary_name, temporary_fd, temporary_identity, "temporary artifact")
        data = contents.encode("utf-8")
        while data:
            written = os.write(temporary_fd, data)
            if written <= 0:
                raise InfrastructureError("could not write the complete temporary artifact")
            data = data[written:]
        os.fsync(temporary_fd)
        # Validate both sides of the rename while the original descriptor is
        # still open. In particular, do not close it via fdopen before replace.
        require_regular_file(os.fstat(temporary_fd), "temporary artifact")
        require_file_entry(results_fd, temporary_name, temporary_fd, temporary_identity, "temporary artifact")
        require_path_directory(results_path, results_identity, "results directory")
        os.replace(
            temporary_name,
            log_name,
            src_dir_fd=results_fd,
            dst_dir_fd=results_fd,
        )
        published = True
        temporary_name = None
        # The open descriptor and the published directory entry must still
        # name the same regular file after replacement.
        require_regular_file(os.fstat(temporary_fd), "published artifact descriptor")
        require_file_entry(results_fd, log_name, temporary_fd, temporary_identity, "published artifact")
        require_path_directory(results_path, results_identity, "results directory")
        os.fsync(results_fd)
        require_path_directory(results_path, results_identity, "results directory")
    finally:
        cleanup_error = None
        try:
            if (
                not published
                and temporary_name is not None
                and temporary_fd is not None
                and temporary_identity is not None
            ):
                try:
                    # Unlink only the exact temporary identity created above.
                    require_file_entry(
                        results_fd, temporary_name, temporary_fd, temporary_identity, "temporary artifact cleanup"
                    )
                    os.unlink(temporary_name, dir_fd=results_fd)
                except FileNotFoundError:
                    pass
                except (InfrastructureError, OSError, ValueError) as error:
                    cleanup_error = InfrastructureError(f"could not clean temporary artifact: {error}")
        finally:
            try:
                if temporary_fd is not None:
                    os.close(temporary_fd)
            except OSError as error:
                if cleanup_error is None:
                    cleanup_error = InfrastructureError(f"could not close temporary artifact: {error}")
            finally:
                os.close(results_fd)
        if cleanup_error is not None:
            raise cleanup_error


class CandidateResult(NamedTuple):
    name: str
    code: int
    stdout: str
    stderr: str = ""

    @property
    def text(self):
        return self.stdout + self.stderr


def parse_probe_rows(text):
    """Parse numeric Markdown probe rows, rejecting malformed row structures."""
    rows = []
    errors = []
    for line in text.splitlines():
        if not re.match(r"^\s*\|\s*\d+\s*\|", line):
            continue
        fields = [field.strip() for field in line.split("|")]
        if len(fields) != 6 or fields[0] or fields[-1]:
            errors.append(f"malformed probe row: {line!r}")
            continue
        number = int(fields[1])
        title = fields[2]
        verdict = fields[3].lower()
        evidence = fields[4]
        rows.append((number, verdict))
        if not title:
            errors.append(f"probe {number} has an empty title")
        if verdict not in {"pass", "fail", "not shown"}:
            errors.append(f"probe {number} has invalid verdict {fields[3]!r}")
        if not evidence:
            errors.append(f"probe {number} has empty evidence")
    return rows, errors


def validate_results(results, https_enabled, infrastructure_reasons=()):
    """Return (exit status, infrastructure reasons) without trusting exit codes."""
    reasons = list(infrastructure_reasons)
    named = [result for result in results if result.name]
    if not named:
        reasons.append("no candidate results")

    for name in CANDIDATES:
        count = sum(result.name == name for result in named)
        if count == 0:
            reasons.append(f"{name}: no candidate result")
        elif count > 1:
            reasons.append(f"{name}: duplicate candidate results ({count})")
    for result in named:
        if result.name not in CANDIDATES:
            reasons.append(f"{result.name}: unexpected candidate result")

    if ONLY is not None:
        # Environment validation reports an invalid value through the common
        # infrastructure path; do not let int() leak a second exception.
        expected = [int(ONLY)] if ONLY in VALID_ONLY else []
    else:
        expected = list(range(1, 10)) + ([11] if https_enabled else [])

    for result in named:
        name = result.name
        if result.code not in (0, 1):
            reasons.append(f"{name}: candidate exited with code {result.code}, expected 0 or 1")
        if not result.stdout.strip():
            reasons.append(f"{name}: empty stdout")

        rows, row_errors = parse_probe_rows(result.stdout)
        reasons.extend(f"{name}: {error}" for error in row_errors)
        stderr_rows, stderr_errors = parse_probe_rows(result.stderr)
        if stderr_rows or stderr_errors:
            reasons.append(f"{name}: probe rows must be written to stdout, not stderr")

        actual = [number for number, _ in rows]
        if actual != expected:
            missing = [number for number in expected if number not in actual]
            unexpected = [number for number in actual if number not in expected]
            duplicates = sorted({number for number in actual if actual.count(number) > 1})
            differences = []
            if missing:
                differences.append(f"missing rows {missing}")
            if unexpected:
                differences.append(f"unexpected rows {unexpected}")
            if duplicates:
                differences.append(f"duplicate rows {duplicates}")
            if not differences:
                differences.append("rows are out of order")
            reasons.append(
                f"{name}: expected probe rows {expected}, got {actual}: " + "; ".join(differences)
            )

        not_shown = [number for number, verdict in rows if verdict == "not shown"]
        if not_shown:
            reasons.append(f"{name}: not-shown verdicts in probe rows {not_shown}")
        verdicts = [verdict for _, verdict in rows]
        if result.code == 0 and any(verdict != "pass" for verdict in verdicts):
            reasons.append(f"{name}: exit 0 but not every probe row passes")
        if result.code == 1 and not any(verdict == "fail" for verdict in verdicts):
            reasons.append(f"{name}: exit 1 but no probe row fails")

    if reasons:
        return 2, reasons
    return (1 if any(result.code == 1 for result in named) else 0), []


def validate_repro(rows, code, infrastructure_reasons=()):
    """Classify reproducible-build output without hiding setup failures."""
    reasons = list(infrastructure_reasons)
    if not rows:
        reasons.append("no reproducible-build results")
    if code not in (0, 1):
        reasons.append(f"reproducible build exited with code {code}, expected 0 or 1")
    if reasons:
        return 2, reasons
    return code, []


def artifact_text(results, reasons=()):
    """Save reasons and output together; never write an empty failure log."""
    output = "".join(result.text for result in results)
    if not output.strip():
        if results:
            output = "### no candidate output; refusing to report success\n"
        else:
            output = "### no candidate results; refusing to report success\n"
    if not reasons:
        return output
    reason_text = "\n".join(f"### infrastructure failure: {reason}" for reason in reasons)
    return reason_text + "\n" + output


def report(results):
    """Print all candidate output after validate_results has classified it."""
    if not results:
        print("### no candidate results; refusing to report success")
    for result in results:
        print(result.text.rstrip())


def record_candidate_health(fixture, name, infrastructure_reasons):
    """Retain health evidence before another candidate can reset HTTPSR."""
    for error in fixture.health_errors():
        infrastructure_reasons.append(f"{name}: {error}")


def local(fixture, run_dir, results, infrastructure_reasons):
    cargo_build(host_target_dir(run_dir), packages())
    for name in CANDIDATES:
        git_controls = host_git_controls("local", fixture, run_dir, name) if probe3_selected() else None
        result = run(
            [
                host_binary(run_dir, name),
                *candidate_args("local", fixture, run_dir, name, git_control_results=git_controls),
            ],
            check=False,
            home=run_dir / f"home-local-{name}",
        )
        results.append(CandidateResult(name, result.returncode, result.stdout, result.stderr))
        record_candidate_health(fixture, name, infrastructure_reasons)
    return results


ANDROID_OWNER_VARIABLE = "SPIKE_OWNER_TOKEN"


def android_token_read():
    """Read the owner token from standard input into the shell variable.

    The token travels over stdin, never in an argument list, so it appears in
    no command line, process listing, log line, or error message.
    """
    return f"IFS= read -r {ANDROID_OWNER_VARIABLE}"


def android_ownership_check(remote_root, owner_token):
    """Validate the path and token, and return the ownership shell check.

    The expected token is validated here but not embedded in the command: the
    caller reads it from standard input into SPIKE_OWNER_TOKEN first (see
    android_token_read), and the check compares the marker against that
    variable. Ownership semantics are unchanged.
    """
    if re.fullmatch(r"/data/local/tmp/spike-run-[0-9a-f]{32}", remote_root) is None:
        raise InfrastructureError(f"refusing to clean unowned Android path {remote_root!r}")
    if re.fullmatch(r"[0-9a-f]{64}", owner_token) is None:
        raise InfrastructureError("invalid Android run ownership token")
    root = shlex.quote(remote_root)
    marker = shlex.quote(f"{remote_root}/.spike-run-owner")
    return (
        f"test -d {root} && test ! -L {root} && "
        f"test -f {marker} && test ! -L {marker} && "
        f'test "$(cat {marker})" = "${ANDROID_OWNER_VARIABLE}"'
    )


def android_cleanup_command(adb, remote_root, owner_token):
    ownership_check = android_ownership_check(remote_root, owner_token)
    root = shlex.quote(remote_root)
    return [
        *adb,
        "shell",
        f"{android_token_read()} && {ownership_check} && rm -rf {root} && test ! -e {root}",
    ]


def android(fixture, run_dir, results, infrastructure_reasons):
    android_target_dir = Path(run_dir) / "android-target"
    cargo_build(android_target_dir, packages(), android=True)
    # Probe 3's positive controls always execute the current host binary,
    # including when the candidate itself is an Android binary.
    if probe3_selected():
        cargo_build(host_target_dir(run_dir), packages())
    adb = SDK / "platform-tools/adb"
    serial = os.environ.get("SPIKE_SERIAL")
    adb = [adb] + (["-s", serial] if serial else [])
    remote_root = f"/data/local/tmp/{run_dir.name}"
    remote_home = f"{remote_root}/home"
    owner_token = secrets.token_hex(32)
    remote_marker = f"{remote_root}/.spike-run-owner"
    ownership_check = android_ownership_check(remote_root, owner_token)
    cleanup_command = android_cleanup_command(adb, remote_root, owner_token)
    environment = []
    try:
        # Plain mkdir is an exclusivity check: an existing remote run root is an
        # infrastructure error, not a directory this run may trust or clean.
        # The random marker is verified before any recursive removal. The token
        # reaches the remote shell over stdin, never as a command argument.
        create = (
            f"mkdir {shlex.quote(remote_root)} && {android_token_read()} && "
            f'printf %s "${ANDROID_OWNER_VARIABLE}" > {shlex.quote(remote_marker)} && '
            f"{ownership_check}"
        )
        run([*adb, "shell", create], quiet=True, stdin_text=owner_token + "\n", redact=(owner_token,))
        run([*adb, "shell", f"mkdir {shlex.quote(remote_home)} && touch {shlex.quote(remote_home + '/.spike-home')}"], quiet=True)
        for name in CANDIDATES:
            binary = android_target_dir / "aarch64-linux-android/release" / name
            remote_path = f"{remote_root}/{name}"
            remote_binary = shlex.quote(remote_path)
            run([*adb, "push", binary, remote_path], quiet=True)
            # The shared libraries the client needs from outside the Android system.
            readelf = NDK / "toolchains/llvm/prebuilt/darwin-x86_64/bin/llvm-readelf"
            needed = re.findall(r"NEEDED\)\s+Shared library: \[(\S+)\]", run([readelf, "-d", binary], quiet=True).stdout)
            print(f"{name} needs: {' '.join(needed) or 'nothing beyond the Android system'}")
            # OpenSSL reads the CPU feature list and runs an SVE instruction without
            # a trap when the list names SVE. The API 33 emulator on Apple silicon
            # names SVE but faults on the instruction. The variable disables that
            # detection. It is a workaround for the emulator, and it is reported.
            startup = run([*adb, "shell", f"{remote_binary} >/dev/null 2>&1"], check=False)
            armcap = os.environ.get("SPIKE_OPENSSL_ARMCAP", "0")
            workaround = f"OPENSSL_armcap={shlex.quote(armcap)}"
            starts = "yes" if startup.returncode == 2 else f"no (exit code {startup.returncode})"
            print(f"{name} starts without OPENSSL_armcap: {starts}; probes run with the workaround `{workaround}`")
            environment.append(f"{name} needs: {' '.join(needed) or 'nothing beyond the Android system'}. {name} starts without OPENSSL_armcap: {starts}. The probes ran with `{workaround}`.")
            git_controls = host_git_controls("android", fixture, run_dir, name) if probe3_selected() else None
            quoted = shlex.join(
                [str(a) for a in candidate_args("android", fixture, run_dir, name, git_control_results=git_controls)]
            )
            home = shlex.quote(remote_home)
            result = run([*adb, "shell", f"HOME={home} {workaround} {remote_binary} {quoted}"], check=False)
            results.append(CandidateResult(name, result.returncode, result.stdout, result.stderr))
            record_candidate_health(fixture, name, infrastructure_reasons)
        results.insert(0, CandidateResult("", 0, "\n".join(environment) + "\n"))
    except BaseException as primary:
        clean_external(cleanup_command, primary, stdin_text=owner_token + "\n", redact=(owner_token,))
        raise
    clean_external(cleanup_command, stdin_text=owner_token + "\n", redact=(owner_token,))
    return results


def strip_hash(binary, target, tag):
    """Strip a copy of the binary. Return the hash and the size of the copy."""
    stripped = binary.with_name(binary.name + "." + tag + ".stripped")
    shutil.copy(binary, stripped)
    if target == "android":
        strip = NDK / "toolchains/llvm/prebuilt/darwin-x86_64/bin/llvm-strip"
        run([strip, stripped], quiet=True)
    elif target == "linux":
        # The Rust image has binutils. Mount only this run's owned build
        # directory, not the shared SPIKE_DATA parent.
        docker_run(
            ["-v", f"{stripped.parent}:/d", "rust:1.100.1", "strip", "-S", f"/d/{stripped.name}"],
            "strip",
            quiet=True,
        )
    else:
        run(["strip", "-S", stripped], quiet=True)
    size = stripped.stat().st_size
    digest = sha256(stripped)
    stripped.unlink()
    return digest, size


def build(name, target_dir, target):
    common = ["build", "--release", "--locked", "-p", name]
    if target == "android":
        cargo_build(target_dir, ["-p", name], android=True)
        return target_dir / "aarch64-linux-android/release" / name
    if target == "linux":
        # Two clean directories, bind-mounted into the build container.
        docker_run(
            ["-v", f"{ROOT}:/work:ro", "-v", f"{target_dir}:/repro-{target_dir.name[-1]}", "-w", "/work", "-e", "CARGO_HOME=/cargo", "-e", f"CARGO_TARGET_DIR=/repro-{target_dir.name[-1]}", "rust:1.100.1", "cargo", *common],
            "repro-build",
            quiet=True,
        )
        return target_dir / "release" / name
    cargo_build(target_dir, ["-p", name])
    return target_dir / "release" / name


REPRO_ROWS = []


def repro(target, run_dir):
    """Build one client twice, in two clean directories at different paths."""
    outcomes = []
    for name in CANDIDATES:
        hashes = []
        for attempt in ("a", "b"):
            # The fresh run root makes this path exclusive. Including the
            # candidate also keeps one candidate's artifacts out of the next
            # candidate's supposedly clean build.
            target_dir = run_dir / f"repro-{target}-{name}-{attempt}"
            target_dir.mkdir()
            binary = build(name, target_dir, target)
            hashes.append(strip_hash(binary, target, attempt))
        same = hashes[0][0] == hashes[1][0]
        outcomes.append(same)
        row = f"| {name} | {target} | {'same' if same else 'different'} | {hashes[0][1]} and {hashes[1][1]} bytes | `{hashes[0][0][:16]}` / `{hashes[1][0][:16]}` |"
        REPRO_ROWS.append(row)
    return 1 if not outcomes or not all(outcomes) else 0


def linux(fixture, run_dir, results, infrastructure_reasons):
    """Build in a Rust image. Run in a minimal container with no Git and no SSH client."""
    # On Linux the client starts without the workaround, so the probes run without it.
    armcap_value = os.environ.get("SPIKE_LINUX_ARMCAP", "none")
    armcap = "" if armcap_value == "none" else f"OPENSSL_armcap={shlex.quote(armcap_value)}"
    armcap_description = "no OPENSSL_armcap variable" if not armcap else f"OPENSSL_armcap={armcap_value}"
    image = os.environ.get("SPIKE_LINUX_IMAGE", "rust:1.100.1")
    runtime = os.environ.get("SPIKE_LINUX_RUNTIME", "debian:trixie-slim")
    target_dir = run_dir / "linux-target"
    target_dir.mkdir()
    run(["docker", "pull", image], quiet=True)
    run(["docker", "pull", runtime], quiet=True)
    build_command = [
        "-v", f"{ROOT}:/work:ro",
        "-v", f"{target_dir}:/work/target",
        "-w", "/work",
        "-e", "CARGO_HOME=/cargo",
        "-e", "CARGO_TARGET_DIR=/work/target",
        image,
    ]
    docker_run([*build_command, "rustc", "--version"], "build-check", quiet=True)
    docker_run([*build_command, "cargo", "build", "--release", "--locked", *packages()], "build", quiet=True)
    # The runtime image intentionally has no Git; host helpers supply probe 3's
    # positive-control evidence instead.
    if probe3_selected():
        cargo_build(host_target_dir(run_dir), packages())
    for name in CANDIDATES:
        git_controls = host_git_controls("linux", fixture, run_dir, name) if probe3_selected() else None
        args = shlex.join(
            [str(a) for a in candidate_args("linux", fixture, run_dir, name, git_control_results=git_controls)]
        )
        executable = shlex.quote(f"/work/target/release/{name}")
        script = (
            "if command -v git >/dev/null || command -v ssh >/dev/null; then echo 'TOOLS PRESENT'; exit 3; fi; "
            "if printenv SSH_AUTH_SOCK >/dev/null 2>&1; then echo 'AGENT PRESENT'; exit 3; fi; "
            f"{executable} >/dev/null 2>&1; echo \"starts without OPENSSL_armcap: exit-code $?\"; "
            f"echo {shlex.quote('probes run with ' + armcap_description)}; "
            f"{armcap + ' ' if armcap else ''}{executable} {args}"
        )
        # Each runtime container is new. Its unique root and HOME therefore
        # cannot inherit a previous candidate's files or SSH configuration.
        runtime_root = f"/tmp/{run_dir.name}"
        runtime_home = f"{runtime_root}/home"
        setup = (
            f"mkdir {shlex.quote(runtime_root)} && mkdir {shlex.quote(runtime_home)} && "
            f"touch {shlex.quote(runtime_home + '/.spike-home')}"
        )
        command = [
            "-v", f"{target_dir}:/work/target:ro",
            "-e", f"HOME={runtime_home}",
            "-w", "/work",
            runtime,
            "sh", "-c",
            setup + "; if [ $? -ne 0 ]; then exit 3; fi; echo 'needs:'; ldd " + executable + " | grep -v 'linux-vdso\\|ld-linux' | sed 's/^/  /'; " + script,
        ]
        result = docker_run(command, "runtime", check=False)
        results.append(CandidateResult(name, result.returncode, result.stdout, result.stderr))
        record_candidate_health(fixture, name, infrastructure_reasons)
    return results


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("command", choices=["local", "android", "linux", "repro"])
    parser.add_argument("target", nargs="?", choices=["host", "android", "linux"])
    args = parser.parse_args()
    results = []
    infrastructure_reasons = []
    owned_run_dir = None
    run_dir = None
    repro_code = 0
    https_enabled = ONLY is None or ONLY == "11"
    command_name = args.command + (f"-{args.target}" if args.command == "repro" and args.target else "")
    header = "| Candidate | Target | Stripped bytes | Size | SHA-256, first 16 of each build |\n|---|---|---|---|---|"
    REPRO_ROWS.clear()
    try:
        validate_environment()
        if args.command == "repro" and not args.target:
            raise InfrastructureError("repro needs a target: host, android or linux")
        owned_run_dir = create_run_dir()
        run_dir = owned_run_dir.path
        if args.command == "repro":
            repro_code = repro(args.target, run_dir)
        else:
            with Fixture(run_dir / "fixture") as fixture:
                https_enabled = bool(fixture.https_port)
                if args.command == "local":
                    local(fixture, run_dir, results, infrastructure_reasons)
                elif args.command == "android":
                    android(fixture, run_dir, results, infrastructure_reasons)
                else:
                    linux(fixture, run_dir, results, infrastructure_reasons)
    except InfrastructureError as error:
        infrastructure_reasons.append(str(error))
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        infrastructure_reasons.append(f"infrastructure operation failed: {error}")
    finally:
        if owned_run_dir is not None:
            try:
                owned_run_dir.cleanup()
            except InfrastructureError as error:
                infrastructure_reasons.append(str(error))
            except (OSError, ValueError) as error:
                infrastructure_reasons.append(f"could not clean owned run directory {run_dir}: {error}")

    if args.command == "repro":
        output = header + "\n"
        if REPRO_ROWS:
            output += "\n".join(REPRO_ROWS) + "\n"
        else:
            output += "### no reproducible-build candidate output; refusing to report success\n"
        results = [CandidateResult("", repro_code, output)]
        status, reasons = validate_repro(REPRO_ROWS, repro_code, infrastructure_reasons)
    else:
        status, reasons = validate_results(results, https_enabled, infrastructure_reasons)
    try:
        keep(result_name(command_name, status == 2), artifact_text(results, reasons))
    except InfrastructureError as error:
        status = 2
        reasons.append(str(error))
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        status = 2
        reasons.append(f"result persistence failed: {error}")
    for reason in reasons:
        print(f"### infrastructure failure: {reason}")
    report(results)
    return status


if __name__ == "__main__":
    try:
        sys.exit(main() or 0)
    except KeyboardInterrupt:
        sys.exit(130)
