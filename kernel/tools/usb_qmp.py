#!/usr/bin/env python3
"""Host QMP driver for QEMU USB HID and hotplug kernel tests.

Watches the QEMU serial log file for readiness markers printed by `ktest` and
sends real QMP `input-send-event` and `device_del` commands to `qemu-xhci`.
"""

import json
import socket
import sys
import time


class Qmp:
    def __init__(self, path: str, deadline: float):
        while True:
            try:
                self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                self.sock.settimeout(5.0)
                self.sock.connect(path)
                break
            except OSError:
                if time.monotonic() >= deadline:
                    raise
                time.sleep(0.05)
        self.buf = b""
        self._recv()  # greeting
        self.cmd("qmp_capabilities")

    def _recv(self) -> dict:
        while b"\n" not in self.buf:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise EOFError("QMP closed")
            self.buf += chunk
        line, self.buf = self.buf.split(b"\n", 1)
        return json.loads(line.decode("utf-8"))

    def cmd(self, execute: str, arguments: dict | None = None) -> dict:
        msg: dict = {"execute": execute}
        if arguments is not None:
            msg["arguments"] = arguments
        self.sock.sendall((json.dumps(msg) + "\n").encode("utf-8"))
        while True:
            reply = self._recv()
            if "return" in reply or "error" in reply:
                return reply

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass


def wait_marker(log_path: str, marker: str, deadline: float) -> bool:
    while time.monotonic() < deadline:
        try:
            with open(log_path, "rb") as f:
                data = f.read()
            if marker.encode("ascii") in data:
                return True
            if b"the first program has ended" in data or b"kernel panic" in data:
                return False
        except FileNotFoundError:
            pass
        time.sleep(0.05)
    return False


def main() -> int:
    if len(sys.argv) != 3:
        sys.stderr.write("usage: usb_qmp.py <qmp.sock> <serial.log>\n")
        return 2
    qmp_path, log_path = sys.argv[1], sys.argv[2]
    deadline = time.monotonic() + 90.0
    qmp = Qmp(qmp_path, deadline)
    try:
        if wait_marker(log_path, "usb-hid: ready", deadline):
            time.sleep(0.15)
            # Keyboard events on usb-kbd.
            for qcode in ("a", "ret"):
                qmp.cmd(
                    "input-send-event",
                    {
                        "events": [
                            {
                                "type": "key",
                                "data": {
                                    "down": True,
                                    "key": {"type": "qcode", "data": qcode},
                                },
                            }
                        ]
                    },
                )
                time.sleep(0.05)
                qmp.cmd(
                    "input-send-event",
                    {
                        "events": [
                            {
                                "type": "key",
                                "data": {
                                    "down": False,
                                    "key": {"type": "qcode", "data": qcode},
                                },
                            }
                        ]
                    },
                )
                time.sleep(0.05)

            # Absolute pointer and button events on usb-tablet.
            qmp.cmd(
                "input-send-event",
                {
                    "events": [
                        {"type": "abs", "data": {"axis": "x", "value": 16384}},
                        {"type": "abs", "data": {"axis": "y", "value": 8192}},
                        {"type": "btn", "data": {"down": True, "button": "left"}},
                    ]
                },
            )
            time.sleep(0.05)
            qmp.cmd(
                "input-send-event",
                {
                    "events": [
                        {"type": "abs", "data": {"axis": "x", "value": 20000}},
                        {"type": "abs", "data": {"axis": "y", "value": 12000}},
                        {"type": "btn", "data": {"down": False, "button": "left"}},
                    ]
                },
            )

        if wait_marker(log_path, "usb-hotplug: ready", deadline):
            time.sleep(0.1)
            qmp.cmd("device_del", {"id": "usbstick"})
    except (OSError, EOFError):
        pass
    finally:
        qmp.close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
