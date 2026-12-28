"""Run an application and a synthetic IASIO device on opposite sides of the Rust DLL."""

import ctypes as c
import struct
from pathlib import Path

from asio_layout import Asio, Oas

from host import Float64, Int32, Pointer, UInt32, dll, method


class Buffer(c.Structure):
    _fields_ = [("input", Int32), ("index", Int32), ("halves", Pointer * 2)]


class Info(c.Structure):
    _fields_ = [
        ("index", Int32),
        ("input", Int32),
        ("active", Int32),
        ("group", Int32),
        ("kind", Int32),
        ("name", c.c_char * 32),
    ]


assert c.sizeof(Buffer) == 24 and c.sizeof(Info) == 52
vtable = (Pointer * 24)()
device = c.pointer(c.cast(vtable, Pointer))
# ctypes callbacks must outlive the native pointers stored in the mock vtable.
callback_refs = []


def slot(slot_index, *params, ret=Int32):
    def register(handler):
        callback = c.WINFUNCTYPE(ret, Pointer, *params)(handler)
        callback_refs.append(callback)
        vtable[slot_index] = c.cast(callback, Pointer)
        return callback

    return register


ref_count = 1
events = []


@slot(Asio.ADD_REF, ret=UInt32)
def add(this):
    global ref_count
    ref_count += 1
    return ref_count


@slot(Asio.RELEASE, ret=UInt32)
def release(this):
    global ref_count
    ref_count -= 1
    return ref_count


@slot(Asio.INIT, Pointer)
def init(this, window):
    events.append("init")
    return 1


@slot(Asio.GET_DRIVER_VERSION)
def version(this):
    return 1


@slot(Asio.GET_CHANNELS, c.POINTER(Int32), c.POINTER(Int32))
def channels(this, inputs, outputs):
    inputs[0], outputs[0] = 2, 1
    return 0


@slot(Asio.GET_LATENCIES, c.POINTER(Int32), c.POINTER(Int32))
def latency(this, inputs, outputs):
    inputs[0], outputs[0] = 23, 41
    return 0


@slot(Asio.GET_SAMPLE_RATE, c.POINTER(Float64))
def rate(this, hz):
    hz[0] = 48000
    return 0


# ASIO sample types: 16 is signed PCM16 little endian, 19 is float32 little endian.
output_kind = 19


@slot(Asio.GET_CHANNEL_INFO, c.POINTER(Info))
def info(this, channel_info_buffer):
    channel_info_buffer[0].kind = 16 if channel_info_buffer[0].input else output_kind
    channel_info_buffer[0].name = b"Synthetic"
    return 0


@slot(Asio.GET_SAMPLE_POSITION, c.POINTER(UInt32), c.POINTER(UInt32))
def position(this, sample_position, timestamp):
    sample_position[0], sample_position[1] = 0, 42
    timestamp[0], timestamp[1] = 0, 500000
    return 0


input_halves = [(c.c_int16 * 4)(32767, 0, -32767, 0), (c.c_int16 * 4)(0, -32767, 0, 32767)]
output_halves = [(c.c_float * 4)(9, 9, 9, 9) for _ in range(2)]
BufferSwitch = c.WINFUNCTYPE(None, Int32, Int32)
TimedSwitch = c.WINFUNCTYPE(Pointer, Pointer, Int32, Int32)
AsioMessage = c.WINFUNCTYPE(Int32, Int32, Int32, Pointer, c.POINTER(Float64))
RateChanged = c.WINFUNCTYPE(None, Float64)
notifications = []


@AsioMessage
def handle(selector, value, ptr, opt):
    notifications.append((selector, value))
    return 1 if selector == 7 else 0


@RateChanged
def on_rate(hz):
    notifications.append(hz)


backend = None
time_info = (UInt32 * 40)()
# ASIOTimeInfo starts after four reserved words in ASIOTime. Skip the
# 64-bit speed, then write system time and sample position as high/low pairs.
time_info[6:10] = [3, 456, 2, 4]
time_info[12] = 3  # kSystemTimeValid | kSamplePositionValid
time_ptr = c.addressof(time_info)
fail = False


