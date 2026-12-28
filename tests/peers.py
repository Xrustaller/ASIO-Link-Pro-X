"""Run clients in independent Python processes. Never touch a physical device."""

import ctypes as c
import os
import struct
import subprocess
import sys
from pathlib import Path

from asio_layout import Asio, Oas

Pointer, Int32, UInt32, Float64 = c.c_void_p, c.c_int32, c.c_uint32, c.c_double
SamplePointer = c.POINTER(Float64)
Render = c.WINFUNCTYPE(
    None, Pointer, c.c_uint64, Int32, Int32, c.c_uint64, SamplePointer, SamplePointer, c.c_size_t
)


def client():
    dll = c.WinDLL(
        str(
            Path(os.environ.get("CARGO_TARGET_DIR", Path(__file__).resolve().parents[1] / "target"))
            / "release/asio_link_driver.dll"
        )
    )
    connect = dll.AsioLinkOpenPeer
    connect.argtypes = [Pointer, UInt32, UInt32, Float64, Pointer, c.c_size_t, c.POINTER(Pointer)]
    step = dll.AsioLinkProcessPeer
    step.argtypes = [Pointer, Render, Pointer]
    close = dll.AsioLinkClosePeer
    close.argtypes = [Pointer]
    key = bytes.fromhex(sys.argv[1])
    role = sys.argv[2]
    profile = bytearray([255]) * Oas.PROFILE_BYTES
    for i in range(Oas.GROUPS):
        struct.pack_into(
            "<4I", profile, i * Oas.RECORD_BYTES, Oas.MAGIC, Oas.RECORD_BYTES, i + 1, 256
        )
    # Physical channel 2 via group 1 uses the cell gain without master gain.
    struct.pack_into("<i", profile, 12, 0)
    struct.pack_into("<i", profile, Oas.cell(1, 0, 1, 3), 128 if role == "half" else 256)
    if role == "wdm":
        for bank, column in [(0, 2), (1, 0)]:
            struct.pack_into("<i", profile, Oas.cell(3, bank, 31, column), 64)
        struct.pack_into("<i", profile, Oas.cell(2, 0, 31, 2), 256)
    if role == "half":
        return asio_client(dll, key, bytes(profile))
    peer = Pointer()
    for rate in [44100, 48000]:
        result_code = connect(key, 32, 4, rate, bytes(profile), len(profile), c.byref(peer))
        assert result_code == (Asio.INVALID_PARAMETER if rate == 44100 else 0), result_code
    other = Pointer()
    assert (
        connect(key, 32, 4, 48000, bytes(profile), len(profile), c.byref(other))
        == Asio.INVALID_MODE
        and not other
    )
    assert dll.DllCanUnloadNow() == 1
    seen = []

    @Render
    def render(user, sequence, half, direct, stamp, source, destination, sample_count):
        # Planar input has four frames per channel. Read channels four and three.
        seen.append((sequence, half, direct, sample_count, list(source[12:16]), list(source[8:12])))
        if role == "late":
            print("waiting", flush=True)
            sys.stdin.readline()
        for i in range(4):
            destination[i] = source[(8 if role == "wdm" else 12) + i]
        # Keep a quieter sample so clipping cannot hide a missing peer.
        if role == "wdm":
            destination[1] = destination[0] * 0.25
        else:
            destination[2 + half] *= 0.25

    print("ready", flush=True)
    for i in range(1 if role == "late" else 2):
        for _ in range(10):
            result_code = step(peer, render, None)
            if result_code != 1:
                break
        assert result_code == 0, (result_code, role)
    if role != "late":
        scale = 0.5 if role == "half" else 1.0
        assert seen == [
            (1, 0, 1, 128, [scale, 0, -scale, 0], [1.0, 0, 0, 0] if role == "wdm" else [0] * 4),
            (2, 1, 0, 128, [0, -scale, 0, scale], [1.0, 0, 0, 0] if role == "wdm" else [0] * 4),
        ], seen
    print("done", flush=True)
    if role == "full":
        assert step(peer, render, None) == Asio.INVALID_MODE
    assert close(peer) == 0 and dll.DllCanUnloadNow() == 0


