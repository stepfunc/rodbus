#!/usr/bin/env python3
# Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
# No use to design, develop, specify, test, validate, or improve Other Implementations,
# subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
# Text and data mining rights, including for AI training, are reserved under
# Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

"""Run the checklist of the Conformance Test Specification for Modbus TCP, version 3.0, on rodbus.

usage: conformance/run.py <conformance-server binary> <results directory>

It needs a tcpdump that may capture packets: run it as root, or give tcpdump the capability cap_net_raw.
The results directory, which must not exist, gets:

- results.txt: each case, with the request sent, the response expected and the one received
- capture.pcap: the packets of the whole run
- server.log: the server's log

It fails unless every case passes and the capture holds exactly the requests and responses in
results.txt.

The requests and the expected responses are built here from the Modbus specifications, without any
code of rodbus.
"""

import datetime
import pathlib
import signal
import socket
import struct
import subprocess
import sys
import time

HOST = "127.0.0.1"
# what conformance-server serves
UNIT, POINTS = 255, 3000
TIMEOUT = 5
# of the first request: the ones that follow use both bytes
FIRST_TRANSACTION = 0x12F0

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

The server under test, conformance/src/main.rs, serves unit 255 with 3000 coils, 3000 discrete inputs,
3000 holding registers and 3000 input registers, at addresses 0 to 2999, with functions 1 to 6, 15 and
16. It computes the values it returns from their address, and accepts writes without storing them:
- a coil is on if its address is a multiple of 3, and a discrete input if it's a multiple of 5;
- a holding register holds its address, and an input register 65535 minus its address.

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


def single_write_cases(function, *values):
    def request(address, value):
        return struct.pack(">BHH", function, address, value)

    # a write that succeeds is answered with the same bytes
    names = {"the first point": 0, "the last point": POINTS - 1, "a point between them": POINTS // 2}
    valid = [
        (function, name, request(address, value), request(address, value))
        for (name, address), value in zip(names.items(), values)
    ]
    past = request(POINTS, values[0])
    return [*valid, (function, "the address after the last point", past, exception(function, ILLEGAL_DATA_ADDRESS))]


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
    # as the server computes them
    def coil(address):
        return address % 3 == 0

    def discrete_input(address):
        return address % 5 == 0

    def holding_register(address):
        return address

    def input_register(address):
        return 0xFFFF - address

    return [
        *read_cases(1, 2000, bits, coil),
        *read_cases(2, 2000, bits, discrete_input),
        *read_cases(3, 125, registers, holding_register),
        *read_cases(4, 125, registers, input_register),
        *single_write_cases(5, 0xFF00, 0x0000, 0xFF00),
        (5, "a value that is neither on nor off", bytes.fromhex("05 0000 1234"), exception(5, ILLEGAL_DATA_VALUE)),
        *single_write_cases(6, 0x1234, 0xFFFF, 0x0000),
        *multiple_write_cases(15, 1968, bits, coil),
        *multiple_write_cases(16, 123, registers, holding_register),
        *unsupported_cases(),
    ]


def frame(transaction, pdu):
    return struct.pack(">HHHB", transaction, 0, len(pdu) + 1, UNIT) + pdu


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


def run_cases(port, out):
    """Run every case, on one connection until a case fails; return each case's frames and result"""
    exchanges = []
    connection = None
    for number, (function, name, request, response) in enumerate(cases(), start=1):
        transaction = FIRST_TRANSACTION + number - 1
        sent, expected = frame(transaction, request), frame(transaction, response)
        connection = connection or socket.create_connection((HOST, port), timeout=TIMEOUT)
        connection.sendall(sent)
        received = receive(connection)
        passed = received == expected
        exchanges.append((sent, received, passed))
        out.write(
            f"\n{'PASS' if passed else 'FAIL'} {number}: function {function}, {FUNCTIONS[function]}: {name}\n"
            f"  sent     {sent.hex(' ')}\n"
            f"  expected {expected.hex(' ')}\n"
            f"  received {received.hex(' ') or 'nothing'}\n"
        )
        if not passed:
            # the server may have closed it, or may still answer
            connection.close()
            connection = None
    return exchanges


def start_capture(port, path):
    """Start tcpdump, and wait until it captures"""
    command = ["tcpdump", "-i", "lo", "-Z", "root", "-U", "--immediate-mode", "-w", str(path), f"tcp port {port}"]
    capture = subprocess.Popen(command, stderr=subprocess.PIPE, text=True)
    for line in capture.stderr:
        if "listening on" in line:
            return capture
    sys.exit("tcpdump didn't start")


def captured_streams(port, pcap):
    """The bytes sent to the server at `port` and by it, in order, in a capture of loopback TCP over IPv4

    Loopback doesn't lose or reorder packets, so their payloads in order are the stream."""
    data = pcap.read_bytes()
    to_server, from_server = b"", b""
    position = 24
    while position < len(data):
        length = struct.unpack_from("=I", data, position + 8)[0]
        packet = data[position + 16 : position + 16 + length]
        position += 16 + length
        ip = packet[14:]
        ip = ip[: int.from_bytes(ip[2:4], "big")]
        tcp = ip[(ip[0] & 0x0F) * 4 :]
        payload = tcp[(tcp[12] >> 4) * 4 :]
        if int.from_bytes(tcp[2:4], "big") == port:
            to_server += payload
        else:
            from_server += payload
    return to_server, from_server


def start_server(path, log):
    """Start the server, and return it with the port it listens on, which it prints"""
    server = subprocess.Popen([path], stdout=subprocess.PIPE, stderr=log, text=True)
    port = server.stdout.readline()
    if not port:
        sys.exit("the server didn't start")
    return server, int(port)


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
        server, port = start_server(server_path, log)
        try:
            out.write(f"\nThe server listened on TCP port {port}. To read capture.pcap in Wireshark, choose\n")
            out.write("Analyze > Decode As, and decode that port as Modbus/TCP.\n")
            capture = start_capture(port, pcap)
            try:
                exchanges = run_cases(port, out)
                # let the last packets reach tcpdump
                time.sleep(1)
            finally:
                capture.send_signal(signal.SIGINT)
                capture_status = capture.wait()
        finally:
            server.terminate()
            server.wait()
        sent, received, passed = zip(*exchanges)
        complete = capture_status == 0 and captured_streams(port, pcap) == (b"".join(sent), b"".join(received))
        out.write(f"\n{sum(passed)} of {len(passed)} cases passed\n")
        holds = "holds exactly" if complete else "DOESN'T HOLD exactly"
        out.write(f"capture.pcap {holds} these requests and responses\n")

    print((results / "results.txt").read_text())
    if not (all(passed) and complete):
        sys.exit(1)


if __name__ == "__main__":
    main()