@slot(Asio.CREATE_BUFFERS, c.POINTER(Buffer), Int32, Int32, c.POINTER(Pointer))
def create(this, descriptors, buffer_count, frames, callbacks_ptr):
    global backend
    events.append(
        [
            (descriptors[buffer_index].input, descriptors[buffer_index].index)
            for buffer_index in range(buffer_count)
        ]
    )
    if fail or frames != 4 or buffer_count != 2:
        return Asio.INVALID_MODE
    for buffer_index in range(buffer_count):
        for half in range(2):
            descriptors[buffer_index].halves[half] = c.addressof(
                (input_halves if descriptors[buffer_index].input else output_halves)[half]
            )
    notify = AsioMessage(callbacks_ptr[2])
    notifications.clear()
    result = notify(7, 0, None, None)
    RateChanged(callbacks_ptr[1])(48000)
    if result != 1 or notifications != [(7, 0), (8, 0), 48000.0]:
        return -999
    backend = (BufferSwitch(callbacks_ptr[0]), TimedSwitch(callbacks_ptr[3]))
    return 0


@slot(Asio.START)
def start(this):
    events.append("start")
    backend[0](0, 1)
    backend[1](time_ptr, 1, 0)
    return 0


@slot(Asio.STOP)
def stop(this):
    events.append("stop")
    return 0


@slot(Asio.DISPOSE_BUFFERS)
def dispose(this):
    global backend
    events.append("dispose")
    backend = None
    return 0


profile = bytearray([255]) * Oas.PROFILE_BYTES
for record_index in range(Oas.GROUPS):
    struct.pack_into(
        "<4I",
        profile,
        record_index * Oas.RECORD_BYTES,
        Oas.MAGIC,
        Oas.RECORD_BYTES,
        record_index + 1,
        256,
    )
# Physical input 2 -> virtual input 4, plus a direct send to physical output 1.
struct.pack_into("<i", profile, Oas.cell(1, 0, 1, 3), 256)
struct.pack_into("<i", profile, Oas.cell(1, 1, 1, 0), 128)
wrap = dll.AsioLinkCreateHosted
wrap.argtypes = [Pointer, Pointer, c.c_size_t, Int32, c.POINTER(Pointer)]
obj = Pointer()
assert (
    wrap(device, bytes(profile), len(profile) - 1, 32, c.byref(obj)) == Asio.INVALID_PARAMETER
    and not obj.value
)
create_session = dll.AsioLinkCreateSession
create_session.argtypes = [Pointer, c.c_size_t, Pointer, UInt32, Pointer, c.POINTER(Pointer)]
header = b"ALPX64\x01\0aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee" + struct.pack("<I", 32)
session = header + profile
for bad in (session[:-1], header + bytes(len(profile)), header[:44] + bytes(4) + profile):
    assert (
        create_session(bad, len(bad), device, 0, None, c.byref(obj)) < 0
        and not obj.value
        and ref_count == 1
    )
assert create_session(session, len(session), device, 0, None, c.byref(obj)) == 0
assert ref_count == 2 and dll.DllCanUnloadNow() == 1


def call(method_index, *params):
    return method(obj, method_index, *params)


assert call(Asio.INIT, Pointer)(None) == 1 and call(Asio.GET_DRIVER_VERSION)() == 2
inputs, outputs = Int32(), Int32()
assert (
    call(Asio.GET_CHANNELS, Pointer, Pointer)(c.byref(inputs), c.byref(outputs)) == 0
    and inputs.value == outputs.value == 32
)
for channel, direction, kind, name in [
    (3, 1, 16, b"LinkIn4"),
    (1, 1, 16, b"Synthetic"),
    (4, 0, 19, b"LinkOut5"),
]:
    description = Info(channel, direction)
    assert call(Asio.GET_CHANNEL_INFO, Pointer)(c.byref(description)) == 0 and (
        description.kind,
        description.name,
    ) == (kind, name)
