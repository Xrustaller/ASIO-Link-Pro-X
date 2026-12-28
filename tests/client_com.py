"""Private COM class factory, never register or load a physical driver."""

import ctypes as c
import os
import sys
import uuid
from pathlib import Path

from asio_layout import Asio, Control, Factory, WinMsg


def guid(text):
    return (c.c_uint8 * 16).from_buffer_copy(uuid.UUID(text).bytes_le)


Pointer = c.c_void_p
Int32 = c.c_int32


def call(obj, method_index, *args):
    vtable = c.cast(obj, c.POINTER(c.POINTER(Pointer)))[0]
    invoke = c.WINFUNCTYPE(Int32, Pointer, *args)(vtable[method_index])
    return lambda *values: invoke(obj, *values)


dll = c.WinDLL(
    str(
        Path(os.environ.get("CARGO_TARGET_DIR", Path(__file__).resolve().parents[1] / "target"))
        / "release/asio_link_driver.dll"
    )
)
driver_clsid = guid("7a8e54f6-fd54-4464-91e0-e84b6b5fb0ac")
factory_iid = guid("00000001-0000-0000-c000-000000000046")
factory = Pointer()
assert dll.DllGetClassObject(driver_clsid, factory_iid, c.byref(factory)) == 0
device = Pointer()
result_code = call(factory, Factory.CREATE_INSTANCE, Pointer, Pointer, Pointer)(
    None, driver_clsid, c.byref(device)
)
if sys.argv[1] in (
    "daw",
    "negotiate",
    "hardware",
    "idle",
    "switch",
    "resume",
    "first",
    "again",
    "late",
    "retry",
    "secondary",
    "secondary_gap",
    "secondary_busy",
):
    import time

    assert result_code == 0 and device
    # Let the parent publish or replace the invitation after the factory returns.
    marker = Path(sys.argv[2])

    def signal_ready():
        # Publish only after closing the handle. On Windows the host may
        # acknowledge immediately by deleting the marker.
        pending = marker.with_name(marker.name + ".pending")
        pending.touch(exist_ok=False)
        pending.rename(marker)

    signal_ready()
    if sys.argv[1] == "retry":
        # The saved device failed to open. init must not wait on the notice.
        ui = c.WinDLL("user32")
        ui.FindWindowW.restype = Pointer
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            notice = Pointer(ui.FindWindowW("#32770", "ASIO Link Pro X"))
            if notice and ui.GetDlgItem(notice, 100):
                assert call(device, Asio.INIT, Pointer)(None) == 0
                assert ui.PostMessageW(notice, WinMsg.CLOSE, 0, 0)
                break
            time.sleep(0.01)
        else:
            raise AssertionError("missing driver failure notice")
    until = time.monotonic() + 6
    while marker.exists() and time.monotonic() < until:
        time.sleep(0.005)
    assert not marker.exists()
    if sys.argv[1] in ("first", "again", "late", "retry"):
        import threading

        user32 = c.WinDLL("user32")
        user32.FindWindowW.restype = Pointer
        user32.FindWindowExW.restype = Pointer
        user32.GetDlgItem.restype = Pointer
        main = Pointer(user32.FindWindowW("AsioLinkProX-" + str(os.getpid()), None))
        assert main
        result = []

        def initialize():
            init = threading.Thread(
                target=lambda: result.append(call(device, Asio.INIT, Pointer)(None)), daemon=True
            )
            init.start()
            deadline = time.monotonic() + 6
            submitted = None
            while init.is_alive() and time.monotonic() < deadline:
                dialog = Pointer()
                while True:
                    dialog = Pointer(
                        user32.FindWindowExW(None, dialog, "#32770", "ASIO Link Pro X")
                    )
                    if not dialog:
                        break
                    if (
                        user32.IsWindowVisible(dialog)
                        and user32.GetDlgItem(dialog, Control.DRIVER)
                        and not user32.GetDlgItem(dialog, Control.STRICT_CLOCK)
                    ):
                        break
                if dialog:
                    assert sys.argv[1] not in ("again", "late"), "saved driver prompted again"
                    assert not user32.IsWindowEnabled(main)
                    if sys.argv[1] == "retry":
                        assert (
                            user32.SendDlgItemMessageW(
                                dialog, Control.DRIVER, WinMsg.COMBO_SELECTION, 0, 0
                            )
                            == 1
                        )
                        assert user32.IsWindowEnabled(Pointer(user32.GetDlgItem(dialog, 1)))
                    assert (
                        user32.SendDlgItemMessageW(
                            dialog, Control.DRIVER, WinMsg.COMBO_SELECT, 1, 0
                        )
                        == 1
                    )
                    user32.SendMessageW(
                        dialog, WinMsg.COMMAND, Control.DRIVER | WinMsg.SELECTION_CHANGED, 0
                    )
                    assert user32.IsWindowEnabled(Pointer(user32.GetDlgItem(dialog, 1)))
                    submitted = time.monotonic()
                    assert user32.PostMessageW(dialog, WinMsg.COMMAND, 1, 0)
                    break
                time.sleep(0.02)
            init.join(4)
            assert not init.is_alive()
            return submitted

        submitted = initialize()
        if sys.argv[1] == "first" and submitted is not None:
            # The probe rejects the first selection because its device vanished.
            elapsed = time.monotonic() - submitted
            assert result == [0] and elapsed < 1.5, ("stale selection", result, elapsed)
            result.clear()
            assert initialize() is not None
        assert result == [1], (sys.argv[1], result)
        rate = c.c_double()
        assert (
            call(device, Asio.GET_SAMPLE_RATE, Pointer)(c.byref(rate)) == 0 and rate.value == 48000
        )
        sizes = [Int32() for _ in range(4)]
        assert (
            call(device, Asio.GET_BUFFER_SIZE, Pointer, Pointer, Pointer, Pointer)(
                *[c.byref(x) for x in sizes]
            )
            == 0
            and sizes[2].value == 256
        )
        # Keep the DAW alive until the host finishes dispatching timer messages.
        signal_ready()
        deadline = time.monotonic() + 4
        while marker.exists() and time.monotonic() < deadline:
            time.sleep(0.005)
        assert not marker.exists()
        assert call(device, Asio.RELEASE)() == 0 and call(factory, Asio.RELEASE)() == 0
        sys.exit(0)
    if sys.argv[1] in ("secondary_gap", "secondary_busy"):
        assert call(device, Asio.INIT, Pointer)(None) == 0, "init accepted a retired secondary pipe"
        assert call(device, Asio.GET_SAMPLE_RATE, Pointer)(c.byref(c.c_double())) != 0
        assert (
            call(device, Asio.GET_CHANNELS, Pointer, Pointer)(c.byref(Int32()), c.byref(Int32()))
            != 0
        )
        signal_ready()
        until = time.monotonic() + 6
        while marker.exists() and time.monotonic() < until:
            time.sleep(0.005)
        assert not marker.exists()
    assert call(device, Asio.INIT, Pointer)(None) == 1

    class Buffer(c.Structure):
        _fields_ = [("input", Int32), ("index", Int32), ("halves", Pointer * 2)]

    # The test host feeds input 3 and checks the half-level return on output 8.
    lanes = (Buffer * 2)(Buffer(1, 2), Buffer(0, 7))
    received = []
    released_after_close = []

    @c.WINFUNCTYPE(None, Int32, Int32)
    def process(half, direct):
        source, destination = [c.c_double.from_address(lane.halves[half]) for lane in lanes]
        destination.value = source.value * 0.5
        received.append(source.value)
        if sys.argv[1] == "daw" and len(received) == 3:
            # The host deletes the marker after queuing a reset and closing the pipe.
            signal_ready()
            deadline = time.monotonic() + 4
            while marker.exists() and time.monotonic() < deadline:
                time.sleep(0.002)
            released_after_close.append(not marker.exists())

    messages = []
    updates = []
    rates = []
    sizes_seen = []

    @c.WINFUNCTYPE(None, c.c_double)
    def rate_changed(hz):
        rates.append(hz)

    @c.WINFUNCTYPE(Int32, Int32, Int32, Pointer, Pointer)
    def message(selector, value, ptr, opt):
        # kAsioLatenciesChanged requires a fresh latency query inside the callback.
        if selector == 6:
            input_latency, output_latency = Int32(), Int32()
            updates.append(
                (
                    call(device, Asio.GET_LATENCIES, Pointer, Pointer)(
                        c.byref(input_latency), c.byref(output_latency)
                    ),
                    input_latency.value,
                    output_latency.value,
                )
            )
        messages.append(selector)
        if sys.argv[1] == "switch" and len(messages) == 1:
            return 0
        # kAsioBufferSizeChange can be declined so the driver requests a full reset.
        if selector == 4:
            sizes_seen.append(value)
            return int(value == 512)  # Reject 128 to exercise the reset fallback.
        return 1

    callbacks = (Pointer * 4)(
        c.cast(process, Pointer), c.cast(rate_changed, Pointer), c.cast(message, Pointer), None
    )
    if sys.argv[1] in ("secondary", "secondary_gap", "secondary_busy"):
        sizes = [Int32() for _ in range(4)]
        rate = c.c_double()
        assert (
            call(device, Asio.GET_BUFFER_SIZE, Pointer, Pointer, Pointer, Pointer)(
                *[c.byref(x) for x in sizes]
            )
            == 0
        )
        assert call(device, Asio.GET_SAMPLE_RATE, Pointer)(c.byref(rate)) == 0
        actual = rate.value, sizes[2].value
        assert actual == (44100, 512), actual
        assert (
            call(device, Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(
                lanes, 2, 512, callbacks
            )
            == 0
        )
        assert call(device, Asio.START)() == 0
        until = time.monotonic() + 4
        while not received and time.monotonic() < until:
            time.sleep(0.002)
        assert call(device, Asio.STOP)() == 0 and call(device, Asio.DISPOSE_BUFFERS)() == 0
        assert received == [1.0] and not messages and not rates, (received, messages, rates)
        assert call(device, Asio.RELEASE)() == 0 and call(factory, Asio.RELEASE)() == 0
        sys.exit(0)
    if sys.argv[1] == "resume":
        user32 = c.WinDLL("user32")
        user32.FindWindowExW.restype = Pointer
        user32.GetLastActivePopup.restype = Pointer
        name = "AsioLinkProX-" + str(os.getpid())
        win = Pointer(user32.FindWindowExW(None, None, name, None))
        assert win
        for step in range(2):
            assert (
                call(device, Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(
                    lanes, 2, 256, callbacks
                )
                == 0
            )
            assert call(device, Asio.START)() == 0
            until = time.monotonic() + 4
            while len(received) <= step and time.monotonic() < until:
                time.sleep(0.005)
            assert received == [1.0] * (step + 1), received
            assert call(device, Asio.STOP)() == 0 and call(device, Asio.DISPOSE_BUFFERS)() == 0
            assert call(device, Asio.RELEASE)() == 0
            if step:
                break
            released = time.monotonic()
            while time.monotonic() - released < 6:
                popup = user32.GetLastActivePopup(win)
                if popup and popup != win.value and not user32.IsWindowEnabled(win):
                    break
                time.sleep(0.01)
            else:
                raise AssertionError("missing close confirmation")
            time.sleep(max(0, 3 - (time.monotonic() - released)))
            assert user32.PostMessageW(Pointer(popup), WinMsg.COMMAND, 2, 0)
            until = time.monotonic() + 2
            while not user32.IsWindowEnabled(win) and time.monotonic() < until:
                time.sleep(0.01)
            assert user32.IsWindowEnabled(win)
            device = Pointer()
            assert (
                call(factory, Factory.CREATE_INSTANCE, Pointer, Pointer, Pointer)(
                    None, driver_clsid, c.byref(device)
                )
                == 0
            )
            start = time.monotonic()
            assert call(device, Asio.INIT, Pointer)(None) == 1
            assert time.monotonic() - start < 2
            assert user32.FindWindowExW(None, None, name, None) == win.value
            assert not user32.FindWindowExW(None, win, name, None)
        assert call(factory, Asio.RELEASE)() == 0
        sys.exit(0)
    if sys.argv[1] in ("idle", "switch"):

        def wait_for(check):
            deadline = time.monotonic() + 8
            while not check() and time.monotonic() < deadline:
                time.sleep(0.002)
            assert check(), (messages, received)

    if sys.argv[1] == "idle":
        # The DAW keeps its COM object, but the card changes format after
        # disposeBuffers, when no callback thread can deliver reset notices.
        def next_stage():
            signal_ready()
            wait_for(lambda: not marker.exists())

        def check_retired():
            assert call(device, Asio.GET_SAMPLE_RATE, Pointer)(c.byref(rate)) != 0, (
                "retired sample rate still available"
            )
            assert (
                call(device, Asio.GET_BUFFER_SIZE, Pointer, Pointer, Pointer, Pointer)(
                    *[c.byref(x) for x in sizes]
                )
                != 0
            )
            assert (
                call(device, Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(
                    lanes, 2, 512, callbacks
                )
                != 0
            )

        for step, (hz, frames) in enumerate(
            [(48000, 256), (48000, 512), (44100, 512), (48000, 512)]
        ):
            if step == 2:
                next_stage()
                assert call(device, Asio.INIT, Pointer)(None) == 0
                assert call(device, Asio.GET_SAMPLE_RATE, Pointer)(c.byref(c.c_double())) != 0
            if step:
                next_stage()
                assert call(device, Asio.INIT, Pointer)(None) == 1
            sizes = [Int32() for _ in range(4)]
            rate = c.c_double()
            assert (
                call(device, Asio.GET_BUFFER_SIZE, Pointer, Pointer, Pointer, Pointer)(
                    *[c.byref(x) for x in sizes]
                )
                == 0
            )
            assert call(device, Asio.GET_SAMPLE_RATE, Pointer)(c.byref(rate)) == 0
            actual = rate.value, sizes[2].value
            assert actual == (hz, frames), (actual, (hz, frames))
            assert (
                call(device, Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(
                    lanes, 2, frames, callbacks
                )
                == 0
            )
            assert call(device, Asio.START)() == 0
            # Each negotiated format gets one impulse and one silent block.
            wait_for(lambda step=step: len(received) == 2 * step + 1)
            # A redundant init while running must not wait on the audio worker.
            assert call(device, Asio.INIT, Pointer)(None) == 1
            next_stage()
            wait_for(lambda step=step: len(received) == 2 * step + 2)
            assert call(device, Asio.STOP)() == 0
            if step == 3:
                next_stage()
            assert call(device, Asio.DISPOSE_BUFFERS)() == 0
            if step == 2:
                assert call(device, Asio.SET_SAMPLE_RATE, c.c_double)(48000) == Asio.INVALID_MODE
                check_retired()
            if step == 3:
                check_retired()
            assert received == [1.0, 0.0] * (step + 1), received
            assert not messages and not rates, (messages, rates)
        assert call(device, Asio.RELEASE)() == 0 and call(factory, Asio.RELEASE)() == 0
        sys.exit(0)
    if sys.argv[1] == "switch":
        sizes = [Int32() for _ in range(4)]
        hz = c.c_double()
        for step in range(3):
            if step == 2:
                # The replacement is still opening when disposeBuffers returns.
                assert call(device, Asio.GET_SAMPLE_RATE, Pointer)(c.byref(hz)) != 0
                assert (
                    call(device, Asio.GET_BUFFER_SIZE, Pointer, Pointer, Pointer, Pointer)(
                        *[c.byref(x) for x in sizes]
                    )
                    != 0
                )
                assert (
                    call(device, Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(
                        lanes, 2, 256, callbacks
                    )
                    != 0
                )
                wait_for(lambda: call(device, Asio.INIT, Pointer)(None) == 1)
            frames = 512 if step == 2 else 256
            assert (
                call(device, Asio.GET_BUFFER_SIZE, Pointer, Pointer, Pointer, Pointer)(
                    *[c.byref(x) for x in sizes]
                )
                == 0
            )
            assert sizes[2].value == frames, sizes[2].value
            assert call(device, Asio.GET_SAMPLE_RATE, Pointer)(c.byref(hz)) == 0 and hz.value == (
                44100 if step == 2 else 48000
            )
            assert (
                call(device, Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(
                    lanes, 2, frames, callbacks
                )
                == 0
            )
            assert call(device, Asio.START)() == 0
            wait_for(lambda step=step: len(messages) == step + 2)
            assert call(device, Asio.STOP)() == 0
            assert call(device, Asio.DISPOSE_BUFFERS)() == 0
        # Both requested hardware and fallback failed.
        assert call(device, Asio.INIT, Pointer)(None) == 0
        assert call(device, Asio.GET_SAMPLE_RATE, Pointer)(c.byref(hz)) != 0
        assert (
            call(device, Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(
                lanes, 2, 512, callbacks
            )
            != 0
        )
        assert messages == [3, 3, 3, 3], messages
        assert received == [1.0] * 3, received
        assert call(device, Asio.RELEASE)() == 0
        assert call(factory, Asio.RELEASE)() == 0
        sys.exit(0)
    if sys.argv[1] == "hardware":
        import faulthandler

        faulthandler.enable()
        # The card stops delivering callbacks before announcing its new format.
        # Keep the same COM object and rebuild the DAW's buffers on its owner thread.
        formats = [(48000, 256), (48000, 512), (44100, 512), (44100, 512), (48000, 128)]
        expected = [[4], [4, 3], [4, 3, 3], [4, 3, 3, 4, 3], [4, 3, 3, 4, 3]]
        for step, (hz, frames) in enumerate(formats):
            print("Hardware reset", step, hz, frames, messages, rates, flush=True)
            if step == 4:
                # A full COM reinitialization must see the replacement ticket too.
                assert call(device, Asio.RELEASE)() == 0
                device = Pointer()
                assert (
                    call(factory, Factory.CREATE_INSTANCE, Pointer, Pointer, Pointer)(
                        None, driver_clsid, c.byref(device)
                    )
                    == 0
                )
                assert call(device, Asio.INIT, Pointer)(None) == 1
            sizes = [Int32() for _ in range(4)]
            rate = c.c_double()
            assert (
                call(device, Asio.GET_BUFFER_SIZE, Pointer, Pointer, Pointer, Pointer)(
                    *[c.byref(x) for x in sizes]
                )
                == 0
            )
            assert sizes[2].value == frames, (sizes[2].value, frames)
            assert (
                call(device, Asio.GET_SAMPLE_RATE, Pointer)(c.byref(rate)) == 0 and rate.value == hz
            ), rate.value
            assert (
                call(device, Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(
                    lanes, 2, frames, callbacks
                )
                == 0
            )
            assert call(device, Asio.START)() == 0
            until = time.monotonic() + 4
            while (
                len(messages) < len(expected[step]) or len(received) <= step
            ) and time.monotonic() < until:
                time.sleep(0.002)
            assert call(device, Asio.STOP)() == 0
            assert call(device, Asio.DISPOSE_BUFFERS)() == 0
            assert messages == expected[step], messages
            assert received == [1.0] * (step + 1), received
        assert rates == [44100, 48000], rates
        assert sizes_seen == [512, 128], sizes_seen
        assert call(device, Asio.RELEASE)() == 0
        assert call(factory, Asio.RELEASE)() == 0
        sys.exit(0)
    if sys.argv[1] == "negotiate":
        import faulthandler

        faulthandler.dump_traceback_later(6, exit=True)
        sizes = [Int32() for _ in range(4)]
        assert (
            call(device, Asio.GET_BUFFER_SIZE, Pointer, Pointer, Pointer, Pointer)(
                *[c.byref(x) for x in sizes]
            )
            == 0
        )
        assert [x.value for x in sizes] == [32, 1024, 256, -1]
        assert call(device, Asio.CAN_SAMPLE_RATE, c.c_double)(96000) == Asio.NO_CLOCK
        assert call(device, Asio.CAN_SAMPLE_RATE, c.c_double)(44100) == 0
        assert call(device, Asio.SET_SAMPLE_RATE, c.c_double)(44100) == 0
        rate = c.c_double()
        assert (
            call(device, Asio.GET_SAMPLE_RATE, Pointer)(c.byref(rate)) == 0 and rate.value == 44100
        )
        assert (
            call(device, Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(
                lanes, 2, 123, callbacks
            )
            != 0
        )
        assert (
            call(device, Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(
                lanes, 2, 512, callbacks
            )
            == 0
        )
        assert call(device, Asio.SET_SAMPLE_RATE, c.c_double)(48000) != 0
        assert call(device, Asio.DISPOSE_BUFFERS)() == 0
        assert (
            call(device, Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(
                lanes, 2, 16, callbacks
            )
            != 0
        )
        assert (
            call(device, Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(
                lanes, 2, 32, callbacks
            )
            == 0
        )
        assert (
            call(device, Asio.GET_BUFFER_SIZE, Pointer, Pointer, Pointer, Pointer)(
                *[c.byref(x) for x in sizes]
            )
            == 0
        )
        assert sizes[2].value == 32
        assert call(device, Asio.DISPOSE_BUFFERS)() == 0
        assert call(device, Asio.RELEASE)() == 0
        assert call(factory, Asio.RELEASE)() == 0
        sys.exit(0)
    assert (
        call(device, Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(lanes, 2, 256, callbacks)
        == 0
    )
    assert call(device, Asio.START)() == 0
    until = time.monotonic() + 5
    while (len(received) < 3 or len(messages) < 4) and time.monotonic() < until:
        time.sleep(0.005)
    assert call(device, Asio.STOP)() == 0
    assert call(device, Asio.DISPOSE_BUFFERS)() == 0
    assert received == [1.0, 0.0, 1.0], received
    assert released_after_close == [True]
    assert messages == [6, 5, 3, 3], messages
    assert updates == [(0, 23, 41)], updates
    assert call(device, Asio.RELEASE)() == 0
elif sys.argv[1] in ("yes", "looper"):
    assert result_code == 0 and device, result_code
    assert call(device, Asio.INIT, Pointer)(None) == 1
    inputs, outputs = Int32(), Int32()
    assert (
        call(device, Asio.GET_CHANNELS, Pointer, Pointer)(c.byref(inputs), c.byref(outputs)) == 0
        and inputs.value == outputs.value == 32
    )
    if sys.argv[1] == "looper":

        class Buffer(c.Structure):
            _fields_ = [("input", Int32), ("index", Int32), ("halves", Pointer * 2)]

        lanes = (Buffer * 3)(Buffer(1, 10), Buffer(0, 1), Buffer(0, 7))
        received = []

        @c.WINFUNCTYPE(None, Int32, Int32)
        def process(half, direct):
            source, send, echo = [c.c_double.from_address(lane.halves[half]) for lane in lanes]
            send.value = 0.25 if not received else 0
            echo.value = source.value
            received.append(source.value)

        callbacks = (Pointer * 4)(c.cast(process, Pointer), None, None, None)
        assert (
            call(device, Asio.CREATE_BUFFERS, Pointer, Int32, Int32, Pointer)(
                lanes, 3, 256, callbacks
            )
            == 0
        )
        assert call(device, Asio.START)() == 0
        import time

        until = time.monotonic() + 5
        while len(received) < 3 and time.monotonic() < until:
            time.sleep(0.005)
        assert call(device, Asio.STOP)() == 0
        assert call(device, Asio.DISPOSE_BUFFERS)() == 0
        assert received == [0.0, 0.75, 0.0], received
    assert call(device, Asio.RELEASE)() == 0
else:
    # An uninvited DAW may enumerate our driver. Only init opens the UI.
    assert result_code == 0 and device
    name = c.create_string_buffer(32)
    call(device, Asio.GET_DRIVER_NAME, Pointer)(name)
    assert name.value == b"ASIO Link Pro X"
    assert call(device, Asio.RELEASE)() == 0
assert call(factory, Asio.RELEASE)() == 0 and dll.DllCanUnloadNow() == 0
