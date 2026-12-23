#!/usr/bin/env python3
# Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
# No use to design, develop, specify, test, validate, or improve Other Implementations,
# subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
# Text and data mining rights, including for AI training, are reserved under
# Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

"""Run the checklist of the Conformance Test Specification for Modbus TCP, version 3.0, on rodbus.

usage: sudo conformance/run.py <conformance-server binary> <results directory>

It needs root to capture packets and to serve port 502, where Wireshark decodes Modbus by itself.
The results directory, which must not exist, gets:

- results.txt: each case, with the request sent, the response expected and the one received
- capture.pcap: the packets of the whole run
- server.log: the server's log

It fails unless every case passes and the capture holds every request and response in results.txt.

The requests and the expected responses are built here from the Modbus specifications, without any
code of rodbus.
"""

import datetime
import pathlib
import socket
import struct
import subprocess
import sys
import time

HOST, PORT = "127.0.0.1", 502
# what conformance-server serves
UNIT, POINTS = 255, 3000
TIMEOUT = 5

# what a write of multiple points has left for their values, of the 253 bytes a PDU can have
MAX_VALUE_BYTES = 247

ILLEGAL_FUNCTION, ILLEGAL_DATA_ADDRESS, ILLEGAL_DATA_VALUE = 1, 2, 3

FUNCTIONS = {
    1: "Read Coils",
    2: "Read Discrete Inputs",
    3: "Read Holding Registers",
    4: "Read Input Registers",
    5: "Write Single Coil",
    6: "Write Single Register",
    7: "Read Exception Status",
    8: "Diagnostics",
    11: "Get Comm Event Counter",
    12: "Get Comm Event Log",
    15: "Write Multiple Coils",
    16: "Write Multiple Registers",
    17: "Report Server ID",
    20: "Read File Record",
    21: "Write File Record",
    22: "Mask Write Register",
    23: "Read/Write Multiple Registers",
    24: "Read FIFO Queue",
    43: "Encapsulated Interface Transport",
}

HEADER = """\
rodbus: Modbus TCP conformance checklist

Step Function I/O ran these tests on its own library. They follow the checklist in the Conformance
Test Specification for Modbus TCP, version 3.0 (Modbus Organization, December 15, 2009). They are not
a certification by the Modbus Organization, and don't use its test tool.

The specification leaves some choices to the tester. These tests:
- expect exception 03 for a quantity, byte count or coil value that isn't allowed, and 02 for an
  address that doesn't exist, as the Modbus Application Protocol Specification V1.1b3 defines them;
- also check the values that are read, which the specification doesn't require;
- write 124 registers, one more than allowed, with the values of only 123. All 124 would make the
  request longer than the 253 bytes Modbus allows, and the server closes a connection that sends one;
- check that each public function the library doesn't support is refused with exception 01.
"""