buffers = (Buffer * 3)(Buffer(1, 3), Buffer(0, 0), Buffer(1, 1))
import threading

update = dll.AsioLinkUpdateProfile
update.argtypes = [Pointer, Pointer, c.c_size_t]


def apply_profile(data):
    return update(obj, bytes(data), len(data))


busy_results = []
probe = None
seen = []


def process(time_info_ptr, index, direct):
    if probe is not None:
        worker = threading.Thread(target=lambda: busy_results.append(apply_profile(probe)))
        worker.start()
        worker.join(timeout=2)
        busy_results.append(worker.is_alive())
    sample = (UInt32 * 2)()
    clock = (UInt32 * 2)()
    result_code = call(Asio.GET_SAMPLE_POSITION, Pointer, Pointer)(sample, clock)
    source = (c.c_int16 * 4).from_address(buffers[0].halves[index])
    kind = c.c_float if output_kind == 19 else c.c_int16
    target = (kind * 4).from_address(buffers[1].halves[index])
    seen.append((time_info_ptr, index, direct, result_code, sample[1], list(source)))
    target[:] = [0.25, -0.25, 0.25, -0.25] if output_kind == 19 else [8192, -8192, 8192, -8192]


@BufferSwitch
def basic(index, direct):
    process(0, index, direct)


@TimedSwitch
def extended(time_info_ptr, index, direct):
    process(time_info_ptr, index, direct)
    return time_info_ptr


callbacks = (Pointer * 4)(
    c.cast(basic, Pointer),
    c.cast(on_rate, Pointer),
    c.cast(handle, Pointer),
    c.cast(extended, Pointer),
)
make = call(Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)
fail = True
assert make(buffers, 3, 4, callbacks) == Asio.INVALID_MODE and ref_count == 2
assert not any(buffer.halves[0] for buffer in buffers)
fail = False
for _ in range(2):
    seen.clear()
    assert make(buffers, 3, 4, callbacks) == 0
    assert events[-1] == [(0, 0), (1, 1)] and ref_count == 3
    assert make(buffers, 3, 4, callbacks) == Asio.INVALID_MODE
    assert call(Asio.START)() == 0
    assert seen == [
        (0, 0, 1, 0, 42, list(input_halves[0])),
        (time_ptr, 1, 0, 0, 42, list(input_halves[1])),
    ], seen
    assert list(output_halves[0]) == [0.75, -0.25, -0.25, -0.25], list(output_halves[0])
    assert list(output_halves[1]) == [0.25, -0.75, 0.25, 0.25], list(output_halves[1])
    changed = bytearray(profile)
    struct.pack_into("<i", changed, Oas.cell(1, 0, 1, 3), -1)
    struct.pack_into("<i", changed, Oas.cell(1, 1, 1, 0), 256)
    probe = changed
    backend[0](0, 1)
    probe = None
    assert busy_results == [Asio.INVALID_MODE, False], busy_results
    busy_results.clear()
    assert seen[-1][-1] == list(input_halves[0])
    assert apply_profile(changed) == 0
    assert apply_profile(bytes(len(profile))) == Asio.INVALID_PARAMETER
    backend[1](time_ptr, 1, 1)
    assert seen[-1][-1] == [0] * 4
    assert list(output_halves[1]) == [0.25, -1.0, 0.25, 0.75], list(output_halves[1])
    assert apply_profile(profile) == 0
    backend[0](0, 1)
    assert seen[-1][-1] == list(input_halves[0]) and list(output_halves[0]) == [
        0.75,
        -0.25,
        -0.25,
        -0.25,
    ]
    assert call(Asio.STOP)() == 0 and call(Asio.DISPOSE_BUFFERS)() == 0
    assert events[-3:] == ["start", "stop", "dispose"] and ref_count == 2
from peers import check as check_peers

