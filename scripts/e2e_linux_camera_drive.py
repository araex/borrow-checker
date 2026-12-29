#!/usr/bin/env python3
"""Drive the BorrowChecker Linux fake-camera E2E through AT-SPI accessibility.

Usage:
  e2e_linux_camera_drive.py <config-path> <expected-url> <log-path> [--tree-out <path>]

Waits for the real app window to appear on the session accessibility bus,
presses the "Scan invite QR code" button on the backend-setup page, then
polls until the QR import completes:

  * the app-state config file exists, parses, and names the git backend with
    the expected remote URL (the invitation the fake camera displays), and
  * the app log (BORROWCHECKER_LOG_FILE) shows the backend opened.

The accessibility tree is dumped before the click and after the import (to
--tree-out) as evidence that the UI moved from backend-setup to the
post-import identity screen ("Who are you?" on the fresh imported dataset).
Scan/import failures surface early from the app log.

Exits 0 on success, 1 on failure or timeout. Requires python3 with
gobject-introspection and the Atspi typelib (at-spi2-core).
"""

import json
import sys
import time

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402

SCAN_BUTTON = "Scan invite QR code"
# After the import the app leaves backend-setup and lands on the identity
# onboarding screen (a fresh imported dataset has no members yet).
POST_IMPORT_TEXT = "Who are you?"
POLL_INTERVAL = 0.5
WAIT_WINDOW_S = 60.0
WAIT_IMPORT_S = 90.0


def fail(message):
    print(f"E2E-DRIVE FAIL: {message}", file=sys.stderr)
    sys.exit(1)


def walk(accessible, depth=0):
    """Yield (depth, role_name, name) for the accessible subtree.

    Every call is guarded: some accessible objects (notably application
    roots) refuse role/name queries, and a single failure must not prune
    the whole subtree.
    """
    try:
        role = Atspi.role_get_name(accessible.get_role())
    except Exception:
        role = "?"
    try:
        name = accessible.get_name() or ""
    except Exception:
        name = ""
    yield (depth, role, name)
    try:
        count = accessible.get_child_count()
    except Exception:
        count = 0
    for index in range(count):
        try:
            child = accessible.get_child_at_index(index)
        except Exception:
            continue
        if child is not None:
            yield from walk(child, depth + 1)


def find_button(desktop, label):
    """Return the accessible push button named `label`, or None."""
    for app_index in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(app_index)
        if app is None:
            continue
        stack = [app]
        while stack:
            node = stack.pop()
            try:
                if node.get_role() == Atspi.Role.PUSH_BUTTON and (node.get_name() or "") == label:
                    return node
                stack.extend(
                    node.get_child_at_index(i) for i in range(node.get_child_count())
                )
            except Exception:
                continue
    return None


def tree_has_text(desktop, text):
    for app_index in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(app_index)
        if app is None:
            continue
        for _depth, _role, name in walk(app):
            if text in name:
                return True
    return False


def press(accessible):
    action = accessible.get_action_iface()
    if action is None:
        fail(f"accessible {accessible.get_name()!r} has no action interface")
    names = []
    for index in range(action.get_n_actions()):
        try:
            names.append(action.get_name(index) or "")
        except Exception:
            names.append("")
    for wanted in ("click", "press", "do"):
        if wanted in names:
            action.do_action(names.index(wanted))
            return names
    if names:
        action.do_action(0)
        return names
    fail(f"accessible {accessible.get_name()!r} exposes no actions")


def dump_tree(desktop, handle, title):
    handle.write(f"== {title} ==\n")
    for app_index in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(app_index)
        if app is None:
            continue
        handle.write(f"-- application: {app.get_name()!r}\n")
        for depth, role, name in walk(app):
            if name:
                handle.write(f"{'  ' * depth}[{role}] {name}\n")
    handle.flush()


def log_contains(path, needles):
    try:
        with open(path, "r", errors="replace") as handle:
            text = handle.read()
    except FileNotFoundError:
        return None
    for needle in needles:
        if needle in text:
            return needle
    return None


def config_imported(path, expected_url):
    try:
        with open(path, "r") as handle:
            value = json.load(handle)
    except (FileNotFoundError, json.JSONDecodeError):
        return False
    if value.get("backend") != "git":
        return False
    backend_config = value.get("backend_config") or {}
    return backend_config.get("remote_url") == expected_url


def main():
    args = sys.argv[1:]
    tree_out = None
    if "--tree-out" in args:
        index = args.index("--tree-out")
        tree_out = args[index + 1]
        del args[index : index + 2]
    if len(args) != 3:
        fail("usage: e2e_linux_camera_drive.py <config-path> <expected-url> <log-path> [--tree-out <path>]")
    config_path, expected_url, log_path = args

    Atspi.init()
    desktop = Atspi.get_desktop(0)

    tree_handle = open(tree_out, "w") if tree_out else open("/dev/null", "w")

    # 1. Wait for the app window and the scan button on the setup page.
    deadline = time.time() + WAIT_WINDOW_S
    button = None
    while time.time() < deadline:
        button = find_button(desktop, SCAN_BUTTON)
        if button is not None:
            break
        early = log_contains(log_path, ["panicked", "failed to create the Slint window"])
        if early:
            fail(f"app log shows an early startup failure: {early!r}")
        time.sleep(POLL_INTERVAL)
    if button is None:
        dump_tree(desktop, tree_handle, "tree at scan-button timeout")
        fail(f"no {SCAN_BUTTON!r} button appeared within {WAIT_WINDOW_S}s")

    dump_tree(desktop, tree_handle, "backend-setup page before scan")
    print(f"E2E-DRIVE: found {SCAN_BUTTON!r} button, pressing it")

    # 2. Press the scan button; the app starts the camera session.
    action_names = press(button)
    print(f"E2E-DRIVE: pressed via action(s) {action_names}")

    # 3. Poll for the import to complete.
    deadline = time.time() + WAIT_IMPORT_S
    while time.time() < deadline:
        if config_imported(config_path, expected_url):
            break
        failure = log_contains(
            log_path,
            [
                "invitation scan failed",
                "invitation import decode failed",
                "failed to open backend",
                "backend open failed",
            ],
        )
        if failure:
            dump_tree(desktop, tree_handle, "tree at import failure")
            fail(f"app log shows an import failure: {failure!r}")
        time.sleep(POLL_INTERVAL)
    else:
        dump_tree(desktop, tree_handle, "tree at import timeout")
        fail(f"import did not complete within {WAIT_IMPORT_S}s")

    # Give the UI a moment to render the post-import screen.
    time.sleep(2.0)

    # 4. Verify the observable outcomes.
    if not config_imported(config_path, expected_url):
        fail("app-state config does not name the expected git backend URL")
    opened = log_contains(log_path, ["backend opened"])
    if not opened:
        fail("app log does not show 'backend opened'")
    if find_button(desktop, SCAN_BUTTON) is not None:
        fail("the setup page (scan button) is still visible after the import")
    if not tree_has_text(desktop, POST_IMPORT_TEXT):
        dump_tree(desktop, tree_handle, "tree after import (missing post-import text)")
        fail(f"post-import screen text {POST_IMPORT_TEXT!r} not found after the import")

    dump_tree(desktop, tree_handle, "post-import screen after import")
    print("E2E-DRIVE OK: QR scanned via the fake camera, backend imported, UI past backend-setup")
    sys.exit(0)


if __name__ == "__main__":
    main()