def bits(values):
    """`values` eight to a byte, the first in the lowest bit"""
    data = bytearray((len(values) + 7) // 8)
    for i, value in enumerate(values):
        data[i // 8] |= value << (i % 8)
    return bytes(data)


def registers(values):
    return b"".join(struct.pack(">H", value) for value in values)


def exception(function, code):
    return bytes([function | 0x80, code])


def read_cases(function, limit, encode, value):
    """Reads of a type of point, whose value at an address is `value` of it"""

    def request(start, count):
        return struct.pack(">BHH", function, start, count)

    def valid(name, start, count):
        data = encode([value(address) for address in range(start, start + count)])
        return function, name, request(start, count), bytes([function, len(data)]) + data

    def refused(name, start, count, code):
        return function, name, request(start, count), exception(function, code)

    return [
        valid("the first point", 0, 1),
        valid("the last point", POINTS - 1, 1),
        valid(f"the most points, {limit}, from the first", 0, limit),
        valid(f"the most points, {limit}, up to the last", POINTS - limit, limit),
        refused("no points", 0, 0, ILLEGAL_DATA_VALUE),
        refused(f"too many points, {limit + 1}", 0, limit + 1, ILLEGAL_DATA_VALUE),
        refused("the address after the last point", POINTS, 1, ILLEGAL_DATA_ADDRESS),
        refused("the last point and the address after it", POINTS - 1, 2, ILLEGAL_DATA_ADDRESS),
        refused("past address 65535", 0xFFFF, 2, ILLEGAL_DATA_ADDRESS),
    ]


def single_write_cases(function, value):
    def request(address):
        return struct.pack(">BHH", function, address, value)

    # a write that succeeds is answered with the same bytes
    return [
        (function, "the first point", request(0), request(0)),
        (function, "the last point", request(POINTS - 1), request(POINTS - 1)),
        (function, "a point between them", request(POINTS // 2), request(POINTS // 2)),
        (function, "the address after the last point", request(POINTS), exception(function, ILLEGAL_DATA_ADDRESS)),
    ]


def multiple_write_cases(function, limit, encode, value):
    def request(start, count, data=None):
        data = encode([value(i) for i in range(count)]) if data is None else data
        return struct.pack(">BHHB", function, start, count, len(data)) + data

    def valid(name, start, count):
        return function, name, request(start, count), struct.pack(">BHH", function, start, count)

    def refused(name, code, *args):
        return function, name, request(*args), exception(function, code)

    # the values of one more point than allowed, unless they don't fit in the largest request
    too_many = encode([value(i) for i in range(limit + 1)])
    if len(too_many) > MAX_VALUE_BYTES:
        too_many = encode([value(i) for i in range(limit)])
    return [
        valid("the first point", 0, 1),
        valid("the last point", POINTS - 1, 1),
        valid(f"the most points, {limit}, from the first", 0, limit),
        valid(f"the most points, {limit}, up to the last", POINTS - limit, limit),
        refused("no points", ILLEGAL_DATA_VALUE, 0, 0),
        refused(f"too many points, {limit + 1}", ILLEGAL_DATA_VALUE, 0, limit + 1, too_many),
        refused("a byte count that doesn't fit the quantity", ILLEGAL_DATA_VALUE, 0, 1, bytes(3)),
        refused("the address after the last point", ILLEGAL_DATA_ADDRESS, POINTS, 1),
        refused("the last point and the address after it", ILLEGAL_DATA_ADDRESS, POINTS - 1, 2),
    ]


def unsupported_cases():
    """A well-formed request for each public function that rodbus doesn't support"""
    bodies = {
        7: "",
        8: "0000 1234",
        11: "",
        12: "",
        17: "",
        20: "07 06 0001 0000 0001",
        21: "09 06 0001 0000 0001 1234",
        22: "0000 FFFF 0000",
        23: "0000 0001 0000 0001 02 1234",
        24: "0000",
        43: "0E 01 00",
    }
    return [
        (function, "not supported", bytes([function]) + bytes.fromhex(body), exception(function, ILLEGAL_FUNCTION))
        for function, body in bodies.items()
    ]


def cases():
    def odd(address):
        return address % 2

    def same(address):
        return address

    return [
        *read_cases(1, 2000, bits, odd),
        *read_cases(2, 2000, bits, odd),
        *read_cases(3, 125, registers, same),
        *read_cases(4, 125, registers, same),
        *single_write_cases(5, 0xFF00),
        (5, "a value that is neither on nor off", bytes.fromhex("05 0000 1234"), exception(5, ILLEGAL_DATA_VALUE)),
        *single_write_cases(6, 0x1234),
        *multiple_write_cases(15, 1968, bits, odd),
        *multiple_write_cases(16, 123, registers, same),
        *unsupported_cases(),
    ]


def frame(transaction, pdu):
    return struct.pack(">HHHB", transaction, 0, len(pdu) + 1, UNIT) + pdu


def connect():
    """Connect to the server, which may still be starting"""
    deadline = time.monotonic() + TIMEOUT
    while True:
        try:
            return socket.create_connection((HOST, PORT), timeout=TIMEOUT)
        except ConnectionRefusedError:
            if time.monotonic() > deadline:
                raise
            time.sleep(0.05)


def receive(connection):
    """The next frame, or what arrived of it before the connection closed or timed out"""
    data = b""
    try:
        while len(data) < 6 or len(data) < 6 + int.from_bytes(data[4:6], "big"):
            part = connection.recv(4096)
            if not part:
                break
            data += part
    except OSError:
        pass
    return data


def run_cases(out):
    """Run every case, on one connection until a case fails; return the frames exchanged and the failures"""
    frames, failures = [], 0
    connection = connect()
    for number, (function, name, request, response) in enumerate(cases(), start=1):
        sent, expected = frame(number, request), frame(number, response)
        connection.sendall(sent)
        received = receive(connection)
        passed = received == expected
        if not passed:
            failures += 1
            # the server may have closed it, or may still answer
            connection.close()
            connection = connect()
        frames += [sent, received]
        out.write(
            f"\n{'PASS' if passed else 'FAIL'} {number}: function {function}, {FUNCTIONS[function]}: {name}\n"
            f"  sent     {sent.hex(' ')}\n"
            f"  expected {expected.hex(' ')}\n"
            f"  received {received.hex(' ') or 'nothing'}\n"
        )
    connection.close()
    return frames, failures


def start_capture(path):
    """Start tcpdump, and wait until it captures"""
    command = ["tcpdump", "-i", "lo", "-Z", "root", "-U", "--immediate-mode", "-w", str(path), f"tcp port {PORT}"]
    capture = subprocess.Popen(command, stderr=subprocess.PIPE, text=True)
    for line in capture.stderr:
        if "listening on" in line:
            return capture
    sys.exit("tcpdump didn't start")


def commit():
    def git(*args):
        root = pathlib.Path(__file__).parent
        return subprocess.run(["git", *args], cwd=root, check=True, capture_output=True, text=True).stdout.strip()

    modified = " with local changes" if git("status", "--porcelain", "--untracked-files=no") else ""
    return git("rev-parse", "HEAD") + modified


def main():
    if len(sys.argv) != 3:
        sys.exit("usage: run.py <conformance-server binary> <results directory>")
    server_path, results = sys.argv[1], pathlib.Path(sys.argv[2])
    results.mkdir(parents=True)
    pcap = results / "capture.pcap"

    with open(results / "results.txt", "w") as out, open(results / "server.log", "w") as log:
        out.write(f"{HEADER}\ncommit: {commit()}\n")
        out.write(f"started: {datetime.datetime.now(datetime.timezone.utc):%Y-%m-%d %H:%M:%S} UTC\n")
        capture = start_capture(pcap)
        server = subprocess.Popen([server_path, f"{HOST}:{PORT}"], stdout=log, stderr=log)
        try:
            frames, failures = run_cases(out)
        finally:
            server.terminate()
            server.wait()
            # let the last packets reach tcpdump, which writes them out when it's interrupted
            time.sleep(1)
            capture.send_signal(2)
            capture.wait()
        captured = pcap.read_bytes()
        missing = sum(sent_or_received not in captured for sent_or_received in frames)
        count = len(frames) // 2
        out.write(f"\n{count - failures} of {count} cases passed\n")
        out.write(f"{len(frames) - missing} of {len(frames)} requests and responses are in capture.pcap\n")

    print((results / "results.txt").read_text())
    if failures or missing:
        sys.exit(1)


if __name__ == "__main__":
    main()