assert make(buffers, 3, 4, callbacks) == 0
check_peers(dll, obj, call, backend, output_halves)
assert call(Asio.DISPOSE_BUFFERS)() == 0
assert call(Asio.RELEASE)() == 0 and ref_count == 1
assert dll.DllCanUnloadNow() == 0
print(
    "PASS: hosted DLL, sparse requests, virtual channels, double buffers, OAS, callback return mix, retry and release"
)

# Reuse the same mock driver and application with WDM active. No device I/O.
transfer = c.WINFUNCTYPE(Int32, Pointer, c.c_size_t)
transport = dll.AsioLinkCreateWithTransport
transport.argtypes = [Pointer, Pointer, c.c_size_t, Int32, UInt32, transfer, c.POINTER(Pointer)]
profile[16 : 16 + Oas.MATRIX_BYTES] = b"\xff" * Oas.MATRIX_BYTES
for record_index in range(5):
    profile[
        Oas.RECORD_BYTES * record_index + Oas.DELAYS : Oas.RECORD_BYTES * (record_index + 1)
    ] = bytes(128)


def route(group_id, bank, row, column, value=256):
    struct.pack_into("<i", profile, Oas.cell(group_id, bank, row, column), value)


packets = []
peer_capture = []
fault = None
# ASIOVADPRO requests reserve four bytes per sample even for PCM16.
# The transport returns a status block, not the full request length.
WDM_PAYLOAD = 0x54C
STATUS_BYTES = 0x3C4
WAVEFORMATEX_BYTES = 18
# The two format tables each have a corresponding per-device active flag.
FORMAT_AND_ACTIVE_OFFSETS = ((0x24C, 0x48C), (0x36C, 0x4CC))
STREAM_READY_OFFSET = 0x188


@transfer
def send(ptr, packet_bytes):
    if packet_bytes != WDM_PAYLOAD + 32 * 4 * 4:
        packets.append(("bad length", packet_bytes))
        return -1
    packet = (c.c_ubyte * packet_bytes).from_address(ptr)
    frames, size, _flags, _mode, direction, _stamp, hz = struct.unpack_from("<5IQI", packet)
    offset = struct.unpack_from("<i", packet, 32 + 4 * device_index)[0]
    start = WDM_PAYLOAD + device_index * channels_per_device * 4 * 4
    if direction == 2:
        packets.append(("read", offset, hz, frames, size))
        if fault == "missing":
            return -1
        if fault == "short":
            return 20
        struct.pack_into("<i", packet, STREAM_READY_OFFSET + 4 * device_index, 1)
        for format_offset, active_offset in FORMAT_AND_ACTIVE_OFFSETS:
            struct.pack_into("<i", packet, active_offset + device_index * 4, 1)
            struct.pack_into(
                "<HHIIHHH",
                packet,
                format_offset + WAVEFORMATEX_BYTES * device_index,
                1,
                channels_per_device,
                44100 if fault == "rate" else hz,
                hz * channels_per_device * 2,
                channels_per_device * 2,
                16,
                0,
            )
        if fault != "idle":
            struct.pack_into("<h", packet, start + 2, 32767)
    else:
        samples = [
            struct.unpack_from("<h", packet, start + frame_index * channels_per_device * 2)[0]
            for frame_index in range(4)
        ]
        peer_capture.append(struct.unpack_from("<h", packet, start + 2)[0])
        packets.append(("write", offset, samples))
    return STATUS_BYTES