def asio_client(dll, key, profile):
    import threading

    factory = dll.AsioLinkCreateMultiClient
    factory.argtypes = [Pointer, UInt32, UInt32, Float64, Pointer, c.c_size_t, c.POINTER(Pointer)]
    peer = Pointer()
    assert factory(key, 32, 4, 48000, profile, len(profile), c.byref(peer)) == 0
    table = c.cast(peer, c.POINTER(c.POINTER(Pointer)))[0]

    def method(method_index, *args):
        invoke = c.WINFUNCTYPE(Int32, Pointer, *args)(table[method_index])
        return lambda *values: invoke(peer, *values)

    class Buffer(c.Structure):
        _fields_ = [("direction", Int32), ("index", Int32), ("halves", Pointer * 2)]

    buffers = (Buffer * 2)(Buffer(1, 3), Buffer(0, 0))
    assert method(Asio.INIT, Pointer)(None) == 1
    # Reuse the two scratch integers for channels and latency before querying sizes.
    first_value, second_value, preferred, granularity = Int32(), Int32(), Int32(), Int32()
    assert (
        method(Asio.GET_CHANNELS, Pointer, Pointer)(c.byref(first_value), c.byref(second_value))
        == 0
        and first_value.value == second_value.value == 32
    )
    assert method(Asio.GET_LATENCIES, Pointer, Pointer)(
        c.byref(first_value), c.byref(second_value)
    ) == 0 and (first_value.value, second_value.value) == (23, 41)
    assert method(Asio.GET_BUFFER_SIZE, Pointer, Pointer, Pointer, Pointer)(
        *map(c.byref, [first_value, second_value, preferred, granularity])
    ) == 0 and [x.value for x in [first_value, second_value, preferred, granularity]] == [
        4,
        4,
        4,
        -1,
    ]
    assert (
        method(Asio.CAN_SAMPLE_RATE, Float64)(44100) == Asio.NO_CLOCK
        and method(Asio.SET_SAMPLE_RATE, Float64)(48000) == 0
    )
    info = (Int32 * 13)(3, 1)
    assert method(Asio.GET_CHANNEL_INFO, Pointer)(info) == 0 and info[4] == 20
    seen = []
    done = threading.Event()

    @c.WINFUNCTYPE(Pointer, Pointer, Int32, Int32)
    def switch(time, half, direct):
        source = (Float64 * 4).from_address(buffers[0].halves[half])
        destination = (Float64 * 4).from_address(buffers[1].halves[half])
        destination[:] = source[:]
        destination[2 + half] *= 0.25
        sample_position, timestamp = (UInt32 * 2)(), (UInt32 * 2)()
        result_code = method(Asio.GET_SAMPLE_POSITION, Pointer, Pointer)(sample_position, timestamp)
        seen.append(
            (
                half,
                direct,
                list(source),
                result_code,
                list(sample_position),
                list(timestamp),
                list((UInt32 * 10).from_address(time))[6:10],
            )
        )
        if len(seen) == 2:
            done.set()
        return time

    callbacks = (Pointer * 4)(None, None, None, c.cast(switch, Pointer))
    create = method(Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)
    assert create(buffers, 2, 8, callbacks) == Asio.INVALID_PARAMETER
    assert create(buffers, 2, 4, callbacks) == 0
    assert method(Asio.GET_CHANNEL_INFO, Pointer)(info) == 0 and info[2] == 1
    assert method(Asio.START)() == 0
    print("ready", flush=True)
    assert done.wait(timeout=5)
    assert seen[0][:5] == (0, 1, [0.5, 0, -0.5, 0], 0, [0, 0]), seen
    assert seen[1] == (1, 0, [0, -0.5, 0, 0.5], 0, [2, 4], [3, 456], [3, 456, 2, 4]), seen
    print("done", flush=True)
    assert method(Asio.STOP)() == 0 and method(Asio.DISPOSE_BUFFERS)() == 0
    assert method(Asio.GET_CHANNEL_INFO, Pointer)(info) == 0 and info[2] == 0
    assert method(Asio.RELEASE)() == 0 and dll.DllCanUnloadNow() == 0


def check(dll, obj, call, backend, outputs, wdm=False):
    add = dll.AsioLinkAddPeer
    add.argtypes = [Pointer, UInt32, Pointer]
    remove = dll.AsioLinkRemovePeer
    remove.argtypes = [Pointer, Pointer]
    workers = []
    try:
        for role in ["wdm"] if wdm else ["full", "half", "late"]:
            key = (c.c_ubyte * 16)()
            # Force an immediate timeout for the intentionally stalled peer.
            assert add(obj, 0 if role == "late" else 1000, key) == 0
            process = subprocess.Popen(
                [sys.executable, "-B", __file__, bytes(key).hex(), role],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                text=True,
                creationflags=subprocess.CREATE_NO_WINDOW,
            )
            workers.append((key, process, role))
            assert process.stdout.readline().strip() == "ready", role
        assert call(Asio.START)() == 0
        if wdm:
            assert list(outputs[0]) == [1.0, 0.0, 0.25, -0.25], list(outputs[0])
        else:
            assert list(outputs[0]) == [1.0, -0.25, -0.625, -0.25], list(outputs[0])
            assert list(outputs[1]) == [0.25, -1.0, 0.25, 0.625], list(outputs[1])
        for key, process, role in workers:
            if role == "late":
                assert process.stdout.readline().strip() == "waiting"
                process.stdin.write("resume\n")
                process.stdin.flush()
            assert process.stdout.readline().strip() == "done", role
            if role != "late":
                assert remove(obj, key) == 0
                assert remove(obj, key) == Asio.INVALID_PARAMETER
            assert process.wait(timeout=5) == 0
        if not wdm:
            backend[0](0, 1)
            assert list(outputs[0]) == [0.75, -0.25, -0.25, -0.25]
            assert remove(obj, workers[-1][0]) == 0
        assert call(Asio.STOP)() == 0
        print(
            "PASS: independent Rust DLL peers, "
            + (
                "shared WDM input and capture"
                if wdm
                else "two returns, both halves, late block discarded, disconnect"
            )
        )
    finally:
        for key, process, role in workers:
            if process.poll() is None:
                process.kill()
                process.wait()
            process.stdin.close()
            process.stdout.close()


if __name__ == "__main__":
    client()
