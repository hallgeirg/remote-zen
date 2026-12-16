#!/usr/bin/env python3
"""Exercise the packaged Linux UI with the loopback fixture in disposable Sway only."""
import contextlib
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import time


def sway(*args):
    return json.loads(subprocess.check_output(["swaymsg", "-r", *args], timeout=4))


def capture():
    ppm = subprocess.check_output(["grim", "-o", "HEADLESS-1", "-t", "ppm", "-"], timeout=4)
    header, w, h, maximum, data = ppm.split(None, 4)
    assert (header, w, h, maximum) == (b"P6", b"1100", b"760", b"255")
    assert len(data) == 1100 * 760 * 3
    # The fixture has a blue band every 128 remote pixels. Measure the on-screen
    # interval and locate the white pointer marker without a screenshot baseline.
    intervals = []
    for x in (160, 340, 700, 900):
        bands = []
        # A cropped band at the top has no visible leading edge.
        last = True
        for y in range(35, 745):
            i = (1100 * y + x) * 3
            blue = data[i:i+3] == bytes((20, 40, 80))
            if blue and not last:
                bands.append(y)
            last = blue
        intervals += [b - a for a, b in zip(bands, bands[1:]) if b - a > 120]
    first = data.find(b"\xff" * 24, 1100 * 45 * 3)
    marker = None
    if first != -1:
        y, x = divmod(first // 3, 1100)
        marker = x, y
    return (statistics.median(intervals) if intervals else 0, marker)


def check(label, predicate):
    deadline = time.monotonic() + 8
    while True:
        step, marker = capture()
        if predicate(step, marker):
            print(label, "PASS", "band spacing", step, "marker", marker, flush=True)
            return
        if time.monotonic() > deadline:
            raise AssertionError(f"{label} failed with spacing {step} and marker {marker}")


def near(point, x, y, tolerance=16):
    return point is not None and abs(point[0]-x) < tolerance and abs(point[1]-y) < tolerance


def exercise(seat):
    def send(command):
        seat.stdin.write(f"{command}\n".encode())
        seat.stdin.flush()
        if seat.stdout.readline() != b"ok\n":
            raise RuntimeError("Private seat command failed")

    def move(x, y):
        send(f"move {x} {y}")

    def click(x, y):
        move(x, y)
        capture()
        send("down")
        capture()
        send("up")
        capture()

    check("initial fit", lambda step, _: 133 <= step <= 138)
    move(550, 330)
    check("pointer at fit", lambda _, p: near(p, 550, 330))
    click(215, 13)  # +
    check("2x zoom", lambda step, p: 267 <= step <= 274 and near(p, 550, 266))
    move(420, 430)
    send("down")
    capture()
    move(441, 449)
    capture()
    move(500, 490)
    check("local pan without remote input", lambda step, p: step > 250 and near(p, 620, 317, 20))
    send("up")
    capture()
    click(134, 13)  # Done
    move(460, 240)
    check("remote pointer at 2x after pan", lambda step, p: step > 250 and near(p, 460, 240))
    click(290, 13)  # Fit
    check("back to fit", lambda step, _: 133 <= step <= 138)


@contextlib.contextmanager
def headless_seat(home):
    xml = os.environ["RZ_VIRTUAL_POINTER_XML"]
    source = Path(__file__).with_name("zoom-test-seat.c")
    for mode, filename in [("client-header", "virtual-pointer.h"), ("private-code", "virtual-pointer.c")]:
        subprocess.run(["wayland-scanner", mode, xml, home / filename], check=True)
    subprocess.run(["cc", "-I", home, source, home / "virtual-pointer.c", "-lwayland-client",
                    "-o", home / "test-seat"], check=True)
    # winit also needs keyboard focus to forward pointer events. Keep a
    # virtual keyboard present without typing anything into the test client.
    with subprocess.Popen([home / "test-seat"], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as seat, \
            subprocess.Popen(["wtype", "-s", "65000", ""]) as keyboard:
        try:
            assert seat.stdout.readline() == b"ready\n"
            deadline = time.monotonic() + 4
            while not any(s["name"] == "seat0" and s["capabilities"] & 3 == 3 for s in sway("-t", "get_seats")):
                if keyboard.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError("Missing virtual pointer or keyboard")
            yield seat
        finally:
            keyboard.terminate()
            seat.stdin.close()


def run_client(binary, port, seat, home):
    # In the disposable session only, verify that the release actually binds
    # the touchpad protocol before we test the click and drag fallback.
    with (home / "fixture-wayland.log").open("w+b") as trace:
        with subprocess.Popen([binary, "--connect", f"127.0.0.1:{port}"], stderr=trace,
                              env={**os.environ, "WAYLAND_DEBUG": "client"}) as client:
            try:
                exercise(seat)
            finally:
                client.terminate()
        trace.seek(0)
        if not any(b"get_pinch_gesture(" in line for line in trace):
            raise AssertionError("Packaged client did not bind Wayland pinch gestures")
        print("Wayland touchpad protocol bound PASS")


def main():
    home = Path.home()
    runtime = home / "run"
    if not (os.environ.get("WLR_BACKENDS") == "headless" and Path(os.environ["XDG_RUNTIME_DIR"]) == runtime
            and Path(os.environ["SWAYSOCK"]).parent == runtime and home.name.startswith("gui.")):
        raise SystemExit("Requires a disposable private compositor")
    assert [o["name"] for o in sway("-t", "get_outputs")] == ["HEADLESS-1"]
    package = Path(sys.argv[1])
    with headless_seat(home) as seat, subprocess.Popen([package / "libexec/remote-zen-test-screen", "90"],
                          stdout=subprocess.PIPE, text=True) as server:
        try:
            label, port = server.stdout.readline().split()
            assert label == "PORT" and 0 < int(port) <= 65535
            run_client(package / "bin/remote-zen", port, seat, home)
        finally:
            server.terminate()


if __name__ == "__main__":
    main()