for devices in (16, 4):
    channels_per_device = 32 // devices
    device_index = devices - 1
    # WDM last stereo/device channel -> host input 4, driver out 1, WDM capture.
    for group in (2, 3):
        base = (group - 1) * Oas.RECORD_BYTES
        profile[base + 16 : base + 16 + Oas.MATRIX_BYTES] = b"\xff" * Oas.MATRIX_BYTES
        struct.pack_into("<d", profile, base + Oas.DELAYS + 8 * device_index, 25.0)
    route(2, 0, device_index * channels_per_device + 1, 3)
    route(2, 1, device_index * channels_per_device + 1, 0, 128)
    route(3, 1, device_index * channels_per_device, 0)
    route(3, 0, device_index * channels_per_device, 3)
    assert transport(device, bytes(profile), len(profile), 32, devices, send, c.byref(obj)) == 0
    assert call(Asio.INIT, Pointer)(None) == 1
    assert call(Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(buffers, 3, 4, callbacks) == 0
    if devices == 16:
        check_peers(dll, obj, call, backend, output_halves, wdm=True)
        assert peer_capture == [16383, 16383], peer_capture
        peer_capture.clear()
    for fault in ("idle", None, "missing", "short", "rate", None):
        packets.clear()
        seen.clear()
        assert call(Asio.START)() == 0 and call(Asio.STOP)() == 0
        assert not any(peer_capture)
        first = 32767 if fault is None else 0
        assert [x[-1] for x in seen] == [[first, 0, 0, 0]] * 2, seen
        assert list(output_halves[0]) == [0.75 if fault is None else 0.25, -0.25, 0.25, -0.25]
        # 25 ms at 48 kHz is 1,200 frames. Read and write offsets have opposite signs.
        read_packet = ("read", -1200, 48000, 4, 512)
        if fault in ("missing", "short"):
            assert packets == [read_packet, read_packet], packets
        else:
            samples = (
                [32767 if fault is None else 8191, -8191, 8191, -8191]
                if fault != "rate"
                else [0] * 4
            )
            assert packets == [read_packet, ("write", 1200, samples)] * 2, packets
    assert call(Asio.START)() == 0
    old_buffers = [list(outputs.halves) for outputs in buffers]
    # Hardware wiring is downstream of both MIX taps. Explicit silence must
    # survive malformed updates and switching back to a legacy profile.
    hardware = bytearray(Oas.RECORD_BYTES)
    struct.pack_into("<4I", hardware, 0, Oas.MAGIC, Oas.RECORD_BYTES, 10, 256)
    hardware[16:0x8010] = b"\xff" * Oas.MATRIX_BYTES
    hardware[0x8010:0x8018] = b"ALPXOUT1"
    assert apply_profile(profile + hardware) == 0
    assert apply_profile(profile + hardware[:-1]) == Asio.INVALID_PARAMETER
    packets.clear()
    backend[0](0, 1)
    assert list(output_halves[0]) == [0] * 4 and packets == [read_packet, ("write", 1200, samples)]
    struct.pack_into("<i", hardware, 16 + 4 * 4096, 128)
    assert apply_profile(profile + hardware) == 0
    packets.clear()
    backend[0](1, 1)
    assert list(output_halves[1]) == [0.375, -0.125, 0.125, -0.125] and packets == [
        read_packet,
        ("write", 1200, samples),
    ]
    assert apply_profile(profile) == 0
    backend[0](0, 1)
    assert list(output_halves[0]) == [0.75, -0.25, 0.25, -0.25]
    # Delay-only updates must preserve live routes, both buffer halves and PCM.
    delays = bytearray(profile)
    # -2.5 ms and 7.25 ms at 48 kHz correspond to 120 and 348 frames.
    struct.pack_into("<d", delays, Oas.RECORD_BYTES + Oas.DELAYS + 8 * device_index, -2.5)
    struct.pack_into("<d", delays, 2 * Oas.RECORD_BYTES + Oas.DELAYS + 8 * device_index, 7.25)
    probe = delays
    backend[0](0, 1)
    probe = None
    assert busy_results == [Asio.INVALID_MODE, False], busy_results
    busy_results.clear()
    invalid = bytearray(delays)
    struct.pack_into(
        "<d", invalid, 2 * Oas.RECORD_BYTES + Oas.DELAYS + 8 * device_index, float("nan")
    )
    assert apply_profile(invalid) == Asio.INVALID_PARAMETER
    packets.clear()
    backend[0](0, 1)
    assert packets == [read_packet, ("write", 1200, samples)], packets
    assert apply_profile(delays) == 0
    assert apply_profile(invalid) == Asio.INVALID_PARAMETER
    for half in (1, 0):
        packets.clear()
        backend[0](half, 1)
        assert packets == [("read", 120, 48000, 4, 512), ("write", 348, samples)], packets
        assert seen[-1][-1] == [32767, 0, 0, 0] and list(output_halves[half]) == [
            0.75,
            -0.25,
            0.25,
            -0.25,
        ]
    assert apply_profile(profile) == 0
    changed = bytearray(profile)
    struct.pack_into("<i", changed, Oas.RECORD_BYTES + 12, 0)
    struct.pack_into("<i", changed, 2 * Oas.RECORD_BYTES + 12, 0)
    for group, delay in [(2, 10.0), (3, 5.0)]:
        struct.pack_into(
            "<d", changed, (group - 1) * Oas.RECORD_BYTES + Oas.DELAYS + 8 * device_index, delay
        )
    invalid = bytearray(changed)
    struct.pack_into(
        "<d", invalid, 2 * Oas.RECORD_BYTES + Oas.DELAYS + 8 * device_index, float("nan")
    )
    assert apply_profile(invalid) == Asio.INVALID_PARAMETER
    packets.clear()
    backend[0](0, 1)
    assert seen[-1][-1] == [32767, 0, 0, 0] and packets == [read_packet, ("write", 1200, samples)]
    assert apply_profile(changed) == 0
    for half in (1, 0):
        packets.clear()
        backend[0](half, 1)
        assert packets == [("read", -480, 48000, 4, 512), ("write", 240, [0] * 4)], packets
        assert seen[-1][-1] == [0] * 4 and list(output_halves[half]) == [0.25, -0.25, 0.25, -0.25]
    assert old_buffers == [list(outputs.halves) for outputs in buffers] and events[-1] == "start"
    assert call(Asio.STOP)() == 0 and call(Asio.DISPOSE_BUFFERS)() == 0
    assert call(Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(buffers, 3, 4, callbacks) == 0
    packets.clear()
    assert call(Asio.START)() == 0
    assert packets == [("read", -480, 48000, 4, 512), ("write", 240, [0] * 4)] * 2
    assert apply_profile(profile) == 0
    packets.clear()
    backend[0](0, 1)
    assert packets == [read_packet, ("write", 1200, samples)]
    assert call(Asio.STOP)() == 0
    assert call(Asio.DISPOSE_BUFFERS)() == 0 and call(Asio.RELEASE)() == 0 and ref_count == 1
assert dll.DllCanUnloadNow() == 0
# Sum microphone, Windows audio and DAW return at an integer hardware output.
output_kind = 16
float_out = output_halves
output_halves = [(c.c_int16 * 4)() for _ in range(2)]
route(1, 1, 1, 0)
assert transport(device, bytes(profile), len(profile), 32, devices, send, c.byref(obj)) == 0
assert (
    call(Asio.INIT, Pointer)(None) == 1
    and call(Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(buffers, 3, 4, callbacks) == 0
)
assert call(Asio.START)() == 0
assert list(output_halves[0]) == [32767, -8192, -24575, -8192], list(output_halves[0])
assert list(output_halves[1]) == [24575, -32767, 8192, 24575], list(output_halves[1])
assert (
    call(Asio.STOP)() == 0
    and call(Asio.DISPOSE_BUFFERS)() == 0
    and call(Asio.RELEASE)() == 0
    and ref_count == 1
)
output_halves = float_out
output_kind = 19
print("PASS: integer device overload with microphone, WDM and DAW")
print(
    "PASS: injected WDM 16x2 and 4x8, idle to impulse, matrix routing, clipping, timing offsets, failed/short transfers, recovery"
)

print("PASS: live ASIO/WDM profile replacement, busy, rollback, persistence and buffer identity")
# Optional read-only check for the user's 32-channel 16x2 unity-gain profiles.
# Time slots 0..31 identify ASIO inputs, 32..63 speakers, 64..95 DAW returns.
import sys


def verify_profile(path, edited=None):
    raw = Path(path).read_bytes()
    session_file = raw.startswith(b"ALPX64")
    data = raw[48:] if session_file else raw
    assert len(data) in (Oas.PROFILE_BYTES, Oas.PROFILE_BYTES + Oas.RECORD_BYTES)
    extended_outputs = len(data) > Oas.PROFILE_BYTES
    expected_host = [set() for _ in range(32)]
    expected_out = [{64 + index} for index in range(32)]
    expected_capture = [set() for _ in range(32)]
    expected_device = [set(), set()] if extended_outputs else expected_out[:2]
    links = []
    for base in range(0, len(data), Oas.RECORD_BYTES):
        magic, size, group_id, master = struct.unpack_from("<4I", data, base)
        assert magic == Oas.MAGIC and size == Oas.RECORD_BYTES and master == 256
        for index, (level,) in enumerate(
            struct.iter_unpack("<i", data[base + 16 : base + Oas.METADATA])
        ):
            if level < 0:
                continue
            bank, row, column = (
                index // Oas.BANK_CELLS,
                (index // Oas.CHANNELS) % Oas.CHANNELS,
                index % Oas.CHANNELS,
            )
            if group_id == 10 and (row >= 2 or column >= 32):
                continue
            assert row < 32 and column < 32 and level == 256 and group_id in (1, 2, 3, 10)
            links.append((group_id, bank, row, column))
            if group_id in (1, 2):
                assert group_id == 2 or row < 2
                (expected_host, expected_out)[bank][column].add((group_id - 1) * 32 + row)
    for group_id, bank, row, column in links:
        if group_id == 3:
            expected_capture[row].update((expected_host, expected_out)[bank][column])
        if group_id == 10:
            expected_device[row].update((expected_host, expected_out)[bank][column])
    frames = 256
    block = c.c_int16 * frames
    physical = [[block(), block()] for _ in range(4)]
    for index in range(2):
        for half in range(2):
            physical[index][half][index] = 32767

    @slot(Asio.GET_CHANNELS, c.POINTER(Int32), c.POINTER(Int32))
    def two(this, inputs, outputs):
        inputs[0], outputs[0] = 2, 2
        return 0

    @slot(Asio.GET_CHANNEL_INFO, c.POINTER(Info))
    def describe(this, channel_info_buffer):
        channel_info_buffer[0].kind = 16
        return 0

    @slot(Asio.CREATE_BUFFERS, c.POINTER(Buffer), Int32, Int32, c.POINTER(Pointer))
    def allocate(this, descriptors, buffer_count, frame_count, callbacks_ptr):
        global backend
        if buffer_count != 4 or frame_count != frames:
            return Asio.INVALID_MODE
        for index in range(buffer_count):
            lane = descriptors[index].index + (0 if descriptors[index].input else 2)
            for half in range(2):
                descriptors[index].halves[half] = c.addressof(physical[lane][half])
        backend = BufferSwitch(callbacks_ptr[0]), TimedSwitch(callbacks_ptr[3])
        return 0

    actual_capture = []

    def positions(samples):
        return {(index, x) for index, x in enumerate(samples) if x != 0}

    def pulses(times):
        return {(index, 32767) for index in times}

    @transfer
    def io(ptr, packet_bytes):
        if packet_bytes != WDM_PAYLOAD + 32 * frames * 4:
            return -1
        packet = (c.c_ubyte * packet_bytes).from_address(ptr)
        read = struct.unpack_from("<I", packet, 16)[0] == 2
        if read:
            for index in range(16):
                struct.pack_into("<i", packet, STREAM_READY_OFFSET + 4 * index, 1)
                for format_offset, active_offset in FORMAT_AND_ACTIVE_OFFSETS:
                    struct.pack_into("<i", packet, active_offset + 4 * index, 1)
                    struct.pack_into(
                        "<HHIIHHH",
                        packet,
                        format_offset + WAVEFORMATEX_BYTES * index,
                        1,
                        2,
                        48000,
                        192000,
                        4,
                        16,
                        0,
                    )
            # Two channels share a device block. Reserve 8 bytes per stereo frame,
            # then interleave the 16-bit samples at 4-byte spacing.
            for channel in range(32):
                offset = WDM_PAYLOAD + channel // 2 * frames * 8 + 2 * (channel % 2)
                struct.pack_into("<h", packet, offset + 4 * (32 + channel), 32767)
        else:
            actual_capture.append(
                [
                    positions(
                        (c.c_int16 * (frames * 2)).from_address(
                            ptr + WDM_PAYLOAD + channel // 2 * frames * 8
                        )[channel % 2 :: 2]
                    )
                    for channel in range(32)
                ]
            )
        return STATUS_BYTES

    descriptors = (Buffer * 64)(
        *[Buffer(direction, index) for direction in (1, 0) for index in range(32)]
    )
    host_blocks = []

    @BufferSwitch
    def render(half, direct):
        host_blocks.append(
            [positions(block.from_address(descriptors[index].halves[half])) for index in range(32)]
        )
        for index in range(32):
            block.from_address(descriptors[32 + index].halves[half])[64 + index] = 32767

    callbacks_ptr = (Pointer * 4)(c.cast(render, Pointer), None, None, None)
    if session_file:
        assert create_session(raw, len(raw), device, 16, io, c.byref(obj)) == 0
    else:
        assert transport(device, data, len(data), 32, 16, io, c.byref(obj)) == 0
    assert call(Asio.INIT, Pointer)(None) == 1
    assert (
        call(Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(
            descriptors, 64, frames, callbacks_ptr
        )
        == 0
    )
    assert call(Asio.START)() == 0
    assert len(host_blocks) == len(actual_capture) == 2

    def verify_block(block_index, half):
        for channel in range(32):
            assert host_blocks[block_index][channel] == pulses(expected_host[channel]), (
                "host",
                half,
                channel,
                host_blocks[block_index][channel],
                expected_host[channel],
            )
            assert actual_capture[block_index][channel] == pulses(expected_capture[channel]), (
                "capture",
                half,
                channel,
                actual_capture[block_index][channel],
                expected_capture[channel],
            )
        for channel in range(2):
            assert positions(physical[2 + channel][half]) == pulses(expected_device[channel]), (
                "output",
                half,
                channel,
            )

    for half in (0, 1):
        verify_block(half, half)
    muted = bytearray(data)
    for base in range(0, len(data), Oas.RECORD_BYTES):
        if struct.unpack_from("<I", data, base + 8)[0] in (1, 2, 3):
            struct.pack_into("<i", muted, base + 12, 0)
    if edited:
        from_panel = Path(edited).read_bytes()
        assert from_panel == muted
        muted = from_panel
    assert apply_profile(muted) == 0
    for half in (0, 1):
        backend[0](half, 1)
        assert not any(host_blocks[-1]) and not any(actual_capture[-1])
        for index in range(2):
            assert positions(physical[2 + index][half]) == pulses(
                time_info_ptr for time_info_ptr in expected_device[index] if time_info_ptr >= 64
            )
    assert apply_profile(data) == 0
    for half in (0, 1):
        backend[0](half, 1)
        verify_block(-1, half)
    assert (
        call(Asio.STOP)() == 0
        and call(Asio.DISPOSE_BUFFERS)() == 0
        and call(Asio.RELEASE)() == 0
        and ref_count == 1
    )
    print(
        "PASS:",
        Path(path).name,
        len(links),
        "routes, both halves, all 32 input and capture channels, 2 physical outputs, live mute and restore",
    )


if sys.argv[1:2] == ["--panel-update"]:
    verify_profile(sys.argv[2], sys.argv[3])
else:
    for filename in sys.argv[1:]:
        verify_profile(filename)
