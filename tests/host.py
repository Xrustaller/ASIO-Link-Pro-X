"""Load only our private release DLL. No registry access, audio or ASIO discovery."""

import ctypes as c
import os
import threading
import time
import uuid
from pathlib import Path

from asio_layout import Asio, Factory

Pointer, Int32, UInt32, Float64 = c.c_void_p, c.c_int32, c.c_uint32, c.c_double
# Preserve the original shorthand imports for external probe scripts.
P, I, U, D = Pointer, Int32, UInt32, Float64


def guid(guid_text):
    return (c.c_uint8 * 16).from_buffer_copy(uuid.UUID(guid_text).bytes_le)


driver_clsid = guid("67472d87-a356-4a76-9f4f-2397b0659d52")
factory_iid = guid("00000001-0000-0000-c000-000000000046")
unknown = guid("00000000-0000-0000-c000-000000000046")
dll = c.WinDLL(
    str(
        Path(os.environ.get("CARGO_TARGET_DIR", Path(__file__).resolve().parents[1] / "target"))
        / "release/asio_link_driver.dll"
    )
)
dll.DllGetClassObject.argtypes = [Pointer, Pointer, Pointer]


def method(obj, index, *params, ret=Int32):
    table = c.cast(obj, c.POINTER(c.POINTER(Pointer)))[0]
    invoke = c.WINFUNCTYPE(ret, Pointer, *params)(table[index])
    return lambda *args: invoke(obj, *args)


assert dll.DllCanUnloadNow() == 0
factory = Pointer()
assert dll.DllGetClassObject(unknown, factory_iid, c.byref(factory)) < 0
assert dll.DllGetClassObject(driver_clsid, factory_iid, c.byref(factory)) == 0
assert dll.DllCanUnloadNow() == 1
device = Pointer()
assert (
    method(factory, Factory.CREATE_INSTANCE, Pointer, Pointer, Pointer)(
        None, driver_clsid, c.byref(device)
    )
    == 0
)
assert method(factory, Asio.RELEASE)() == 0


def call(index, *params, ret=Int32):
    return method(device, index, *params, ret=ret)


queried_interface = Pointer()
assert (
    call(Asio.QUERY_INTERFACE, Pointer, Pointer)(unknown, c.byref(queried_interface)) == 0
    and queried_interface.value == device.value
)
assert call(Asio.ADD_REF)() == 3 and call(Asio.RELEASE)() == 2 and call(Asio.RELEASE)() == 1
assert call(Asio.START)() == Asio.INVALID_MODE
message = c.create_string_buffer(124)
call(Asio.GET_ERROR_MESSAGE, Pointer, ret=None)(message)
assert message.value == b"No buffers created"
call(Asio.GET_ERROR_MESSAGE, Pointer, ret=None)(message)
assert message.value == b""
assert call(Asio.INIT, Pointer)(None) == 1
call(Asio.GET_DRIVER_NAME, Pointer, ret=None)(message)
assert message.value == b"ASIO Link Null Driver" and call(Asio.GET_DRIVER_VERSION)() == 2
inputs, outputs = Int32(1), Int32(1)
assert call(Asio.GET_CHANNELS, Pointer, Pointer)(c.byref(inputs), c.byref(outputs)) == 0 and (
    inputs.value,
    outputs.value,
) == (0, 0)
assert call(Asio.CAN_SAMPLE_RATE, Float64)(12345) == Asio.NO_CLOCK
rate = Float64()
assert call(Asio.GET_SAMPLE_RATE, Pointer)(c.byref(rate)) == 0 and rate.value == 44100
assert call(Asio.SET_SAMPLE_RATE, Float64)(48000) == 0
# ASIO reports minimum, maximum, preferred size and granularity (frames).
sizes = [Int32() for _ in range(4)]
assert call(Asio.GET_BUFFER_SIZE, Pointer, Pointer, Pointer, Pointer)(*map(c.byref, sizes)) == 0
assert [x.value for x in sizes] == [48, 960, 480, 8]
count = Int32(1)
assert call(Asio.GET_CLOCK_SOURCES, Pointer, Pointer)(message, c.byref(count)) == 0 and message.raw[
    16:
].startswith(b"ASIOLink Clock\0")
assert (
    call(Asio.SET_CLOCK_SOURCE, Int32)(1) == Asio.INVALID_PARAMETER
    and call(Asio.SET_CLOCK_SOURCE, Int32)(0) == 0
)
assert (
    call(Asio.GET_CHANNEL_INFO, Pointer)(message) == 0
    and call(Asio.CONTROL_PANEL)() == 0
    and call(Asio.FUTURE, Int32, Pointer)(0, None) == Asio.INVALID_PARAMETER
    and call(Asio.OUTPUT_READY)() == 0
)
done = threading.Event()
events = []


@c.WINFUNCTYPE(Pointer, Pointer, Int32, Int32)
def callback(time_info, half, direct):
    sample, clock = (UInt32 * 2)(), (UInt32 * 2)()
    result = call(Asio.GET_SAMPLE_POSITION, Pointer, Pointer)(sample, clock)
    # ASIOSamples and ASIOTimeStamp are stored as high word followed by low.
    events.append(
        (result, time_info, half, direct, sample[0], sample[1], clock[0] << 32 | clock[1])
    )
    if len(events) >= 4:
        done.set()


callbacks = (Pointer * 4)(None, None, None, c.cast(callback, Pointer))
# Recreate buffers three times to catch state leaking between start/stop cycles.
for _ in range(3):
    done.clear()
    events.clear()
    create = call(Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)
    assert create(None, 0, 480, callbacks) == 0
    assert create(None, 0, 480, callbacks) == Asio.INVALID_MODE
    assert call(Asio.GET_LATENCIES, Pointer, Pointer)(c.byref(inputs), c.byref(outputs)) == 0 and (
        inputs.value,
        outputs.value,
    ) == (480, 480)
    assert call(Asio.START)() == 0 and call(Asio.START)() == 0
    assert done.wait(3)
    assert call(Asio.STOP)() == 0
    callback_count = len(events)
    time.sleep(0.025)
    assert len(events) == callback_count
    for index, event in enumerate(events):
        assert event[:6] == (0, None, index % 2, 1, 0, index * 480), event
    assert call(Asio.DISPOSE_BUFFERS)() == 0
assert call(Asio.RELEASE)() == 0 and dll.DllCanUnloadNow() == 0
print("PASS: 24 slots, 3 timer cycles, callback positions, unload")
